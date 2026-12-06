use super::*;
use crate::engine::RosterDisclosure;
use crate::gametype::{GametypeContext, GametypeProgram};
use crate::test_world::EmptyWorld;
use qf_content::assets::EntityModelReference;
use qf_math::Vec3;
use qf_protocol::{
    GametypeHudWire, GametypeWire, InventoryWire, ServerFlags, decode_handshake_datagram,
};
use qf_sim::{
    combat::{Projectile, Team, WeaponId},
    entities::{DynamicModelView, MapSpawnFilter},
};
use std::num::NonZeroU32;

mod disclosure_tests;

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

fn preceding_frame(frame: &Publication) -> Publication {
    let mut previous = frame.clone();
    previous.server_tick = previous.server_tick.wrapping_sub(1);
    let server_tick = previous.server_tick;
    previous.test_fields_mut().replication.server_tick = server_tick;
    previous
}

#[test]
fn new_recipient_uses_only_its_views_when_the_base_predates_it() {
    let (mut core, _, spawn_count) = core_with_peers(2);
    let lump_count = core.lump_count;
    let frame = Arc::make_mut(&mut core.current_frame);
    let first = SlotId::new(0).unwrap();
    let joined = SlotId::new(1).unwrap();
    let projectile = Projectile {
        id: 21,
        owner: usize::from(first.as_u8()),
        weapon: WeaponId::RocketLauncher,
        origin: Vec3::ZERO,
        velocity: Vec3::ZERO,
        age_ms: 0,
    };
    let mut hidden = projectile.clone();
    hidden.id = 22;
    let local = {
        let fields = frame.test_fields_mut();
        fields.replication.projectiles = vec![projectile.clone(), hidden.clone()];
        *fields.projectile_views = Arc::new(vec![
            (first, vec![projectile.clone(), hidden]),
            (joined, vec![projectile.clone()]),
        ]);
        *fields.hud = vec![
            (first, GametypeHudWire::Freeplay { can_shoot: false }),
            (joined, GametypeHudWire::Freeplay { can_shoot: false }),
        ];
        assert_eq!(fields.locals[1].0, joined);
        assert_eq!(fields.roster_disclosures[1].0, joined);
        assert_eq!(fields.roster[0].slot, first);
        let local = fields.locals[1].1.clone();
        assert!(matches!(&local.inventory, InventoryWire::Present(_)));
        fields.locals[0].1.inventory = local.inventory.clone();
        assert!(fields.roster[0].pose.is_some());
        fields.roster_disclosures[1].1[0] = RosterDisclosure::new(false, false, true);
        local
    };
    let roster = frame
        .snapshot_for_recipient(None, joined)
        .unwrap()
        .roster
        .iter()
        .map(|entry| entry.to_owned())
        .collect::<Vec<_>>();

    let mut base = preceding_frame(frame);
    let fields = base.test_fields_mut();
    fields.locals.truncate(1);
    fields.hud.truncate(1);
    fields.roster_disclosures.truncate(1);
    Arc::make_mut(fields.projectile_views).truncate(1);

    let recipient = frame.snapshot_for_recipient(Some(&base), joined).unwrap();
    assert!(std::ptr::eq(
        recipient.local_player,
        &frame.test_fields().locals[1].1
    ));
    assert_eq!(recipient.roster.iter().next().unwrap().slot(), first);
    assert!(std::ptr::eq(
        recipient.projectiles.as_ptr(),
        frame.test_fields().projectile_views[1].1.as_ptr()
    ));
    let base_view = recipient.base.unwrap();
    assert!(base_view.local_player.is_none() && base_view.hud.is_none());
    assert!(base_view.roster.is_empty() && base_view.projectiles.is_empty());
    let changes = snapshot::replication_changes(
        frame.snapshot_world(),
        Some(base.snapshot_world()),
        lump_count,
    )
    .unwrap();
    let packet =
        snapshot::build_snapshot(recipient, spawn_count, 0, changes.clone(), false).unwrap();
    assert_eq!(packet.base_tick, Some(base.server_tick));
    assert_eq!(packet.local_player, local);
    assert_eq!(packet.roster_upserts, roster);
    assert!(packet.roster_removed.is_empty());
    assert_eq!(packet.projectiles_upserted, vec![projectile]);
    assert!(packet.projectiles_removed.is_empty());
    assert_eq!(
        packet.gametype_hud,
        Some(GametypeHudWire::Freeplay { can_shoot: false })
    );

    let source = frame.test_fields();
    let fields = base.test_fields_mut();
    *fields.roster_disclosures = source.roster_disclosures.clone();
    *fields.projectile_views = Arc::clone(source.projectile_views);
    *fields.hud = vec![
        (joined, GametypeHudWire::Freeplay { can_shoot: true }),
        (joined, GametypeHudWire::Freeplay { can_shoot: false }),
    ];
    let recipient = frame.snapshot_for_recipient(Some(&base), joined).unwrap();
    let packet = snapshot::build_snapshot(recipient, spawn_count, 0, changes, false).unwrap();
    assert_eq!(packet.local_player.inventory, local.inventory);
    assert!(packet.roster_upserts.is_empty());
    assert!(packet.roster_removed.is_empty());
    assert!(packet.projectiles_upserted.is_empty());
    assert!(packet.projectiles_removed.is_empty());
    assert!(packet.gametype_hud.is_none());
}

