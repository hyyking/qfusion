mod common;

use std::sync::Arc;

use qf_content::bsp::entities::Entity;
use qf_math::Vec3;
use qf_protocol::{GametypeHudWire, LocalPlayerSnap, ServerFlags};
use qf_server::{
    MatchCommand, ServerConfig, ServerMatch,
    gametype::{BOMB_SCRIPT, RhaiGametypeHost},
};
use qf_sim::{
    combat::Team,
    entities::BrushModels,
    movement::pmove::{CONTENTS_SOLID, PmTrace, PmoveWorld},
};

struct Floor;

impl BrushModels for Floor {
    fn model_bounds(&self, _: usize) -> Option<(Vec3, Vec3)> {
        None
    }

    fn box_touches_model(&self, _: usize, _: Vec3, _: Vec3, _: Vec3) -> bool {
        false
    }
}

impl PmoveWorld for Floor {
    fn trace(&self, start: Vec3, mins: Vec3, _: Vec3, end: Vec3, _: u32) -> PmTrace {
        let (from, to) = (start.z + mins.z, end.z + mins.z);
        if from < 0.0 || to >= 0.0 {
            return PmTrace::miss(end);
        }
        let mut hit = PmTrace::miss(end);
        hit.fraction = from / (from - to);
        hit.end_position = start.lerp(end, hit.fraction);
        hit.plane_normal = Vec3::Z;
        hit.contents = CONTENTS_SOLID;
        hit
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        if point.z < 0.0 { CONTENTS_SOLID } else { 0 }
    }
}

fn game(script: &str, map: &[Entity]) -> ServerMatch {
    ServerMatch::with_world(
        ServerConfig {
            seed: 0x1234,
            max_clients: 8,
            flags: ServerFlags {
                pure: false,
                cheats: false,
                instagib: false,
            },
        },
        Arc::new(Floor),
        Arc::new(Floor),
        map,
        &[],
        Box::new(RhaiGametypeHost::compile(script).unwrap()),
    )
    .unwrap()
}

fn add(game: &mut ServerMatch, slot: u8, team: Team) {
    game.add_human(common::slot_id(slot), format!("player{slot}"), team)
        .unwrap();
}

fn command(game: &mut ServerMatch, name: &str) {
    assert!(
        game.command(MatchCommand {
            slot: common::slot_id(0),
            name: name.into(),
            args: String::new(),
        })
        .unwrap()
    );
}

