//! Legacy-compatible distance attenuation and stereo panning.
//!
//! [`crate::spatial::Listener`] describes the listening position and right-facing axis. [`crate::spatial::distance_gain`]
//! applies the legacy inverse-distance-clamped attenuation curve, while
//! [`crate::spatial::distance_and_pan`] computes Euclidean distance and signed side position.
//! [`crate::spatial::pan_gains`] converts that side value into left/right channel gains, and
//! [`crate::spatial::spatial_gains`] combines distance and pan for a world-positioned voice.
//! [`crate::spatial::RaycastWorld`] lets a client expose solid-world traces for
//! [`crate::spatial::estimate_room_reverb`], which estimates a local reverb send from nearby walls.
//!
//! The coordinate conventions match the QFusion/Quake coordinate system: yaw zero
//! faces `+x`, and the listener's right side is `-y` at that orientation. Distances
//! below [`crate::spatial::REF_DISTANCE`] receive full gain, distances above [`crate::spatial::MAX_DISTANCE`] use
//! the gain clamped at that maximum, and a rolloff of zero disables distance loss.
//!
//! # Device-free example
//!
//! ```
//! use qf_audio::spatial::{
//!     Listener, distance_gain, pan_gains, spatial_gains,
//! };
//! use qf_math::Vec3;
//!
//! let listener = Listener::from_yaw(Vec3::ZERO, 0.0);
//! let (left, right) = spatial_gains(
//!     &listener,
//!     Vec3::new(0.0, -750.0, 0.0),
//!     1.0,
//! );
//! assert!(left.abs() < 1e-6);
//! assert!((right - 1.0 / 3.0).abs() < 1e-6);
//! assert_eq!(distance_gain(250.0, 10.0), 1.0);
//! assert_eq!(pan_gains(0.0), (1.0, 1.0));
//! ```

use qf_math::Vec3;

/// Distance at and below which an inverse-distance source remains at full gain.
///
/// This is the OpenAL reference distance used by the legacy sound system
/// (`protocol.h`).
pub const REF_DISTANCE: f32 = 250.0;
/// Maximum distance considered by legacy inverse-distance attenuation.
///
/// Sources farther away are evaluated at this distance before the rolloff formula
/// is applied.
pub const MAX_DISTANCE: f32 = 8000.0;

const ROOM_TRACE_DISTANCE: f32 = 1024.0;
const ROOM_REVERB_MAX_SEND: f32 = 0.5;
const DIAGONAL: f32 = 0.577_350_26;
const ROOM_RAY_DIRECTIONS: [[f32; 3]; 14] = [
    [1.0, 0.0, 0.0],
    [-1.0, 0.0, 0.0],
    [0.0, 1.0, 0.0],
    [0.0, -1.0, 0.0],
    [0.0, 0.0, 1.0],
    [0.0, 0.0, -1.0],
    [DIAGONAL, DIAGONAL, DIAGONAL],
    [DIAGONAL, DIAGONAL, -DIAGONAL],
    [DIAGONAL, -DIAGONAL, DIAGONAL],
    [DIAGONAL, -DIAGONAL, -DIAGONAL],
    [-DIAGONAL, DIAGONAL, DIAGONAL],
    [-DIAGONAL, DIAGONAL, -DIAGONAL],
    [-DIAGONAL, -DIAGONAL, DIAGONAL],
    [-DIAGONAL, -DIAGONAL, -DIAGONAL],
];

/// Ray queries needed to estimate the local acoustic environment.
///
/// `cast_ray` returns the nearest solid hit distance in world units, or `None`
/// when the ray reaches `max_distance` without hitting. `direction` is unit
/// length, and implementations should not report hits beyond the supplied range.
pub trait RaycastWorld {
    /// Casts a ray from `origin` along `direction`, up to `max_distance`.
    fn cast_ray(&self, origin: Vec3, direction: Vec3, max_distance: f32) -> Option<f32>;
}