#[test]
fn current_recipient_requires_views_but_not_hud() {
    let (mut core, _, spawn_count) = core_with_peers(1);
    let lump_count = core.lump_count;
    let frame = Arc::make_mut(&mut core.current_frame);
    let slot = SlotId::new(0).unwrap();
    frame.test_fields_mut().hud.clear();
    let recipient = frame.snapshot_for_recipient(None, slot).unwrap();
    let changes = snapshot::replication_changes(frame.snapshot_world(), None, lump_count).unwrap();
    let packet = snapshot::build_snapshot(recipient, spawn_count, 0, changes, false).unwrap();
    assert!(packet.gametype_hud.is_none());

    let error = |frame: &Publication| {
        frame
            .snapshot_for_recipient(None, slot)
            .err()
            .unwrap()
            .to_string()
    };
    let locals = std::mem::take(frame.test_fields_mut().locals);
    assert_eq!(error(frame), "published frame has no local player for peer");
    *frame.test_fields_mut().locals = locals;
    let roster_views = std::mem::take(frame.test_fields_mut().roster_disclosures);
    assert_eq!(error(frame), "published frame has no recipient roster view");
    *frame.test_fields_mut().roster_disclosures = roster_views;
    *frame.test_fields_mut().projectile_views = Arc::new(Vec::new());
    assert_eq!(
        error(frame),
        "published frame has no recipient projectile view"
    );
}

fn fill_maximum_baseline(core: &mut Impl, spawn_count: SpawnCount) -> qf_protocol::SnapshotPacket {
    let lump_count = core.lump_count;
    let frame = Arc::make_mut(&mut core.current_frame);
    frame.test_fields_mut().replication.dynamic_models = (0..16)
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
    let baseline = |frame: &Publication| {
        let replication =
            snapshot::replication_changes(frame.snapshot_world(), None, lump_count).unwrap();
        snapshot::build_snapshot(
            frame
                .snapshot_for_recipient(None, SlotId::new(0).unwrap())
                .unwrap(),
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
    for model in &mut frame.test_fields_mut().replication.dynamic_models {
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
fn over_limit_delta_rebuilds_a_full_snapshot_for_the_same_recipient() {
    let (mut core, peers, spawn_count) = core_with_peers(1);
    let expected = fill_maximum_baseline(&mut core, spawn_count);
    let current = Arc::clone(&core.current_frame);
    let mut previous = preceding_frame(current.as_ref());
    previous.test_fields_mut().replication.dynamic_models = (16..144)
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
    let previous = Arc::new(previous);
    let recipient = current
        .snapshot_for_recipient(Some(previous.as_ref()), SlotId::new(0).unwrap())
        .unwrap();
    let changes = snapshot::replication_changes(
        current.snapshot_world(),
        Some(previous.snapshot_world()),
        core.lump_count,
    )
    .unwrap();
    let delta = snapshot::build_snapshot(recipient, spawn_count, 0, changes, true).unwrap();
    let mut bytes = vec![0; MAX_SNAPSHOT_BYTES];
    assert!(matches!(
        encode_snapshot(&delta, &mut bytes),
        Err(ProtocolError::BufferFull)
    ));

    let active = core.peer_mut(peers[0].0).unwrap().active_mut().unwrap();
    active.confirmed_base_tick = Some(previous.server_tick);
    active.pinned_base = Some(previous);
    active.force_full_snapshot = false;
    assert!(matches!(
        core.prepare_snapshot(peers[0].0, MonoTime::ZERO).unwrap(),
        SnapshotPreparation::Ready
    ));
    let PeerPhase::Active(active) = &core.peer(peers[0].0).unwrap().phase else {
        panic!("peer must remain active");
    };
    assert!(active.confirmed_base_tick.is_none());
    assert!(active.pinned_base.is_none());
    let transfer = active.transfer.as_ref().unwrap();
    assert!(Arc::ptr_eq(&transfer.frame, &current));
    assert_eq!(
        qf_protocol::decode_snapshot(&transfer.bytes).unwrap(),
        expected
    );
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
    let frame = Arc::make_mut(&mut oversized.current_frame);
    frame
        .test_fields_mut()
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
        decode_handshake_datagram(outbound.datagram.as_slice(), Some(peers[0].1.get())).unwrap();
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

    let mut frame = core.current_frame.as_ref().clone();
    frame.server_tick = baseline.server_tick.wrapping_add(1);
    let server_tick = frame.server_tick;
    frame.test_fields_mut().replication.server_tick = server_tick;
    frame.test_fields_mut().replication.dynamic_models = (0..2)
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
    core.current_frame = Arc::new(frame);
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

    let frame = Arc::make_mut(&mut core.current_frame);
    frame.test_fields_mut().replication.dynamic_models = (0..8)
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
    *frame.test_fields_mut().projectile_views =
        Arc::new(vec![(first, projectiles), (second, Vec::new())]);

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