#[test]
fn legacy_lock_lifecycle_keeps_its_baseline_hashes() {
    let script = r#"
fn spawn_filter() { #{ mode_tag: "hash", team_based: false, spawn_pickups: false, max_players_in_team: 0 } }
fn init(g) { g.set_movement_locked(false); }
fn tick(g) { }
fn on_player_joined(g, id) { if !g.is_spectator(id) { g.spawn_at(id, [id * 128.0, 0.0, 24.0], 0.0); } }
fn on_command(g, id, name, args) {
    if name == "lock" { g.set_movement_locked(true); }
    else if name == "unlock" { g.set_movement_locked(false); }
    else if name == "ghost" { g.ghost(id); }
    else if name == "spawn" { g.spawn_at(id, [0.0, 0.0, 24.0], 0.0); }
    else { return false; }
    true
}
fn hud(g, id) { #{ gametype: "freeplay", can_shoot: false } }
"#;
    let worldspawn = common::entity(&[("classname", "worldspawn"), ("gravity", "850")]);
    let mut game = game(script, &[worldspawn.clone()]);
    assert_eq!(game.state_hash(), 0xed1f_0e5f_395b_1f89);
    add(&mut game, 0, Team::Alpha);
    assert_eq!(game.state_hash(), 0x60f9_7fc1_821a_4447);
    game.tick(&[]).unwrap();
    assert_eq!(game.state_hash(), 0xd7db_5dd2_f7b0_962b);
    command(&mut game, "lock");
    assert_eq!(game.state_hash(), 0x54f1_068a_5844_a095);
    game.tick(&[]).unwrap();
    assert_eq!(game.state_hash(), 0xb594_9adb_b107_fef6);
    add(&mut game, 1, Team::Beta);
    add(&mut game, 2, Team::Spectator);
    game.tick(&[]).unwrap();
    assert_eq!(game.state_hash(), 0x57e4_d3d5_db27_12ba);
    command(&mut game, "ghost");
    game.tick(&[]).unwrap();
    assert_eq!(game.state_hash(), 0xb150_b5a5_c514_3b50);
    command(&mut game, "unlock");
    game.tick(&[]).unwrap();
    assert_eq!(game.state_hash(), 0xfc01_6a93_f1fb_f2bd);
    command(&mut game, "spawn");
    game.tick(&[]).unwrap();
    assert_eq!(game.state_hash(), 0xca5d_af4d_2724_7408);
    game.remove(common::slot_id(0)).unwrap();
    game.tick(&[]).unwrap();
    add(&mut game, 0, Team::Alpha);
    game.tick(&[]).unwrap();
    assert_eq!(game.state_hash(), 0xb123_038c_9d00_710b);
}

// An independently specified initial state for this map, not a copy of the
// executable Bomb hooks. It anchors the stock hash to its policy and settings.
const EXPECTED_BOMB_STARTUP: &str = r#"
fn cvar_schema() {
    [
        #{ key: "g_bomb_roundtime", type: "float", unit: "seconds", "default": 60.0, min: 0.001, max: 86400.0 },
        #{ key: "g_bomb_bombtimer", type: "float", unit: "seconds", "default": 30.0, min: 0.001, max: 86400.0 },
        #{ key: "g_bomb_armtime", type: "float", unit: "seconds", "default": 4.0, min: 0.001, max: 86400.0 },
        #{ key: "g_bomb_defusetime", type: "float", unit: "seconds", "default": 7.0, min: 0.001, max: 86400.0 },
        #{ key: "g_bomb_carriers", type: "bool", unit: "flag", "default": true },
        #{ key: "g_bomb_spawnprotection", type: "float", unit: "seconds", "default": 3.0, min: 0.0, max: 3600.0 },
        #{ key: "g_scorelimit", type: "int", unit: "rounds", "default": 16, min: 0, max: 10000 },
        #{ key: "g_countdown_time", type: "float", unit: "seconds", "default": 5.0, min: 0.0, max: 3600.0 },
        #{ key: "g_timelimit", type: "float", unit: "minutes", "default": 0.0, min: 0.0, max: 1440.0 }
    ]
}
fn spawn_filter() { #{ mode_tag: "bomb", team_based: true, spawn_pickups: false, max_players_in_team: 5 } }
fn init(g) {
    this.cfg = #{
        round: 60000, bomb: 30000, arm: 4000, defuse: 7000,
        carriers: true, protect: 3.0, score_limit: 16, countdown: 5000,
        time_limit: 0, instagib: false,
    };
    this.started = false;
    this.match_state = "warmup";
    this.ready = #{};
    this.state_since = 0;
    this.match_started = 0;
    this.round_state = "pre";
    this.round_started = 0;
    this.round_count = 0;
    this.attacker = 0;
    this.scores = [0, 0];
    this.team_at_start = [0, 0];
    this.winner = -1;
    this.loads = #{};
    this.atk_spawns = [#{ origin: [0.0, 0.0, 24.0], yaw: 0.0, floating: false }];
    this.def_spawns = [#{ origin: [900.0, 0.0, 24.0], yaw: 0.0, floating: false }];
    this.sites = [#{
        letter: "A", indicator: [0.0, 0.0, 24.0], triggers: [],
        explosions: [#{ origin: [200.0, 0.0, 32.0], radius: 101.0, damage: 1.0, delay: 0 }],
    }];
    this.payloads = #{};
    this.next_payload = 1;
    this.bomb = #{
        phase: "idle", origin: [0.0, 0.0, 0.0], velocity: [0.0, 0.0, 0.0],
        carrier: -1, dropper: -1, retake_at: 0, since: 0, site: -1,
        explode_at: 0, arm: 0, defuse: 0, hurry: false,
        plant_lock_until: 0, motion_owner: -1, motion_origin: (), motion_at: 0, planting_carrier: -1,
    };
    g.set_movement_locked(false);
    g.clear_timers();
    g.reset_movers();
    g.clear_world_model(0);
    g.register_objective_site("A", [0.0, 0.0, 24.0]);
}
fn tick(g) { }
"#;

fn local(game: &ServerMatch, slot: u8) -> LocalPlayerSnap {
    game.frame(None)
        .unwrap()
        .locals
        .into_iter()
        .find_map(|(id, player)| (id.as_u8() == slot).then_some(player))
        .unwrap()
}

fn bomb_state(game: &ServerMatch, slot: u8) -> String {
    let hud = game
        .frame(None)
        .unwrap()
        .hud
        .into_iter()
        .find_map(|(id, hud)| (id.as_u8() == slot).then_some(hud))
        .unwrap();
    let GametypeHudWire::Bomb(hud) = hud else {
        panic!("expected Bomb HUD");
    };
    hud.match_state
}

fn slot_command(game: &mut ServerMatch, slot: u8, name: &str) {
    assert!(
        game.command(MatchCommand {
            slot: common::slot_id(slot),
            name: name.into(),
            args: String::new(),
        })
        .unwrap()
    );
}

#[test]
fn stock_bomb_replays_with_explicit_cap_and_restriction_lifecycle() {
    let bomb_map = [
        common::entity(&[("classname", "worldspawn"), ("gravity", "850")]),
        common::entity(&[("classname", "team_ctf_alphaspawn"), ("origin", "900 0 24")]),
        common::entity(&[("classname", "team_ctf_betaspawn"), ("origin", "0 0 24")]),
        common::entity(&[
            ("classname", "misc_capture_area_indicator"),
            ("origin", "0 0 24"),
            ("target", "site"),
        ]),
        common::entity(&[
            ("classname", "target_explosion"),
            ("targetname", "site"),
            ("origin", "200 0 32"),
        ]),
    ];
    let mut bomb = self::game(BOMB_SCRIPT, &bomb_map);
    let mut replay = self::game(BOMB_SCRIPT, &bomb_map);
    let reference = self::game(EXPECTED_BOMB_STARTUP, &bomb_map);
    assert_eq!(reference.state_hash(), 0x0312_befb_1e93_403f);
    assert_eq!(bomb.state_hash(), reference.state_hash());
    assert_eq!(bomb.state_hash(), replay.state_hash());
    for game in [&mut bomb, &mut replay] {
        add(game, 0, Team::Alpha);
        add(game, 1, Team::Beta);
        game.tick(&[]).unwrap();
    }
    assert_eq!(bomb.state_hash(), replay.state_hash());
    assert_eq!(bomb_state(&bomb, 0), "warmup");
    let original_speed = local(&bomb, 0).pmove.stats.max_speed;
    assert!(original_speed > 100);
    assert!(local(&bomb, 0).can_shoot);
    for game in [&mut bomb, &mut replay] {
        game.start_match().unwrap();
        game.tick(&[]).unwrap();
    }
    assert_eq!(bomb.state_hash(), replay.state_hash());
    assert_eq!(bomb_state(&bomb, 0), "countdown");
    assert!(local(&bomb, 0).movement_locked);
    assert!(!local(&bomb, 0).can_shoot);
    assert_eq!(local(&bomb, 0).pmove.stats.max_speed, 100);
    for _ in 0..24 {
        bomb.tick(&[]).unwrap();
        replay.tick(&[]).unwrap();
        assert_eq!(bomb.state_hash(), replay.state_hash());
    }

    for game in [&mut bomb, &mut replay] {
        for slot in 2..=6 {
            add(game, slot, Team::Alpha);
        }
        game.tick(&[]).unwrap();
    }
    assert_eq!(bomb.state_hash(), replay.state_hash());
    for slot in [0, 2, 3, 4, 5] {
        assert_eq!(local(&bomb, slot).team, Team::Alpha);
    }
    assert_eq!(local(&bomb, 1).team, Team::Beta);
    let spectator_speed = local(&bomb, 6).pmove.stats.max_speed;
    assert_eq!(local(&bomb, 6).team, Team::Spectator);
    assert!(!local(&bomb, 6).movement_locked);
    for game in [&mut bomb, &mut replay] {
        slot_command(game, 6, "joinalpha");
        game.tick(&[]).unwrap();
    }
    assert_eq!(bomb.state_hash(), replay.state_hash());
    assert_eq!(local(&bomb, 6).team, Team::Spectator);

    for game in [&mut bomb, &mut replay] {
        game.remove(common::slot_id(2)).unwrap();
        game.tick(&[]).unwrap();
        slot_command(game, 6, "joinalpha");
        game.tick(&[]).unwrap();
    }
    assert_eq!(bomb.state_hash(), replay.state_hash());
    assert_eq!(local(&bomb, 6).team, Team::Alpha);
    assert!(local(&bomb, 6).movement_locked);
    assert_eq!(local(&bomb, 6).pmove.stats.max_speed, 100);

    for game in [&mut bomb, &mut replay] {
        game.remove(common::slot_id(6)).unwrap();
        game.tick(&[]).unwrap();
        add(game, 6, Team::Spectator);
        game.tick(&[]).unwrap();
        slot_command(game, 0, "notready");
        game.tick(&[]).unwrap();
    }
    assert_eq!(bomb.state_hash(), replay.state_hash());
    assert_eq!(local(&bomb, 6).team, Team::Spectator);
    assert!(!local(&bomb, 6).movement_locked);
    assert_eq!(local(&bomb, 6).pmove.stats.max_speed, spectator_speed);
    assert_eq!(bomb_state(&bomb, 0), "warmup");
    assert!(!local(&bomb, 0).movement_locked);
    assert!(local(&bomb, 0).can_shoot);
    assert_eq!(local(&bomb, 0).pmove.stats.max_speed, original_speed);
}
