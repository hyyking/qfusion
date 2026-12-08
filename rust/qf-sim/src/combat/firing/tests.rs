use super::*;
use crate::combat::inventory::{Inventory, WeaponState};
use crate::combat::weapons::WeaponId;
use crate::movement::pmove::PmTrace;
use crate::movement::pmove::{PLAYER_CROUCH_MAXS, PLAYER_CROUCH_MINS, PmoveWorld};
use qf_math::{Bounds, Vec3};
use std::cell::Cell;

use WeaponId::*;

struct Wall;

impl PmoveWorld for Wall {
    fn trace(&self, start: Vec3, mins: Vec3, maxs: Vec3, end: Vec3, _: u32) -> PmTrace {
        let blocked = start[0] < 1000.0
            && end[0] >= 1000.0
            && (start[1] + maxs[1] >= 0.0 || end[1] + mins[1] >= 0.0);
        if blocked {
            let fraction = (1000.0 - start[0]) / (end[0] - start[0]);
            let mut trace = PmTrace::miss(end);
            trace.fraction = fraction;
            trace.end_position = start.lerp(end, fraction);
            trace.plane_normal = -Vec3::X;
            return trace;
        }
        PmTrace::miss(end)
    }

    fn point_contents(&self, _: Vec3) -> u32 {
        0
    }
}

struct PartialWall {
    half_width: f32,
    traces: Cell<usize>,
}

impl PmoveWorld for PartialWall {
    fn trace(&self, start: Vec3, _: Vec3, _: Vec3, end: Vec3, _: u32) -> PmTrace {
        self.traces.set(self.traces.get() + 1);
        if (start.x < 0.0 && end.x >= 0.0) || (start.x > 0.0 && end.x <= 0.0) {
            let fraction = -start.x / (end.x - start.x);
            if start.lerp(end, fraction).y.abs() <= self.half_width {
                let mut trace = PmTrace::miss(end);
                trace.fraction = fraction;
                trace.end_position = start.lerp(end, fraction);
                trace.plane_normal = if start.x < 0.0 { -Vec3::X } else { Vec3::X };
                return trace;
            }
        }
        PmTrace::miss(end)
    }

    fn point_contents(&self, _: Vec3) -> u32 {
        0
    }
}

struct SurfaceWall;

impl PmoveWorld for SurfaceWall {
    fn trace(&self, start: Vec3, _: Vec3, _: Vec3, end: Vec3, _: u32) -> PmTrace {
        let wall = Bounds::new(Vec3::new(0.0, -15.0, -1000.0), Vec3::new(2.0, 15.0, 1000.0));
        let mut trace = PmTrace::miss(end);
        if wall.contains(start) {
            trace.fraction = 0.0;
            trace.start_solid = true;
        } else if let Some(fraction) = wall.intersect_segment(start, end)
            && fraction < 1.0
        {
            trace.fraction = fraction;
            trace.end_position = start.lerp(end, fraction);
        }
        trace
    }

    fn point_contents(&self, _: Vec3) -> u32 {
        0
    }
}

#[derive(Default)]
struct RecordingWorld {
    mins: Cell<Vec3>,
    maxs: Cell<Vec3>,
    start: Cell<Vec3>,
}

impl PmoveWorld for RecordingWorld {
    fn trace(&self, start: Vec3, mins: Vec3, maxs: Vec3, end: Vec3, _: u32) -> PmTrace {
        self.mins.set(mins);
        self.maxs.set(maxs);
        self.start.set(start);
        PmTrace::miss(end)
    }

    fn point_contents(&self, _: Vec3) -> u32 {
        0
    }
}

fn target(identity: CombatTarget, origin: Vec3) -> TargetBounds {
    TargetBounds {
        target: identity,
        bounds: Bounds::at(origin, PLAYER_MINS, PLAYER_MAXS),
    }
}

fn ready(weapon: WeaponId, ammo: u32) -> Inventory {
    let mut inventory = Inventory::default();
    inventory.give_weapon(weapon, ammo);
    for _ in 0..10 {
        inventory.tick(8);
    }
    inventory
}

#[test]
fn muzzle_uses_current_view_height() {
    assert_eq!(
        muzzle(Vec3::new(10.0, 20.0, 30.0), 12.0),
        Vec3::new(10.0, 20.0, 42.0)
    );
}

