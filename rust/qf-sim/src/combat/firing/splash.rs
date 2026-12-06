//! Stateless splash, radial damage, and knockback kernels.
//!
//! Splash evaluation uses game-unit distances, the Pmove world for line-of-
//! sight, and immutable [`crate::combat::weapons::WeaponDef`] values.  It emits no damage event and
//! mutates no player; callers apply returned damage and knockback.

use qf_math::{Bounds, Vec3};

use super::types::{CombatTarget, KNOCKBACK_PUSH, KnockbackScales, PLAYER_MINS};
use crate::combat::weapons::WeaponId;
use crate::movement::pmove::{CONTENTS_SOLID, PmoveWorld};

const SPLASH_VERTICAL_BIAS: f32 = 0.65;

#[derive(Clone, Copy, Debug)]
pub(crate) struct SplashTarget {
    pub bounds: Bounds,
    pub origin: Vec3,
}

/// Damage and push direction produced for one splash target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SplashEffect {
    /// Damage amount after distance falloff and self-damage ratio.
    pub damage: f32,
    /// Knockback magnitude after distance falloff and any self-knockback scaling.
    pub knockback: f32,
    /// Stun duration after distance falloff, in milliseconds.
    pub stun: f32,
    /// Direction toward the vertically biased target center, or zero outside the capsule radius.
    pub push_direction: Vec3,
}

/// Adds a legacy knockback impulse to an existing impulse.
///
/// Knockback is truncated to integer units and converted with [`KNOCKBACK_PUSH`].
/// Values below one and zero directions do not change the current impulse.
pub fn knockback_delta(current_impulse: Vec3, direction: Vec3, knockback: f32) -> Vec3 {
    if knockback >= 1.0 {
        let knockback = knockback as i32;
        current_impulse + direction.normalized_or(Vec3::ZERO) * (knockback as f32 * KNOCKBACK_PUSH)
    } else {
        current_impulse
    }
}

pub(crate) fn scaled_knockback(knockback: f32, scale: f32) -> f32 {
    let knockback = knockback as i32;
    ((knockback as f32 * scale) as i32) as f32
}

fn splash_geometry(bounds: Bounds, center: Vec3, radius: f32) -> (f32, Vec3) {
    let size = bounds.size();
    let inner_radius = (size.x + size.y) * 0.25;
    if radius <= 0.0 || inner_radius >= radius {
        return (0.0, Vec3::ZERO);
    }

    let target_center = bounds.center();
    let min_z = bounds.mins.z + inner_radius;
    let max_z = bounds.maxs.z - inner_radius;
    let capsule_z = if min_z >= max_z {
        min_z
    } else {
        center.z.clamp(min_z, max_z)
    };
    let capsule_center = Vec3::new(target_center.x, target_center.y, capsule_z);
    let distance = (capsule_center - center).length();
    if distance >= radius {
        return (0.0, Vec3::ZERO);
    }

    let fraction = ((radius - distance) / (radius - inner_radius)).clamp(0.0, 1.0);
    let mut push_target = target_center;
    push_target.z += SPLASH_VERTICAL_BIAS * (bounds.maxs.z - target_center.z);
    (fraction, (push_target - center).normalized_or(Vec3::ZERO))
}

pub(crate) fn splash_knockback_geometry(bounds: Bounds, center: Vec3, radius: f32) -> (f32, Vec3) {
    let (fraction, direction) = splash_geometry(bounds, center, radius);
    (fraction * fraction, direction)
}

pub(crate) fn intersects_splash(bounds: Bounds, center: Vec3, radius: f32) -> bool {
    let bounds = bounds.expanded_scalar(1.0);
    let nearest = Vec3::from_fn(|axis| center[axis].clamp(bounds.mins[axis], bounds.maxs[axis]));
    (nearest - center).length_squared() <= radius * radius
}

fn coarse_splash_visible(
    world: &dyn PmoveWorld,
    center: Vec3,
    normal: Option<Vec3>,
    target: SplashTarget,
) -> bool {
    let start = center + normal.unwrap_or(Vec3::ZERO) * 9.0;
    for (y, z) in [
        (0.0, 0.0),
        (15.0, 15.0),
        (15.0, -15.0),
        (-15.0, 15.0),
        (-15.0, -15.0),
    ] {
        let end = target.origin + Vec3::new(0.0, y, z);
        let trace = world.trace(start, Vec3::ZERO, Vec3::ZERO, end, CONTENTS_SOLID);
        if trace.fraction >= 31.0 / 32.0
            || target
                .bounds
                .intersect_segment(start, end)
                .is_some_and(|fraction| fraction < trace.fraction)
        {
            return true;
        }
    }
    false
}

