use super::*;
use qf_math::Vec3;
use qf_protocol::{DynamicModelSnap, EntityVisibilityWire, ReliableSnapshotPart};
use qf_sim::movement::pmove::PmoveState;
use std::{num::NonZeroU32, sync::Arc, thread};

#[test]
fn client_count_parser_enforces_inclusive_range() {
    assert_eq!(parse_clients("1"), Ok(1));
    assert_eq!(parse_clients("64"), Ok(64));
    assert!(parse_clients("0").is_err());
    assert!(parse_clients("65").is_err());
    assert!(parse_clients("not-a-number").is_err());
}

#[test]
fn ready_gate_releases_after_all_clients_register() {
    let gate = Arc::new(ReadyGate::new(2));
    let first = Arc::clone(&gate);
    let second = Arc::clone(&gate);

    let first_thread = thread::spawn(move || first.wait_until_ready(1));
    let second_thread = thread::spawn(move || second.wait_until_ready(2));

    first_thread.join().expect("first gate waiter panicked");
    second_thread.join().expect("second gate waiter panicked");
}

#[test]
fn swarm_applies_and_acknowledges_a_large_snapshot() {
    let spawn_count = SpawnCount(NonZeroU32::new(1).unwrap());
    let token = SessionToken(NonZeroU32::new(2).unwrap());
    let slot = SlotId::new(0).unwrap();
    let welcome = Welcome {
        client_id: ClientId(NonZeroU32::new(3).unwrap()),
        slot,
        session_token: token,
        sim_hz: 125,
    };
    let packet = SnapshotPacket {
        spawn_count,
        server_tick: 10,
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
        roster_upserts: vec![PlayerRosterEntry {
            slot,
            name: Some("swarm".into()),
            is_bot: false,
            team: Team::Alpha,
            alive: true,
            ready: false,
            is_carrier: false,
            teleport_seq: 0,
            pose: None,
        }],
        roster_removed: Vec::new(),
        movers: Vec::new(),
        movers_removed: Vec::new(),
        projectiles_upserted: Vec::new(),
        projectiles_removed: Vec::new(),
        entity_visibility: EntityVisibilityWire::FullBitset {
            lump_count: 0,
            bits: Vec::new(),
        },
        dynamic_models_upserted: (0..2)
            .map(|id| DynamicModelSnap {
                id,
                origin: Vec3::ZERO,
                yaw_degrees: 0.0,
                model_path: "x".repeat(2500),
                skin: None,
            })
            .collect(),
        dynamic_models_removed: Vec::new(),
        gametype_hud: None,
    };
    let mut bytes = vec![0; qf_protocol::MAX_SNAPSHOT_BYTES];
    let length = qf_protocol::encode_snapshot(&packet, &mut bytes).unwrap();
    assert!(length > 4 * qf_protocol::MAX_FRAGMENT_DATA);
    let mut endpoint = SessionEndpoint::<C2SReliable, S2CReliable>::new(token, MonoTime::ZERO);
    let mut server = SessionEndpoint::<S2CReliable, C2SReliable>::new(token, MonoTime::ZERO);
    let mut server_spawn_count = Some(spawn_count);
    let mut begin_sent = true;
    let mut toggle_sent = true;
    let mut options_before_toggle = 0;
    let mut snapshots = HashMap::new();
    let mut assembler = ReliableSnapshotAssembler::new();
    let mut pinned_tick = None;
    let mut stats = ClientStats::default();
    for (index, data) in bytes[..length]
        .chunks(qf_protocol::MAX_SNAPSHOT_PART_BYTES)
        .enumerate()
    {
        handle_events(
            DriverEvents {
                reliable: vec![S2CReliable::SnapshotPart(ReliableSnapshotPart {
                    transfer_id: 7,
                    spawn_count,
                    server_tick: 10,
                    total_len: u32::try_from(length).unwrap(),
                    offset: u32::try_from(index * qf_protocol::MAX_SNAPSHOT_PART_BYTES).unwrap(),
                    data: data.to_vec(),
                })],
                unreliable: None,
                timed_out: false,
            },
            welcome,
            EventState {
                server_spawn_count: &mut server_spawn_count,
                begin_sent: &mut begin_sent,
                toggle_sent: &mut toggle_sent,
                options_before_toggle: &mut options_before_toggle,
                snapshots: &mut snapshots,
                snapshot_assembler: &mut assembler,
                pinned_tick: &mut pinned_tick,
                stats: &mut stats,
            },
            &mut endpoint,
            None,
        )
        .unwrap();
    }
    assert_eq!(stats.full_snapshots, 1);
    assert_eq!(pinned_tick, Some(10));
    let mut datagram = [0; qf_protocol::MAX_DATAGRAM];
    let length = endpoint
        .poll_transmit(MonoTime::ZERO, 10, None, &mut datagram)
        .unwrap()
        .unwrap();
    let events = server
        .handle_datagram(MonoTime::ZERO, &datagram[..length])
        .unwrap();
    assert!(matches!(
        events.reliable.as_slice(),
        [C2SReliable::SnapshotApplied {
            transfer_id: 7,
            server_tick: 10,
            ..
        }]
    ));
}