/// Raycast-derived reverb send for a local one-shot sound.
///
/// Profiles from [`estimate_room_reverb`] are dry in open space and increase as
/// more surrounding ray directions hit nearby solid geometry.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RoomReverb {
    send: f32,
}

impl RoomReverb {
    /// No reverb send.
    pub const DRY: Self = Self { send: 0.0 };

    /// Returns the fraction of the source signal sent to the reverb bus.
    pub fn send(self) -> f32 {
        self.send
    }

    /// Scales the room send by a user reverb amount in the `0.0..=1.0` range.
    pub fn scaled(self, amount: f32) -> Self {
        Self {
            send: self.send * amount.clamp(0.0, 1.0),
        }
    }
}

/// Estimates a small room reverb send by sampling the nearest solid geometry around `origin`.
///
/// Fourteen fixed rays cover the six cardinal directions and eight corners. Each
/// hit contributes in proportion to its proximity within a 1024-unit range, so
/// close walls increase the send while missed rays contribute no reverb. Invalid
/// origins and non-finite hit distances are ignored.
pub fn estimate_room_reverb<W: RaycastWorld + ?Sized>(world: &W, origin: Vec3) -> RoomReverb {
    if !origin
        .to_array()
        .iter()
        .all(|coordinate| coordinate.is_finite())
    {
        return RoomReverb::DRY;
    }

    let proximity = ROOM_RAY_DIRECTIONS
        .iter()
        .filter_map(|direction| {
            let direction = Vec3::new(direction[0], direction[1], direction[2]);
            world
                .cast_ray(origin, direction, ROOM_TRACE_DISTANCE)
                .filter(|distance| distance.is_finite() && *distance >= 0.0)
                .map(|distance| {
                    1.0 - distance.clamp(0.0, ROOM_TRACE_DISTANCE) / ROOM_TRACE_DISTANCE
                })
        })
        .sum::<f32>();
    let send = (proximity / ROOM_RAY_DIRECTIONS.len() as f32 * ROOM_REVERB_MAX_SEND)
        .clamp(0.0, ROOM_REVERB_MAX_SEND);
    RoomReverb { send }
}

/// Computes legacy clamped inverse-distance gain.
///
/// The input distance is clamped to [`REF_DISTANCE`] and [`MAX_DISTANCE`] first.
/// Positive rolloff is used by
///
/// ```text
/// 250 / (250 + rolloff * (distance - 250))
/// ```
///
/// A rolloff of zero or less gives unity gain at every distance. This is the
/// `AL_INVERSE_DISTANCE_CLAMPED` calculation performed by
/// `calcSoundGainForDistanceAndAttenuation` in the legacy implementation.
pub fn distance_gain(distance: f32, rolloff: f32) -> f32 {
    let distance = distance.clamp(REF_DISTANCE, MAX_DISTANCE);
    REF_DISTANCE / (REF_DISTANCE + rolloff.max(0.0) * (distance - REF_DISTANCE))
}

/// Listener state used to distance-attenuate and pan world sounds.
///
/// `origin` is the listener position and `right` is the direction vector toward
/// the listener's right ear. It is intended to be unit length; for finite yaw
/// [`Listener::from_yaw`] supplies such a vector. The default listener is at the
/// origin facing `+x`, so `right` is `-y`.
///
/// Use [`Listener::from_yaw`] for yaw-based setup. Direct construction is useful
/// when another system already has a precise right vector.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Listener {
    /// Listening position in the same world coordinate system as sound origins.
    pub origin: Vec3,
    /// Direction toward the listener's right ear, expected to be unit length.
    pub right: Vec3,
}

impl Default for Listener {
    fn default() -> Self {
        Self {
            origin: Vec3::ZERO,
            right: -Vec3::Y,
        }
    }
}

