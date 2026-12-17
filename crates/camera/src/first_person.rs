//! The first-person rig: the eye in the character's head.

use crate::smooth::yaw_toward_screen_right;
use core::f32::consts::TAU;

use renew_math::{Vec2, Vec3};

use crate::smooth::{
    REACH, UP, approach, direction, finite_or, finite_vec2, hold_pitch, step, wrap_yaw,
};
use crate::{Shot, View};

/// The sway of a walking head.
///
/// The bob is driven by distance travelled, not by time, so footfalls
/// stay in step with the ground at any speed. One cycle is two steps:
/// the head dips twice and sways side to side once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeadBob {
    /// Metres walked per full cycle (two steps).
    pub stride: f32,
    /// Vertical amplitude, metres.
    pub vertical: f32,
    /// Side-to-side amplitude, metres.
    pub lateral: f32,
    /// Roll amplitude, radians.
    pub roll: f32,
    /// Time constant with which the bob fades in when walking starts
    /// and out when it stops, seconds.
    pub fade: f32,
    /// Speed (metres per second) below which the character counts as
    /// standing still.
    pub min_speed: f32,
}

impl Default for HeadBob {
    fn default() -> Self {
        Self {
            stride: 2.8,
            vertical: 0.035,
            lateral: 0.02,
            roll: 0.004,
            fade: 0.12,
            min_speed: 0.3,
        }
    }
}

impl HeadBob {
    /// No bob at all.
    pub const NONE: Self = Self {
        stride: 1.0,
        vertical: 0.0,
        lateral: 0.0,
        roll: 0.0,
        fade: 0.0,
        min_speed: f32::INFINITY,
    };
}

/// Geometry and feel of a [`FirstPersonRig`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FirstPersonConfig {
    /// Height of the eye above the character's origin, metres.
    pub eye_height: f32,
    /// Pitch is clamped to plus or minus this, radians. Keep it below
    /// a right angle: straight up has no heading.
    pub pitch_limit: f32,
    /// Walking sway.
    pub bob: HeadBob,
    /// Time constant with which the eye height follows a change
    /// (crouching, a step up), seconds.
    pub height_lag: f32,
    /// Vertical field of view, radians.
    pub fov_y: f32,
}

impl Default for FirstPersonConfig {
    fn default() -> Self {
        Self {
            eye_height: 1.7,
            pitch_limit: 1.55,
            bob: HeadBob::default(),
            height_lag: 0.08,
            fov_y: 1.308_997,
        }
    }
}

/// One frame of input to a [`FirstPersonRig`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FirstPersonInput {
    /// The character's origin (its feet), world space.
    pub position: Vec3,
    /// Look this frame, radians: `x` yaws toward screen right, `y`
    /// pitches up.
    pub look: Vec2,
    /// Speed over the ground, metres per second.
    pub speed: f32,
    /// Whether the character is standing on something; the bob fades
    /// out in the air.
    pub grounded: bool,
}

/// A first-person camera: yaw and clamped pitch from look input, an
/// eye that follows height changes smoothly, and a head bob.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FirstPersonRig {
    /// Yaw of the line of sight, radians.
    pub yaw: f32,
    /// Pitch of the line of sight, radians.
    pub pitch: f32,
    /// Geometry and feel; may be changed between updates (set
    /// `eye_height` to crouch).
    pub config: FirstPersonConfig,
    height: f32,
    phase: f32,
    weight: f32,
    roll: f32,
}

impl FirstPersonRig {
    /// A rig looking along `yaw`, level.
    #[must_use]
    pub fn new(yaw: f32, config: FirstPersonConfig) -> Self {
        Self {
            yaw,
            pitch: 0.0,
            config,
            height: config.eye_height,
            phase: 0.0,
            weight: 0.0,
            roll: 0.0,
        }
    }

    /// The direction the camera is looking.
    #[must_use]
    pub fn aim_direction(&self) -> Vec3 {
        direction(self.yaw, self.pitch)
    }

    /// The direction of travel for "forward" movement input: the look
    /// direction flattened onto the ground.
    #[must_use]
    pub fn heading(&self) -> Vec3 {
        direction(self.yaw, 0.0)
    }

    /// The bob's roll this frame, radians.
    #[must_use]
    pub fn roll(&self) -> f32 {
        self.roll
    }

