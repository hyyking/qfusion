mod common;

use std::sync::Arc;

use qf_math::{Vec3, ViewAngles};
use qf_protocol::{NetGameEvent, ServerFlags, SlotId};
use qf_server::gametype::{BOMB_SCRIPT, FREEPLAY_SCRIPT, RhaiGametypeHost};
use qf_server::{GameModels, GameWorld, ServerConfig, ServerMatch};
use qf_sim::{
    combat::Team,
    entities::{BrushModels, MapEntities},
    movement::{
        player::NoclipPlayer,
        pmove::{
            CONTENTS_LAVA, CONTENTS_SOLID, PMF_JUMPPAD_TIME, PmEvent, PmTrace, PmoveWorld,
            SURF_NODAMAGE,
        },
        walk::{WalkCommand, WalkPlayer},
    },
    sim::{Sim, SimEvent},
};

use common::{Harness, simple_map, world_models};

struct EmptyModels;

impl BrushModels for EmptyModels {
    fn model_bounds(&self, _index: usize) -> Option<(Vec3, Vec3)> {
        None
    }

    fn box_touches_model(&self, _index: usize, _origin: Vec3, _mins: Vec3, _maxs: Vec3) -> bool {
        false
    }
}

#[derive(Clone, Copy, Debug)]
struct DamageWorld {
    lava_max_z: f32,
    no_damage_floor: bool,
}

impl PmoveWorld for DamageWorld {
    fn trace(&self, start: Vec3, mins: Vec3, _maxs: Vec3, end: Vec3, _mask: u32) -> PmTrace {
        let floor_from = start[2] + mins[2];
        let floor_to = end[2] + mins[2];
        if floor_from < 0.0 {
            let mut hit = PmTrace::miss(start);
            hit.fraction = 0.0;
            hit.plane_normal = Vec3::Z;
            hit.contents = CONTENTS_SOLID;
            hit.entity = 0;
            hit.start_solid = true;
            hit.all_solid = floor_to < 0.0;
            hit.surface_flags = if self.no_damage_floor {
                SURF_NODAMAGE
            } else {
                0
            };
            return hit;
        }
        if floor_to < 0.0 {
            let fraction = floor_from / (floor_from - floor_to);
            let mut hit = PmTrace::miss(end);
            hit.fraction = fraction;
            hit.end_position = start.lerp(end, fraction);
            hit.plane_normal = Vec3::Z;
            hit.contents = CONTENTS_SOLID;
            hit.entity = 0;
            hit.surface_flags = if self.no_damage_floor {
                SURF_NODAMAGE
            } else {
                0
            };
            return hit;
        }
        PmTrace::miss(end)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        if point[2] < 0.0 {
            CONTENTS_SOLID
        } else if self.lava_max_z > 0.0
            && point[0].is_finite()
            && point[1].is_finite()
            && point[2] <= self.lava_max_z
        {
            CONTENTS_LAVA
        } else {
            0
        }
    }
}

fn direct_sim(
    origin: Vec3,
    velocity: Vec3,
    fall_damage: bool,
    jumppad: bool,
) -> (Sim, EmptyModels) {
    let models = EmptyModels;
    let map = MapEntities::spawn(&[], &models);
    let mut sim = Sim::new(map, 71);
    let mut walker = WalkPlayer::from_noclip(&NoclipPlayer {
        position: origin,
        view_angles: ViewAngles::ZERO,
    });
    walker.state.velocity = velocity;
    walker.rules.fall_damage = fall_damage;
    if jumppad {
        walker.state.flags |= PMF_JUMPPAD_TIME;
    }
    sim.add_player(0, walker);
    (sim, models)
}

fn tick_direct(
    world: &DamageWorld,
    origin: Vec3,
    velocity: Vec3,
    fall_damage: bool,
    jumppad: bool,
) -> Vec<SimEvent> {
    let (mut sim, models) = direct_sim(origin, velocity, fall_damage, jumppad);
    let mut events = Vec::new();
    for _ in 0..100 {
        sim.push_input(0, WalkCommand::default());
        sim.tick(world, &models).unwrap();
        events.extend(sim.drain_events());
    }
    events
}

fn damage_match(world: DamageWorld, script: &str) -> ServerMatch {
    damage_match_with_entities(world, script, &simple_map())
}

