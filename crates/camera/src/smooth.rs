//! Small smoothing, angle and number-hygiene helpers shared by the
//! rigs.
//!
//! # Bad numbers
//!
//! Every rig and helper in this crate is total: whatever `f32` it is
//! handed, it returns in bounded time without panicking. The rules are
//! the same everywhere and are applied where a number enters:
//!
//! - A **time step** that is not finite, or is negative, counts as
//!   zero: nothing moves and no state is poisoned.
//! - A **lag** (time constant) that is zero, negative or not a number
//!   means "no smoothing".
//! - A **limit pair** in the wrong order resolves in favour of the
//!   upper bound; a limit that is not a number is ignored.
//! - An **angle** that is not finite reads as zero; yaw is kept wrapped
//!   into `(−π, π]` and pitch a thousandth of a radian short of
//!   straight up or down.
//! - A **field of view** is limited to `[0.01, 3.1]` radians where a
//!   projection is built; one that is not finite reads as 60°.

use core::f32::consts::FRAC_PI_2;

use renew_math::Vec3;
pub(crate) use renew_math::{delta_angle, wrap_angle};

/// World up, as the crate contract fixes it.
pub(crate) const UP: Vec3 = Vec3::new(0.0, 1.0, 0.0);

/// The steepest pitch a line of sight may have.
///
/// A view has no roll: its right axis is world up crossed with the line
/// of sight, which has no direction when the two are parallel — and in
/// `f32`, `cos(π/2)` is slightly *negative*, so a pitch of exactly a
/// right angle would turn the picture upside down. Every rig therefore
/// stops this far short of the pole.
pub(crate) const PITCH_LIMIT: f32 = FRAC_PI_2 - 1.0e-3;

/// How far ahead of the eye a rig that only knows its direction puts
/// the point it looks at.
///
/// A view is two points, so its direction is their difference, and
/// far from the origin a point can only be placed to within the
/// spacing of `f32` there (half a centimetre at 64 km). Over one metre
/// that is a visible error in the aim; over this distance it is not.
pub(crate) const REACH: f32 = 256.0;

/// A clamp that cannot panic.
///
/// `f32::clamp` panics when its bounds are reversed or not numbers,
/// and the bounds here come from configuration a caller may have set
/// to anything. This form takes the lower bound first and lets the
/// upper bound win a disagreement; a bound that is not a number is
/// ignored, and a value that is not a number becomes the lower bound.
pub(crate) trait Bound {
    /// `self` limited to `[low, high]`.
    fn bound(self, low: f32, high: f32) -> f32;
}

impl Bound for f32 {
    fn bound(self, low: f32, high: f32) -> f32 {
        self.max(low).min(high)
    }
}

/// A time step made safe: finite and positive, or zero.
pub(crate) fn step(dt: f32) -> f32 {
    if dt.is_finite() && dt > 0.0 { dt } else { 0.0 }
}

/// `value` if it is finite, otherwise `fallback`.
pub(crate) fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// A vector whose components are all finite, or `fallback`.
pub(crate) fn finite_vec_or(value: Vec3, fallback: Vec3) -> Vec3 {
    if value.is_finite() { value } else { fallback }
}

/// A 2D input made safe: zero unless both components are finite.
pub(crate) fn finite_vec2(value: renew_math::Vec2) -> renew_math::Vec2 {
    if value.is_finite() {
        value
    } else {
        renew_math::Vec2::ZERO
    }
}

/// A yaw made safe and canonical: finite, in `(−π, π]`.
pub(crate) fn wrap_yaw(yaw: f32) -> f32 {
    wrap_angle(finite_or(yaw, 0.0))
}

/// A vertical field of view fit to build a projection from.
pub(crate) fn sane_fov(fov_y: f32) -> f32 {
    finite_or(fov_y, core::f32::consts::FRAC_PI_3).clamp(0.01, 3.1)
}

/// The fraction of a gap closed in `dt` seconds by exponential
/// smoothing with time constant `tau` seconds: `1 − e^(−dt/tau)`.
/// A `tau` that is zero, negative or not a number means no smoothing.
pub(crate) fn factor(tau: f32, dt: f32) -> f32 {
    let dt = step(dt);
    if tau.is_nan() || tau <= 0.0 {
        1.0
    } else if dt <= 0.0 {
        0.0
    } else {
        1.0 - (-dt / tau).exp()
    }
}

/// `current` moved toward `target` by exponential smoothing.
pub(crate) fn approach(current: f32, target: f32, tau: f32, dt: f32) -> f32 {
    current + (target - current) * factor(tau, dt)
}

/// [`approach`] for points.
pub(crate) fn approach_vec(current: Vec3, target: Vec3, tau: f32, dt: f32) -> Vec3 {
    current + (target - current) * factor(tau, dt)
}

/// A rig's stored pitch: inside its configured limits (the upper limit
/// wins a disagreement, a limit that is not a number is ignored, a
/// pitch that is not a number reads as level) and never past
/// [`PITCH_LIMIT`]. Holding the *state* there, and not only the
/// direction made from it, keeps a limit configured beyond the pole
/// from building a dead band that swallows input on the way back.
pub(crate) fn hold_pitch(pitch: f32, low: f32, high: f32) -> f32 {
    finite_or(pitch, 0.0)
        .bound(low, high)
        .bound(-PITCH_LIMIT, PITCH_LIMIT)
}