#[test]
fn penetrating_sweep_hits_player_targets_in_input_order() {
    let targets = [
        target(CombatTarget::Player(2), Vec3::new(500.0, 0.0, 0.0)),
        target(CombatTarget::Player(9), Vec3::new(300.0, 0.0, 0.0)),
    ];
    let (_, hits) = sweep_penetrating_targets(
        &targets,
        &Wall,
        CombatTarget::Player(0),
        Vec3::ZERO,
        Vec3::new(900.0, 0.0, 0.0),
        0.0,
    );
    assert_eq!(hits[0].victim, Some(CombatTarget::Player(9)));
    assert_eq!(hits[1].victim, Some(CombatTarget::Player(2)));
}

#[test]
fn lasergun_trace_uses_half_unit_bounds() {
    let world = RecordingWorld::default();
    sweep_penetrating_targets(
        &[],
        &world,
        CombatTarget::Player(0),
        Vec3::ZERO,
        Vec3::X,
        LASERGUN_TRACE_EXTENT,
    );
    assert_eq!(world.mins.get(), Vec3::splat(-LASERGUN_TRACE_EXTENT));
    assert_eq!(world.maxs.get(), Vec3::splat(LASERGUN_TRACE_EXTENT));
}

#[test]
fn crouched_bounds_can_miss_a_standing_height_ray() {
    let target = TargetBounds {
        target: CombatTarget::Player(1),
        bounds: Bounds::at(
            Vec3::new(300.0, 0.0, 0.0),
            PLAYER_CROUCH_MINS,
            PLAYER_CROUCH_MAXS,
        ),
    };
    let hit = sweep_targets(
        &[target],
        &Wall,
        CombatTarget::Player(0),
        Vec3::new(0.0, 0.0, 22.0),
        Vec3::new(9001.0, 0.0, 22.0),
    );
    assert_eq!(hit.victim, None);
}

#[test]
fn advance_weapon_consumes_selection_and_spends_ammo() {
    let mut inventory = ready(RocketLauncher, 5);
    let mut input = PlayerInput {
        fire: true,
        ..Default::default()
    };
    assert_eq!(
        advance_shooter_weapon(&mut inventory, &mut input, 8),
        Some(RocketLauncher)
    );
    assert_eq!(inventory.ammo(RocketLauncher), 4);
    assert!(input.fire);

    let mut input = PlayerInput {
        select: Some(Machinegun),
        ..Default::default()
    };
    inventory.give_weapon(Machinegun, 20);
    assert_eq!(advance_shooter_weapon(&mut inventory, &mut input, 8), None);
    assert_eq!(input.select, None);
    assert_eq!(inventory.target(), Some(Machinegun));
}

#[test]
fn fast_weapon_swaps_do_not_bypass_per_weapon_refire() {
    let mut inventory = ready(RocketLauncher, 3);
    inventory.give_weapon(Machinegun, 20);
    let mut input = PlayerInput {
        fire: true,
        ..Default::default()
    };
    assert_eq!(
        advance_shooter_weapon(&mut inventory, &mut input, 8),
        Some(RocketLauncher)
    );

    input = PlayerInput {
        select: Some(Machinegun),
        ..Default::default()
    };
    for _ in 0..15 {
        assert_eq!(advance_shooter_weapon(&mut inventory, &mut input, 8), None);
    }
    assert_eq!(inventory.selected(), Some(Machinegun));
    input = PlayerInput {
        fire: true,
        ..Default::default()
    };
    assert_eq!(
        advance_shooter_weapon(&mut inventory, &mut input, 8),
        Some(Machinegun)
    );

    input = PlayerInput {
        select: Some(RocketLauncher),
        ..Default::default()
    };
    for _ in 0..15 {
        assert_eq!(advance_shooter_weapon(&mut inventory, &mut input, 8), None);
    }
    assert_eq!(inventory.selected(), Some(RocketLauncher));
    assert_eq!(inventory.state(), WeaponState::Firing);
    assert!(!inventory.can_fire());
    input = PlayerInput {
        fire: true,
        ..Default::default()
    };
    assert_eq!(advance_shooter_weapon(&mut inventory, &mut input, 8), None);
    assert_eq!(inventory.ammo(RocketLauncher), 2);

    input = PlayerInput::default();
    for _ in 0..100 {
        if inventory.can_fire() {
            break;
        }
        advance_shooter_weapon(&mut inventory, &mut input, 8);
    }
    assert!(inventory.can_fire());
    input.fire = true;
    assert_eq!(
        advance_shooter_weapon(&mut inventory, &mut input, 8),
        Some(RocketLauncher)
    );
}

