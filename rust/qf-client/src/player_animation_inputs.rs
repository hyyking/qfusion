//! Pure Qfusion player-animation input and event classification.
//!
//! Collision and water classification stay with the caller. This module only
//! consumes the resulting standing/crouch/air/swim facts and the presentation pose.

use qf_content::player_animation::PlayerAnimation;
use qf_math::Vec3;
use qf_sim::combat::{WeaponId, WeaponState};
use qf_sim::movement::directions::DIRECTIONS;
use qf_sim::movement::pmove::{PmEvent, PredictedEvent};

const MOVEMENT_DIRECTION_EPSILON: f32 = 0.3;
const WALK_SPEED_EPSILON: f32 = 5.0;
const RUN_SPEED_EPSILON: f32 = 220.0;

/// Caller-derived collision and water facts plus the presented movement pose.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlayerAnimationInputs {
    pub velocity: Vec3,
    pub yaw: f32,
    pub crouching: bool,
    pub airborne: bool,
    pub swimming: bool,
    pub weapon: Option<WeaponId>,
}

impl Default for PlayerAnimationInputs {
    fn default() -> Self {
        Self {
            velocity: Vec3::ZERO,
            yaw: 0.0,
            crouching: false,
            airborne: false,
            swimming: false,
            weapon: None,
        }
    }
}

/// Legacy player-model body part.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlayerAnimationPart {
    Lower,
    Upper,
}

/// Actor animation event carried with the authoritative server tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PlayerAnimationEventKind {
    Pmove(PredictedEvent),
    WeaponFired(WeaponId),
    Pain,
    WeaponSwitch {
        previous: Option<WeaponId>,
        held: Option<WeaponId>,
        phase: Option<WeaponState>,
    },
    Teleport {
        sequence: u8,
    },
}

/// Compatibility name for callers that prefer "timed event kind".
pub type TimedAnimationEventKind = PlayerAnimationEventKind;

/// One privacy-filtered actor event aligned to an authoritative server tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TimedAnimationEvent {
    pub actor: usize,
    pub server_tick: u32,
    pub kind: PlayerAnimationEventKind,
}

fn forward_and_right(yaw_degrees: f32) -> (Vec3, Vec3) {
    let radians = yaw_degrees.to_radians();
    let sin = radians.sin();
    let cos = radians.cos();
    (
        Vec3::new(cos, sin, 0.0),
        // GS_UpdateBaseAnims/AngleVectors has right = -Y at yaw zero.
        Vec3::new(sin, -cos, 0.0),
    )
}

fn held_weapon_upper_animation(weapon: Option<WeaponId>) -> PlayerAnimation {
    match weapon {
        None | Some(WeaponId::Gunblade) => PlayerAnimation::TorsoHoldBlade,
        Some(WeaponId::Lasergun) => PlayerAnimation::TorsoHoldPistol,
        Some(WeaponId::Riotgun) | Some(WeaponId::Plasmagun) => {
            PlayerAnimation::TorsoHoldLightweapon
        }
        Some(WeaponId::GrenadeLauncher) | Some(WeaponId::RocketLauncher) => {
            PlayerAnimation::TorsoHoldHeavyweapon
        }
        Some(WeaponId::Electrobolt) => PlayerAnimation::TorsoHoldAimweapon,
        // Legacy GS_SetBaseAnimUpper's default also covers machinegun,
        // shockwave, and instagun with the light weapon stance.
        Some(WeaponId::Machinegun | WeaponId::Shockwave | WeaponId::Instagun) => {
            PlayerAnimation::TorsoHoldLightweapon
        }
    }
}

