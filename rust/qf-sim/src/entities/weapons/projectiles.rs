use bevy_ecs::prelude::*;
use qf_math::Vec3;

use crate::combat::firing::{
    CombatTarget, Hit, PROJECTILE_PRESTEP, ProjectileStepOutcome, SplashEffect, SplashTarget,
    TargetBounds, WeaponEvent, intersects_splash, knockback_delta, scaled_knockback, splash_effect,
    splash_knockback_geometry, splash_visibility, step_projectile_with_impact,
};
use crate::combat::weapons::WeaponId;
use crate::movement::player::TICK_DURATION;
use crate::movement::pmove::{MASK_DEADSOLID, MASK_PLAYERSOLID, PmoveWorld, STEP_SIZE};

use super::super::components::{
    CombatPolicy, Knockback, Level, Outbox, Slot, StunReaction, WeaponReaction,
};
use super::super::movers::MoverPoseCache;
use super::super::players::Walker;
use super::super::replication::{NetDespawnLog, NetDirty, NetEntity, NetKey, NetScope};
use super::super::schedule::Borrowed;
use super::fire::{collision_world, fill_target_bounds, target_active, target_of};
use super::{
    ActiveShotCount, HasPendingKnockback, PendingShots, Shot, ShotAssets, ShotQuery, TargetQuery,
};

const MAX_STUN_TIME_MS: i32 = 2000;

fn team_of(targets: &TargetQuery<'_, '_>, target: CombatTarget) -> Option<crate::combat::Team> {
    let CombatTarget::Player(slot) = target;
    targets
        .iter()
        .find_map(|(_, _, candidate, _, _, _, team, _, _, _)| {
            (usize::from(candidate.0) == slot).then_some(team.0)
        })
}

fn is_team_damage(
    team_based: bool,
    owner_team: Option<crate::combat::Team>,
    victim_team: Option<crate::combat::Team>,
) -> bool {
    team_based
        && owner_team.is_some()
        && victim_team.is_some()
        && owner_team == victim_team
        && owner_team.is_some_and(|team| team.is_playing())
}

fn soft_direct_hit(weapon: WeaponId) -> bool {
    matches!(
        weapon,
        WeaponId::Machinegun | WeaponId::Lasergun | WeaponId::Plasmagun
    )
}

fn direct_stun_is_clamped(weapon: WeaponId) -> bool {
    matches!(weapon, WeaponId::Machinegun | WeaponId::Lasergun)
}

