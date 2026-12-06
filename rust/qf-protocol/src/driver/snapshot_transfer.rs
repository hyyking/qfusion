use crate::messages::{ReliableSnapshotPart, SnapshotPacket, decode_snapshot};
use crate::types::{ProtocolError, SpawnCount, sequence_is_newer};

struct Assembly {
    transfer_id: u32,
    spawn_count: SpawnCount,
    server_tick: u32,
    total_len: usize,
    bytes: Vec<u8>,
}

/// Reassembles one bounded, ordered reliable snapshot transfer per session.
#[derive(Default)]
pub struct ReliableSnapshotAssembler {
    newest: Option<u32>,
    active: Option<Assembly>,
}

impl ReliableSnapshotAssembler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.newest = None;
        self.active = None;
    }

    pub fn push(
        &mut self,
        part: ReliableSnapshotPart,
    ) -> Result<Option<(u32, SnapshotPacket)>, ProtocolError> {
        part.validate()?;
        let is_new = match self.newest {
            None => true,
            Some(id) if part.transfer_id == id => {
                if self.active.is_none() {
                    return Ok(None);
                }
                false
            }
            Some(id) if sequence_is_newer(part.transfer_id, id) => true,
            Some(_) => return Ok(None),
        };
        if is_new {
            if part.offset != 0 {
                return Err(ProtocolError::InvalidField("snapshot_part.first_offset"));
            }
            let total_len = usize::try_from(part.total_len)
                .map_err(|_| ProtocolError::InvalidField("snapshot_part.total"))?;
            if part.data.len() == total_len {
                let packet = decode_snapshot(&part.data)?;
                validate_snapshot_identity(&part, &packet)?;
                self.newest = Some(part.transfer_id);
                self.active = None;
                return Ok(Some((part.transfer_id, packet)));
            }
            self.newest = Some(part.transfer_id);
            self.active = Some(Assembly {
                transfer_id: part.transfer_id,
                spawn_count: part.spawn_count,
                server_tick: part.server_tick,
                total_len,
                bytes: part.data,
            });
            return Ok(None);
        }

        let active = self.active.as_mut().expect("active transfer checked");
        let total_len = usize::try_from(part.total_len)
            .map_err(|_| ProtocolError::InvalidField("snapshot_part.total"))?;
        if active.transfer_id != part.transfer_id
            || active.spawn_count != part.spawn_count
            || active.server_tick != part.server_tick
            || active.total_len != total_len
        {
            return Err(ProtocolError::InvalidField("snapshot_part.identity"));
        }
        let offset = usize::try_from(part.offset)
            .map_err(|_| ProtocolError::InvalidField("snapshot_part.offset"))?;
        if offset < active.bytes.len() {
            let end = offset + part.data.len();
            return if active.bytes.get(offset..end) == Some(part.data.as_slice()) {
                Ok(None)
            } else {
                Err(ProtocolError::InvalidField("snapshot_part.conflict"))
            };
        }
        if offset != active.bytes.len() {
            return Err(ProtocolError::InvalidField("snapshot_part.order"));
        }
        if offset + part.data.len() == active.total_len {
            let mut bytes = Vec::with_capacity(active.total_len);
            bytes.extend_from_slice(&active.bytes);
            bytes.extend_from_slice(&part.data);
            let packet = decode_snapshot(&bytes)?;
            validate_snapshot_identity(&part, &packet)?;
            self.active = None;
            return Ok(Some((part.transfer_id, packet)));
        }
        active.bytes.extend_from_slice(&part.data);
        Ok(None)
    }
}