    /// Vertical field of view, radians.
    #[must_use]
    pub fn fov_y(&self) -> f32 {
        self.config.fov_y
    }

    /// `view` with the bob's roll and the rig's field of view.
    #[must_use]
    pub fn shot(&self, view: View) -> Shot {
        Shot {
            view,
            roll: self.roll,
            fov_y: self.config.fov_y,
        }
    }

    /// Applies a frame of input, advances by `dt` seconds and returns
    /// the view. The yaw is kept in `(−π, π]`; the pitch stops a
    /// thousandth of a radian short of straight up or down whatever
    /// `pitch_limit` says. The view's target is a point well ahead of
    /// the eye, so the aim stays exact far from the origin. The rig
    /// keeps no copy of the position: one that is not finite comes
    /// straight back in the view, for that frame only.
    pub fn update(&mut self, dt: f32, input: &FirstPersonInput) -> View {
        let dt = step(dt);
        let config = self.config;
        let limit = config.pitch_limit.abs();
        let look = finite_vec2(input.look);
        self.yaw = wrap_yaw(self.yaw + look.x * yaw_toward_screen_right());
        self.pitch = hold_pitch(finite_or(self.pitch, 0.0) + look.y, -limit, limit);
        let eye_height = finite_or(config.eye_height, 1.7);
        self.height = approach(
            finite_or(self.height, eye_height),
            eye_height,
            config.height_lag,
            dt,
        );

        let bob = config.bob;
        let speed = finite_or(input.speed, 0.0).max(0.0);
        let walking = input.grounded && speed > bob.min_speed;
        self.weight = approach(
            finite_or(self.weight, 0.0),
            if walking { 1.0 } else { 0.0 },
            bob.fade,
            dt,
        );
        if walking && bob.stride > 0.0 {
            self.phase = finite_or((self.phase + speed * dt / bob.stride).fract(), 0.0);
        }
        let angle = self.phase * TAU;
        let sway = angle.sin() * self.weight;
        let dip = (2.0 * angle).sin() * self.weight;
        self.roll = sway * finite_or(bob.roll, 0.0);

        let forward = direction(self.yaw, self.pitch);
        let (right, _, _) = View::look_at(Vec3::ZERO, direction(self.yaw, 0.0)).axes();
        let eye = input.position
            + UP * (self.height + dip * finite_or(bob.vertical, 0.0))
            + right * (sway * finite_or(bob.lateral, 0.0));
        View::look_at(eye, eye + forward * REACH)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn look_turns_the_view_and_pitch_is_clamped() {
        let mut rig = FirstPersonRig::new(0.0, FirstPersonConfig::default());
        let view = rig.update(
            0.016,
            &FirstPersonInput {
                position: Vec3::new(1.0, 0.0, 2.0),
                look: Vec2::new(core::f32::consts::FRAC_PI_2, 10.0),
                speed: 0.0,
                grounded: true,
            },
        );
        assert!((view.eye - Vec3::new(1.0, 1.7, 2.0)).length() < 1e-5);
        assert!((rig.pitch - 1.55).abs() < 1e-6);
        assert!((rig.heading() - Vec3::new(1.0, 0.0, 0.0)).length() < 1e-5);
        assert!((view.target - view.eye).normalize().y > 0.99);
    }

    #[test]
    fn the_head_bobs_with_distance_and_settles_when_still() {
        let mut rig = FirstPersonRig::new(0.0, FirstPersonConfig::default());
        let walk = FirstPersonInput {
            speed: 4.0,
            grounded: true,
            ..FirstPersonInput::default()
        };
        let (mut low, mut high, mut side) = (f32::MAX, f32::MIN, 0.0f32);
        for _ in 0..240 {
            let view = rig.update(1.0 / 120.0, &walk);
            low = low.min(view.eye.y);
            high = high.max(view.eye.y);
            side = side.max(view.eye.x.abs());
        }
        assert!(high - low > 0.05 && high - low <= 0.0701, "{}", high - low);
        assert!(side > 0.015 && side <= 0.0201);
        let still = FirstPersonInput {
            grounded: true,
            ..FirstPersonInput::default()
        };
        let mut view = rig.update(0.016, &still);
        for _ in 0..200 {
            view = rig.update(0.016, &still);
        }
        assert!((view.eye - Vec3::new(0.0, 1.7, 0.0)).length() < 1e-4);
        assert!(rig.roll().abs() < 1e-5);
    }

    /// M5 and m10: looking straight up does not flip the picture, and
    /// the aim stays exact far from the origin.
    #[test]
    fn the_aim_is_upright_at_the_pitch_limit_and_exact_far_from_the_origin() {
        let config = FirstPersonConfig {
            pitch_limit: core::f32::consts::FRAC_PI_2,
            ..FirstPersonConfig::default()
        };
        let mut rig = FirstPersonRig::new(0.3, config);
        let level = rig.update(0.016, &FirstPersonInput::default()).axes().0;
        let up = rig.update(
            0.016,
            &FirstPersonInput {
                look: Vec2::new(0.0, 9.0),
                ..FirstPersonInput::default()
            },
        );
        assert!(up.axes().0.dot(level) > 0.999, "the picture turned over");
        for far in [4.0e3f32, 1.6e4, 6.4e4] {
            let mut rig = FirstPersonRig::new(0.0, FirstPersonConfig::default());
            let mut worst = 0.0f32;
            for step in 0..200u8 {
                let view = rig.update(
                    0.016,
                    &FirstPersonInput {
                        position: Vec3::new(far + 0.37, 0.0, -far * 0.5),
                        look: Vec2::new(0.031, if step < 100 { 0.004 } else { -0.004 }),
                        ..FirstPersonInput::default()
                    },
                );
                let aimed = (view.target - view.eye).normalize();
                // The sine of the angle between them: `acos` cannot
                // resolve angles this small.
                worst = worst.max(aimed.cross(rig.aim_direction()).length());
            }
            assert!(
                worst < 1.5e-4,
                "{far} m from the origin the aim is {worst} rad off"
            );
        }
    }

    #[test]
    fn hostile_numbers_never_panic_and_never_poison_the_rig() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            0.0,
            -1.0,
            1.0e30,
        ];
        for dt in bad {
            for x in bad {
                let mut rig = FirstPersonRig::new(x, FirstPersonConfig::default());
                rig.config.pitch_limit = dt;
                rig.config.bob.stride = x;
                rig.config.eye_height = dt;
                rig.update(
                    dt,
                    &FirstPersonInput {
                        position: Vec3::new(1.0, 0.0, 2.0),
                        look: Vec2::new(x, dt),
                        speed: x,
                        grounded: true,
                    },
                );
                rig.update(x, &FirstPersonInput::default());
                rig.config = FirstPersonConfig::default();
                let walking = FirstPersonInput {
                    position: Vec3::new(1.0, 0.0, 2.0),
                    speed: 3.0,
                    grounded: true,
                    ..FirstPersonInput::default()
                };
                rig.update(0.5, &walking);
                let view = rig.update(0.016, &walking);
                assert!(
                    view.eye.is_finite() && view.target.is_finite(),
                    "{dt} {x}: {view:?}"
                );
                assert!(
                    rig.yaw.abs() <= 3.2 && rig.roll().is_finite() && rig.heading().is_finite()
                );
            }
        }
    }

    #[test]
    fn crouching_eases_the_eye_height() {
        let mut rig = FirstPersonRig::new(0.0, FirstPersonConfig::default());
        rig.config.eye_height = 1.0;
        let input = FirstPersonInput::default();
        let first = rig.update(0.016, &input);
        assert!(first.eye.y < 1.7 && first.eye.y > 1.0);
        for _ in 0..200 {
            rig.update(0.016, &input);
        }
        assert!((rig.update(0.016, &input).eye.y - 1.0).abs() < 1e-4);
    }

    #[test]
    fn the_shot_pairs_the_view_with_the_bob_roll_and_lens() {
        let mut rig = FirstPersonRig::new(0.0, FirstPersonConfig::default());
        let walk = FirstPersonInput {
            speed: 4.0,
            grounded: true,
            ..FirstPersonInput::default()
        };
        let mut view = rig.update(0.016, &walk);
        for _ in 0..30 {
            view = rig.update(0.016, &walk);
        }
        assert!(rig.roll().abs() > 1e-6);
        let shot = rig.shot(view);
        assert_eq!(shot.view, view);
        assert_eq!(shot.roll, rig.roll());
        assert_eq!(shot.fov_y, rig.fov_y());
        assert_eq!(rig.fov_y(), FirstPersonConfig::default().fov_y);
    }
}
