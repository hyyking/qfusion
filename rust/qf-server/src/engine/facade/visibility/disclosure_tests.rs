use super::*;

fn project(
    roster: &[PlayerRosterEntry],
    players: &BTreeMap<u8, PlayerProjection>,
    identities: &BTreeMap<u8, VisibilityIdentity>,
    strict: &[bool; PLAYER_LOS_CELLS],
    current: &[bool; PLAYER_LOS_CELLS],
    lookahead: &[bool; PLAYER_LOS_CELLS],
    holds: &mut [Option<VisibilityRecord>],
    tick: u32,
) -> Vec<(SlotId, Vec<RosterDisclosure>)> {
    Impl::project_roster_views(RosterProjectionContext {
        slots: &[0, 1, 2, 3],
        roster,
        players,
        identities,
        team_based: true,
        strict_player_los: strict,
        wire_visibility: current,
        wire_lookahead: lookahead,
        holds,
        tick,
    })
}

fn row(
    roster: &[PlayerRosterEntry],
    views: &[(SlotId, Vec<RosterDisclosure>)],
    viewer: usize,
    target: u8,
) -> PlayerRosterEntry {
    RosterView::new(roster, &views[viewer].1)
        .find(SlotId::new(target).unwrap())
        .unwrap()
        .to_owned()
}

#[test]
fn carrier_and_inventory_disclosure_stay_independent_of_wire_pose() {
    let teams = [Team::Alpha, Team::Beta, Team::Alpha, Team::Spectator];
    let players = teams
        .into_iter()
        .enumerate()
        .map(|(slot, team)| {
            (
                slot as u8,
                PlayerProjection {
                    team,
                    alive: true,
                    health: 100.0,
                    armor: 0.0,
                    pmove: PmoveState::new(Vec3::new(slot as f32 * 100.0, 0.0, 0.0)),
                    view_angles: ViewAngles::ZERO,
                    noclip: false,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let identities = players
        .iter()
        .map(|(&slot, player)| {
            (
                slot,
                VisibilityIdentity {
                    revision: 1,
                    team: player.team,
                    kind: SlotKind::Human,
                    alive: true,
                    noclip: false,
                    teleport_seq: 0,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let roster = players
        .iter()
        .map(|(&slot, player)| PlayerRosterEntry {
            slot: SlotId::new(slot).unwrap(),
            name: Some(format!("player-{slot}")),
            is_bot: false,
            team: player.team,
            alive: true,
            ready: false,
            is_carrier: slot == 1 || slot == 2,
            teleport_seq: 0,
            pose: Some(PlayerRosterPose {
                origin: player.pmove.origin,
                velocity: player.pmove.velocity,
                yaw: 0.0,
                pitch: 0.0,
                held_weapon: None,
                weapon_phase: None,
                crouch: false,
                firing_laser: false,
                health: 100,
                armor: 0,
                inventory: InventoryWire::Present(Inventory::default()),
            }),
        })
        .collect::<Vec<_>>();
    let key = 1;
    let mut holds = vec![None; PLAYER_LOS_CELLS];
    let mut strict = [false; PLAYER_LOS_CELLS];
    let mut current = [false; PLAYER_LOS_CELLS];
    let mut lookahead = [false; PLAYER_LOS_CELLS];
    current[key] = true;
    let views = project(
        &roster,
        &players,
        &identities,
        &strict,
        &current,
        &lookahead,
        &mut holds,
        100,
    );
    let enemy = row(&roster, &views, 0, 1);
    assert!(matches!(
        enemy.pose.unwrap().inventory,
        InventoryWire::Absent
    ));
    assert!(
        !enemy.is_carrier,
        "wire visibility alone is not strict carrier LOS"
    );
    let teammate = row(&roster, &views, 0, 2);
    assert!(matches!(
        teammate.pose.unwrap().inventory,
        InventoryWire::Present(_)
    ));
    assert!(teammate.is_carrier);
    let spectator = row(&roster, &views, 3, 1);
    assert!(matches!(
        spectator.pose.unwrap().inventory,
        InventoryWire::Absent
    ));
    assert!(spectator.is_carrier);

    current[key] = false;
    let views = project(
        &roster,
        &players,
        &identities,
        &strict,
        &current,
        &lookahead,
        &mut holds,
        101,
    );
    let enemy = row(&roster, &views, 0, 1);
    assert!(
        enemy.pose.is_some(),
        "a current sighting holds the wire pose"
    );
    assert!(
        !enemy.is_carrier,
        "a held pose does not hold carrier authority"
    );

    holds[key] = None;
    lookahead[key] = true;
    let views = project(
        &roster,
        &players,
        &identities,
        &strict,
        &current,
        &lookahead,
        &mut holds,
        102,
    );
    let enemy = row(&roster, &views, 0, 1);
    assert!(enemy.pose.is_some());
    assert!(
        !enemy.is_carrier,
        "lookahead does not grant carrier authority"
    );
    assert!(
        holds[key].is_none(),
        "lookahead does not create a visibility hold"
    );

    lookahead[key] = false;
    strict[key] = true;
    let views = project(
        &roster,
        &players,
        &identities,
        &strict,
        &current,
        &lookahead,
        &mut holds,
        103,
    );
    let enemy = row(&roster, &views, 0, 1);
    assert!(
        enemy.pose.is_none(),
        "strict carrier LOS does not grant wire pose"
    );
    assert!(enemy.is_carrier);

    strict[key] = false;
    current[key] = true;
    project(
        &roster,
        &players,
        &identities,
        &strict,
        &current,
        &lookahead,
        &mut holds,
        u32::MAX,
    );
    current[key] = false;
    let views = project(
        &roster,
        &players,
        &identities,
        &strict,
        &current,
        &lookahead,
        &mut holds,
        31,
    );
    assert!(row(&roster, &views, 0, 1).pose.is_some());
    let views = project(
        &roster,
        &players,
        &identities,
        &strict,
        &current,
        &lookahead,
        &mut holds,
        32,
    );
    assert!(row(&roster, &views, 0, 1).pose.is_none());
}