#[test]
fn empty_weapon_switches_to_best_available() {
    let mut inventory = ready(RocketLauncher, 0);
    inventory.give_weapon(Machinegun, 50);
    let mut input = PlayerInput {
        fire: true,
        ..Default::default()
    };
    assert_eq!(advance_shooter_weapon(&mut inventory, &mut input, 8), None);
    assert_eq!(inventory.target(), Some(Machinegun));
}

#[test]
fn projectile_prestep_length_is_exact() {
    let forward = Vec3::X;
    let start = Vec3::ZERO;
    let spawn = start + forward * PROJECTILE_PRESTEP;
    assert_eq!(spawn, Vec3::new(72.0, 0.0, 0.0));
}

#[test]
fn grenade_bounces_with_half_restitution() {
    let mut projectile = Projectile {
        id: 1,
        owner: 0,
        weapon: GrenadeLauncher,
        origin: Vec3::new(999.0, 0.0, 22.0),
        velocity: Vec3::new(1000.0, 0.0, 0.0),
        age_ms: 0,
    };
    assert_eq!(
        step_projectile(&mut projectile, &[], &Wall, 8),
        ProjectileStepOutcome::Alive
    );
    assert_eq!(projectile.origin, Vec3::new(999.5, 0.0, 21.993599));
    assert_eq!(projectile.velocity[0], -500.0);
}

#[test]
fn projectile_timeout_and_direct_hits_detonate() {
    let mut timed = Projectile {
        id: 1,
        owner: 0,
        weapon: GrenadeLauncher,
        origin: Vec3::ZERO,
        velocity: Vec3::ZERO,
        age_ms: 1242,
    };
    let (timeout, impact, _) = step_projectile_with_entity(&mut timed, &[], &Wall, 8);
    assert!(!impact);
    assert!(matches!(
        timeout,
        ProjectileStepOutcome::Detonate { victim: None, .. }
    ));

    let mut direct = Projectile {
        id: 2,
        owner: 0,
        weapon: RocketLauncher,
        origin: Vec3::ZERO,
        velocity: Vec3::X * 100.0,
        age_ms: 0,
    };
    let hit = TargetBounds {
        target: CombatTarget::Player(7),
        bounds: Bounds::at(
            Vec3::new(0.4, 0.0, 0.0),
            Vec3::splat(-0.5),
            Vec3::splat(0.5),
        ),
    };
    let (collision, impact, _) = step_projectile_with_entity(&mut direct, &[hit], &Wall, 8);
    assert!(impact);
    assert!(matches!(
        collision,
        ProjectileStepOutcome::Detonate {
            victim: Some(CombatTarget::Player(7)),
            ..
        }
    ));
}

#[test]
fn splash_preserves_distance_falloff_los_self_ratio_and_knockback() {
    let bounds = Bounds::at(Vec3::new(60.0, 0.0, 0.0), PLAYER_MINS, PLAYER_MAXS);
    let effect = eval_splash_target(
        bounds,
        &Wall,
        RocketLauncher,
        0,
        Vec3::new(-30.0, 0.0, 0.0),
        CombatTarget::Player(0),
        None,
    )
    .unwrap();
    assert!(effect.damage > 0.0 && effect.damage < RocketLauncher.def().damage);
    assert!((effect.knockback - 42.387).abs() < 0.001);
    let expected_stun = 1.0 + (RocketLauncher.def().stun - 1.0) * (10.0_f32 / 84.0).sqrt();
    assert!((effect.stun - expected_stun).abs() < 0.01);
    assert!((effect.damage - 37.602_62).abs() < 0.001);
    assert!(effect.push_direction.x > 0.0);
    assert_eq!(
        knockback_delta(Vec3::ZERO, Vec3::X, 1000.0),
        Vec3::X * 5000.0
    );

    let player_origin = Vec3::new(25.0, 0.0, 0.0);
    assert_eq!(
        eval_radius_damage_player(Vec3::ZERO, player_origin, 100.0, 80.0, true, &Wall),
        Some(60.0)
    );
}

