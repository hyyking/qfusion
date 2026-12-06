use std::{num::NonZeroU32, sync::Arc};

use qf_client::session::{RoleState, predict::ClientPrediction};
use qf_content::bsp::entities::Entity;
use qf_math::{Vec3, ViewAngles};
use qf_protocol::{
    EntityVisibilityWire, LocalPlayerSnap, ServerFlags, SlotId, SnapshotPacket, SpawnCount,
    UserCmd, decode_snapshot, encode_snapshot,
};
use qf_server::{
    MatchInput, ServerConfig, ServerMatch,
    gametype::{BOMB_SCRIPT, RhaiGametypeHost},
};
use qf_sim::{
    combat::{PlayerInput, Team},
    entities::BrushModels,
    movement::{
        pmove::{CONTENTS_SOLID, PmTrace, PmoveWorld},
        walk::WalkCommand,
    },
};

struct Floor;

impl PmoveWorld for Floor {
    fn trace(&self, start: Vec3, mins: Vec3, _: Vec3, end: Vec3, _: u32) -> PmTrace {
        let (from, to) = (start.z + mins.z, end.z + mins.z);
        let mut hit = PmTrace::miss(end);
        if from < 0.0 {
            hit.fraction = 0.0;
            hit.end_position = start;
            hit.plane_normal = Vec3::Z;
            hit.contents = CONTENTS_SOLID;
            hit.entity = 0;
            hit.start_solid = true;
            hit.all_solid = to < 0.0;
        } else if to < 0.0 {
            hit.fraction = from / (from - to);
            hit.end_position = start.lerp(end, hit.fraction);
            hit.plane_normal = Vec3::Z;
            hit.contents = CONTENTS_SOLID;
            hit.entity = 0;
        }
        hit
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        if point.z < 0.0 { CONTENTS_SOLID } else { 0 }
    }
}

impl BrushModels for Floor {
    fn model_bounds(&self, _: usize) -> Option<(Vec3, Vec3)> {
        None
    }

    fn box_touches_model(&self, _: usize, _: Vec3, _: Vec3, _: Vec3) -> bool {
        false
    }
}

fn entity(properties: &[(&str, &str)]) -> Entity {
    Entity {
        properties: properties
            .iter()
            .map(|(key, value)| ((*key).into(), (*value).into()))
            .collect(),
    }
}

fn over_wire(local: LocalPlayerSnap, tick: u32) -> LocalPlayerSnap {
    let packet = SnapshotPacket {
        spawn_count: SpawnCount(NonZeroU32::new(1).unwrap()),
        server_tick: tick,
        base_tick: None,
        acked_cmd_seq: 0,
        local_player: local,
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
        dynamic_models_upserted: Vec::new(),
        dynamic_models_removed: Vec::new(),
        gametype_hud: None,
    };
    let mut buffer = vec![0; qf_protocol::types::MAX_SNAPSHOT_BYTES];
    let length = encode_snapshot(&packet, &mut buffer).unwrap();
    decode_snapshot(&buffer[..length]).unwrap().local_player
}

fn local(game: &ServerMatch) -> LocalPlayerSnap {
    game.frame(None)
        .unwrap()
        .locals
        .into_iter()
        .find_map(|(slot, local)| (slot.as_u8() == 0).then_some(local))
        .unwrap()
}

fn warmup_game(script: &str, entities: &[Entity]) -> ServerMatch {
    let mut game = ServerMatch::with_world(
        ServerConfig {
            seed: 80,
            max_clients: 4,
            flags: ServerFlags {
                pure: false,
                cheats: false,
                instagib: false,
            },
        },
        Arc::new(Floor),
        Arc::new(Floor),
        entities,
        &[],
        Box::new(RhaiGametypeHost::compile(script).unwrap()),
    )
    .unwrap();
    game.add_human(SlotId::new(0).unwrap(), "alpha".into(), Team::Alpha)
        .unwrap();
    game.add_human(SlotId::new(1).unwrap(), "beta".into(), Team::Beta)
        .unwrap();
    game.tick(&[]).unwrap();
    game
}

fn countdown_game(script: &str, entities: &[Entity]) -> ServerMatch {
    let mut game = warmup_game(script, entities);
    game.start_match().unwrap();
    game.tick(&[]).unwrap();
    game
}

fn bomb_entities() -> Vec<Entity> {
    vec![
        entity(&[("classname", "worldspawn"), ("gravity", "850")]),
        entity(&[("classname", "team_ctf_alphaspawn"), ("origin", "900 0 24")]),
        entity(&[("classname", "team_ctf_betaspawn"), ("origin", "0 0 24")]),
        entity(&[
            ("classname", "misc_capture_area_indicator"),
            ("origin", "0 0 24"),
            ("target", "site"),
        ]),
        entity(&[
            ("classname", "target_explosion"),
            ("targetname", "site"),
            ("origin", "200 0 32"),
        ]),
    ]
}