/// Pure lower/upper Qfusion base-animation classifier.
///
/// `airborne` and `swimming` are caller-derived from collision data. This function
/// performs no world traces and applies swim, crouch, and air precedence in that order.
pub fn classify_player_animation(
    inputs: PlayerAnimationInputs,
) -> (PlayerAnimation, PlayerAnimation) {
    let horizontal = Vec3::new(inputs.velocity.x, inputs.velocity.y, 0.0);
    let speed = horizontal.length();
    let movedir = if speed > WALK_SPEED_EPSILON {
        horizontal / speed
    } else {
        Vec3::ZERO
    };
    let (forward, right) = forward_and_right(inputs.yaw);

    let front = speed > WALK_SPEED_EPSILON && movedir.dot(forward) > MOVEMENT_DIRECTION_EPSILON;
    let back = speed > WALK_SPEED_EPSILON && -movedir.dot(forward) > MOVEMENT_DIRECTION_EPSILON;
    let rightward = speed > WALK_SPEED_EPSILON && movedir.dot(right) > MOVEMENT_DIRECTION_EPSILON;
    let leftward = speed > WALK_SPEED_EPSILON && -movedir.dot(right) > MOVEMENT_DIRECTION_EPSILON;

    let lower = if inputs.swimming {
        if front {
            PlayerAnimation::LegsSwimForward
        } else {
            PlayerAnimation::LegsSwimNeutral
        }
    } else if inputs.crouching {
        if speed > WALK_SPEED_EPSILON {
            PlayerAnimation::LegsCrouchWalk
        } else {
            PlayerAnimation::LegsCrouchIdle
        }
    } else if inputs.airborne {
        PlayerAnimation::LegsJumpNeutral
    } else if speed > RUN_SPEED_EPSILON {
        if front {
            PlayerAnimation::LegsRunForward
        } else if back {
            PlayerAnimation::LegsRunBack
        } else if rightward {
            PlayerAnimation::LegsRunRight
        } else if leftward {
            PlayerAnimation::LegsRunLeft
        } else {
            // Legacy run/inertia fallback is the walk-forward leg animation.
            PlayerAnimation::LegsWalkForward
        }
    } else if speed > WALK_SPEED_EPSILON {
        if front {
            PlayerAnimation::LegsWalkForward
        } else if back {
            PlayerAnimation::LegsWalkBack
        } else if rightward {
            PlayerAnimation::LegsWalkRight
        } else if leftward {
            PlayerAnimation::LegsWalkLeft
        } else {
            PlayerAnimation::LegsWalkForward
        }
    } else {
        PlayerAnimation::LegsStandIdle
    };

    let upper = if inputs.swimming {
        PlayerAnimation::TorsoSwim
    } else {
        held_weapon_upper_animation(inputs.weapon)
    };

    (lower, upper)
}

fn shot_torso_animation(weapon: WeaponId) -> PlayerAnimation {
    match weapon {
        // The Rust simulator implements strong legacy mode only; gunblade
        // strong-shot stance is therefore the pistol animation.
        WeaponId::Gunblade => PlayerAnimation::TorsoShootPistol,
        WeaponId::Lasergun => PlayerAnimation::TorsoShootPistol,
        WeaponId::Riotgun | WeaponId::Plasmagun => PlayerAnimation::TorsoShootLightweapon,
        WeaponId::GrenadeLauncher | WeaponId::RocketLauncher => {
            PlayerAnimation::TorsoShootHeavyweapon
        }
        WeaponId::Electrobolt => PlayerAnimation::TorsoShootAimweapon,
        // Legacy fire-event default/light stance for machinegun, shockwave,
        // and instagun.
        WeaponId::Machinegun | WeaponId::Shockwave | WeaponId::Instagun => {
            PlayerAnimation::TorsoShootLightweapon
        }
    }
}

/// Dash event mapping used by `CG_Event_Dash`.
pub fn classify_dash_animation(parameter: i32) -> Option<(PlayerAnimationPart, PlayerAnimation)> {
    let animation = match parameter {
        0 => PlayerAnimation::LegsDash,
        1 => PlayerAnimation::LegsDashLeft,
        2 => PlayerAnimation::LegsDashRight,
        3 => PlayerAnimation::LegsDashBack,
        _ => return None,
    };
    Some((PlayerAnimationPart::Lower, animation))
}