#[test]
fn legacy_splash_damage_and_stun_use_capsule_falloff_and_minima() {
    let bounds = Bounds::at(Vec3::ZERO, PLAYER_MINS, PLAYER_MAXS);
    for (center, expected_damage, expected_stun) in [
        (Vec3::ZERO, 90.0, 1250.0),
        (Vec3::new(58.0, 0.0, 0.0), 66.568_54, 884.176_4),
        (Vec3::new(100.0, 0.0, 0.0), 10.0, 1.0),
        (Vec3::new(117.0, 0.0, 0.0), 10.0, 1.0),
    ] {
        let effect = eval_splash_target(
            bounds,
            &Wall,
            RocketLauncher,
            0,
            center,
            CombatTarget::Player(1),
            None,
        )
        .unwrap();
        assert!(
            (effect.damage - expected_damage).abs() < 0.001,
            "{center:?}"
        );
        assert!((effect.stun - expected_stun).abs() < 0.001, "{center:?}");
    }

    assert_eq!(
        eval_splash_target(
            bounds,
            &Wall,
            RocketLauncher,
            0,
            Vec3::new(117.01, 0.0, 0.0),
            CombatTarget::Player(1),
            None,
        ),
        None
    );

    let effect = |target| {
        eval_splash_target(
            bounds,
            &Wall,
            Plasmagun,
            0,
            Vec3::new(30.0, 0.0, 0.0),
            CombatTarget::Player(target),
            None,
        )
        .unwrap()
    };
    assert!((effect(0).damage - effect(1).damage * 0.5).abs() < 0.001);
}

#[test]
fn splash_visibility_checks_offsets_and_propagates_around_obstacles() {
    let bounds = Bounds::at(Vec3::new(35.0, 0.0, 0.0), PLAYER_MINS, PLAYER_MAXS);
    let evaluate = |world: &PartialWall| {
        eval_splash_target(
            bounds,
            world,
            RocketLauncher,
            0,
            Vec3::new(-35.0, 0.0, 0.0),
            CombatTarget::Player(1),
            None,
        )
    };

    let side_visible = PartialWall {
        half_width: 5.0,
        traces: Cell::new(0),
    };
    assert!(evaluate(&side_visible).is_some());
    assert!(side_visible.traces.get() <= 5);

    let around_corner = PartialWall {
        half_width: 15.0,
        traces: Cell::new(0),
    };
    assert!(evaluate(&around_corner).is_some());
    assert!(around_corner.traces.get() > 5);

    let targets: Vec<_> = [
        Vec3::new(35.0, 0.0, 0.0),
        Vec3::new(35.0, 2.0, 0.0),
        Vec3::new(-70.0, 0.0, 0.0),
        Vec3::new(200.0, 0.0, 0.0),
    ]
    .into_iter()
    .map(|origin| SplashTarget {
        bounds: Bounds::at(origin, PLAYER_MINS, PLAYER_MAXS),
        origin,
    })
    .collect();
    assert_eq!(
        splash_visibility(
            &around_corner,
            Vec3::new(-35.0, 0.0, 0.0),
            None,
            100.0,
            &targets,
        ),
        [true, true, true, false]
    );

    let sealed = PartialWall {
        half_width: 1000.0,
        traces: Cell::new(0),
    };
    assert_eq!(evaluate(&sealed), None);
}

#[test]
fn splash_visibility_offsets_impact_rays_and_propagates_from_surface() {
    let target = SplashTarget {
        bounds: Bounds::at(Vec3::new(70.0, 0.0, 0.0), PLAYER_MINS, PLAYER_MAXS),
        origin: Vec3::new(70.0, 0.0, 0.0),
    };
    let recording = RecordingWorld::default();
    assert_eq!(
        splash_visibility(&recording, Vec3::ZERO, Some(-Vec3::X), 100.0, &[target]),
        [true]
    );
    assert_eq!(recording.start.get(), -Vec3::X * 9.0);
    assert_eq!(
        splash_visibility(&SurfaceWall, Vec3::ZERO, Some(-Vec3::X), 100.0, &[target]),
        [true]
    );
}

