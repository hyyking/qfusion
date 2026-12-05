use qf_content::bsp::entities::Entity;
use qf_math::Vec3;
use qf_sim::combat::{PlayerInput, Team, WeaponId};
use qf_sim::entities::{BrushModels, MapEntities, MapSpawnFilter};
use qf_sim::movement::player::{NoclipPlayer, TICK_DURATION};
use qf_sim::movement::pmove::{CONTENTS_SOLID, PmTrace, PmoveWorld};
use qf_sim::movement::walk::WalkPlayer;
use qf_sim::sim::{Sim, SimEvent};

struct Models;

impl BrushModels for Models {
    fn model_bounds(&self, _: usize) -> Option<(Vec3, Vec3)> {
        None
    }

    fn box_touches_model(&self, _: usize, _: Vec3, _: Vec3, _: Vec3) -> bool {
        false
    }
}

struct Floor;

impl PmoveWorld for Floor {
    fn trace(&self, start: Vec3, mins: Vec3, _: Vec3, end: Vec3, _: u32) -> PmTrace {
        let (from, to) = (start[2] + mins[2], end[2] + mins[2]);
        if from < 0.0 || to >= 0.0 {
            return PmTrace::miss(end);
        }
        let fraction = from / (from - to);
        let mut hit = PmTrace::miss(end);
        hit.fraction = fraction;
        hit.end_position = start.lerp(end, fraction);
        hit.plane_normal = Vec3::Z;
        hit.contents = CONTENTS_SOLID;
        hit
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        if point[2] < 0.0 { CONTENTS_SOLID } else { 0 }
    }
}

struct Wall;

impl PmoveWorld for Wall {
    fn trace(&self, start: Vec3, mins: Vec3, maxs: Vec3, end: Vec3, mask: u32) -> PmTrace {
        let floor = Floor.trace(start, mins, maxs, end, mask);
        if start[0] >= 1000.0 {
            let mut hit = PmTrace::miss(start);
            hit.fraction = 0.0;
            hit.start_solid = true;
            hit.all_solid = end[0] >= 1000.0;
            hit.plane_normal = -Vec3::X;
            hit.contents = CONTENTS_SOLID;
            return hit;
        }
        if start[0] < 1000.0 && end[0] >= 1000.0 {
            let fraction = (1000.0 - start[0]) / (end[0] - start[0]);
            if fraction < floor.fraction {
                let mut hit = PmTrace::miss(end);
                hit.fraction = fraction;
                hit.end_position = start.lerp(end, fraction);
                hit.plane_normal = -Vec3::X;
                hit.contents = CONTENTS_SOLID;
                return hit;
            }
        }
        floor
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        Floor.point_contents(point)
    }
}

fn sim(team_based: bool, weapon: WeaponId) -> Sim {
    let lump = [Entity {
        properties: [("classname".to_owned(), "worldspawn".to_owned())]
            .into_iter()
            .collect(),
    }];
    let mut filter = MapSpawnFilter::new("weapon-reactions", team_based, false);
    filter.max_players_in_team = if team_based { 5 } else { 0 };
    let mut sim = Sim::new(MapEntities::spawn_with_filter(&lump, &Models, &filter), 17);
    for (slot, x) in [(0_u8, 0.0), (1_u8, 300.0)] {
        sim.add_player(
            slot,
            WalkPlayer::from_noclip(&NoclipPlayer {
                position: Vec3::new(x, 0.0, 24.0),
                view_angles: qf_math::ViewAngles::ZERO,
            }),
        );
    }
    sim.inventory_mut(0).unwrap().give_weapon(weapon, 20);
    for _ in 0..50 {
        sim.tick(&Floor, &Models).unwrap();
    }
    sim.drain_events();
    sim
}

fn set_stats(sim: &mut Sim, slot: u8, knockback: i32, stun: i32) {
    let mut player = sim.map().player(slot).unwrap().clone();
    player.state.stats.knockback = knockback;
    player.state.stats.stun = stun;
    sim.map_mut().set_player_preserving_teleport(slot, player);
}