/// Wall-jump event mapping that uses the legacy `AngleVectors` yaw convention.
pub fn classify_walljump_animation(normal: Vec3, yaw: f32) -> PlayerAnimation {
    let (forward, right) = forward_and_right(yaw);
    if normal.dot(right) > MOVEMENT_DIRECTION_EPSILON {
        PlayerAnimation::LegsWalljumpRight
    } else if -normal.dot(right) > MOVEMENT_DIRECTION_EPSILON {
        PlayerAnimation::LegsWalljumpLeft
    } else if -normal.dot(forward) > MOVEMENT_DIRECTION_EPSILON {
        PlayerAnimation::LegsWalljumpBack
    } else {
        PlayerAnimation::LegsWalljump
    }
}

fn decoded_direction(parameter: i32) -> Option<Vec3> {
    if parameter < 0 || parameter as usize >= DIRECTIONS.len() {
        return None;
    }
    let [x, y, z] = DIRECTIONS[parameter as usize];
    Some(Vec3::new(x, y, z))
}

/// Jump-leg selection for an actor pose. `jumped_left` records the legacy
/// alternating-leg state and avoids synthesizing a leg choice from a snapshot.
pub fn classify_jump_animation(velocity: Vec3, yaw: f32, jumped_left: bool) -> PlayerAnimation {
    let horizontal = Vec3::new(velocity.x, velocity.y, 0.0);
    if horizontal.length() < 100.0 {
        return PlayerAnimation::LegsJumpNeutral;
    }
    let movedir = horizontal.normalized_or(Vec3::ZERO);
    let (forward, _) = forward_and_right(yaw);
    if movedir.dot(forward) > 0.25 {
        if jumped_left {
            PlayerAnimation::LegsJumpLeg1
        } else {
            PlayerAnimation::LegsJumpLeg2
        }
    } else {
        PlayerAnimation::LegsJumpNeutral
    }
}

/// Maps an actor event to one legacy lower/upper animation without collision work.
pub fn classify_actor_animation_event(
    kind: &PlayerAnimationEventKind,
) -> Option<(PlayerAnimationPart, PlayerAnimation)> {
    match kind {
        PlayerAnimationEventKind::Pmove(event) => match event.event {
            PmEvent::Dash => classify_dash_animation(event.parameter),
            PmEvent::WallJump | PmEvent::WallJumpFailed => {
                Some((PlayerAnimationPart::Lower, PlayerAnimation::LegsWalljump))
            }
            PmEvent::DoubleJump => None,
            PmEvent::Jump => Some((PlayerAnimationPart::Lower, PlayerAnimation::LegsJumpNeutral)),
            PmEvent::JumpPad => {
                Some((PlayerAnimationPart::Lower, PlayerAnimation::LegsJumpNeutral))
            }
            PmEvent::Fall if event.parameter > 10 => {
                Some((PlayerAnimationPart::Upper, PlayerAnimation::TorsoPain3))
            }
            PmEvent::Fall => None,
        },
        PlayerAnimationEventKind::WeaponFired(weapon) => {
            Some((PlayerAnimationPart::Upper, shot_torso_animation(*weapon)))
        }
        PlayerAnimationEventKind::Pain => {
            Some((PlayerAnimationPart::Upper, PlayerAnimation::TorsoPain2))
        }
        PlayerAnimationEventKind::WeaponSwitch { held, phase, .. } => {
            let animation = match phase {
                Some(WeaponState::SwitchingDown) => PlayerAnimation::TorsoWeaponSwitchout,
                Some(WeaponState::SwitchingUp) => PlayerAnimation::TorsoWeaponSwitchin,
                Some(WeaponState::Ready) | Some(WeaponState::Firing) | None => {
                    if held.is_some() {
                        PlayerAnimation::TorsoWeaponSwitchin
                    } else {
                        PlayerAnimation::TorsoWeaponSwitchout
                    }
                }
                Some(WeaponState::Reloading) => PlayerAnimation::TorsoWeaponSwitchout,
            };
            Some((PlayerAnimationPart::Upper, animation))
        }
        PlayerAnimationEventKind::Teleport { .. } => None,
    }
}