fn hard_knockback_timer(knockback: f32) -> Option<i32> {
    if knockback < 1.0 {
        return None;
    }
    let knockback = knockback as i32;
    Some(knockback.saturating_mul(3).clamp(100, 250))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_instant_hit(
    targets: &mut TargetQuery<'_, '_>,
    target_order: &[(u8, Entity)],
    world: &dyn crate::movement::pmove::PmoveWorld,
    owner: usize,
    weapon: WeaponId,
    direction: Vec3,
    start: Vec3,
    hit: &Hit,
    policy: CombatPolicy,
    pending_knockback: &mut HasPendingKnockback,
    events: &mut Vec<WeaponEvent>,
) {
    let def = weapon.def();
    let base_knockback = if weapon == WeaponId::Electrobolt {
        let distance = (hit.point - start).length_fast();
        let fraction = ((distance - PROJECTILE_PRESTEP)
            / (def.timeout as f32 - PROJECTILE_PRESTEP))
            .clamp(0.0, 1.0);
        def.knockback - (def.knockback - def.splash_min_knockback.min(def.knockback)) * fraction
    } else {
        def.knockback
    };
    let knockback = scaled_knockback(base_knockback, policy.knockback.global());
    match hit.victim {
        Some(target @ CombatTarget::Player(victim)) => {
            if !target_active(target_order, targets, target) {
                return;
            }
            let Some(entity) = target_of(target_order, target) else {
                return;
            };
            let owner_team = team_of(targets, CombatTarget::Player(owner));
            let victim_team = team_of(targets, target);
            let team_damage = is_team_damage(policy.team_based, owner_team, victim_team);
            if let Ok((_, _, _, _, _, _, _, impulse, mut reaction, _)) = targets.get_mut(entity) {
                if knockback > 0.0
                    && let Some(mut impulse) = impulse
                {
                    impulse.0 = knockback_delta(impulse.0, direction, knockback);
                    pending_knockback.0 = true;
                }
                if victim != owner
                    && !soft_direct_hit(weapon)
                    && let Some(timer) = hard_knockback_timer(knockback)
                {
                    reaction.knockback_timer = Some(timer);
                    pending_knockback.0 = true;
                }
                if victim != owner && !team_damage && def.stun > 0.0 {
                    let stun = def.stun as i32;
                    if stun > 0 {
                        reaction
                            .stun_actions
                            .push(if direct_stun_is_clamped(weapon) {
                                StunReaction::Clamp(stun)
                            } else {
                                StunReaction::Accumulate(stun)
                            });
                        pending_knockback.0 = true;
                    }
                }
            }
            events.push(WeaponEvent::Damage {
                victim,
                attacker: owner,
                weapon,
                amount: def.damage,
            });
            events.push(WeaponEvent::Impact {
                weapon,
                origin: hit.point,
                normal: hit.normal,
                victim: Some(victim),
            });
        }
        None => {
            if weapon == WeaponId::Instagun {
                instagun_world_splash_on_targets(
                    targets,
                    target_order,
                    world,
                    owner,
                    hit,
                    policy,
                    pending_knockback,
                );
            }
            events.push(WeaponEvent::Impact {
                weapon,
                origin: hit.point,
                normal: hit.normal,
                victim: None,
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn splash_hits(
    targets: &TargetQuery<'_, '_>,
    target_order: &[(u8, Entity)],
    world: &dyn PmoveWorld,
    weapon: WeaponId,
    owner: usize,
    center: Vec3,
    normal: Option<Vec3>,
    skip: Option<CombatTarget>,
    self_knockback_scale: f32,
) -> Vec<(u8, Entity, SplashEffect)> {
    let candidates: Vec<_> = target_order
        .iter()
        .filter_map(|&(slot, entity)| {
            let target = CombatTarget::Player(usize::from(slot));
            if skip == Some(target) {
                return None;
            }
            let (_, hitbox, _, health, alive, damageable, _, _, _, _) = targets.get(entity).ok()?;
            if !alive.0 || !damageable.0 || health.0 <= 0.0 {
                return None;
            }
            Some((
                slot,
                entity,
                SplashTarget {
                    bounds: qf_math::Bounds::at(hitbox.origin, hitbox.mins, hitbox.maxs),
                    origin: hitbox.origin,
                },
            ))
        })
        .collect();
    let geometry: Vec<_> = candidates.iter().map(|(_, _, target)| *target).collect();
    let visibility =
        splash_visibility(world, center, normal, weapon.def().splash_radius, &geometry);
    candidates
        .into_iter()
        .zip(visibility)
        .filter_map(|((slot, entity, target), visible)| {
            visible
                .then(|| {
                    splash_effect(
                        target.bounds,
                        weapon,
                        owner,
                        center,
                        CombatTarget::Player(usize::from(slot)),
                        self_knockback_scale,
                    )
                })
                .flatten()
                .map(|effect| (slot, entity, effect))
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) fn splash_on_targets(
    targets: &mut TargetQuery<'_, '_>,
    target_order: &[(u8, Entity)],
    world: &dyn crate::movement::pmove::PmoveWorld,
    weapon: WeaponId,
    owner: usize,
    center: Vec3,
    normal: Option<Vec3>,
    skip: Option<CombatTarget>,
    policy: CombatPolicy,
    pending_knockback: &mut HasPendingKnockback,
    events: &mut Vec<WeaponEvent>,
) {
    if weapon.def().splash_radius <= 0.0 {
        return;
    }
    let owner_team = team_of(targets, CombatTarget::Player(owner));
    for (slot, entity, effect) in splash_hits(
        targets,
        target_order,
        world,
        weapon,
        owner,
        center,
        normal,
        skip,
        policy.knockback.self_knockback(),
    ) {
        let target = CombatTarget::Player(usize::from(slot));
        let CombatTarget::Player(victim) = target;
        let victim_team = team_of(targets, target);
        let team_damage = is_team_damage(policy.team_based, owner_team, victim_team);
        let knockback_value = scaled_knockback(effect.knockback, policy.knockback.global());
        if let Ok((_, _, _, _, _, _, _, knockback, mut reaction, _)) = targets.get_mut(entity) {
            if knockback_value > 0.0
                && let Some(mut knockback) = knockback
            {
                knockback.0 = knockback_delta(knockback.0, effect.push_direction, knockback_value);
                pending_knockback.0 = true;
            }
            if victim != owner
                && let Some(timer) = hard_knockback_timer(knockback_value)
            {
                reaction.knockback_timer = Some(timer);
                pending_knockback.0 = true;
            }
            if victim != owner && !team_damage {
                let stun = effect.stun as i32;
                if stun > 0 {
                    reaction.stun_actions.push(StunReaction::Accumulate(stun));
                    pending_knockback.0 = true;
                }
            }
        }
        if effect.damage > 0.0 {
            events.push(WeaponEvent::Damage {
                victim,
                attacker: owner,
                weapon,
                amount: effect.damage,
            });
        }
    }
}

pub(super) fn instagun_world_splash_on_targets(
    targets: &mut TargetQuery<'_, '_>,
    target_order: &[(u8, Entity)],
    world: &dyn crate::movement::pmove::PmoveWorld,
    owner: usize,
    hit: &Hit,
    policy: CombatPolicy,
    pending_knockback: &mut HasPendingKnockback,
) {
    let weapon = WeaponId::Instagun;
    for (slot, entity, effect) in splash_hits(
        targets,
        target_order,
        world,
        weapon,
        owner,
        hit.point,
        Some(hit.normal),
        None,
        policy.knockback.self_knockback(),
    ) {
        let target = CombatTarget::Player(usize::from(slot));
        let CombatTarget::Player(victim) = target;
        let knockback_value = scaled_knockback(effect.knockback, policy.knockback.global());
        if let Ok((_, _, _, _, _, _, _, knockback, mut reaction, _)) = targets.get_mut(entity) {
            if knockback_value > 0.0
                && let Some(mut knockback) = knockback
            {
                knockback.0 = knockback_delta(knockback.0, effect.push_direction, knockback_value);
                pending_knockback.0 = true;
            }
            if victim != owner
                && let Some(timer) = hard_knockback_timer(knockback_value)
            {
                reaction.knockback_timer = Some(timer);
                pending_knockback.0 = true;
            }
        }
    }
}

fn projectile_hit_direction(
    targets: &TargetQuery<'_, '_>,
    target_order: &[(u8, Entity)],
    world: &dyn PmoveWorld,
    weapon: WeaponId,
    hit: &Hit,
    direction: Vec3,
) -> Vec3 {
    let Some(target) = hit.victim else {
        return direction;
    };
    let Some(entity) = target_of(target_order, target) else {
        return direction;
    };
    let Ok((_, hitbox, _, _, _, _, _, _, _, last_tick)) = targets.get(entity) else {
        return direction;
    };
    if hit.point.z > hitbox.origin.z + hitbox.mins.z + 16.0 {
        return direction;
    }

    let movement = last_tick.and_then(|tick| tick.0.as_ref());
    if movement.is_some_and(|tick| tick.result.water_level > 1) {
        return direction;
    }
    let on_ground = movement.is_some_and(|tick| tick.result.ground_entity.is_some());
    let near_ground = if on_ground {
        true
    } else {
        let trace = world.trace(
            hitbox.origin,
            hitbox.mins,
            hitbox.maxs,
            hitbox.origin - Vec3::Z * STEP_SIZE,
            MASK_DEADSOLID,
        );
        (trace.fraction < 1.0 || trace.start_solid) && trace.plane_normal.z >= 0.7
    };
    if near_ground {
        let bounds = qf_math::Bounds::at(hitbox.origin, hitbox.mins, hitbox.maxs);
        splash_knockback_geometry(bounds, hit.point, weapon.def().splash_radius).1
    } else {
        direction
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_shockwave_corona(
    targets: &mut TargetQuery<'_, '_>,
    target_order: &[(u8, Entity)],
    world: &dyn PmoveWorld,
    projectile: &crate::combat::Projectile,
    policy: CombatPolicy,
    dt_ms: u32,
    pending_knockback: &mut HasPendingKnockback,
    events: &mut Vec<WeaponEvent>,
) {
    if projectile.weapon != WeaponId::Shockwave {
        return;
    }
    let def = projectile.weapon.def();
    let activation_ms = (1000.0 * def.splash_radius / def.speed) as u32 + 64;
    if projectile.age_ms < activation_ms {
        return;
    }

    let frame_seconds = dt_ms as f32 * 0.001;
    let dps = def.damage * projectile.velocity.length_fast() / (2.0 * def.splash_radius);
    let damage = 2.0 * dps * frame_seconds;
    let stun = (def.stun * frame_seconds) as i32;
    let knockback = scaled_knockback(
        8.0 * def.knockback * frame_seconds,
        policy.knockback.global(),
    );
    let owner_team = team_of(targets, CombatTarget::Player(projectile.owner));
    for &(slot, entity) in target_order {
        let Ok((_, hitbox, _, health, alive, damageable, team, _, _, _)) = targets.get(entity)
        else {
            continue;
        };
        if !alive.0 || !damageable.0 || health.0 <= 0.0 {
            continue;
        }
        let bounds = qf_math::Bounds::at(hitbox.origin, hitbox.mins, hitbox.maxs);
        if !intersects_splash(bounds, projectile.origin, def.splash_radius) {
            continue;
        }
        let trace = world.trace(
            projectile.origin,
            Vec3::ZERO,
            Vec3::ZERO,
            hitbox.origin,
            MASK_PLAYERSOLID,
        );
        if trace.start_solid
            || !bounds
                .intersect_segment(projectile.origin, hitbox.origin)
                .is_some_and(|fraction| fraction < trace.fraction)
        {
            continue;
        }
        let direction = (hitbox.origin - projectile.origin).normalized_or(Vec3::ZERO);
        let team_damage = is_team_damage(policy.team_based, owner_team, Some(team.0));
        let victim = usize::from(slot);
        if let Ok((_, _, _, _, _, _, _, impulse, mut reaction, _)) = targets.get_mut(entity) {
            if knockback > 0.0
                && let Some(mut impulse) = impulse
            {
                impulse.0 = knockback_delta(impulse.0, direction, knockback);
                pending_knockback.0 = true;
            }
            if victim != projectile.owner
                && let Some(timer) = hard_knockback_timer(knockback)
            {
                reaction.knockback_timer = Some(timer);
                pending_knockback.0 = true;
            }
            if victim != projectile.owner && !team_damage && stun > 0 {
                reaction.stun_actions.push(StunReaction::Accumulate(stun));
                pending_knockback.0 = true;
            }
        }
        if damage > 0.0 {
            events.push(WeaponEvent::Damage {
                victim,
                attacker: projectile.owner,
                weapon: projectile.weapon,
                amount: damage,
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn detonate_on_targets(
    targets: &mut TargetQuery<'_, '_>,
    target_order: &[(u8, Entity)],
    world: &dyn crate::movement::pmove::PmoveWorld,
    weapon: WeaponId,
    owner: usize,
    point: Vec3,
    normal: Vec3,
    direction: Vec3,
    victim: Option<CombatTarget>,
    impact: bool,
    policy: CombatPolicy,
    pending_knockback: &mut HasPendingKnockback,
    events: &mut Vec<WeaponEvent>,
) {
    let hit = Hit {
        fraction: 1.0,
        point,
        normal,
        victim,
    };
    let push_direction =
        projectile_hit_direction(targets, target_order, world, weapon, &hit, direction);
    apply_instant_hit(
        targets,
        target_order,
        world,
        owner,
        weapon,
        push_direction,
        point,
        &hit,
        policy,
        pending_knockback,
        events,
    );
    splash_on_targets(
        targets,
        target_order,
        world,
        weapon,
        owner,
        point,
        (impact && weapon != WeaponId::GrenadeLauncher).then_some(normal),
        victim,
        policy,
        pending_knockback,
        events,
    );
}

#[allow(clippy::too_many_arguments)]
pub(in crate::entities) fn step_projectiles(
    borrowed: Res<Borrowed>,
    movers: Res<MoverPoseCache>,
    combat_policy: Res<CombatPolicy>,
    mut pending_shots: ResMut<PendingShots>,
    mut active_shots: ResMut<ActiveShotCount>,
    mut pending_knockback: ResMut<HasPendingKnockback>,
    mut outbox: ResMut<Outbox>,
    mut shot_order: Local<Vec<(u32, Entity)>>,
    mut target_order: Local<Vec<(u8, Entity)>>,
    mut active: Local<Vec<TargetBounds>>,
    mut commands: Commands,
    mut despawns: ResMut<NetDespawnLog>,
    level: Res<Level>,
    mut shots: ShotQuery,
    mut targets: TargetQuery,
) {
    if shots.is_empty() && pending_shots.0.is_empty() {
        return;
    }
    profiling::scope!("qf-sim::schedule::projectiles");
    target_order.clear();
    target_order.extend(targets.iter().filter_map(
        |(entity, _, slot, health, alive, damageable, _, _, _, _)| {
            if !alive.0 || !damageable.0 || health.0 <= 0.0 {
                return None;
            }
            Some((slot.0, entity))
        },
    ));
    target_order.sort_unstable_by_key(|&(slot, _)| slot);
    shot_order.clear();
    shot_order.extend(shots.iter().map(|(entity, shot)| (shot.0.id, entity)));
    shot_order.sort_unstable_by_key(|&(id, _)| id);
    let mut despawned = 0;
    let mut spawned = 0;
    let spatial = collision_world(&borrowed, &movers);
    let dt_ms = TICK_DURATION.as_millis() as u32;
    for &(_, entity) in shot_order.iter() {
        {
            let Ok((_, shot)) = shots.get(entity) else {
                continue;
            };
            apply_shockwave_corona(
                &mut targets,
                &target_order,
                &spatial,
                &shot.0,
                *combat_policy,
                dt_ms,
                &mut pending_knockback,
                &mut outbox.weapons,
            );
        }
        let (outcome, impact) = {
            let Ok((_, mut shot)) = shots.get_mut(entity) else {
                continue;
            };
            fill_target_bounds(&mut active, &target_order, &mut targets);
            step_projectile_with_impact(&mut shot.0, &active, &spatial, dt_ms)
        };
        if let ProjectileStepOutcome::Detonate {
            point,
            normal,
            direction,
            victim,
        } = outcome
        {
            let Ok((_, shot)) = shots.get(entity) else {
                continue;
            };
            detonate_on_targets(
                &mut targets,
                &target_order,
                &spatial,
                shot.0.weapon,
                shot.0.owner,
                point,
                normal,
                direction,
                victim,
                impact,
                *combat_policy,
                &mut pending_knockback,
                &mut outbox.weapons,
            );
            despawns
                .0
                .push((level.tick as u32, NetKey::Projectile(shot.0.id)));
            commands.entity(entity).despawn();
            despawned += 1;
        }
    }
    pending_shots
        .0
        .sort_unstable_by_key(|projectile| projectile.id);
    for mut projectile in pending_shots.0.drain(..) {
        fill_target_bounds(&mut active, &target_order, &mut targets);
        let (outcome, impact) =
            step_projectile_with_impact(&mut projectile, &active, &spatial, dt_ms);
        match outcome {
            ProjectileStepOutcome::Alive => {
                let assets = ShotAssets::for_weapon(projectile.weapon)
                    .expect("projectile weapon has no asset metadata");
                let id = projectile.id;
                commands.spawn((
                    Shot(projectile),
                    assets,
                    NetEntity {
                        key: NetKey::Projectile(id),
                        scope: NetScope::Global,
                    },
                    NetDirty::default(),
                ));
                spawned += 1;
            }
            ProjectileStepOutcome::Detonate {
                point,
                normal,
                direction,
                victim,
            } => detonate_on_targets(
                &mut targets,
                &target_order,
                &spatial,
                projectile.weapon,
                projectile.owner,
                point,
                normal,
                direction,
                victim,
                impact,
                *combat_policy,
                &mut pending_knockback,
                &mut outbox.weapons,
            ),
        }
    }
    active_shots.0 = shot_order.len() - despawned + spawned;
}

pub(in crate::entities) fn apply_knockback(
    mut pending_knockback: ResMut<HasPendingKnockback>,
    mut players: Query<(&mut Walker, &mut Knockback, &mut WeaponReaction), With<Slot>>,
) {
    pending_knockback.0 = false;
    if !players.iter().any(|(_, knockback, reaction)| {
        knockback.0 != Vec3::ZERO
            || reaction.knockback_timer.is_some()
            || !reaction.stun_actions.is_empty()
    }) {
        return;
    }
    profiling::scope!("qf-sim::schedule::knockback");
    for (mut walker, mut knockback, mut reaction) in &mut players {
        if knockback.0 != Vec3::ZERO {
            walker.0.state.velocity += knockback.0;
            knockback.0 = Vec3::ZERO;
        }
        if let Some(timer) = reaction.knockback_timer {
            walker.0.state.stats.knockback = timer;
            reaction.knockback_timer = None;
        }
        for action in reaction.stun_actions.drain(..) {
            let next = match action {
                StunReaction::Clamp(stun) => {
                    if walker.0.state.stats.stun < stun {
                        stun
                    } else {
                        walker.0.state.stats.stun
                    }
                }
                StunReaction::Accumulate(stun) => walker.0.state.stats.stun.saturating_add(stun),
            };
            walker.0.state.stats.stun = next.clamp(0, MAX_STUN_TIME_MS);
        }
    }
}
