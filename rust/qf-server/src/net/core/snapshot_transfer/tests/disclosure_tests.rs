use super::*;
use qf_protocol::PlayerRosterEntry;

type Flags = (bool, bool, bool);

fn legacy_view(rows: &[PlayerRosterEntry], flags: &[Flags]) -> Vec<PlayerRosterEntry> {
    rows.iter()
        .zip(flags)
        .map(|(row, &(pose, inventory, carrier))| {
            let mut row = row.clone();
            row.is_carrier &= carrier;
            if !pose {
                row.pose = None;
            } else if !inventory && let Some(pose) = &mut row.pose {
                pose.inventory = InventoryWire::Absent;
            }
            row
        })
        .collect()
}

fn legacy_changes(
    current: &[PlayerRosterEntry],
    previous: &[PlayerRosterEntry],
) -> (Vec<PlayerRosterEntry>, Vec<SlotId>) {
    let upserts = current
        .iter()
        .filter_map(|entry| {
            let old = previous.iter().find(|old| old.slot == entry.slot);
            if old.is_some_and(|old| old == entry) {
                return None;
            }
            let mut compact = entry.clone();
            if let Some(old) = old {
                if old.name == compact.name {
                    compact.name = None;
                }
                if let (Some(old_pose), Some(new_pose)) = (&old.pose, &mut compact.pose)
                    && old_pose.inventory == new_pose.inventory
                {
                    new_pose.inventory = InventoryWire::Unchanged;
                }
            }
            Some(compact)
        })
        .collect();
    let removed = previous
        .iter()
        .filter(|entry| !current.iter().any(|current| current.slot == entry.slot))
        .map(|entry| entry.slot)
        .collect();
    (upserts, removed)
}