fn fire(sim: &mut Sim) {
    sim.push_weapon_input(
        0,
        PlayerInput {
            fire: true,
            ..Default::default()
        },
    );
    sim.tick(&Floor, &Models).unwrap();
}

#[test]
fn enemy_electrobolt_accumulates_stun_and_sets_hard_knockback_timer() {
    let mut sim = sim(false, WeaponId::Electrobolt);
    sim.map_mut()
        .with_player_mut(1, |player| player.team = Team::Beta);
    set_stats(&mut sim, 1, 0, 100);

    fire(&mut sim);

    let victim = sim.map().player(1).unwrap();
    assert_eq!(victim.state.stats.knockback, 240);
    assert_eq!(
        victim.state.stats.stun,
        100 - TICK_DURATION.as_millis() as i32 + 1000
    );
    assert!(sim.view().players[1].velocity.x > 0.0);
}

#[test]
fn soft_lasergun_clamps_stun_without_setting_knockback_timer() {
    let mut sim = sim(false, WeaponId::Lasergun);
    sim.map_mut()
        .with_player_mut(1, |player| player.team = Team::Beta);
    set_stats(&mut sim, 1, 50, 100);

    fire(&mut sim);

    let victim = sim.map().player(1).unwrap();
    assert_eq!(
        victim.state.stats.knockback,
        50 - TICK_DURATION.as_millis() as i32
    );
    assert_eq!(victim.state.stats.stun, 300);
}

#[test]
fn team_mode_suppresses_teammate_stun_but_not_hard_knockback_timer() {
    let mut sim = sim(true, WeaponId::Electrobolt);
    sim.map_mut()
        .with_player_mut(0, |player| player.team = Team::Alpha);
    sim.map_mut()
        .with_player_mut(1, |player| player.team = Team::Alpha);

    fire(&mut sim);

    let victim = sim.map().player(1).unwrap();
    assert_eq!(victim.state.stats.knockback, 240);
    assert_eq!(victim.state.stats.stun, 0);
}

#[test]
fn projectile_from_dead_owner_does_not_stun_teammate() {
    let mut sim = sim(true, WeaponId::RocketLauncher);
    sim.map_mut()
        .with_player_mut(0, |player| player.team = Team::Alpha);
    sim.map_mut()
        .with_player_mut(1, |player| player.team = Team::Alpha);
    fire(&mut sim);
    sim.set_alive(0, false);
    for _ in 0..40 {
        sim.tick(&Floor, &Models).unwrap();
        if sim.map().player(1).unwrap().state.stats.knockback > 0 {
            break;
        }
    }

    let victim = sim.map().player(1).unwrap();
    assert!(victim.state.stats.knockback > 0);
    assert_eq!(victim.state.stats.stun, 0);
}

#[test]
fn replacing_a_walker_preserves_supplied_reaction_timers() {
    let mut sim = sim(false, WeaponId::Electrobolt);
    let mut player = sim.map().player(1).unwrap().clone();
    player.state.stats.knockback = 123;
    player.state.stats.stun = 456;
    sim.map_mut().set_player(1, player);

    let restored = sim.map().player(1).unwrap();
    assert_eq!(restored.state.stats.knockback, 123);
    assert_eq!(restored.state.stats.stun, 456);
}

#[test]
fn ffa_equal_team_ids_still_apply_stun_and_hard_timer() {
    let mut sim = sim(false, WeaponId::Electrobolt);
    sim.map_mut()
        .with_player_mut(0, |player| player.team = Team::Alpha);
    sim.map_mut()
        .with_player_mut(1, |player| player.team = Team::Alpha);

    fire(&mut sim);

    let victim = sim.map().player(1).unwrap();
    assert_eq!(victim.state.stats.knockback, 240);
    assert_eq!(victim.state.stats.stun, 1000);
}