impl Listener {
    /// Builds a listener from an eye position and yaw in degrees.
    ///
    /// Quake axes are used: yaw zero looks along `+x`, and the right-hand side is
    /// `-y` at that orientation. Pitch and roll do not affect which side a source
    /// occupies and are intentionally ignored.
    ///
    /// # Example
    ///
    /// ```
    /// use qf_audio::spatial::Listener;
    /// use qf_math::Vec3;
    ///
    /// let listener = Listener::from_yaw(Vec3::ZERO, 90.0);
    /// assert!((listener.right.x - 1.0).abs() < 1e-6);
    /// assert!(listener.right.y.abs() < 1e-6);
    /// ```
    pub fn from_yaw(origin: Vec3, yaw_degrees: f32) -> Self {
        let (sin, cos) = yaw_degrees.to_radians().sin_cos();
        Self {
            origin,
            right: Vec3::new(sin, -cos, 0.0),
        }
    }
}

/// Returns the Euclidean distance and signed pan of `source` relative to `listener`.
///
/// The pan is `-1` for hard left, `0` for directly ahead or behind, and `+1` for
/// hard right. Behind/ahead separation is not represented; only the projection onto
/// the listener's right axis is used. Coincident sources and sources within `1e-3`
/// units return `(0.0, 0.0)`. Other pans are clamped to `[-1, 1]`.
pub fn distance_and_pan(listener: &Listener, source: Vec3) -> (f32, f32) {
    let d = source - listener.origin;
    let distance = d.length();
    if distance < 1e-3 {
        return (0.0, 0.0);
    }
    let side = d.dot(listener.right) / distance;
    (distance, side.clamp(-1.0, 1.0))
}

/// Converts a signed pan to cosine-shaped left/right gains.
///
/// The input is clamped to `[-1, 1]`. A centered pan keeps unity gain in both
/// channels. At positive pan, the right channel remains unity and the left channel
/// fades toward nearly zero; at negative pan, the left channel remains unity and
/// the right fades toward nearly zero. This makes a directly lateral source have
/// essentially no gain in the far ear; the two gains are not normalized to
/// constant total power.
pub fn pan_gains(pan: f32) -> (f32, f32) {
    let pan = pan.clamp(-1.0, 1.0);
    let quarter = std::f32::consts::FRAC_PI_2;
    let left = (pan.max(0.0) * quarter).cos();
    let right = ((-pan).max(0.0) * quarter).cos();
    (left, right)
}