/// Pose-aware actor event mapping; wall jumps decode the legacy normal table
/// and use the caller-supplied yaw plus the legacy AngleVectors right vector.
pub fn classify_actor_animation_event_for_pose(
    kind: &PlayerAnimationEventKind,
    yaw: f32,
) -> Option<(PlayerAnimationPart, PlayerAnimation)> {
    match kind {
        PlayerAnimationEventKind::Pmove(event)
            if matches!(event.event, PmEvent::WallJump | PmEvent::WallJumpFailed) =>
        {
            let animation = decoded_direction(event.parameter)
                .map(|normal| classify_walljump_animation(normal, yaw))
                .unwrap_or(PlayerAnimation::LegsWalljump);
            Some((PlayerAnimationPart::Lower, animation))
        }
        _ => classify_actor_animation_event(kind),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn animation_inputs(
        velocity: Vec3,
        yaw: f32,
        crouching: bool,
        airborne: bool,
        swimming: bool,
        weapon: Option<WeaponId>,
    ) -> PlayerAnimationInputs {
        PlayerAnimationInputs {
            velocity,
            yaw,
            crouching,
            airborne,
            swimming,
            weapon,
        }
    }

    #[test]
    fn animation_base_run_directions_use_anglevectors_right_convention() {
        let (lower, _) = classify_player_animation(animation_inputs(
            Vec3::new(0.0, 100.0, 0.0),
            0.0,
            false,
            false,
            false,
            Some(WeaponId::Machinegun),
        ));
        assert_eq!(lower, PlayerAnimation::LegsWalkLeft);

        let (lower, _) = classify_player_animation(animation_inputs(
            Vec3::new(0.0, -100.0, 0.0),
            0.0,
            false,
            false,
            false,
            Some(WeaponId::Machinegun),
        ));
        assert_eq!(lower, PlayerAnimation::LegsWalkRight);
    }

    #[test]
    fn animation_base_precedence_and_weapon_stance() {
        let (lower, upper) = classify_player_animation(animation_inputs(
            Vec3::new(300.0, 0.0, 0.0),
            0.0,
            true,
            true,
            true,
            Some(WeaponId::Electrobolt),
        ));
        assert_eq!(lower, PlayerAnimation::LegsSwimForward);
        assert_eq!(upper, PlayerAnimation::TorsoSwim);

        let (lower, upper) = classify_player_animation(animation_inputs(
            Vec3::new(300.0, 0.0, 0.0),
            0.0,
            true,
            true,
            false,
            Some(WeaponId::Lasergun),
        ));
        assert_eq!(lower, PlayerAnimation::LegsCrouchWalk);
        assert_eq!(upper, PlayerAnimation::TorsoHoldPistol);
    }

    #[test]
    fn animation_event_mapping_uses_strong_gunblade_and_source_events() {
        assert_eq!(
            classify_actor_animation_event(&PlayerAnimationEventKind::WeaponFired(
                WeaponId::Gunblade
            )),
            Some((
                PlayerAnimationPart::Upper,
                PlayerAnimation::TorsoShootPistol
            ))
        );
        assert_eq!(
            classify_actor_animation_event(&PlayerAnimationEventKind::WeaponSwitch {
                previous: Some(WeaponId::Gunblade),
                held: Some(WeaponId::RocketLauncher),
                phase: Some(WeaponState::SwitchingUp),
            }),
            Some((
                PlayerAnimationPart::Upper,
                PlayerAnimation::TorsoWeaponSwitchin
            ))
        );
        assert_eq!(
            classify_actor_animation_event(&PlayerAnimationEventKind::Pain),
            Some((PlayerAnimationPart::Upper, PlayerAnimation::TorsoPain2))
        );
        assert_eq!(
            classify_dash_animation(2),
            Some((PlayerAnimationPart::Lower, PlayerAnimation::LegsDashRight))
        );
    }

    #[test]
    fn animation_walljump_uses_anglevectors_right() {
        let right_normal = Vec3::new(0.0, -1.0, 0.0);
        assert_eq!(
            classify_walljump_animation(right_normal, 0.0),
            PlayerAnimation::LegsWalljumpRight
        );
        let back_normal = Vec3::new(-1.0, 0.0, 0.0);
        assert_eq!(
            classify_walljump_animation(back_normal, 0.0),
            PlayerAnimation::LegsWalljumpBack
        );
    }
}
