use super::*;
use crate::net::snapshot;

pub(super) enum SnapshotPreparation {
    Ready,
    TooLarge,
}

impl Impl {
    pub(super) fn prepare_snapshot(
        &mut self,
        addr: SocketAddr,
        now: MonoTime,
    ) -> ServerResult<SnapshotPreparation> {
        if !self.snapshots_ready {
            return Ok(SnapshotPreparation::Ready);
        }

        let Some(index) = self.peers.get(&addr).copied() else {
            return Ok(SnapshotPreparation::Ready);
        };
        let Some(ServerSlot::Human(peer)) = self.slots.get_mut(index) else {
            return Ok(SnapshotPreparation::Ready);
        };
        if peer.reliable_overflowed {
            return Ok(SnapshotPreparation::Ready);
        }
        let slot = peer.slot;
        let session_token = peer.session_token;
        let deferred_pending = !peer.deferred_reliable.is_empty();
        let endpoint = &mut peer.endpoint;
        let Some(active) = (match &mut peer.phase {
            PeerPhase::Active(active) => Some(active),
            PeerPhase::ConnectedAwaitingBegin(_) => None,
        }) else {
            return Ok(SnapshotPreparation::Ready);
        };

        let transfer_complete = active.transfer.as_ref().is_some_and(|transfer| {
            transfer.applied
                && transfer
                    .last_message
                    .is_some_and(|id| !endpoint.reliable_message_pending(id))
        });
        if transfer_complete {
            let transfer = active.transfer.take().expect("completed transfer exists");
            active.confirmed_base_tick = Some(transfer.frame.server_tick);
            active.pinned_base = Some(transfer.frame);
            active.force_full_snapshot = false;
            active.snapshot_due = true;
        }
        if let Some(transfer) = &mut active.transfer {
            if !deferred_pending
                && endpoint.pending_reliable_messages() < MAX_SNAPSHOT_RELIABLE_MESSAGES
                && transfer.next_offset < transfer.bytes.len()
            {
                let end =
                    (transfer.next_offset + MAX_SNAPSHOT_PART_BYTES).min(transfer.bytes.len());
                let part = S2CReliable::SnapshotPart(ReliableSnapshotPart {
                    transfer_id: transfer.id,
                    spawn_count: self.config_spawn_count,
                    server_tick: transfer.frame.server_tick,
                    total_len: u32::try_from(transfer.bytes.len())
                        .expect("snapshot length is bounded"),
                    offset: u32::try_from(transfer.next_offset)
                        .expect("snapshot offset is bounded"),
                    data: transfer.bytes[transfer.next_offset..end].to_vec(),
                });
                if let Some(id) = endpoint
                    .queue_reliable_tracked(&part, ReliableClass::Critical)
                    .map_err(protocol_error)?
                {
                    transfer.next_offset = end;
                    transfer.last_message = Some(id);
                }
            }
            return Ok(SnapshotPreparation::Ready);
        }

        if !active.emissions.is_empty() {
            return Ok(SnapshotPreparation::Ready);
        }
        active.candidates.retain(|candidate| {
            !(candidate.fragmented
                && candidate.base_tick.is_none()
                && !candidate.complete()
                && now.saturating_sub(candidate.created_at) >= Duration::from_secs(2))
        });
        if !active.snapshot_due {
            return Ok(SnapshotPreparation::Ready);
        }
        let Some(frame) = self.frames.back().cloned() else {
            return Ok(SnapshotPreparation::Ready);
        };
        let mut base = if active.force_full_snapshot {
            None
        } else {
            active.confirmed_base_tick.and_then(|tick| {
                active
                    .pinned_base
                    .as_ref()
                    .filter(|frame| frame.server_tick == tick)
                    .cloned()
                    .or_else(|| {
                        self.frames
                            .iter()
                            .find(|frame| frame.server_tick == tick)
                            .cloned()
                    })
            })
        };
        let mut pinned = base.as_ref().is_some_and(|base| {
            active
                .pinned_base
                .as_ref()
                .is_some_and(|anchor| Arc::ptr_eq(base, anchor))
        });
        if let Some(base_frame) = &base {
            let distance = frame.server_tick.wrapping_sub(base_frame.server_tick);
            if pinned && distance == 0 {
                return Ok(SnapshotPreparation::Ready);
            }
            if distance == 0 || distance >= 0x8000_0000 || (!pinned && distance > 256) {
                base = None;
                pinned = false;
                active.confirmed_base_tick = None;
                active.pinned_base = None;
                active.force_full_snapshot = true;
            }
        }
        if base.is_none()
            && active.candidates.iter().any(|candidate| {
                candidate.fragmented && candidate.base_tick.is_none() && !candidate.invalidated
            })
        {
            return Ok(SnapshotPreparation::Ready);
        }

        let base_tick = base.as_ref().map(|base| base.server_tick);
        let replication = if let Some(cache) = &self.replication_snapshot_cache
            && cache.server_tick == frame.server_tick
            && cache.base_tick == base_tick
        {
            cache.value.clone()
        } else {
            let value = snapshot::replication_changes(
                &frame.replication,
                base.as_ref().map(|base| &base.replication),
                self.lump_count,
            )?;
            self.replication_snapshot_cache = Some(ReplicationSnapshotCache {
                server_tick: frame.server_tick,
                base_tick,
                value: value.clone(),
            });
            value
        };
        let mut packet = snapshot::build_snapshot_with_replication(
            &frame,
            base.as_deref(),
            slot,
            self.config_spawn_count,
            active.acked_cmd_seq,
            replication,
            pinned,
        )?;
        let header = PacketHeader {
            kind: PacketKind::Session,
            payload_len: 0,
            sequence: endpoint.next_packet_sequence(),
            ack: 0,
            ack_bits: 0,
            session_token: session_token.get(),
            tick: frame.server_tick,
        };
        let mut encoded = encode_snapshot_or_fragments(header, false, &packet);
        if matches!(encoded, Err(ProtocolError::BufferFull)) && base.is_some() {
            active.confirmed_base_tick = None;
            active.pinned_base = None;
            active.force_full_snapshot = true;
            let value = snapshot::replication_changes(&frame.replication, None, self.lump_count)?;
            self.replication_snapshot_cache = Some(ReplicationSnapshotCache {
                server_tick: frame.server_tick,
                base_tick: None,
                value: value.clone(),
            });
            packet = snapshot::build_snapshot_with_replication(
                &frame,
                None,
                slot,
                self.config_spawn_count,
                active.acked_cmd_seq,
                value,
                false,
            )?;
            encoded = encode_snapshot_or_fragments(header, false, &packet);
        }
        let datagrams = match encoded {
            Ok(datagrams) => datagrams,
            Err(ProtocolError::TooManyFragments(_)) => {
                let mut bytes = vec![0; MAX_SNAPSHOT_BYTES];
                let length = match encode_snapshot(&packet, &mut bytes) {
                    Ok(length) => length,
                    Err(ProtocolError::BufferFull) => return Ok(SnapshotPreparation::TooLarge),
                    Err(error) => return Err(protocol_error(error)),
                };
                bytes.truncate(length);
                for candidate in &mut active.candidates {
                    candidate.invalidated = true;
                }
                let id = active.next_transfer_id;
                active.next_transfer_id = id.wrapping_add(1);
                active.transfer = Some(SnapshotTransfer {
                    id,
                    frame,
                    bytes,
                    next_offset: 0,
                    last_message: None,
                    applied: false,
                });
                active.snapshot_due = false;
                return Ok(SnapshotPreparation::Ready);
            }
            Err(ProtocolError::BufferFull) => return Ok(SnapshotPreparation::TooLarge),
            Err(error) => return Err(protocol_error(error)),
        };
        let count = u8::try_from(datagrams.datagrams.len())
            .map_err(|_| ServerError::new("snapshot fragment count overflow"))?;
        let first = endpoint
            .reserve_snapshot_sequences(count)
            .map_err(protocol_error)?;
        let encoded_first = datagrams
            .datagrams
            .first()
            .and_then(|packet| decode_header(packet.as_slice()).ok())
            .map(|header| header.sequence)
            .ok_or_else(|| ServerError::new("snapshot helper returned no datagrams"))?;
        if first != encoded_first {
            return Err(ServerError::new("snapshot sequence reservation drifted"));
        }

        let candidate_id = active.next_candidate_id;
        active.next_candidate_id = active.next_candidate_id.wrapping_add(1);
        let tick = packet.server_tick;
        let base_tick = packet.base_tick;
        let sequences = datagrams
            .datagrams
            .into_iter()
            .enumerate()
            .map(|(index, datagram)| {
                let sequence = first.wrapping_add(index as u32);
                active.emissions.push_back(SnapshotEmission {
                    candidate_id,
                    sequence,
                    datagram,
                });
                CandidateSequence {
                    sequence,
                    emitted: false,
                    acknowledged: false,
                }
            })
            .collect::<Vec<_>>();
        active.candidates.push_back(SnapshotCandidate {
            id: candidate_id,
            created_at: now,
            tick,
            base_tick,
            fragmented: sequences.len() > 1,
            invalidated: false,
            sequences,
        });
        while active.candidates.len() > MAX_SNAPSHOT_CANDIDATES {
            active.candidates.pop_front();
        }
        active.snapshot_due = false;
        active.force_full_snapshot = false;
        Ok(SnapshotPreparation::Ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gametype::{GametypeContext, GametypeProgram};
    use qf_content::assets::EntityModelReference;
    use qf_math::Vec3;
    use qf_protocol::{GametypeWire, ServerFlags, decode_handshake_datagram};
    use qf_sim::{
        combat::{Projectile, Team, WeaponId},
        entities::{BrushModels, DynamicModelView, MapSpawnFilter},
        movement::pmove::{PmTrace, PmoveWorld},
    };
    use std::num::NonZeroU32;

    struct EmptyWorld;

    impl PmoveWorld for EmptyWorld {
        fn trace(&self, _: Vec3, _: Vec3, _: Vec3, end: Vec3, _: u32) -> PmTrace {
            PmTrace::miss(end)
        }

        fn point_contents(&self, _: Vec3) -> u32 {
            0
        }
    }

    impl BrushModels for EmptyWorld {
        fn model_bounds(&self, _: usize) -> Option<(Vec3, Vec3)> {
            None
        }

        fn box_touches_model(&self, _: usize, _: Vec3, _: Vec3, _: Vec3) -> bool {
            false
        }
    }

    struct EmptyGametype;

    impl GametypeProgram for EmptyGametype {
        fn spawn_filter(&mut self) -> ServerResult<MapSpawnFilter> {
            Ok(MapSpawnFilter::free_for_all())
        }

        fn init(&mut self, _: &mut GametypeContext<'_>) -> ServerResult<()> {
            Ok(())
        }

        fn tick(&mut self, _: &mut GametypeContext<'_>) -> ServerResult<()> {
            Ok(())
        }

        fn state_hash(&self) -> u64 {
            0
        }
    }

    fn peer(slot: SlotId, token: SessionToken) -> PeerSession {
        let challenge = u64::from(slot.as_u8()) + 1;
        let mut active = ActivePeer::new(challenge);
        active.snapshot_due = true;
        PeerSession {
            client_id: ClientId(NonZeroU32::new(u32::from(slot.as_u8()) + 1).unwrap()),
            session_token: token,
            slot,
            client_nonce: challenge,
            server_challenge: challenge,
            name: format!("peer-{}", slot.as_u8()),
            user_info: BTreeMap::new(),
            reliable_overflowed: false,
            deferred_reliable: VecDeque::new(),
            deferred_reliable_bytes: 0,
            initial_team: Team::Alpha,
            endpoint: SessionEndpoint::new(token, MonoTime::ZERO),
            phase: PeerPhase::Active(active),
            last_seen: MonoTime::ZERO,
        }
    }

    fn core_with_peers(count: u8) -> (Impl, Vec<(SocketAddr, SessionToken)>, SpawnCount) {
        let flags = ServerFlags {
            pure: false,
            cheats: false,
            instagib: false,
        };
        let world = Arc::new(EmptyWorld);
        let mut game = ServerMatch::with_world(
            crate::ServerConfig {
                seed: 1,
                max_clients: count,
                flags,
            },
            world.clone(),
            world,
            &[],
            &[],
            Box::new(EmptyGametype),
        )
        .unwrap();
        for index in 0..count {
            game.add_human(
                SlotId::new(index).unwrap(),
                format!("peer-{index}"),
                Team::Alpha,
            )
            .unwrap();
        }
        game.tick(&[]).unwrap();
        let spawn_count = SpawnCount(NonZeroU32::new(1).unwrap());
        let mut core = Impl::new(
            super::super::super::NetConfig {
                bind: "127.0.0.1:0".parse().unwrap(),
                spawn_count,
                snapshot_hz: 125,
                password: None,
                server_data: S2CReliable::ServerData {
                    spawn_count,
                    gametype: GametypeWire::Freeplay,
                    flags,
                    map_name: "test".into(),
                    map_entry: "maps/test.bsp".into(),
                    map_sha256: [0; 32],
                    content_manifest: Vec::new(),
                    content_http_url: None,
                    server_info: Vec::new(),
                    max_clients: count,
                    local_slot: SlotId::new(0).unwrap(),
                    options_schema: Vec::new(),
                },
                cookie_secret: [1; 16],
                token_seed: [2; 32],
            },
            game,
            ActiveSessions::default(),
        )
        .unwrap();
        let mut peers = Vec::new();
        for index in 0..count {
            let slot = SlotId::new(index).unwrap();
            let addr = SocketAddr::from(([127, 0, 0, 1], 30001 + u16::from(index)));
            let token = SessionToken(NonZeroU32::new(11 + u32::from(index)).unwrap());
            core.slots[usize::from(index)] = ServerSlot::Human(Box::new(peer(slot, token)));
            core.peers.insert(addr, usize::from(index));
            peers.push((addr, token));
        }
        core.snapshots_ready = true;
        (core, peers, spawn_count)
    }

    fn fill_maximum_baseline(
        core: &mut Impl,
        spawn_count: SpawnCount,
    ) -> qf_protocol::SnapshotPacket {
        let lump_count = core.lump_count;
        let frame = Arc::get_mut(core.frames.back_mut().unwrap()).unwrap();
        frame.replication.dynamic_models = (0..16)
            .map(|id| DynamicModelView {
                id,
                origin: Vec3::ZERO,
                yaw_degrees: 0.0,
                models: vec![EntityModelReference {
                    model: String::new(),
                    attach_to_tag: None,
                    animated: false,
                }],
                skin: None,
            })
            .collect();
        let baseline = |frame: &PublishedFrame| {
            let replication =
                snapshot::replication_changes(&frame.replication, None, lump_count).unwrap();
            snapshot::build_snapshot_with_replication(
                frame,
                None,
                SlotId::new(0).unwrap(),
                spawn_count,
                0,
                replication,
                false,
            )
            .unwrap()
        };
        let mut bytes = vec![0; MAX_SNAPSHOT_BYTES];
        let initial = encode_snapshot(&baseline(frame), &mut bytes).unwrap();
        let mut remaining = MAX_SNAPSHOT_BYTES - initial;
        for model in &mut frame.replication.dynamic_models {
            let length = remaining.min(4096);
            model.models[0].model = "m".repeat(length);
            remaining -= length;
        }
        assert_eq!(remaining, 0);
        let packet = baseline(frame);
        assert_eq!(
            encode_snapshot(&packet, &mut bytes).unwrap(),
            MAX_SNAPSHOT_BYTES
        );
        packet
    }

    #[test]
    fn exact_maximum_snapshot_transfers_and_one_extra_byte_disconnects() {
        let (mut core, peers, spawn_count) = core_with_peers(1);
        let expected = fill_maximum_baseline(&mut core, spawn_count);
        let (addr, token) = peers[0];
        let mut client = SessionEndpoint::<C2SReliable, S2CReliable>::new(token, MonoTime::ZERO);
        let mut assembler = qf_protocol::ReliableSnapshotAssembler::new();
        let mut completed = None;
        let mut parts_received = 0;
        let mut print_after_parts = None;
        for _ in 0..500 {
            for _ in 0..256 {
                let Some(outbound) = core.poll_transmit(MonoTime::ZERO).unwrap() else {
                    break;
                };
                assert!(outbound.datagram.as_slice().len() <= MAX_DATAGRAM);
                let events = client
                    .handle_datagram(MonoTime::ZERO, outbound.datagram.as_slice())
                    .unwrap();
                for message in events.reliable {
                    match message {
                        S2CReliable::SnapshotPart(part) => {
                            parts_received += 1;
                            if parts_received == 1 {
                                client
                                    .queue_reliable(&C2SReliable::SnapshotApplied {
                                        transfer_id: part.transfer_id,
                                        spawn_count,
                                        server_tick: part.server_tick,
                                    })
                                    .unwrap();
                                core.queue_peer_message(
                                    addr,
                                    S2CReliable::ServerPrint {
                                        kind: PrintKind::Warning,
                                        text: "control message".into(),
                                    },
                                )
                                .unwrap();
                            }
                            if let Some((id, packet)) = assembler.push(part).unwrap() {
                                client
                                    .queue_reliable(&C2SReliable::SnapshotApplied {
                                        transfer_id: id,
                                        spawn_count,
                                        server_tick: packet.server_tick,
                                    })
                                    .unwrap();
                                completed = Some(packet);
                            }
                        }
                        S2CReliable::ServerPrint { .. } => {
                            print_after_parts = Some(parts_received);
                        }
                        _ => {}
                    }
                }
            }
            let mut datagram = [0; MAX_DATAGRAM];
            if let Some(length) = client
                .poll_transmit(MonoTime::ZERO, 0, None, &mut datagram)
                .unwrap()
            {
                core.handle_datagram(MonoTime::ZERO, addr, &datagram[..length])
                    .unwrap();
            }
            if completed.is_none() {
                assert!(core.peer(addr).is_some_and(|peer| {
                    matches!(&peer.phase, PeerPhase::Active(active) if active.confirmed_base_tick.is_none())
                }));
            }
            if completed.is_some()
                && core.peer(addr).is_some_and(|peer| {
                    matches!(&peer.phase, PeerPhase::Active(active) if active.pinned_base.is_some())
                })
            {
                break;
            }
        }
        assert_eq!(completed, Some(expected));
        assert!(print_after_parts.is_some_and(|count| count > 0 && count < parts_received));
        assert!(core.peer(addr).is_some_and(|peer| {
            matches!(&peer.phase, PeerPhase::Active(active) if active.pinned_base.is_some())
        }));

        let (mut oversized, peers, spawn_count) = core_with_peers(1);
        fill_maximum_baseline(&mut oversized, spawn_count);
        let frame = Arc::get_mut(oversized.frames.back_mut().unwrap()).unwrap();
        frame
            .replication
            .dynamic_models
            .iter_mut()
            .find(|model| model.models[0].model.len() < 4096)
            .unwrap()
            .models[0]
            .model
            .push('m');
        let outbound = oversized.poll_transmit(MonoTime::ZERO).unwrap().unwrap();
        let (_, notice) =
            decode_handshake_datagram(outbound.datagram.as_slice(), Some(peers[0].1.get()))
                .unwrap();
        assert!(matches!(
            notice,
            HandshakeMsg::Disconnected {
                reason: DisconnectReason::SnapshotTooLarge,
                ..
            }
        ));
    }

    #[test]
    fn oversized_delta_uses_reliable_transfer_against_the_acknowledged_base() {
        let (mut core, peers, spawn_count) = core_with_peers(1);
        let (addr, token) = peers[0];
        let mut client = SessionEndpoint::<C2SReliable, S2CReliable>::new(token, MonoTime::ZERO);
        let baseline = core.poll_transmit(MonoTime::ZERO).unwrap().unwrap();
        let events = client
            .handle_datagram(MonoTime::ZERO, baseline.datagram.as_slice())
            .unwrap();
        let Some(UnreliableBody::Snapshot(baseline)) = events.unreliable else {
            panic!("the initial baseline must use the small snapshot path");
        };
        let mut datagram = [0; MAX_DATAGRAM];
        let length = client
            .poll_transmit(MonoTime::ZERO, 0, None, &mut datagram)
            .unwrap()
            .unwrap();
        core.handle_datagram(MonoTime::ZERO, addr, &datagram[..length])
            .unwrap();

        let old = core.frames.back().unwrap();
        let mut frame = PublishedFrame {
            server_tick: baseline.server_tick.wrapping_add(1),
            replication: old.replication.clone(),
            locals: old.locals.clone(),
            roster: old.roster.clone(),
            roster_views: Arc::clone(&old.roster_views),
            hud: old.hud.clone(),
            projectile_views: Arc::clone(&old.projectile_views),
        };
        frame.replication.server_tick = frame.server_tick;
        frame.replication.dynamic_models = (0..2)
            .map(|id| DynamicModelView {
                id,
                origin: Vec3::ZERO,
                yaw_degrees: 0.0,
                models: vec![EntityModelReference {
                    model: "m".repeat(3000),
                    attach_to_tag: None,
                    animated: false,
                }],
                skin: None,
            })
            .collect();
        core.frames.push_back(Arc::new(frame));
        if let Some(active) = core.peer_mut(addr).and_then(PeerSession::active_mut) {
            assert_eq!(active.confirmed_base_tick, Some(baseline.server_tick));
            active.snapshot_due = true;
        } else {
            panic!("peer must remain active");
        }

        let mut assembler = qf_protocol::ReliableSnapshotAssembler::new();
        let mut received = None;
        for _ in 0..100 {
            for _ in 0..32 {
                let Some(outbound) = core.poll_transmit(MonoTime::ZERO).unwrap() else {
                    break;
                };
                let events = client
                    .handle_datagram(MonoTime::ZERO, outbound.datagram.as_slice())
                    .unwrap();
                for message in events.reliable {
                    if let S2CReliable::SnapshotPart(part) = message
                        && let Some((id, packet)) = assembler.push(part).unwrap()
                    {
                        client
                            .queue_reliable(&C2SReliable::SnapshotApplied {
                                transfer_id: id,
                                spawn_count,
                                server_tick: packet.server_tick,
                            })
                            .unwrap();
                        received = Some(packet);
                    }
                }
            }
            if let Some(length) = client
                .poll_transmit(MonoTime::ZERO, 0, None, &mut datagram)
                .unwrap()
            {
                core.handle_datagram(MonoTime::ZERO, addr, &datagram[..length])
                    .unwrap();
            }
            if received.is_some() {
                break;
            }
        }
        let delta = received.expect("the large delta must be transferred");
        assert_eq!(delta.base_tick, Some(baseline.server_tick));
        assert_eq!(delta.dynamic_models_upserted.len(), 2);
        assert!(
            delta
                .dynamic_models_upserted
                .iter()
                .all(|model| model.model_path.len() == 3000)
        );
    }

    #[test]
    fn application_ack_before_final_delivery_is_not_latched() {
        let (mut core, peers, spawn_count) = core_with_peers(1);
        let expected = fill_maximum_baseline(&mut core, spawn_count);
        let (addr, token) = peers[0];
        let mut client = SessionEndpoint::<C2SReliable, S2CReliable>::new(token, MonoTime::ZERO);
        let mut final_datagram = None;
        for _ in 0..500 {
            for _ in 0..256 {
                let Some(outbound) = core.poll_transmit(MonoTime::ZERO).unwrap() else {
                    break;
                };
                let all_queued = core.peer(addr).is_some_and(|peer| {
                    matches!(&peer.phase, PeerPhase::Active(active)
                        if active.transfer.as_ref().is_some_and(|transfer|
                            transfer.next_offset == transfer.bytes.len()))
                });
                if all_queued {
                    final_datagram = Some(outbound.datagram.as_slice().to_vec());
                    break;
                }
                client
                    .handle_datagram(MonoTime::ZERO, outbound.datagram.as_slice())
                    .unwrap();
            }
            if final_datagram.is_some() {
                break;
            }
            let mut datagram = [0; MAX_DATAGRAM];
            if let Some(length) = client
                .poll_transmit(MonoTime::ZERO, 0, None, &mut datagram)
                .unwrap()
            {
                core.handle_datagram(MonoTime::ZERO, addr, &datagram[..length])
                    .unwrap();
            }
        }
        let final_datagram = final_datagram.expect("the last part must be queued");
        client
            .queue_reliable(&C2SReliable::SnapshotApplied {
                transfer_id: 0,
                spawn_count,
                server_tick: expected.server_tick,
            })
            .unwrap();
        let mut datagram = [0; MAX_DATAGRAM];
        let length = client
            .poll_transmit(MonoTime::ZERO, 0, None, &mut datagram)
            .unwrap()
            .unwrap();
        core.handle_datagram(MonoTime::ZERO, addr, &datagram[..length])
            .unwrap();

        client
            .handle_datagram(MonoTime::ZERO, &final_datagram)
            .unwrap();
        let length = client
            .poll_transmit(MonoTime::ZERO, 0, None, &mut datagram)
            .unwrap()
            .unwrap();
        core.handle_datagram(MonoTime::ZERO, addr, &datagram[..length])
            .unwrap();
        core.poll_transmit(MonoTime::ZERO).unwrap();
        assert!(core.peer(addr).is_some_and(|peer| {
            matches!(&peer.phase, PeerPhase::Active(active)
                if active.confirmed_base_tick.is_none() && active.transfer.is_some())
        }));
    }

    #[test]
    fn oversized_recipient_is_disconnected_without_stopping_other_peers() {
        let (mut core, peers, _) = core_with_peers(2);
        let first = SlotId::new(0).unwrap();
        let second = SlotId::new(1).unwrap();
        let (first_addr, first_token) = peers[0];
        let (second_addr, second_token) = peers[1];

        let frame = Arc::get_mut(core.frames.back_mut().unwrap()).unwrap();
        frame.replication.dynamic_models = (0..8)
            .map(|id| DynamicModelView {
                id,
                origin: Vec3::ZERO,
                yaw_degrees: 0.0,
                models: vec![EntityModelReference {
                    model: "m".repeat(4096),
                    attach_to_tag: None,
                    animated: false,
                }],
                skin: None,
            })
            .collect();
        let projectiles = (0..1024)
            .map(|id| Projectile {
                id,
                owner: 0,
                weapon: WeaponId::RocketLauncher,
                origin: Vec3::ZERO,
                velocity: Vec3::ZERO,
                age_ms: 0,
            })
            .collect();
        frame.projectile_views = Arc::new(vec![(first, projectiles), (second, Vec::new())]);

        let disconnected = core.poll_transmit(MonoTime::ZERO).unwrap().unwrap();
        assert_eq!(disconnected.addr, first_addr);
        let (_, notice) =
            decode_handshake_datagram(disconnected.datagram.as_slice(), Some(first_token.get()))
                .unwrap();
        assert!(matches!(
            notice,
            HandshakeMsg::Disconnected {
                reason: DisconnectReason::SnapshotTooLarge,
                ..
            }
        ));
        assert_eq!(core.human_count(), 1);
        assert!(core.peers.contains_key(&second_addr));

        let mut receiver =
            SessionEndpoint::<C2SReliable, S2CReliable>::new(second_token, MonoTime::ZERO);
        let mut received_part = false;
        for _ in 0..5 {
            if let Some(outbound) = core.poll_transmit(MonoTime::ZERO).unwrap() {
                assert_eq!(outbound.addr, second_addr);
                let events = receiver
                    .handle_datagram(MonoTime::ZERO, outbound.datagram.as_slice())
                    .unwrap();
                received_part |= events
                    .reliable
                    .iter()
                    .any(|message| matches!(message, S2CReliable::SnapshotPart(_)));
            }
        }
        assert!(
            received_part,
            "the unaffected peer must continue receiving snapshots"
        );
    }
}