/// Combines clamped distance attenuation and lateral panning for a world source.
///
/// The returned pair is `(left_gain, right_gain)` before a voice volume or mixer
/// master volume is applied. A rolloff less than or equal to zero leaves distance
/// gain at one in this pure function, but the lateral pan is still applied.
/// The mixer separately treats a world placement with non-positive rolloff as
/// fully local gain.
pub fn spatial_gains(listener: &Listener, source: Vec3, rolloff: f32) -> (f32, f32) {
    let (distance, pan) = distance_and_pan(listener, source);
    let gain = distance_gain(distance, rolloff);
    let (l, r) = pan_gains(pan);
    (l * gain, r * gain)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-5
    }

    #[test]
    fn full_gain_within_reference_distance() {
        assert!(close(distance_gain(0.0, 1.0), 1.0));
        assert!(close(distance_gain(REF_DISTANCE, 10.0), 1.0));
    }

    #[test]
    fn matches_legacy_inverse_distance_formula() {
        // 250 / (250 + 1 * (750 - 250)) = 1/3
        assert!(close(distance_gain(750.0, 1.0), 1.0 / 3.0));
        // 250 / (250 + 3 * 1000)
        assert!(close(distance_gain(1250.0, 3.0), 250.0 / 3250.0));
    }

    #[test]
    fn gain_is_clamped_at_max_distance_and_zero_rolloff_is_flat() {
        assert!(close(
            distance_gain(1.0e6, 2.0),
            distance_gain(MAX_DISTANCE, 2.0)
        ));
        assert!(close(distance_gain(5000.0, 0.0), 1.0));
    }

    #[test]
    fn higher_attenuation_is_quieter() {
        assert!(distance_gain(2000.0, 0.5) > distance_gain(2000.0, 2.5));
    }

    #[test]
    fn pan_follows_listener_orientation() {
        // Facing +x: +y is to the left, -y to the right.
        let facing_x = Listener::from_yaw(Vec3::ZERO, 0.0);
        assert!(close(
            distance_and_pan(&facing_x, Vec3::new(0.0, -100.0, 0.0)).1,
            1.0
        ));
        assert!(close(
            distance_and_pan(&facing_x, Vec3::new(0.0, 100.0, 0.0)).1,
            -1.0
        ));
        assert!(close(
            distance_and_pan(&facing_x, Vec3::new(100.0, 0.0, 0.0)).1,
            0.0
        ));
        // Turning 90 degrees left makes +x the right-hand side.
        let facing_y = Listener::from_yaw(Vec3::ZERO, 90.0);
        assert!(close(
            distance_and_pan(&facing_y, Vec3::new(100.0, 0.0, 0.0)).1,
            1.0
        ));
    }

    #[test]
    fn coincident_source_is_centered() {
        let l = Listener::default();
        assert_eq!(distance_and_pan(&l, Vec3::ZERO), (0.0, 0.0));
    }

    #[test]
    fn pan_gains_keep_center_and_silence_far_ear() {
        assert_eq!(pan_gains(0.0), (1.0, 1.0));
        let (l, r) = pan_gains(1.0);
        assert!(l < 1e-6 && close(r, 1.0));
        let (l, r) = pan_gains(-1.0);
        assert!(close(l, 1.0) && r < 1e-6);
        let (l, r) = pan_gains(0.5);
        assert!(l < r + 1e-6 && l > 0.0);
    }

    #[test]
    fn spatial_gains_combine_distance_and_pan() {
        let l = Listener::from_yaw(Vec3::ZERO, 0.0);
        let (gl, gr) = spatial_gains(&l, Vec3::new(0.0, -750.0, 0.0), 1.0);
        assert!(gl < 1e-6);
        assert!(close(gr, 1.0 / 3.0));
    }

    struct FixedRaycast(Option<f32>);

    impl RaycastWorld for FixedRaycast {
        fn cast_ray(&self, _origin: Vec3, _direction: Vec3, _max_distance: f32) -> Option<f32> {
            self.0
        }
    }

    #[test]
    fn room_reverb_increases_as_surrounding_walls_get_closer() {
        let open = estimate_room_reverb(&FixedRaycast(None), Vec3::ZERO);
        let far = estimate_room_reverb(&FixedRaycast(Some(900.0)), Vec3::ZERO);
        let near = estimate_room_reverb(&FixedRaycast(Some(64.0)), Vec3::ZERO);

        assert_eq!(open, RoomReverb::DRY);
        assert!(near.send() > far.send());
        assert!(far.send() > open.send());
        assert!(near.send() <= ROOM_REVERB_MAX_SEND);
    }

    #[test]
    fn room_reverb_ignores_invalid_ray_data() {
        let invalid_origin =
            estimate_room_reverb(&FixedRaycast(Some(16.0)), Vec3::new(f32::NAN, 0.0, 0.0));
        let invalid_hit = estimate_room_reverb(&FixedRaycast(Some(f32::NAN)), Vec3::ZERO);

        assert_eq!(invalid_origin, RoomReverb::DRY);
        assert_eq!(invalid_hit, RoomReverb::DRY);
    }

    #[test]
    fn room_reverb_amount_scales_the_environment_send() {
        let room = estimate_room_reverb(&FixedRaycast(Some(64.0)), Vec3::ZERO);

        assert_eq!(room.scaled(0.0), RoomReverb::DRY);
        assert_eq!(room.scaled(0.5).send(), room.send() * 0.5);
        assert_eq!(room.scaled(1.0), room);
        assert_eq!(room.scaled(2.0), room);
    }
}