/// The unit direction for a yaw about world up and a pitch above the
/// horizon. Yaw zero looks along +Z and grows toward +X; positive pitch
/// looks up. The pitch is held within [`PITCH_LIMIT`] of the horizon,
/// and angles that are not finite read as zero.
pub(crate) fn direction(yaw: f32, pitch: f32) -> Vec3 {
    let pitch = finite_or(pitch, 0.0).clamp(-PITCH_LIMIT, PITCH_LIMIT);
    let (sin_yaw, cos_yaw) = finite_or(yaw, 0.0).sin_cos();
    let (sin_pitch, cos_pitch) = pitch.sin_cos();
    Vec3::new(sin_yaw * cos_pitch, sin_pitch, cos_yaw * cos_pitch)
}

/// The sign that makes a yaw *input* turn the view toward screen
/// right: `+1` when growing yaw (from +Z toward +X) moves the line of
/// sight toward [`crate::View::axes`]'s right, `-1` otherwise.
///
/// Read from the view basis rather than written down, so every rig's
/// "toward screen right" stays true if the crate's handedness — the
/// one decision `View::axes` embodies — is ever changed.
pub(crate) fn yaw_toward_screen_right() -> f32 {
    let (right, _, _) = crate::View::look_at(Vec3::ZERO, Vec3::new(0.0, 0.0, 1.0)).axes();
    if right.x >= 0.0 { 1.0 } else { -1.0 }
}

/// The yaw of a direction's horizontal part, or `None` when it points
/// straight up or down (or nowhere, or is not finite).
pub(crate) fn yaw_of(direction: Vec3) -> Option<f32> {
    let horizontal = direction.x * direction.x + direction.z * direction.z;
    if horizontal > 1.0e-10 && horizontal.is_finite() {
        Some(direction.x.atan2(direction.z))
    } else {
        None
    }
}

/// The pitch of a direction above the horizon; zero for one that is
/// not finite.
pub(crate) fn pitch_of(direction: Vec3) -> f32 {
    let horizontal = (direction.x * direction.x + direction.z * direction.z).sqrt();
    finite_or(direction.y.atan2(horizontal), 0.0)
}

/// A unit vector, or `fallback` when `v` has no usable length.
pub(crate) fn unit_or(v: Vec3, fallback: Vec3) -> Vec3 {
    let length_squared = v.length_squared();
    if length_squared > 1.0e-12 && length_squared.is_finite() {
        v * (1.0 / length_squared.sqrt())
    } else {
        fallback
    }
}

/// The unit vector `t` of the way along the great arc from `from` to
/// `to` (both unit). Opposite vectors turn about world up.
pub(crate) fn turn_toward(from: Vec3, to: Vec3, t: f32) -> Vec3 {
    let cosine = from.dot(to).clamp(-1.0, 1.0);
    if cosine > 0.9999 {
        return unit_or(from + (to - from) * t, to);
    }
    let angle = cosine.acos();
    let axis = from.cross(to);
    let axis = if axis.length_squared() > 1.0e-10 {
        unit_or(axis, UP)
    } else {
        // Exactly opposite: any perpendicular will do; prefer turning
        // about world up so the horizon stays level.
        unit_or(UP - from * UP.dot(from), Vec3::new(1.0, 0.0, 0.0))
    };
    rotate_about(from, axis, angle * t)
}

/// `v` rotated about the unit `axis` by `angle` radians (Rodrigues).
pub(crate) fn rotate_about(v: Vec3, axis: Vec3, angle: f32) -> Vec3 {
    let (sine, cosine) = angle.sin_cos();
    v * cosine + axis.cross(v) * sine + axis * (axis.dot(v) * (1.0 - cosine))
}

/// Hermite smoothstep on `[0, 1]`; not-a-number reads as 0.
pub(crate) fn smoothstep(t: f32) -> f32 {
    let t = renew_math::clamp01(t);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::PI;

    /// M5: a pitch of exactly a right angle must not flip the basis.
    #[test]
    fn a_direction_never_reaches_the_pole_so_the_basis_never_flips() {
        for yaw in [0.0f32, 0.7, -2.5, PI] {
            let right_at = |pitch: f32| {
                crate::View::look_at(Vec3::ZERO, direction(yaw, pitch))
                    .axes()
                    .0
            };
            let level = right_at(0.0);
            for pitch in [
                FRAC_PI_2 - 1.0e-4,
                FRAC_PI_2,
                2.0,
                -FRAC_PI_2,
                -9.0,
                f32::INFINITY,
            ] {
                assert!(
                    (right_at(pitch) - level).length() < 1e-3,
                    "yaw {yaw} pitch {pitch}: {:?} against {level:?}",
                    right_at(pitch)
                );
            }
        }
        assert!((direction(0.0, FRAC_PI_2).y - 1.0).abs() < 1e-5);
    }

    #[test]
    fn hostile_numbers_never_panic_and_read_as_their_defaults() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            -1.0,
            0.0,
        ];
        for a in bad {
            for b in bad {
                assert!(direction(a, b).is_finite());
                assert!((0.0..=1.0).contains(&factor(a, b)), "{a} {b}");
                assert!(approach(1.0, 2.0, a, b).is_finite());
                let wrapped = wrap_yaw(a);
                assert!((-PI..=PI).contains(&wrapped), "{a}: {wrapped}");
                assert!((0.01..=3.1).contains(&sane_fov(a)));
                assert!(step(a) >= 0.0 && step(a).is_finite());
                let wild = Vec3::new(a, b, a);
                assert!(unit_or(wild, UP).is_finite());
                assert!(pitch_of(wild).is_finite());
                let _ = yaw_of(wild);
                let _ = 5.0f32.bound(a, b);
                assert!((0.0..=1.0).contains(&smoothstep(a)));
            }
        }
        assert!((wrap_yaw(1.0e5) - wrap_angle(1.0e5)).abs() < 1e-6);
    }
}
