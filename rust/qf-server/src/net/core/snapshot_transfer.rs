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
        profiling::scope!("qf-server::net::snapshot_assembly");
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
        let world = frame.snapshot_world();
        let base_world = base.as_deref().map(PublishedFrame::snapshot_world);
        let replication = if let Some(cache) = &self.replication_snapshot_cache
            && cache.server_tick == frame.server_tick
            && cache.base_tick == base_tick
        {
            cache.value.clone()
        } else {
            let value = snapshot::replication_changes(world, base_world, self.lump_count)?;
            self.replication_snapshot_cache = Some(ReplicationSnapshotCache {
                server_tick: frame.server_tick,
                base_tick,
                value: value.clone(),
            });
            value
        };
        let recipient = frame.snapshot_for_recipient(base.as_deref(), slot)?;
        let mut packet = snapshot::build_snapshot(
            recipient,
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
            let value = snapshot::replication_changes(world, None, self.lump_count)?;
            self.replication_snapshot_cache = Some(ReplicationSnapshotCache {
                server_tick: frame.server_tick,
                base_tick: None,
                value: value.clone(),
            });
            packet = snapshot::build_snapshot(
                recipient.without_base(),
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
mod tests;