#[test]
fn legacy_splash_knockback_matches_enemy_and_self_impulses() {
    let bounds = Bounds::at(Vec3::ZERO, PLAYER_MINS, PLAYER_MAXS);
    let center = Vec3::new(58.0, 0.0, 0.0);
    let enemy = eval_splash_target(
        bounds,
        &Wall,
        RocketLauncher,
        0,
        center,
        CombatTarget::Player(1),
        None,
    )
    .unwrap();
    let owner = eval_splash_target(
        bounds,
        &Wall,
        RocketLauncher,
        0,
        center,
        CombatTarget::Player(0),
        None,
    )
    .unwrap();

    assert!((enemy.knockback - 51.25).abs() < 0.001);
    assert!((owner.knockback - 60.475).abs() < 0.001);
    assert!((enemy.push_direction - Vec3::new(-0.895_659, 0.0, 0.444_741)).length() < 0.0001);
    assert!(
        (knockback_delta(Vec3::ZERO, enemy.push_direction, enemy.knockback)
            - Vec3::new(-228.393, 0.0, 113.409))
        .length()
            < 0.01
    );
    assert!(
        (knockback_delta(Vec3::ZERO, owner.push_direction, owner.knockback)
            - Vec3::new(-268.698, 0.0, 133.422))
        .length()
            < 0.01
    );
}

#[test]
fn legacy_splash_knockback_uses_crouched_bounds_and_capsule_edges() {
    let crouched = Bounds::at(Vec3::ZERO, PLAYER_CROUCH_MINS, PLAYER_CROUCH_MAXS);
    let effect = eval_splash_target(
        crouched,
        &Wall,
        RocketLauncher,
        0,
        Vec3::new(58.0, 0.0, 0.0),
        CombatTarget::Player(1),
        None,
    )
    .unwrap();
    assert!((effect.knockback - 51.25).abs() < 0.001);
    assert!((effect.push_direction - Vec3::new(-58.0, 0.0, 9.0).normalized()).length() < 0.0001);

    let standing = Bounds::at(Vec3::ZERO, PLAYER_MINS, PLAYER_MAXS);
    for center in [Vec3::new(100.0, 0.0, 0.0), Vec3::new(0.0, 0.0, 28.8)] {
        let effect = eval_splash_target(
            standing,
            &Wall,
            RocketLauncher,
            0,
            center,
            CombatTarget::Player(1),
            None,
        )
        .unwrap();
        assert_eq!(effect.push_direction, Vec3::ZERO);
        assert_eq!(
            knockback_delta(Vec3::ZERO, effect.push_direction, effect.knockback),
            Vec3::ZERO
        );
    }

    let instagun = eval_splash_target(
        standing,
        &Wall,
        Instagun,
        0,
        Vec3::new(79.0, 0.0, 0.0),
        CombatTarget::Player(0),
        None,
    )
    .unwrap();
    assert!((instagun.knockback - 1.022_949_2).abs() < 0.0001);
}

#[test]
fn legacy_splash_knockback_self_boost_applies_only_to_weapon_jump_projectiles() {
    let bounds = Bounds::at(Vec3::ZERO, PLAYER_MINS, PLAYER_MAXS);
    for (weapon, expected_scale) in [
        (Gunblade, 1.18),
        (GrenadeLauncher, 1.18),
        (RocketLauncher, 1.18),
        (Plasmagun, 1.18),
        (Shockwave, 1.0),
        (Instagun, 1.0),
    ] {
        let effect = |target| {
            eval_splash_target(
                bounds,
                &Wall,
                weapon,
                0,
                Vec3::new(20.0, 0.0, 0.0),
                CombatTarget::Player(target),
                None,
            )
            .unwrap()
        };
        assert!(
            (effect(0).knockback - effect(1).knockback * expected_scale).abs() < 0.001,
            "{weapon:?}"
        );
    }
}

#[test]
fn legacy_knockback_uses_integer_units_without_a_cap() {
    assert_eq!(
        knockback_delta(Vec3::ZERO, Vec3::X * 4.0, 51.99),
        Vec3::X * 255.0
    );
    assert_eq!(knockback_delta(Vec3::ZERO, Vec3::X, 0.99), Vec3::ZERO);
    assert_eq!(
        knockback_delta(Vec3::ZERO, Vec3::X, 250.0),
        Vec3::X * 1250.0
    );
}