fn damage_match_with_entities(
    world: DamageWorld,
    script: &str,
    entities: &[qf_content::bsp::entities::Entity],
) -> ServerMatch {
    let models = world_models(false);
    let gametype = RhaiGametypeHost::compile(script).unwrap();
    let world: Arc<dyn GameWorld> = Arc::new(world);
    let brush_models: Arc<dyn GameModels> = Arc::new(common::SyntheticModels::from_models(&models));
    let config = ServerConfig {
        seed: 19,
        max_clients: 8,
        flags: ServerFlags {
            pure: false,
            cheats: false,
            instagib: false,
        },
    };
    ServerMatch::with_world(
        config,
        world,
        brush_models,
        entities,
        &models,
        Box::new(gametype),
    )
    .unwrap()
}

fn world_damage_script(spawn_z: f32, health: f32) -> String {
    format!(
        r#"
        fn spawn_filter() {{ #{{
            mode_tag: "world-damage",
            team_based: true,
            spawn_pickups: false,
            max_players_in_team: 0
        }} }}
        fn init(g) {{ }}
        fn tick(g) {{ }}
        fn on_player_joined(g, id) {{
            g.spawn_at(id, [0.0, 0.0, {spawn_z}], 0.0);
            g.set_health(id, {health});
            g.set_armor(id, 0.0);
        }}
        fn on_damage(g, victim, attacker, amount, cause) {{
            if g.apply_damage(victim, amount) {{
                g.emit("killed", #{{ victim: victim, attacker: attacker }});
            }}
        }}
        fn on_command(g, id, name, args) {{
            if name == "respawn" {{
                g.spawn_at(id, [0.0, 0.0, 24.0], 0.0);
                g.set_health(id, 100.0);
                g.set_armor(id, 0.0);
                return true;
            }}
            false
        }}
        fn hud(g, id) {{ #{{ can_shoot: false }} }}
        "#
    )
}

#[test]
fn fall_event_creates_authoritative_world_damage() {
    let events = tick_direct(
        &DamageWorld {
            lava_max_z: 0.0,
            no_damage_floor: false,
        },
        Vec3::new(0.0, 0.0, 64.0),
        Vec3::new(0.0, 0.0, -900.0),
        true,
        false,
    );
    let fall = events.iter().find_map(|event| match event {
        SimEvent::Pmove { event, .. } if event.event == PmEvent::Fall => Some(*event),
        _ => None,
    });
    assert_eq!(fall.map(|event| event.parameter), Some(15));
    assert!(events.iter().any(|event| matches!(
        event,
        SimEvent::Damage(request)
            if request.cause == qf_sim::combat::DamageCause::WorldFall
                && request.amount == 15.0
    )));
}

#[test]
fn fall_damage_respects_disabled_rule_surface_and_jump_pad_protection() {
    let rule_off = tick_direct(
        &DamageWorld {
            lava_max_z: 0.0,
            no_damage_floor: false,
        },
        Vec3::new(0.0, 0.0, 64.0),
        Vec3::new(0.0, 0.0, -900.0),
        false,
        false,
    );
    assert!(rule_off.iter().any(|event| matches!(
        event,
        SimEvent::Pmove { event, .. } if event.event == PmEvent::Fall && event.parameter == 0
    )));
    assert!(
        !rule_off
            .iter()
            .any(|event| matches!(event, SimEvent::Damage(_)))
    );

    let no_damage = tick_direct(
        &DamageWorld {
            lava_max_z: 0.0,
            no_damage_floor: true,
        },
        Vec3::new(0.0, 0.0, 64.0),
        Vec3::new(0.0, 0.0, -900.0),
        true,
        false,
    );
    assert!(no_damage.iter().any(|event| matches!(
        event,
        SimEvent::Pmove { event, .. } if event.event == PmEvent::Fall && event.parameter == 0
    )));
    assert!(
        !no_damage
            .iter()
            .any(|event| matches!(event, SimEvent::Damage(_)))
    );

    let jumppad = tick_direct(
        &DamageWorld {
            lava_max_z: 0.0,
            no_damage_floor: false,
        },
        Vec3::new(0.0, 0.0, 30.0),
        Vec3::new(0.0, 0.0, -900.0),
        true,
        true,
    );
    assert!(jumppad.iter().any(|event| matches!(
        event,
        SimEvent::Pmove { event, .. } if event.event == PmEvent::Fall && event.parameter == 0
    )));
    assert!(
        !jumppad
            .iter()
            .any(|event| matches!(event, SimEvent::Damage(_)))
    );
}

#[test]
fn lava_damage_scales_by_water_level_and_fixed_tick() {
    for (lava_max_z, expected) in [(10.0, 0.24), (40.0, 0.48), (96.0, 0.72)] {
        let events = tick_direct(
            &DamageWorld {
                lava_max_z,
                no_damage_floor: false,
            },
            Vec3::new(0.0, 0.0, 24.0),
            Vec3::ZERO,
            true,
            false,
        );
        let amount = events.iter().find_map(|event| match event {
            SimEvent::Damage(request)
                if request.cause == qf_sim::combat::DamageCause::WorldLava =>
            {
                Some(request.amount)
            }
            _ => None,
        });
        assert!(
            amount.is_some_and(|amount| (amount - expected).abs() < 0.001),
            "lava level {lava_max_z}: expected {expected}, got {amount:?}"
        );
    }
}

#[test]
fn fall_and_lava_produce_two_world_effect_requests_in_one_tick() {
    let world = DamageWorld {
        lava_max_z: 24.0,
        no_damage_floor: false,
    };
    let (mut sim, models) = direct_sim(
        Vec3::new(0.0, 0.0, 30.0),
        Vec3::new(0.0, 0.0, -1800.0),
        true,
        false,
    );
    sim.push_input(0, WalkCommand::default());
    sim.tick(&world, &models).unwrap();
    let events = sim.drain_events();

    assert!(events.iter().any(|event| matches!(
        event,
        SimEvent::Damage(request)
            if request.cause == qf_sim::combat::DamageCause::WorldFall
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        SimEvent::Damage(request)
            if request.cause == qf_sim::combat::DamageCause::WorldLava
    )));
}

#[test]
fn lava_damage_requires_live_playing_non_noclip_player() {
    let world = DamageWorld {
        lava_max_z: 96.0,
        no_damage_floor: false,
    };
    let (mut sim, models) = direct_sim(Vec3::new(0.0, 0.0, 24.0), Vec3::ZERO, true, false);
    sim.push_input(0, WalkCommand::default());
    sim.tick(&world, &models).unwrap();
    assert!(sim.drain_events().iter().any(|event| matches!(
        event,
        SimEvent::Damage(request)
            if request.cause == qf_sim::combat::DamageCause::WorldLava
    )));

    sim.set_noclip(0, true);
    sim.push_input(0, WalkCommand::default());
    sim.tick(&world, &models).unwrap();
    assert!(
        !sim.drain_events()
            .iter()
            .any(|event| matches!(event, SimEvent::Damage(_)))
    );

    sim.set_noclip(0, false);
    sim.set_alive(0, false);
    sim.push_input(0, WalkCommand::default());
    sim.tick(&world, &models).unwrap();
    assert!(
        !sim.drain_events()
            .iter()
            .any(|event| matches!(event, SimEvent::Damage(_)))
    );

    sim.set_alive(0, true);
    sim.map_mut()
        .with_player_mut(0, |player| player.team = Team::Spectator)
        .unwrap();
    sim.push_input(0, WalkCommand::default());
    sim.tick(&world, &models).unwrap();
    assert!(
        !sim.drain_events()
            .iter()
            .any(|event| matches!(event, SimEvent::Damage(_)))
    );
}

#[test]
fn server_lava_damage_routes_through_gametype_and_feedback() {
    let script = world_damage_script(24.0, 100.0);
    let mut h = Harness::new(damage_match(
        DamageWorld {
            lava_max_z: 96.0,
            no_damage_floor: false,
        },
        &script,
    ));
    h.add_human(0, "lava", Team::Alpha);
    h.tick();
    h.run_until(20, |h| h.local(0).health < 100);

    assert!(h.events.iter().any(|event| matches!(
        event,
        NetGameEvent::VictimDamage { victim, .. } if victim.as_u8() == 0
    )));
    let feedback = h.events.iter().find_map(|event| match event {
        NetGameEvent::VictimDamage {
            victim,
            applied_damage,
        } if victim.as_u8() == 0 => Some(*applied_damage),
        _ => None,
    });
    assert!(feedback.is_some_and(|amount| (amount - 0.72).abs() < 0.01));
}

#[test]
fn server_fall_damage_routes_through_gametype_and_feedback() {
    let script = world_damage_script(500.0, 100.0);
    let mut h = Harness::new(damage_match(
        DamageWorld {
            lava_max_z: 0.0,
            no_damage_floor: false,
        },
        &script,
    ));
    h.add_human(0, "fall", Team::Alpha);
    h.tick();
    h.run_until(300, |h| h.local(0).health < 100);

    assert!(h.events.iter().any(|event| matches!(
        event,
        NetGameEvent::Pmove { kind, .. }
            if kind.event == PmEvent::Fall && kind.parameter > 0
    )));
    assert!(h.events.iter().any(|event| matches!(
        event,
        NetGameEvent::VictimDamage { victim, .. } if victim.as_u8() == 0
    )));
}

#[test]
fn bomb_fall_damage_applies_during_countdown() {
    let entities = common::bomb_map(
        &[Vec3::new(0.0, 0.0, 500.0)],
        &[Vec3::new(1000.0, 0.0, 500.0)],
        Vec3::new(200.0, 0.0, 24.0),
        false,
    );
    let mut h = Harness::new(damage_match_with_entities(
        DamageWorld {
            lava_max_z: 0.0,
            no_damage_floor: false,
        },
        BOMB_SCRIPT,
        &entities,
    ));
    h.add_human(0, "fall", Team::Alpha);
    h.start_match();
    h.tick();
    h.run_until(300, |h| {
        h.events.iter().any(|event| {
            matches!(
                event,
                NetGameEvent::Pmove { kind, .. }
                    if kind.event == PmEvent::Fall && kind.parameter > 0
            )
        })
    });
    h.tick();

    let player = h.local(0);
    assert!(player.health < 100 || player.armor < 100);
}

#[test]
fn freeplay_fall_damage_routes_through_builtin_gametype() {
    let mut entities = simple_map();
    for entity in &mut entities {
        if entity
            .properties
            .iter()
            .any(|(key, value)| key == "classname" && value == "info_player_deathmatch")
        {
            let (_, origin) = entity
                .properties
                .iter_mut()
                .find(|(key, _)| key == "origin")
                .expect("deathmatch spawn origin");
            *origin = "0 0 500".into();
        }
    }

    let mut h = Harness::new(damage_match_with_entities(
        DamageWorld {
            lava_max_z: 0.0,
            no_damage_floor: false,
        },
        FREEPLAY_SCRIPT,
        &entities,
    ));
    h.add_human(0, "fall", Team::Alpha);
    h.tick();
    h.run_until(300, |h| {
        h.events.iter().any(|event| {
            matches!(
                event,
                NetGameEvent::Pmove { kind, .. }
                    if kind.event == PmEvent::Fall && kind.parameter > 0
            )
        })
    });
    h.tick();

    let player = h.local(0);
    assert!(player.health < 100 || player.armor < 100);
}

#[test]
fn respawn_before_next_tick_rejects_stale_fall_damage() {
    let script = world_damage_script(500.0, 100.0);
    let mut h = Harness::new(damage_match(
        DamageWorld {
            lava_max_z: 0.0,
            no_damage_floor: false,
        },
        &script,
    ));
    h.add_human(0, "fall", Team::Alpha);
    h.run_until(300, |h| {
        h.events.iter().any(|event| {
            matches!(
                event,
                NetGameEvent::Pmove { kind, .. }
                    if kind.event == PmEvent::Fall && kind.parameter > 0
            )
        })
    });
    assert_eq!(h.local(0).health, 100);
    let before_respawn = h.events.len();
    h.command(0, "respawn", "");
    h.tick();
    assert_eq!(h.local(0).health, 100);
    assert!(
        !h.events[before_respawn..]
            .iter()
            .any(|event| matches!(event, NetGameEvent::VictimDamage { .. }))
    );
}

#[test]
fn server_nodamage_surface_keeps_health_and_emits_zero_damage_fall_event() {
    let script = world_damage_script(500.0, 100.0);
    let mut h = Harness::new(damage_match(
        DamageWorld {
            lava_max_z: 0.0,
            no_damage_floor: true,
        },
        &script,
    ));
    h.add_human(0, "safe-fall", Team::Alpha);
    h.ticks(300);

    assert_eq!(h.local(0).health, 100);
    assert!(h.events.iter().any(|event| matches!(
        event,
        NetGameEvent::Pmove { kind, .. }
            if kind.event == PmEvent::Fall && kind.parameter == 0
    )));
    assert!(!h.events.iter().any(|event| matches!(
        event,
        NetGameEvent::VictimDamage { victim, .. } if victim.as_u8() == 0
    )));
}

#[test]
fn lava_death_emits_kill_feed_and_no_followup_damage_to_dead_player() {
    let script = world_damage_script(24.0, 1.0);
    let mut h = Harness::new(damage_match(
        DamageWorld {
            lava_max_z: 96.0,
            no_damage_floor: false,
        },
        &script,
    ));
    h.add_human(0, "lava-death", Team::Alpha);
    h.tick();
    h.run_until(20, |h| !h.local(0).alive);

    assert_eq!(h.local(0).health, 0);
    assert!(h.events.iter().any(|event| matches!(
        event,
        NetGameEvent::KillFeed { victim, .. } if victim.as_u8() == 0
    )));
    let health_after_death = h.local(0).health;
    h.ticks(5);
    assert_eq!(h.local(0).health, health_after_death);
}

#[test]
fn two_world_effects_kill_respawn_and_skip_later_effect_in_same_tick() {
    let script = r#"
        fn spawn_filter() { #{mode_tag: "world-effects", team_based: true, spawn_pickups: false, max_players_in_team: 0} }
        fn init(g) { }
        fn tick(g) { }
        fn on_player_joined(g, id) {
            g.spawn_at(id, [0.0, 0.0, 1500.0], 0.0);
            g.set_health(id, 10.0);
            g.set_armor(id, 0.0);
        }
        fn on_damage(g, victim, attacker, amount, cause) {
            if g.apply_damage(victim, amount) {
                g.emit("killed", #{victim: victim, attacker: attacker});
                g.spawn_at(victim, [0.0, 0.0, 64.0], 0.0);
                g.set_health(victim, 100.0);
                g.set_armor(victim, 0.0);
            }
        }
        fn hud(g, id) { #{can_shoot: false} }
    "#;
    let mut h = Harness::new(damage_match(
        DamageWorld {
            lava_max_z: 24.0,
            no_damage_floor: false,
        },
        script,
    ));
    h.add_human(0, "world-effects", Team::Alpha);
    h.run_until(300, |h| {
        h.events.iter().any(|event| {
            matches!(
                event,
                NetGameEvent::KillFeed { victim, .. } if victim.as_u8() == 0
            )
        })
    });

    assert_eq!(h.local(0).health, 100);
    assert!(h.events.iter().any(|event| matches!(
        event,
        NetGameEvent::Pmove { kind, .. }
            if kind.event == PmEvent::Fall && kind.parameter > 0
    )));
    let kill = h
        .events
        .iter()
        .position(|event| {
            matches!(
                event,
                NetGameEvent::KillFeed { victim, .. } if victim.as_u8() == 0
            )
        })
        .unwrap();
    assert!(!h.events[kill + 1..].iter().any(|event| matches!(
        event,
        NetGameEvent::VictimDamage { victim, .. } if victim.as_u8() == 0
    )));
    assert!(
        h.events
            .iter()
            .filter(|event| matches!(
                event,
                NetGameEvent::KillFeed { victim, .. } if victim.as_u8() == 0
            ))
            .count()
            == 1
    );
    h.ticks(10);
    assert_eq!(h.local(0).health, 100);
}

#[test]
fn remove_reuse_and_respawn_do_not_apply_stale_lava_damage() {
    let script = world_damage_script(24.0, 100.0);
    let mut h = Harness::new(damage_match(
        DamageWorld {
            lava_max_z: 96.0,
            no_damage_floor: false,
        },
        &script,
    ));
    h.add_human(0, "old-player", Team::Alpha);
    h.tick();

    h.game.remove(SlotId::new(0).unwrap()).unwrap();
    h.game
        .add_human(SlotId::new(0).unwrap(), "new-player".into(), Team::Alpha)
        .unwrap();
    h.tick();
    assert_eq!(h.local(0).health, 100);

    h.command(0, "respawn", "");
    h.tick();
    assert_eq!(h.local(0).health, 100);
}