#[test]
fn enemy_electrobolt_stun_is_clamped_at_2000() {
    let mut sim = sim(false, WeaponId::Electrobolt);
    sim.map_mut()
        .with_player_mut(1, |player| player.team = Team::Beta);
    set_stats(&mut sim, 1, 0, 1900);

    fire(&mut sim);

    assert_eq!(sim.map().player(1).unwrap().state.stats.stun, 2000);
}

#[test]
fn stun_accumulation_saturates_before_clamping() {
    let mut sim = sim(false, WeaponId::Electrobolt);
    sim.map_mut()
        .with_player_mut(1, |player| player.team = Team::Beta);
    set_stats(&mut sim, 1, 0, i32::MAX);

    fire(&mut sim);
    assert_eq!(sim.map().player(1).unwrap().state.stats.stun, 2000);
}

#[test]
fn rocket_wall_jump_is_self_only_and_does_not_set_reaction_timers() {
    let lump = [Entity {
        properties: [("classname".to_owned(), "worldspawn".to_owned())]
            .into_iter()
            .collect(),
    }];
    let mut sim = Sim::new(
        MapEntities::spawn_with_filter(
            &lump,
            &Models,
            &MapSpawnFilter::new("weapon-reactions", false, false),
        ),
        29,
    );
    sim.add_player(
        0,
        WalkPlayer::from_noclip(&NoclipPlayer {
            position: Vec3::new(950.0, 0.0, 24.0),
            view_angles: qf_math::ViewAngles::ZERO,
        }),
    );
    sim.inventory_mut(0)
        .unwrap()
        .give_weapon(WeaponId::RocketLauncher, 5);
    for _ in 0..50 {
        sim.tick(&Wall, &Models).unwrap();
    }
    sim.drain_events();

    sim.push_weapon_input(
        0,
        PlayerInput {
            fire: true,
            ..Default::default()
        },
    );
    sim.tick(&Wall, &Models).unwrap();

    let owner = sim.map().player(0).unwrap();
    assert_eq!(owner.state.stats.knockback, 0);
    assert_eq!(owner.state.stats.stun, 0);
    assert!(owner.state.velocity.x < 0.0);
}

#[test]
fn direct_plasma_hit_stuns_without_a_hard_knockback_timer() {
    let mut sim = sim(false, WeaponId::Plasmagun);
    sim.map_mut()
        .with_player_mut(1, |player| player.team = Team::Beta);
    fire(&mut sim);
    sim.push_weapon_input(0, PlayerInput::default());
    for _ in 0..30 {
        if sim.map().player(1).unwrap().state.stats.stun > 0 {
            break;
        }
        sim.tick(&Floor, &Models).unwrap();
    }

    let victim = sim.map().player(1).unwrap();
    assert!(victim.state.stats.stun > 0);
    assert_eq!(victim.state.stats.knockback, 0);
}

#[test]
fn instagun_world_impact_pushes_without_splash_damage() {
    let lump = [Entity {
        properties: [("classname".to_owned(), "worldspawn".to_owned())]
            .into_iter()
            .collect(),
    }];
    let mut sim = Sim::new(
        MapEntities::spawn_with_filter(
            &lump,
            &Models,
            &MapSpawnFilter::new("instajump", false, false),
        ),
        30,
    );
    sim.add_player(
        0,
        WalkPlayer::from_noclip(&NoclipPlayer {
            position: Vec3::new(950.0, 0.0, 24.0),
            view_angles: qf_math::ViewAngles::ZERO,
        }),
    );
    sim.inventory_mut(0)
        .unwrap()
        .give_weapon(WeaponId::Instagun, 5);
    for _ in 0..50 {
        sim.tick(&Wall, &Models).unwrap();
    }
    sim.drain_events();

    sim.push_weapon_input(
        0,
        PlayerInput {
            fire: true,
            ..PlayerInput::default()
        },
    );
    sim.tick(&Wall, &Models).unwrap();
    assert!(sim.map().player(0).unwrap().state.velocity.x < 0.0);
    assert!(
        !sim.drain_events()
            .iter()
            .any(|event| matches!(event, SimEvent::Damage(_)))
    );
}