#[test]
fn hitscan_stops_at_world_geometry_and_occludes_targets() {
    let hit = sweep_targets(
        &[target(CombatTarget::Player(9), Vec3::new(1100.0, 0.0, 0.0))],
        &Wall,
        CombatTarget::Player(0),
        Vec3::new(500.0, 0.0, 22.0),
        Vec3::new(1500.0, 0.0, 22.0),
    );
    assert_eq!(hit.victim, None);
    assert_eq!(hit.point.x, 1000.0);

    let before_wall = sweep_targets(
        &[target(CombatTarget::Player(8), Vec3::new(900.0, 0.0, 0.0))],
        &Wall,
        CombatTarget::Player(0),
        Vec3::new(500.0, 0.0, 22.0),
        Vec3::new(1500.0, 0.0, 22.0),
    );
    assert_eq!(before_wall.victim, Some(CombatTarget::Player(8)));
}

#[test]
fn refire_limits_rate_and_spends_exactly_one_shot() {
    let mut inventory = ready(Machinegun, 100);
    let mut input = PlayerInput {
        fire: true,
        ..Default::default()
    };
    let mut shots = 0;
    for _ in 0..125 {
        shots += usize::from(advance_shooter_weapon(&mut inventory, &mut input, 8).is_some());
    }
    assert!((17..=21).contains(&shots), "{shots}");
    assert_eq!(inventory.ammo(Machinegun), 100 - shots as u32);
}

#[test]
fn cycle_input_is_consumed_once() {
    let mut inventory = ready(RocketLauncher, 5);
    inventory.give_weapon(Plasmagun, 20);
    let mut input = PlayerInput {
        cycle: 1,
        ..Default::default()
    };
    assert_eq!(advance_shooter_weapon(&mut inventory, &mut input, 8), None);
    assert_eq!(input.cycle, 0);
    assert_eq!(inventory.target(), Some(Plasmagun));
}

#[test]
fn splash_can_skip_the_direct_victim_and_respects_los() {
    let bounds = Bounds::at(Vec3::new(1100.0, 0.0, 0.0), PLAYER_MINS, PLAYER_MAXS);
    assert_eq!(
        eval_splash_target(
            bounds,
            &Wall,
            RocketLauncher,
            0,
            Vec3::new(900.0, 0.0, 0.0),
            CombatTarget::Player(1),
            None,
        ),
        None
    );
    assert_eq!(
        eval_splash_target(
            bounds,
            &Wall,
            RocketLauncher,
            0,
            Vec3::new(1090.0, 0.0, 0.0),
            CombatTarget::Player(1),
            Some(CombatTarget::Player(1)),
        ),
        None
    );
}

#[test]
fn knockback_accumulates_without_a_per_hit_cap() {
    let first = knockback_delta(Vec3::ZERO, Vec3::X, 250.0);
    let second = knockback_delta(first, Vec3::X, 250.0);
    assert_eq!(first, Vec3::X * 1250.0);
    assert_eq!(second, Vec3::X * 2500.0);
}

#[test]
fn spread_draws_replay_in_rng_purpose_order() {
    let draw = || {
        let mut rng = crate::rng::Rng::substream(91, 13, RNG_PURPOSE_FIRE + 4);
        let phase = rng.below(256) as f32;
        (0..Riotgun.def().projectiles_per_shot)
            .map(|pellet| spread_offsets(Riotgun, pellet, Some(phase), &mut rng))
            .collect::<Vec<_>>()
    };
    assert_eq!(draw(), draw());
}

#[test]
fn non_grenade_direct_wall_impact_does_not_bounce() {
    let mut projectile = Projectile {
        id: 3,
        owner: 0,
        weapon: RocketLauncher,
        origin: Vec3::new(999.0, 0.0, 22.0),
        velocity: Vec3::new(1000.0, 0.0, 0.0),
        age_ms: 0,
    };
    assert!(matches!(
        step_projectile(&mut projectile, &[], &Wall, 8),
        ProjectileStepOutcome::Detonate {
            victim: None,
            normal,
            ..
        } if normal == -Vec3::X
    ));
}