pub(crate) fn splash_visibility(
    world: &dyn PmoveWorld,
    center: Vec3,
    normal: Option<Vec3>,
    radius: f32,
    targets: &[SplashTarget],
) -> Vec<bool> {
    let mut visible = vec![false; targets.len()];
    if radius <= 0.0 {
        return visible;
    }

    let mut pending = Vec::new();
    for (index, &target) in targets.iter().enumerate() {
        if !intersects_splash(target.bounds, center, radius) {
            continue;
        }
        if coarse_splash_visible(world, center, normal, target) {
            visible[index] = true;
        } else {
            pending.push(index);
        }
    }
    if pending.is_empty() {
        return visible;
    }

    let steps: usize = if radius >= 48.0 { 11 } else { 5 };
    let mid = steps / 2;
    let step = 2.0 * radius / steps as f32;
    let mut visited = vec![false; steps * steps * steps];
    let mut queue = Vec::with_capacity(steps * steps * steps);
    let index_of = |coord: [usize; 3]| (coord[0] * steps + coord[1]) * steps + coord[2];
    let first = [mid, mid, mid];
    visited[index_of(first)] = true;
    queue.push((first, center));
    let mut head = 0;
    let mut remaining = pending.len();

    while head < queue.len() {
        let (coord, point) = queue[head];
        head += 1;
        for &index in &pending {
            if !visible[index] && targets[index].bounds.expanded_scalar(1.0).contains(point) {
                visible[index] = true;
                remaining -= 1;
            }
        }
        if remaining == 0 {
            break;
        }
        for axis in 0..3 {
            for sign in [-1, 1] {
                let next_index = coord[axis] as i32 + sign;
                if next_index < 0 || next_index >= steps as i32 {
                    continue;
                }
                let mut next_coord = coord;
                next_coord[axis] = next_index as usize;
                let index = index_of(next_coord);
                if visited[index] {
                    continue;
                }
                let mut next_point = point;
                next_point[axis] += sign as f32 * step;
                if (next_point - center).length_squared() >= radius * radius {
                    continue;
                }
                let trace_start = if coord == first {
                    center + normal.unwrap_or(Vec3::ZERO) * 9.0
                } else {
                    point
                };
                let trace = world.trace(
                    trace_start,
                    Vec3::ZERO,
                    Vec3::ZERO,
                    next_point,
                    CONTENTS_SOLID,
                );
                if trace.fraction == 1.0 && !trace.start_solid {
                    visited[index] = true;
                    queue.push((next_coord, next_point));
                }
            }
        }
    }
    visible
}

/// Evaluates a weapon splash against one player target snapshot.
///
/// `bounds` are the target's standing or caller-selected collision bounds and
/// `center` is the explosion origin.  `skip` excludes a direct victim,
/// `owner` identifies possible self damage, and `world` supplies visibility
/// and wave-propagation traces. Player bounds use the standard standing or
/// crouched minimum height to recover the player origin for visibility traces.
///
/// Damage and stun use legacy capsule-based square-root falloff; knockback uses
/// squared falloff and the default weapon-jump self multiplier.
#[allow(clippy::too_many_arguments)]
pub fn eval_splash_target(
    bounds: Bounds,
    world: &dyn PmoveWorld,
    weapon: WeaponId,
    owner: usize,
    center: Vec3,
    target: CombatTarget,
    skip: Option<CombatTarget>,
) -> Option<SplashEffect> {
    if skip == Some(target) {
        return None;
    }
    let target_center = bounds.center();
    let origin = Vec3::new(
        target_center.x,
        target_center.y,
        bounds.mins.z - PLAYER_MINS.z,
    );
    if !splash_visibility(
        world,
        center,
        None,
        weapon.def().splash_radius,
        &[SplashTarget { bounds, origin }],
    )[0]
    {
        return None;
    }
    splash_effect(
        bounds,
        weapon,
        owner,
        center,
        target,
        KnockbackScales::default().self_knockback(),
    )
}

pub(crate) fn splash_effect(
    bounds: Bounds,
    weapon: WeaponId,
    owner: usize,
    center: Vec3,
    target: CombatTarget,
    self_knockback_scale: f32,
) -> Option<SplashEffect> {
    let def = weapon.def();
    if def.splash_radius <= 0.0 || !intersects_splash(bounds, center, def.splash_radius) {
        return None;
    }
    let (fraction, push_direction) = splash_geometry(bounds, center, def.splash_radius);
    let damage_fraction = fraction.sqrt();
    let min_damage = def.splash_min_damage.min(def.damage);
    let mut damage = (min_damage + (def.damage - min_damage) * damage_fraction).max(0.0);
    let min_knockback = if weapon == WeaponId::Instagun {
        1.0
    } else {
        def.splash_min_knockback.min(def.knockback)
    };
    let kick_fraction = fraction * fraction;
    let mut knockback = (min_knockback + (def.knockback - min_knockback) * kick_fraction).max(0.0);
    let min_stun = def.stun.min(1.0);
    let stun = if def.stun > 0.0 {
        (min_stun + (def.stun - min_stun) * damage_fraction)
            .max(0.0)
            .min(def.stun)
    } else {
        0.0
    };
    if target == CombatTarget::Player(owner)
        && matches!(
            weapon,
            WeaponId::Gunblade
                | WeaponId::GrenadeLauncher
                | WeaponId::RocketLauncher
                | WeaponId::Plasmagun
        )
    {
        damage *= def.self_damage_ratio;
        knockback *= self_knockback_scale;
    }
    if knockback < 1.0 {
        knockback = 0.0;
    }
    Some(SplashEffect {
        damage,
        knockback,
        stun,
        push_direction,
    })
}

/// Evaluates a simple finite-radius damage amount for one player origin.
///
/// Returns `None` for negative/non-finite radius or damage, a target at or
/// beyond `radius`, or geometry blocking the origin-to-player trace.  With
/// `falloff == true`, damage is `damage * (1 - distance/radius)`; otherwise
/// the full damage value is returned if positive and inside the radius.
pub fn eval_radius_damage_player(
    origin: Vec3,
    player_origin: Vec3,
    radius: f64,
    damage: f64,
    falloff: bool,
    world: &dyn PmoveWorld,
) -> Option<f64> {
    if !radius.is_finite() || radius <= 0.0 || !damage.is_finite() || damage <= 0.0 {
        return None;
    }
    if world
        .trace(
            origin,
            Vec3::ZERO,
            Vec3::ZERO,
            player_origin,
            CONTENTS_SOLID,
        )
        .fraction
        < 1.0
    {
        return None;
    }
    let distance = f64::from((player_origin - origin).length());
    if distance >= radius {
        return None;
    }
    let amount = if falloff {
        damage * (1.0 - distance / radius)
    } else {
        damage
    };
    (amount > 0.0).then_some(amount)
}
