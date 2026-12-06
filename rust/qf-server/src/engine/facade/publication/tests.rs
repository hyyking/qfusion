use super::*;
use crate::gametype::RhaiGametypeHost;
use crate::test_world::EmptyWorld;
use qf_protocol::ServerFlags;
use qf_sim::movement::player::NoclipPlayer;

#[test]
fn bot_initial_snapshot_counts_sparse_roster_and_checks_its_slot() {
    let script = r#"
            fn spawn_filter() { #{ mode_tag: "test", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
            fn init(g) { }
            fn tick(g) { }
        "#;
    let mut game = Impl::with_world(
        ServerConfig {
            seed: 1,
            max_clients: 64,
            flags: ServerFlags {
                pure: false,
                cheats: false,
                instagib: false,
            },
        },
        Arc::new(EmptyWorld),
        Arc::new(EmptyWorld),
        &[],
        &[],
        Box::new(RhaiGametypeHost::compile(script).unwrap()),
        KnockbackScales::default(),
    )
    .unwrap();
    for (slot, team) in [(63, Team::Spectator), (9, Team::Beta), (2, Team::Alpha)] {
        let walk = WalkPlayer::from_noclip(&NoclipPlayer {
            position: Vec3::new(f32::from(slot), 2.0, 3.0),
            view_angles: ViewAngles::new(10.0, 20.0, 30.0),
        });
        game.sim.add_player(slot, walk);
        game.sim
            .map_mut()
            .with_player_mut(usize::from(slot), |player| player.team = team)
            .unwrap();
    }
    game.sim
        .inventory_mut(9)
        .unwrap()
        .give_weapon(WeaponId::Machinegun, 17);
    let snapshot = game.bot_init_snapshot(9, true).unwrap();
    assert_eq!(
        snapshot.values["team_counts"],
        ScriptValue::Map(BTreeMap::from([
            ("alpha".into(), ScriptValue::Int(1)),
            ("beta".into(), ScriptValue::Int(1)),
            ("spectator".into(), ScriptValue::Int(1)),
        ]))
    );
    assert_eq!(snapshot.values["slot"], ScriptValue::Int(9));
    assert_eq!(snapshot.values["team"], ScriptValue::Int(1));
    assert_eq!(
        snapshot.values["origin"],
        vec3_script(Vec3::new(9.0, 2.0, 3.0))
    );
    assert_eq!(
        snapshot.values["view_angles"],
        ScriptValue::Array(vec![
            ScriptValue::Float(10.0),
            ScriptValue::Float(20.0),
            ScriptValue::Float(30.0),
        ])
    );
    let ScriptValue::Array(inventory) = &snapshot.values["inventory"] else {
        panic!("expected inventory");
    };
    assert!(inventory.contains(&ScriptValue::Map(BTreeMap::from([
        (
            "name".into(),
            ScriptValue::String(WeaponId::Machinegun.def().short_name.into()),
        ),
        ("ammo".into(), ScriptValue::Int(17)),
    ]))));
    assert_eq!(snapshot.values["can_shoot"], ScriptValue::Bool(true));

    game.sim.remove_player(2);
    let snapshot = game.bot_init_snapshot(9, true).unwrap();
    let ScriptValue::Map(counts) = &snapshot.values["team_counts"] else {
        panic!("expected team counts");
    };
    assert_eq!(counts["alpha"], ScriptValue::Int(0));
    assert!(
        game.bot_init_snapshot(64, false)
            .unwrap_err()
            .to_string()
            .contains("outside")
    );
}
