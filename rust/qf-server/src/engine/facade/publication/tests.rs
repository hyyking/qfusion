use super::*;
use crate::gametype::RhaiGametypeHost;
use crate::settings::MatchSettings;
use crate::test_world::EmptyWorld;
use qf_protocol::ServerFlags;
use qf_sim::entities::BrushModels;
use qf_sim::movement::player::NoclipPlayer;
use qf_sim::movement::pmove::{PmTrace, PmoveWorld};
use std::sync::atomic::{AtomicBool, Ordering};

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
        MatchSettings::new(),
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
    let actions = SampledActions {
        effective: ActionPermissions {
            can_shoot: true,
            ..ActionPermissions::default()
        },
        explicit: true,
    };
    let snapshot = game.bot_init_snapshot(9, actions).unwrap();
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
    let snapshot = game.bot_init_snapshot(9, actions).unwrap();
    let ScriptValue::Map(counts) = &snapshot.values["team_counts"] else {
        panic!("expected team counts");
    };
    assert_eq!(counts["alpha"], ScriptValue::Int(0));
    assert!(
        game.bot_init_snapshot(64, SampledActions::default())
            .unwrap_err()
            .to_string()
            .contains("outside")
    );
}

fn entity(properties: &[(&str, &str)]) -> Entity {
    Entity {
        properties: properties
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect(),
    }
}