#[test]
fn frozen_disclosures_match_legacy_full_and_delta_bytes() {
    let (core, _, spawn_count) = core_with_peers(4);
    let mut current = core.current_frame.as_ref().clone();
    current.server_tick = 12;
    current.test_fields_mut().replication.server_tick = 12;
    let mut previous = preceding_frame(&current);
    let patterns = [
        (false, false, false),
        (false, false, true),
        (true, false, false),
        (true, true, true),
    ];
    let old_flags = (0..4)
        .map(|viewer| {
            (0..4)
                .map(|target| patterns[(viewer + target) % patterns.len()])
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut new_flags = old_flags.clone();
    new_flags[0][0] = (false, false, true);
    for viewer in 0..4 {
        previous.test_fields_mut().roster_disclosures[viewer].1 = old_flags[viewer]
            .iter()
            .map(|&(pose, inventory, carrier)| RosterDisclosure::new(pose, inventory, carrier))
            .collect();
        new_flags[viewer].pop();
        current.test_fields_mut().roster_disclosures[viewer].1 = new_flags[viewer]
            .iter()
            .map(|&(pose, inventory, carrier)| RosterDisclosure::new(pose, inventory, carrier))
            .collect();
    }
    previous.test_fields_mut().roster[0].is_carrier = true;
    current.test_fields_mut().roster[0].is_carrier = true;
    current.test_fields_mut().roster[0].name = Some("renamed".into());
    previous.test_fields_mut().roster[1]
        .pose
        .as_mut()
        .unwrap()
        .origin[0] += 300.0;
    if let InventoryWire::Present(inventory) = &mut previous.test_fields_mut().roster[2]
        .pose
        .as_mut()
        .unwrap()
        .inventory
    {
        inventory.give_weapon(WeaponId::RocketLauncher, 17);
    } else {
        panic!("canonical inventory must be present");
    }
    current.test_fields_mut().roster.pop();

    for base in [None, Some(&previous)] {
        let changes = snapshot::replication_changes(
            current.snapshot_world(),
            base.map(Publication::snapshot_world),
            core.lump_count,
        )
        .unwrap();
        for viewer in 0..3 {
            let slot = SlotId::new(viewer as u8).unwrap();
            let recipient = current.snapshot_for_recipient(base, slot).unwrap();
            let packet =
                snapshot::build_snapshot(recipient, spawn_count, 0, changes.clone(), false)
                    .unwrap();
            let old = base.map_or_else(Vec::new, |base| {
                legacy_view(base.test_fields().roster, &old_flags[viewer])
            });
            let expected_view = legacy_view(current.test_fields().roster, &new_flags[viewer]);
            let (upserts, removed) = legacy_changes(&expected_view, &old);
            let mut expected = packet.clone();
            expected.roster_upserts = upserts;
            expected.roster_removed = removed;
            let mut actual_bytes = vec![0; MAX_SNAPSHOT_BYTES];
            let mut expected_bytes = vec![0; MAX_SNAPSHOT_BYTES];
            let actual_len = encode_snapshot(&packet, &mut actual_bytes).unwrap();
            let expected_len = encode_snapshot(&expected, &mut expected_bytes).unwrap();
            assert_eq!(
                &actual_bytes[..actual_len],
                &expected_bytes[..expected_len],
                "recipient {viewer}, base {}",
                base.is_some()
            );
        }
    }
}

#[test]
fn evicted_pin_retains_the_original_authorized_baseline() {
    let (mut core, _, spawn_count) = core_with_peers(2);
    let anchor = Arc::clone(&core.current_frame);
    assert!(Arc::ptr_eq(
        &anchor,
        &core.game.latest_publication().unwrap()
    ));
    for _ in 0..257 {
        core.step_game_tick().unwrap();
        assert!(Arc::ptr_eq(
            &core.current_frame,
            &core.game.latest_publication().unwrap()
        ));
    }
    assert!(!core.game.has_publication(anchor.server_tick));
    assert_eq!(Arc::strong_count(&anchor), 1);
    assert!(Arc::ptr_eq(
        &core.current_frame,
        &core.game.latest_publication().unwrap()
    ));

    let viewer = SlotId::new(0).unwrap();
    let target = SlotId::new(1).unwrap();
    assert!(
        anchor
            .snapshot_for_recipient(None, viewer)
            .unwrap()
            .roster
            .find(target)
            .unwrap()
            .to_owned()
            .pose
            .is_some()
    );
    let current = Arc::make_mut(&mut core.current_frame);
    current.test_fields_mut().roster_disclosures[0].1[1] =
        RosterDisclosure::new(false, false, false);
    let recipient = current
        .snapshot_for_recipient(Some(anchor.as_ref()), viewer)
        .unwrap();
    assert!(
        recipient
            .roster
            .find(target)
            .unwrap()
            .to_owned()
            .pose
            .is_none()
    );
    assert!(
        recipient
            .base
            .unwrap()
            .roster
            .find(target)
            .unwrap()
            .to_owned()
            .pose
            .is_some()
    );
    let changes = snapshot::replication_changes(
        current.snapshot_world(),
        Some(anchor.snapshot_world()),
        core.lump_count,
    )
    .unwrap();
    let packet = snapshot::build_snapshot(recipient, spawn_count, 0, changes, true).unwrap();
    assert_eq!(packet.base_tick, Some(anchor.server_tick));
    assert!(
        packet
            .roster_upserts
            .iter()
            .any(|row| row.slot == target && row.pose.is_none())
    );
}

#[test]
fn late_ack_of_an_evicted_candidate_releases_the_pin() {
    let (mut core, _, _) = core_with_peers(1);
    let anchor = Arc::clone(&core.current_frame);
    core.step_game_tick().unwrap();
    assert!(Arc::ptr_eq(
        &core.current_frame,
        &core.game.latest_publication().unwrap()
    ));
    let candidate_tick = core.current_frame.server_tick;
    for _ in 0..257 {
        core.step_game_tick().unwrap();
    }
    assert!(!core.game.has_publication(anchor.server_tick));
    assert!(!core.game.has_publication(candidate_tick));

    let mut active = ActivePeer::new(1);
    active.force_full_snapshot = false;
    active.confirmed_base_tick = Some(anchor.server_tick);
    active.pinned_base = Some(Arc::clone(&anchor));
    active.candidates.push_back(SnapshotCandidate {
        id: 1,
        created_at: MonoTime::ZERO,
        tick: candidate_tick,
        base_tick: Some(anchor.server_tick),
        fragmented: false,
        invalidated: false,
        sequences: vec![CandidateSequence {
            sequence: 7,
            emitted: true,
            acknowledged: false,
        }],
    });

    acknowledge_snapshots(&mut active, 7, 0, &core.game);
    assert!(active.force_full_snapshot);
    assert!(active.confirmed_base_tick.is_none());
    assert!(active.pinned_base.is_none());
    assert_eq!(Arc::strong_count(&anchor), 1);
}