fn eighty_speed_bomb() -> String {
    let old = "max_speed: 100, dash_speed: 0";
    assert_eq!(BOMB_SCRIPT.matches(old).count(), 1);
    BOMB_SCRIPT.replace(old, "max_speed: 80, dash_speed: 0")
}

#[test]
fn bomb_80_rule_survives_wire_prediction_and_unacknowledged_replay() {
    let script = eighty_speed_bomb();
    let entities = bomb_entities();
    let mut game = countdown_game(&script, &entities);
    let mut masked_control = countdown_game(&script, &entities);
    let slot = SlotId::new(0).unwrap();
    let initial = over_wire(local(&game), game.published_tick());
    assert!(initial.alive && initial.movement_locked);
    assert_eq!(initial.pmove.stats.max_speed, 80);
    assert_eq!(initial.pmove.stats.dash_speed, 0);
    assert_eq!(initial.pmove, local(&masked_control).pmove);

    let role = RoleState::Playing {
        alive: true,
        can_shoot: false,
    };
    let mut prediction = ClientPrediction::new(&initial, role);
    let mut fifth = None;
    for sequence in 1..=24 {
        let walk = WalkCommand {
            forward: 1.0,
            up: 1.0,
            special: true,
            view_angles: ViewAngles::ZERO,
            ..WalkCommand::default()
        };
        prediction
            .predict(
                &Floor,
                UserCmd {
                    cmd_seq: sequence,
                    client_tick: sequence,
                    walk,
                    weapon: PlayerInput::default(),
                },
            )
            .unwrap();
        game.tick(&[MatchInput {
            slot,
            walk,
            weapon: PlayerInput::default(),
            cmd_seq: sequence,
        }])
        .unwrap();
        masked_control
            .tick(&[MatchInput {
                slot,
                walk: WalkCommand {
                    up: 0.0,
                    special: false,
                    ..walk
                },
                weapon: PlayerInput::default(),
                cmd_seq: sequence,
            }])
            .unwrap();
        let authoritative = local(&game);
        assert_eq!(prediction.walk_state().unwrap(), authoritative.pmove);
        assert_eq!(
            authoritative.pmove,
            local(&masked_control).pmove,
            "up and special differ from the explicitly masked control at command {sequence}"
        );
        let velocity = authoritative.pmove.velocity;
        assert!(
            Vec3::new(velocity.x, velocity.y, 0.0).length() <= 80.01,
            "80-unit rule exceeded at command {sequence}: {velocity:?}"
        );
        if sequence == 5 {
            fifth = Some(over_wire(authoritative, game.published_tick()));
        }
    }
    let authoritative = local(&game);
    let velocity = authoritative.pmove.velocity;
    let horizontal = Vec3::new(velocity.x, velocity.y, 0.0).length();
    assert!(
        (70.0..=80.01).contains(&horizontal),
        "80-unit rule did not permit capped movement: {horizontal}"
    );
    prediction
        .reconcile(&Floor, &fifth.unwrap(), 5, role)
        .unwrap();
    assert_eq!(prediction.walk_state().unwrap(), authoritative.pmove);
    assert_eq!(prediction.walk_state().unwrap().stats.max_speed, 80);
}

#[test]
fn entering_bomb_countdown_masks_commands_queued_before_the_restriction() {
    let script = eighty_speed_bomb();
    let entities = bomb_entities();
    let mut game = warmup_game(&script, &entities);
    let warmup = over_wire(local(&game), game.published_tick());
    assert!(!warmup.movement_locked);
    let role = RoleState::Playing {
        alive: true,
        can_shoot: false,
    };
    let mut prediction = ClientPrediction::new(&warmup, role);
    let walk = WalkCommand {
        forward: 1.0,
        up: 1.0,
        special: true,
        view_angles: ViewAngles::ZERO,
        ..WalkCommand::default()
    };
    for sequence in 1..=16 {
        prediction
            .predict(
                &Floor,
                UserCmd {
                    cmd_seq: sequence,
                    client_tick: sequence,
                    walk,
                    weapon: PlayerInput::default(),
                },
            )
            .unwrap();
    }
    assert!(
        prediction
            .usercmd_batch()
            .unwrap()
            .cmds
            .iter()
            .all(|cmd| cmd.walk.up == 1.0 && cmd.walk.special)
    );

    game.start_match().unwrap();
    game.tick(&[]).unwrap();
    let countdown = over_wire(local(&game), game.published_tick());
    assert!(countdown.movement_locked);
    assert_eq!(countdown.pmove.stats.max_speed, 80);
    prediction.reconcile(&Floor, &countdown, 0, role).unwrap();
    for sequence in 1..=16 {
        game.tick(&[MatchInput {
            slot: SlotId::new(0).unwrap(),
            walk,
            weapon: PlayerInput::default(),
            cmd_seq: sequence,
        }])
        .unwrap();
    }
    assert_eq!(prediction.walk_state().unwrap(), local(&game).pmove);
}