fn publication_game(
    world: Arc<dyn GameWorld>,
    models: Arc<dyn GameModels>,
    entities: &[Entity],
    catalog_models: &[Model],
) -> Impl {
    let script = r#"
        fn spawn_filter() { #{mode_tag: "test", team_based: true, spawn_pickups: false, max_players_in_team: 0} }
        fn init(g) { }
        fn tick(g) { }
    "#;
    Impl::with_world(
        ServerConfig {
            seed: 1,
            max_clients: 64,
            flags: ServerFlags {
                pure: false,
                cheats: false,
                instagib: false,
            },
        },
        world,
        models,
        entities,
        catalog_models,
        Box::new(RhaiGametypeHost::compile(script).unwrap()),
        MatchSettings::new(),
    )
    .unwrap()
}

fn add_player(game: &mut Impl, slot: u8, team: Team, origin: Vec3) -> PlayerProjection {
    let pmove = PmoveState::new(origin);
    game.sim.add_player(
        slot,
        WalkPlayer::from_noclip(&NoclipPlayer {
            position: origin,
            view_angles: ViewAngles::ZERO,
        }),
    );
    game.sim
        .map_mut()
        .with_player_mut(usize::from(slot), |player| {
            player.team = team;
            player.alive = true;
        })
        .unwrap();
    PlayerProjection {
        team,
        alive: true,
        health: 100.0,
        armor: 0.0,
        pmove,
        view_angles: ViewAngles::ZERO,
        noclip: false,
    }
}

fn pickup_marker(classname: &str, origin: Vec3) -> ScriptValue {
    ScriptValue::Map(BTreeMap::from([
        ("kind".into(), ScriptValue::String(classname.into())),
        ("label".into(), ScriptValue::String(classname.into())),
        ("origin".into(), vec3_script(origin)),
    ]))
}

#[test]
fn bot_landmarks_preserve_authored_order_labels_and_distinct_capture_rules() {
    let entities = [
        entity(&[("classname", "worldspawn")]),
        entity(&[("classname", "item_Unknown"), ("origin", "10 0 0")]),
        entity(&[("classname", "Item_wrong_case"), ("origin", "20 0 0")]),
        entity(&[("classname", "ammo_Magic"), ("model", "*1")]),
        entity(&[
            ("classname", "weapon_Custom"),
            ("origin", "40 0 0"),
            ("model", "*1"),
        ]),
        entity(&[("classname", "ammo_missing"), ("origin", "invalid")]),
        entity(&[
            ("classname", "item_overridden"),
            ("classname", "weapon_Last"),
            ("origin", "50 0 0"),
        ]),
        entity(&[
            ("classname", "misc_capture_area_indicator"),
            ("origin", "500 500 500"),
        ]),
        entity(&[
            ("classname", "misc_capture_area_indicator"),
            ("model", "*1"),
        ]),
        entity(&[
            ("classname", "Misc_capture_area_indicator"),
            ("origin", "800 800 800"),
        ]),
    ];
    let model = |mins, maxs| Model {
        mins,
        maxs,
        first_face: 0,
        num_faces: 0,
        first_brush: 0,
        num_brushes: 0,
    };
    let catalog_models = [
        model([0.0; 3], [0.0; 3]),
        model([100.0, 200.0, 300.0], [120.0, 220.0, 320.0]),
    ];
    let world = Arc::new(EmptyWorld);
    let mut game = publication_game(world.clone(), world, &entities, &catalog_models);
    let owner = add_player(&mut game, 0, Team::Alpha, Vec3::ZERO);
    let players = BTreeMap::from([(0, owner)]);
    let owner = &players[&0];
    let snapshot = game.make_bot_snapshot(BotSnapshotProjection {
        slot: 0,
        owner,
        actions: SampledActions::default(),
        inventory: game.sim.inventory(0).unwrap(),
        players: &players,
        hud: &HudValues::new(),
        objectives: &[],
        projectiles: &[],
        movers: &[],
    });
    assert_eq!(
        snapshot.values["visible_pickups"],
        ScriptValue::Array(vec![
            pickup_marker("item_Unknown", Vec3::new(10.0, 0.0, 0.0)),
            pickup_marker("ammo_Magic", Vec3::new(110.0, 210.0, 310.0)),
            pickup_marker("weapon_Custom", Vec3::new(40.0, 0.0, 0.0)),
            pickup_marker("weapon_Last", Vec3::new(50.0, 0.0, 0.0)),
        ])
    );

    let marker = |origin| ObjectiveMarker {
        kind: "capture".into(),
        label: String::new(),
        origin,
    };
    let mut objectives = vec![
        marker(Vec3::new(500.0, 500.0, 500.0)),
        marker(Vec3::new(500.5, 500.0, 500.0)),
        marker(Vec3::new(110.0, 210.0, 310.0)),
        marker(Vec3::new(800.0, 800.0, 800.0)),
    ];
    game.sanitize_bomb_observations(
        0,
        owner,
        &players,
        &[],
        &[],
        None,
        &[false; PLAYER_LOS_CELLS],
        &mut HudValues::new(),
        &mut objectives,
    );
    assert_eq!(
        objectives,
        vec![
            marker(Vec3::new(500.0, 500.0, 500.0)),
            marker(Vec3::new(500.5, 500.0, 500.0)),
        ]
    );
}

#[derive(Default)]
struct OriginOccluder(AtomicBool);

impl PmoveWorld for OriginOccluder {
    fn trace(&self, start: Vec3, _: Vec3, _: Vec3, end: Vec3, _: u32) -> PmTrace {
        let mut trace = PmTrace::miss(end);
        if self.0.load(Ordering::Relaxed)
            && start == Vec3::new(0.0, 0.0, 30.0)
            && end == Vec3::new(100.0, 0.0, 0.0)
        {
            trace.fraction = 0.5;
        }
        trace
    }

    fn point_contents(&self, _: Vec3) -> u32 {
        0
    }
}

impl BrushModels for OriginOccluder {
    fn model_bounds(&self, _: usize) -> Option<(Vec3, Vec3)> {
        None
    }

    fn box_touches_model(&self, _: usize, _: Vec3, _: Vec3, _: Vec3) -> bool {
        false
    }
}

#[test]
fn bot_player_los_is_strict_eye_to_origin_including_sparse_last_slot() {
    let world = Arc::new(OriginOccluder::default());
    let mut game = publication_game(world.clone(), world.clone(), &[], &[]);
    let players = BTreeMap::from([
        (0, add_player(&mut game, 0, Team::Alpha, Vec3::ZERO)),
        (
            7,
            add_player(&mut game, 7, Team::Alpha, Vec3::new(50.0, 0.0, 0.0)),
        ),
        (
            63,
            add_player(&mut game, 63, Team::Beta, Vec3::new(100.0, 0.0, 0.0)),
        ),
    ]);
    let snapshot = || {
        game.make_bot_snapshot(BotSnapshotProjection {
            slot: 0,
            owner: &players[&0],
            actions: SampledActions::default(),
            inventory: game.sim.inventory(0).unwrap(),
            players: &players,
            hud: &HudValues::new(),
            objectives: &[],
            projectiles: &[],
            movers: &[],
        })
    };
    world.0.store(true, Ordering::Relaxed);
    let (wire, _) = game.wire_visibility_matrix(&players, &[]);
    assert!(
        wire[63],
        "wire eye-to-eye visibility is deliberately different"
    );
    let hidden = snapshot();
    assert_eq!(hidden.values["visible_enemies"], ScriptValue::Array(vec![]));
    let ScriptValue::Array(teammates) = &hidden.values["teammates"] else {
        panic!("expected teammates");
    };
    assert_eq!(teammates.len(), 1);
    world.0.store(false, Ordering::Relaxed);
    let visible = snapshot();
    let ScriptValue::Array(enemies) = &visible.values["visible_enemies"] else {
        panic!("expected enemies");
    };
    assert!(
        matches!(&enemies[..], [ScriptValue::Map(fields)] if fields["id"] == ScriptValue::Int(63))
    );
}
