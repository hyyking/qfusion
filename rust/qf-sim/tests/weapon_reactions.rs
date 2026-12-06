use qf_content::bsp::entities::Entity;
use qf_math::Vec3;
use qf_sim::combat::{KnockbackScales, PlayerInput, Team, WeaponEvent, WeaponId};
use qf_sim::entities::{BrushModels, MapCategory, MapEntities, MapSpawnFilter};
use qf_sim::movement::player::{NoclipPlayer, TICK_DURATION};
use qf_sim::movement::pmove::{CONTENTS_SOLID, CONTENTS_WATER, PMF_ON_GROUND, PmTrace, PmoveWorld};
use qf_sim::movement::walk::{WalkCommand, WalkPlayer};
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

struct WaterFloor;

impl PmoveWorld for WaterFloor {
    fn trace(&self, start: Vec3, mins: Vec3, maxs: Vec3, end: Vec3, mask: u32) -> PmTrace {
        Floor.trace(start, mins, maxs, end, mask)
    }

    fn point_contents(&self, point: Vec3) -> u32 {
        if point.z < 0.0 {
            CONTENTS_SOLID
        } else {
            CONTENTS_WATER
        }
    }
}

struct Screen;

impl PmoveWorld for Screen {
    fn trace(&self, start: Vec3, mins: Vec3, maxs: Vec3, end: Vec3, mask: u32) -> PmTrace {
        let floor = Floor.trace(start, mins, maxs, end, mask);
        if (start.x < 250.0 && end.x >= 250.0) || (start.x > 250.0 && end.x <= 250.0) {
            let fraction = (250.0 - start.x) / (end.x - start.x);
            if fraction < floor.fraction {
                let mut hit = PmTrace::miss(end);
                hit.fraction = fraction;
                hit.end_position = start.lerp(end, fraction);
                hit.plane_normal = if start.x < 250.0 { -Vec3::X } else { Vec3::X };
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
    let mut filter = MapSpawnFilter::new("weapon-reactions", team_based, false);
    filter.max_players_in_team = if team_based { 5 } else { 0 };
    sim_with_filter(filter, weapon)
}

fn sim_with_filter(filter: MapSpawnFilter, weapon: WeaponId) -> Sim {
    let lump = [Entity {
        properties: [("classname".to_owned(), "worldspawn".to_owned())]
            .into_iter()
            .collect(),
    }];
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

fn rocket_impact(sim: &mut Sim, world: &dyn PmoveWorld, pitch: f32) -> (Vec3, f32) {
    sim.push_input(
        0,
        WalkCommand {
            view_angles: qf_math::ViewAngles::new(pitch, 0.0, 0.0),
            ..Default::default()
        },
    );
    sim.push_weapon_input(
        0,
        PlayerInput {
            fire: true,
            ..Default::default()
        },
    );
    for _ in 0..40 {
        sim.tick(world, &Models).unwrap();
        if let Some(point) = sim.drain_events().iter().find_map(|event| match event {
            SimEvent::Weapon(WeaponEvent::Impact {
                origin,
                victim: Some(1),
                ..
            }) => Some(*origin),
            _ => None,
        }) {
            let victim = sim.map().player(1).unwrap();
            return (
                victim.state.velocity,
                point.z - (victim.state.origin.z + victim.state.mins.z),
            );
        }
    }
    panic!("rocket did not hit the target");
}

fn first_shockwave_corona(sim: &mut Sim, world: &dyn PmoveWorld) -> (u32, f32) {
    sim.push_weapon_input(
        0,
        PlayerInput {
            fire: true,
            ..Default::default()
        },
    );
    for _ in 0..40 {
        let prior = sim.view().projectiles.first().cloned();
        sim.tick(world, &Models).unwrap();
        let events = sim.drain_events();
        if let Some(amount) = events.iter().find_map(|event| match event {
            SimEvent::Weapon(WeaponEvent::Damage {
                victim: 1,
                weapon: WeaponId::Shockwave,
                amount,
                ..
            }) => Some(*amount),
            _ => None,
        }) {
            assert!(!events.iter().any(|event| matches!(
                event,
                SimEvent::Weapon(WeaponEvent::Impact {
                    victim: Some(1),
                    ..
                })
            )));
            return (prior.unwrap().age_ms, amount);
        }
    }
    panic!("shockwave did not produce corona damage");
}

#[test]
fn enemy_electrobolt_accumulates_stun_and_sets_hard_knockback_timer() {
    let mut sim = sim(false, WeaponId::Electrobolt);
    sim.map_mut()
        .with_player_mut(1, |player| player.team = Team::Beta);
    set_stats(&mut sim, 1, 0, 100);

    fire(&mut sim);

    let victim = sim.map().player(1).unwrap();
    assert_eq!(victim.state.stats.knockback, 204);
    assert_eq!(
        victim.state.stats.stun,
        100 - TICK_DURATION.as_millis() as i32 + 1000
    );
    assert!(sim.view().players[1].velocity.x > 0.0);
}

#[test]
fn electrobolt_knockback_falls_off_with_hit_distance() {
    for (victim_x, expected_velocity, expected_timer) in
        [(80.0, 400.0, 240), (516.0, 280.0, 168), (956.0, 175.0, 105)]
    {
        let mut sim = sim(false, WeaponId::Electrobolt);
        let mut victim = sim.map().player(1).unwrap().clone();
        victim.state.origin.x = victim_x;
        sim.map_mut().set_player_preserving_teleport(1, victim);

        fire(&mut sim);

        let victim = sim.map().player(1).unwrap();
        assert_eq!(victim.state.velocity.x, expected_velocity, "{victim_x}");
        assert_eq!(victim.state.stats.knockback, expected_timer, "{victim_x}");
    }
}

#[test]
fn configured_global_knockback_scales_impulses_and_reaction_timers() {
    for (victim_x, scale, expected_velocity, expected_timer) in [
        (300.0, 0.0, 0.0, 0),
        (300.0, -1.0, 0.0, 0),
        (300.0, 0.5, 170.0, 102),
        (516.0, 2.0, 560.0, 250),
    ] {
        let mut sim = sim(false, WeaponId::Electrobolt);
        let mut victim = sim.map().player(1).unwrap().clone();
        victim.state.origin.x = victim_x;
        sim.map_mut().set_player_preserving_teleport(1, victim);
        sim.map_mut()
            .set_knockback_scales(KnockbackScales::new(scale, 1.18).unwrap());

        fire(&mut sim);

        let victim = sim.map().player(1).unwrap();
        assert_eq!(victim.state.velocity.x, expected_velocity, "{scale}");
        assert_eq!(victim.state.stats.knockback, expected_timer, "{scale}");
        assert_eq!(victim.state.stats.stun, 1000, "{scale}");
    }
}

#[test]
fn configured_self_and_global_scales_both_apply_to_rocket_jumps() {
    for (global, self_scale, expected_speed) in [(0.5, 2.0, 495.0), (1.0, -1.0, 0.0)] {
        let mut sim = sim(false, WeaponId::RocketLauncher);
        let default_hash = sim.state_hash();
        sim.map_mut()
            .set_knockback_scales(KnockbackScales::new(global, self_scale).unwrap());
        assert_ne!(sim.state_hash(), default_hash);
        sim.push_input(
            0,
            WalkCommand {
                view_angles: qf_math::ViewAngles::new(-89.0, 0.0, 0.0),
                ..Default::default()
            },
        );

        fire(&mut sim);

        let owner = sim.map().player(0).unwrap();
        assert!((owner.state.velocity.length() - expected_speed).abs() < 0.2);
        assert_eq!(owner.state.stats.knockback, 0);
    }
}

#[test]
fn knockback_scales_reject_invalid_values() {
    for invalid in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert!(KnockbackScales::new(invalid, 1.0).is_err());
        assert!(KnockbackScales::new(1.0, invalid).is_err());
    }
    assert!(KnockbackScales::new(0.0, 0.0).is_ok());
    assert!(KnockbackScales::new(-1.0, -1.0).is_ok());
}

#[test]
fn configured_knockback_replays_with_matching_settings() {
    let scales = KnockbackScales::new(0.5, 2.0).unwrap();
    let mut original = sim(false, WeaponId::Electrobolt);
    original.map_mut().set_knockback_scales(scales);
    original.start_log();
    fire(&mut original);
    let log = original.take_log().unwrap();

    let mut replay = sim(false, WeaponId::Electrobolt);
    replay.map_mut().set_knockback_scales(scales);
    assert_eq!(log.replay(&mut replay, &Floor, &Models), Ok(()));
}

#[test]
fn shockwave_corona_starts_after_grace_and_applies_legacy_reactions() {
    let mut sim = sim(false, WeaponId::Shockwave);
    let (age_ms, damage) = first_shockwave_corona(&mut sim, &Floor);

    assert_eq!(age_ms, 184);
    assert!((damage - 3.789).abs() < 0.01, "{damage}");
    let victim = sim.map().player(1).unwrap();
    assert_eq!(victim.state.stats.knockback, 100);
    assert_eq!(victim.state.stats.stun, 4);
    assert!(victim.state.velocity.x > 20.0 && victim.state.velocity.x < 25.0);
    assert!(victim.state.velocity.z < -7.0);
}

#[test]
fn shockwave_corona_respects_world_occlusion_and_global_scale() {
    let mut blocked = sim(false, WeaponId::Shockwave);
    blocked.push_weapon_input(
        0,
        PlayerInput {
            fire: true,
            ..Default::default()
        },
    );
    for _ in 0..24 {
        blocked.tick(&Screen, &Models).unwrap();
        assert!(!blocked.drain_events().iter().any(|event| matches!(
            event,
            SimEvent::Weapon(WeaponEvent::Damage { victim: 1, .. })
        )));
    }
    assert_eq!(blocked.view().projectiles.len(), 1);
    assert_eq!(blocked.map().player(1).unwrap().state.stats.knockback, 0);

    let mut scaled = sim(false, WeaponId::Shockwave);
    scaled
        .map_mut()
        .set_knockback_scales(KnockbackScales::new(0.5, 2.0).unwrap());
    let (age_ms, _) = first_shockwave_corona(&mut scaled, &Floor);
    assert_eq!(age_ms, 184);
    let victim = scaled.map().player(1).unwrap();
    assert!(victim.state.velocity.x > 8.0 && victim.state.velocity.x < 10.0);
    assert_eq!(victim.state.stats.knockback, 100);
    assert_eq!(victim.state.stats.stun, 4);
}

#[test]
fn shockwave_corona_preserves_teammate_and_self_reaction_rules() {
    let mut teammate = sim(true, WeaponId::Shockwave);
    for slot in [0, 1] {
        teammate
            .map_mut()
            .with_player_mut(slot, |player| player.team = Team::Alpha);
    }
    first_shockwave_corona(&mut teammate, &Floor);
    let victim = teammate.map().player(1).unwrap();
    assert_eq!(victim.state.stats.knockback, 100);
    assert_eq!(victim.state.stats.stun, 0);

    let mut owner = sim(false, WeaponId::Shockwave);
    owner.set_alive(1, false);
    owner
        .map_mut()
        .set_knockback_scales(KnockbackScales::new(1.0, 3.0).unwrap());
    owner.push_weapon_input(
        0,
        PlayerInput {
            fire: true,
            ..Default::default()
        },
    );
    loop {
        owner.tick(&Floor, &Models).unwrap();
        owner.drain_events();
        if owner.view().projectiles[0].age_ms >= 184 {
            break;
        }
    }
    let wave = owner.view().projectiles[0].clone();
    let mut player = owner.map().player(0).unwrap().clone();
    player.state.origin = Vec3::new(wave.origin.x, 60.0, 24.0);
    player.state.velocity = Vec3::ZERO;
    owner.map_mut().set_player_preserving_teleport(0, player);
    owner.tick(&Floor, &Models).unwrap();

    assert!(owner.drain_events().iter().any(|event| matches!(
        event,
        SimEvent::Weapon(WeaponEvent::Damage {
            victim: 0,
            attacker: 0,
            weapon: WeaponId::Shockwave,
            ..
        })
    )));
    let player = owner.map().player(0).unwrap();
    assert!((player.state.velocity.length() - 25.0).abs() < 0.2);
    assert_eq!(player.state.stats.knockback, 0);
    assert_eq!(player.state.stats.stun, 0);
}

#[test]
fn shockwave_corona_reaches_targets_through_damageable_players() {
    let mut sim = sim(false, WeaponId::Shockwave);
    let mut first = sim.map().player(1).unwrap().clone();
    first.state.origin.x = 260.0;
    sim.map_mut().set_player_preserving_teleport(1, first);
    sim.add_player(
        2,
        WalkPlayer::from_noclip(&NoclipPlayer {
            position: Vec3::new(300.0, 0.0, 24.0),
            view_angles: qf_math::ViewAngles::ZERO,
        }),
    );
    sim.push_weapon_input(
        0,
        PlayerInput {
            fire: true,
            ..Default::default()
        },
    );
    loop {
        sim.tick(&Floor, &Models).unwrap();
        sim.drain_events();
        if sim.view().projectiles[0].age_ms >= 184 {
            break;
        }
    }

    sim.tick(&Floor, &Models).unwrap();
    let victims: Vec<_> = sim
        .drain_events()
        .into_iter()
        .filter_map(|event| match event {
            SimEvent::Weapon(WeaponEvent::Damage {
                victim,
                weapon: WeaponId::Shockwave,
                ..
            }) => Some(victim),
            _ => None,
        })
        .collect();
    assert_eq!(victims, [1, 2]);
}

#[test]
fn spread_weapon_knockback_follows_aim_not_individual_pellets() {
    for weapon in [WeaponId::Machinegun, WeaponId::Riotgun] {
        let mut control = sim(false, weapon);
        control.tick(&Floor, &Models).unwrap();
        let baseline = control.map().player(1).unwrap().state.velocity;
        let mut sim = sim(false, weapon);
        fire(&mut sim);

        let impulse = sim.map().player(1).unwrap().state.velocity - baseline;
        assert!(impulse.x > 0.0, "{weapon:?}: {impulse:?}");
        assert!(impulse.y.abs() < 0.001, "{weapon:?}: {impulse:?}");
        assert!(impulse.z.abs() < 0.001, "{weapon:?}: {impulse:?}");
    }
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
    assert_eq!(victim.state.stats.knockback, 204);
    assert_eq!(victim.state.stats.stun, 0);
}

#[test]
fn explicit_teammate_stun_is_independent_of_team_mode_category_and_cap() {
    for team_based in [false, true] {
        for category in [
            MapCategory::FreeForAll,
            MapCategory::Duel,
            MapCategory::Team,
        ] {
            for cap in [1, 5] {
                for allow_stun in [false, true] {
                    let mut filter = MapSpawnFilter::new("weapon-reactions", team_based, false);
                    filter.map_category = Some(category);
                    filter.max_players_in_team = cap;
                    filter.teammate_stun = Some(allow_stun);
                    let mut sim = sim_with_filter(filter, WeaponId::Electrobolt);
                    for slot in [0, 1] {
                        sim.map_mut()
                            .with_player_mut(slot, |player| player.team = Team::Alpha);
                    }
                    fire(&mut sim);
                    let victim = sim.map().player(1).unwrap();
                    assert_eq!(victim.state.stats.stun, if allow_stun { 1000 } else { 0 });
                    assert_eq!(victim.state.stats.knockback, 204);
                    assert_eq!(victim.state.velocity.x, 340.0);
                }
            }
        }
    }
}

#[test]
fn teammate_stun_policy_keeps_enemy_and_self_reactions_unchanged() {
    for allow_stun in [false, true] {
        let mut filter = MapSpawnFilter::new("weapon-reactions", true, false);
        filter.teammate_stun = Some(allow_stun);
        let mut enemy = sim_with_filter(filter.clone(), WeaponId::Electrobolt);
        enemy
            .map_mut()
            .with_player_mut(0, |player| player.team = Team::Alpha);
        enemy
            .map_mut()
            .with_player_mut(1, |player| player.team = Team::Beta);
        fire(&mut enemy);
        assert_eq!(enemy.map().player(1).unwrap().state.stats.stun, 1000);

        let mut owner = sim_with_filter(filter, WeaponId::RocketLauncher);
        owner.push_input(
            0,
            WalkCommand {
                view_angles: qf_math::ViewAngles::new(-89.0, 0.0, 0.0),
                ..Default::default()
            },
        );
        fire(&mut owner);
        let player = owner.map().player(0).unwrap();
        assert_eq!(player.state.stats.knockback, 0);
        assert_eq!(player.state.stats.stun, 0);
        assert!((player.state.velocity.length() - 585.0).abs() < 0.2);
    }
}

#[test]
fn teammate_stun_policy_applies_to_projectile_splash_and_corona() {
    for allow_stun in [false, true] {
        let mut filter = MapSpawnFilter::new("weapon-reactions", true, false);
        filter.teammate_stun = Some(allow_stun);
        let mut rocket = sim_with_filter(filter.clone(), WeaponId::RocketLauncher);
        for slot in [0, 1] {
            rocket
                .map_mut()
                .with_player_mut(slot, |player| player.team = Team::Alpha);
        }
        fire(&mut rocket);
        for _ in 0..40 {
            if rocket.map().player(1).unwrap().state.stats.knockback > 0 {
                break;
            }
            rocket.tick(&Floor, &Models).unwrap();
        }
        let victim = rocket.map().player(1).unwrap();
        assert!(victim.state.stats.knockback > 0);
        assert_eq!(victim.state.stats.stun > 0, allow_stun);

        let mut corona = sim_with_filter(filter, WeaponId::Shockwave);
        for slot in [0, 1] {
            corona
                .map_mut()
                .with_player_mut(slot, |player| player.team = Team::Alpha);
        }
        first_shockwave_corona(&mut corona, &Floor);
        let victim = corona.map().player(1).unwrap();
        assert_eq!(victim.state.stats.knockback, 100);
        assert_eq!(victim.state.stats.stun, if allow_stun { 4 } else { 0 });
    }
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
    assert_eq!(victim.state.stats.knockback, 204);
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
fn rocket_floor_jump_uses_legacy_self_impulse() {
    let mut sim = sim(false, WeaponId::RocketLauncher);
    sim.push_input(
        0,
        WalkCommand {
            view_angles: qf_math::ViewAngles::new(-89.0, 0.0, 0.0),
            ..Default::default()
        },
    );

    fire(&mut sim);

    let owner = sim.map().player(0).unwrap();
    assert!(owner.state.velocity.z > 584.7, "{:?}", owner.state.velocity);
    assert!((owner.state.velocity.length() - 585.0).abs() < 0.2);
    assert_eq!(owner.state.stats.knockback, 0);
    assert_eq!(owner.state.stats.stun, 0);
}

#[test]
fn rocket_splash_emits_legacy_damage_and_stun() {
    let mut sim = sim(false, WeaponId::RocketLauncher);
    let mut victim = sim.map().player(1).unwrap().clone();
    victim.state.origin.x = 58.0;
    sim.map_mut().set_player_preserving_teleport(1, victim);
    sim.push_input(
        0,
        WalkCommand {
            view_angles: qf_math::ViewAngles::new(-89.0, 0.0, 0.0),
            ..Default::default()
        },
    );

    fire(&mut sim);

    let damage = sim
        .drain_events()
        .iter()
        .find_map(|event| match event {
            SimEvent::Weapon(WeaponEvent::Damage {
                victim: 1,
                weapon: WeaponId::RocketLauncher,
                amount,
                ..
            }) => Some(*amount),
            _ => None,
        })
        .unwrap();
    assert!((damage - 65.715).abs() < 0.1, "{damage}");
    assert_eq!(sim.map().player(1).unwrap().state.stats.stun, 870);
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
    assert!((owner.state.velocity.x + 339.902).abs() < 0.2);
    assert!((owner.state.velocity.z + 8.158).abs() < 0.2);
}

#[test]
fn grounded_low_projectile_knockback_pushes_upward() {
    let mut sim = sim(false, WeaponId::RocketLauncher);
    let (velocity, hit_height) = rocket_impact(&mut sim, &Floor, -8.8);

    assert!((0.0..=16.0).contains(&hit_height), "{hit_height}");
    assert!(velocity.x > 100.0 && velocity.x < 220.0, "{velocity:?}");
    assert!(velocity.z > 400.0, "{velocity:?}");
    assert!((velocity.length() - 500.0).abs() < 0.1, "{velocity:?}");
}

#[test]
fn airborne_low_projectile_knockback_keeps_projectile_direction() {
    let mut sim = sim(false, WeaponId::RocketLauncher);
    let mut victim = sim.map().player(1).unwrap().clone();
    victim.state.origin.z = 124.0;
    victim.state.velocity = Vec3::ZERO;
    victim.state.flags &= !PMF_ON_GROUND;
    victim.ground_entity = None;
    sim.map_mut().set_player_preserving_teleport(1, victim);

    let (velocity, hit_height) = rocket_impact(&mut sim, &Floor, 7.2);
    assert!((0.0..=16.0).contains(&hit_height), "{hit_height}");
    let victim = sim.map().player(1).unwrap();
    assert!(victim.state.origin.z + victim.state.mins.z > 18.0);
    assert!(velocity.x > 490.0, "{velocity:?}");
    assert!(velocity.z < 0.0, "{velocity:?}");
}

#[test]
fn near_ground_low_projectile_knockback_pushes_upward() {
    let mut sim = sim(false, WeaponId::RocketLauncher);
    let mut victim = sim.map().player(1).unwrap().clone();
    victim.state.origin.z = 50.0;
    victim.state.flags &= !PMF_ON_GROUND;
    victim.ground_entity = None;
    sim.map_mut().set_player_preserving_teleport(1, victim);

    let (velocity, hit_height) = rocket_impact(&mut sim, &Floor, -6.5);
    let victim = sim.map().player(1).unwrap();
    let feet = victim.state.origin.z + victim.state.mins.z;
    assert!((0.0..=16.0).contains(&hit_height), "{hit_height}");
    assert!(feet > 0.0 && feet < 18.0, "{feet}");
    assert!(velocity.x < 300.0 && velocity.z > 200.0, "{velocity:?}");
}

#[test]
fn submerged_low_projectile_knockback_keeps_projectile_direction() {
    let mut sim = sim(false, WeaponId::RocketLauncher);
    let (velocity, hit_height) = rocket_impact(&mut sim, &WaterFloor, -8.8);

    assert!((0.0..=16.0).contains(&hit_height), "{hit_height}");
    assert!(sim.map().last_outcome(1).unwrap().result.water_level > 1);
    assert!(velocity.x > 490.0, "{velocity:?}");
    assert!(velocity.z < 0.0, "{velocity:?}");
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