fn validate_snapshot_identity(
    part: &ReliableSnapshotPart,
    packet: &SnapshotPacket,
) -> Result<(), ProtocolError> {
    if packet.spawn_count != part.spawn_count || packet.server_tick != part.server_tick {
        return Err(ProtocolError::InvalidField(
            "snapshot_part.snapshot_identity",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::messages::{
        DynamicModelSnap, EntityVisibilityWire, InventoryWire, LocalPlayerSnap, S2CReliable,
        encode_s2c, encode_snapshot,
    };
    use crate::types::{MAX_RELIABLE_CHUNK_DATA, MAX_SNAPSHOT_BYTES, MAX_SNAPSHOT_PART_BYTES};
    use qf_math::Vec3;
    use qf_sim::{combat::Team, movement::pmove::PmoveState};
    use std::num::NonZeroU32;

    fn snapshot() -> SnapshotPacket {
        SnapshotPacket {
            spawn_count: SpawnCount(NonZeroU32::new(1).unwrap()),
            server_tick: 42,
            base_tick: None,
            acked_cmd_seq: 0,
            local_player: LocalPlayerSnap {
                pmove: PmoveState::new(Vec3::ZERO),
                noclip: false,
                alive: true,
                team: Team::Alpha,
                health: 100,
                armor: 0,
                can_shoot: true,
                movement_locked: false,
                is_ready: false,
                can_ready: true,
                teleport_seq: 0,
                inventory: InventoryWire::Absent,
            },
            roster_upserts: Vec::new(),
            roster_removed: Vec::new(),
            movers: Vec::new(),
            movers_removed: Vec::new(),
            projectiles_upserted: Vec::new(),
            projectiles_removed: Vec::new(),
            entity_visibility: EntityVisibilityWire::FullBitset {
                lump_count: 0,
                bits: Vec::new(),
            },
            dynamic_models_upserted: vec![DynamicModelSnap {
                id: 1,
                origin: Vec3::ZERO,
                yaw_degrees: 0.0,
                model_path: String::new(),
                skin: None,
            }],
            dynamic_models_removed: Vec::new(),
            gametype_hud: None,
        }
    }

    fn parts(packet: &SnapshotPacket, bytes: &[u8], id: u32) -> Vec<ReliableSnapshotPart> {
        bytes
            .chunks(MAX_SNAPSHOT_PART_BYTES)
            .enumerate()
            .map(|(index, data)| ReliableSnapshotPart {
                transfer_id: id,
                spawn_count: packet.spawn_count,
                server_tick: packet.server_tick,
                total_len: u32::try_from(bytes.len()).unwrap(),
                offset: u32::try_from(index * MAX_SNAPSHOT_PART_BYTES).unwrap(),
                data: data.to_vec(),
            })
            .collect()
    }

    #[test]
    fn exact_maximum_snapshot_round_trips_in_bounded_reliable_parts() {
        let mut packet = snapshot();
        let model = packet.dynamic_models_upserted[0].clone();
        packet.dynamic_models_upserted = (0..16)
            .map(|id| DynamicModelSnap {
                id,
                ..model.clone()
            })
            .collect();
        let mut bytes = vec![0; MAX_SNAPSHOT_BYTES];
        let initial = encode_snapshot(&packet, &mut bytes).unwrap();
        let mut remaining = MAX_SNAPSHOT_BYTES - initial;
        for model in &mut packet.dynamic_models_upserted {
            let length = remaining.min(4096);
            model.model_path = "x".repeat(length);
            remaining -= length;
        }
        assert_eq!(remaining, 0);
        let length = encode_snapshot(&packet, &mut bytes).unwrap();
        assert_eq!(length, MAX_SNAPSHOT_BYTES);

        let mut assembler = ReliableSnapshotAssembler::new();
        let mut completed = None;
        for part in parts(&packet, &bytes, 9) {
            let mut wire = [0; MAX_RELIABLE_CHUNK_DATA];
            assert!(encode_s2c(&S2CReliable::SnapshotPart(part.clone()), &mut wire).is_ok());
            completed = assembler.push(part).unwrap().or(completed);
        }
        assert_eq!(completed, Some((9, packet.clone())));
        packet
            .dynamic_models_upserted
            .iter_mut()
            .find(|model| model.model_path.len() < 4096)
            .unwrap()
            .model_path
            .push('x');
        assert_eq!(
            encode_snapshot(&packet, &mut bytes),
            Err(ProtocolError::BufferFull)
        );
    }

    #[test]
    fn conflicting_or_invalid_parts_do_not_commit_partial_state() {
        let mut packet = snapshot();
        packet.dynamic_models_upserted[0].model_path = "x".repeat(900);
        let mut bytes = vec![0; MAX_SNAPSHOT_BYTES];
        let length = encode_snapshot(&packet, &mut bytes).unwrap();
        let parts = parts(&packet, &bytes[..length], 3);
        assert_eq!(parts.len(), 2);
        let mut assembler = ReliableSnapshotAssembler::new();
        assert!(assembler.push(parts[0].clone()).unwrap().is_none());
        let mut conflict = parts[0].clone();
        conflict.data[0] ^= 1;
        assert!(assembler.push(conflict).is_err());
        let mut wrong_tick = parts[1].clone();
        wrong_tick.server_tick += 1;
        assert!(assembler.push(wrong_tick).is_err());
        let mut corrupt_final = parts[1].clone();
        *corrupt_final.data.last_mut().unwrap() = 0xff;
        assert!(assembler.push(corrupt_final).is_err());
        assert_eq!(assembler.push(parts[1].clone()).unwrap(), Some((3, packet)));
        assert!(assembler.push(parts[1].clone()).unwrap().is_none());
    }

    #[test]
    fn newer_wrapped_transfer_replaces_partial_state_without_mixing_parts() {
        let mut packet = snapshot();
        packet.dynamic_models_upserted[0].model_path = "x".repeat(900);
        let mut bytes = vec![0; MAX_SNAPSHOT_BYTES];
        let length = encode_snapshot(&packet, &mut bytes).unwrap();
        let old = parts(&packet, &bytes[..length], u32::MAX);
        let new = parts(&packet, &bytes[..length], 0);
        let mut assembler = ReliableSnapshotAssembler::new();
        assert!(assembler.push(old[0].clone()).unwrap().is_none());
        assert!(assembler.push(new[0].clone()).unwrap().is_none());
        assert!(assembler.push(old[1].clone()).unwrap().is_none());
        assert_eq!(assembler.push(new[1].clone()).unwrap(), Some((0, packet)));
        assembler.reset();
        assert!(assembler.push(new[1].clone()).is_err());
        let mut too_large = new[0].clone();
        too_large.total_len = u32::try_from(MAX_SNAPSHOT_BYTES + 1).unwrap();
        assert!(assembler.push(too_large).is_err());
    }
}
