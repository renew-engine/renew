//! The fly rig: a free camera for editors, debugging and spectating.

use crate::smooth::Bound;
use crate::smooth::yaw_toward_screen_right;
use renew_math::{Vec2, Vec3};

use crate::View;
use crate::smooth::{
    REACH, UP, direction, factor, finite_or, finite_vec_or, finite_vec2, hold_pitch, step, wrap_yaw,
};

/// Feel of a [`FlyRig`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlyConfig {
    /// Cruising speed, metres per second.
    pub speed: f32,
    /// Speed multiplier while boosting.
    pub boost: f32,
    /// Slowest the speed wheel may set, metres per second.
    pub speed_min: f32,
    /// Fastest the speed wheel may set, metres per second.
    pub speed_max: f32,
    /// Fraction by which one wheel step changes the cruising speed.
    pub speed_step: f32,
    /// Time constant with which the velocity follows the input,
    /// seconds: the glide when a key is pressed or released.
    pub glide: f32,
    /// Pitch is clamped to plus or minus this, radians.
    pub pitch_limit: f32,
    /// Vertical field of view, radians.
    pub fov_y: f32,
}

impl Default for FlyConfig {
    fn default() -> Self {
        Self {
            speed: 8.0,
            boost: 4.0,
            speed_min: 0.25,
            speed_max: 500.0,
            speed_step: 0.15,
            glide: 0.08,
            pitch_limit: 1.55,
            fov_y: core::f32::consts::FRAC_PI_3,
        }
    }
}

/// One frame of input to a [`FlyRig`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FlyInput {
    /// Movement axes in `[-1, 1]`: `x` toward screen right, `y` along
    /// world up, `z` along the line of sight.
    pub movement: Vec3,
    /// Look this frame, radians: `x` yaws toward screen right, `y`
    /// pitches up.
    pub look: Vec2,
    /// Whether the boost multiplier applies.
    pub boost: bool,
    /// Speed-wheel steps this frame; positive speeds up.
    pub speed_steps: f32,
}

/// A free-flying camera: look where the pointer goes, move where the
/// keys say, glide to a stop.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FlyRig {
    /// Where the eye is.
    pub position: Vec3,
    /// Yaw of the line of sight, radians.
    pub yaw: f32,
    /// Pitch of the line of sight, radians.
    pub pitch: f32,
    /// Feel; may be changed between updates.
    pub config: FlyConfig,
    velocity: Vec3,
}

impl FlyRig {
    /// A rig at `position` looking along `yaw` and `pitch`.
    #[must_use]
    pub fn new(position: Vec3, yaw: f32, pitch: f32, config: FlyConfig) -> Self {
        Self {
            position,
            yaw,
            pitch,
            config,
            velocity: Vec3::ZERO,
        }
    }

    /// A rig placed to reproduce `view` — for taking over from another
    /// rig without a jump.
    #[must_use]
    pub fn from_view(view: View, config: FlyConfig) -> Self {
        let (_, _, forward) = view.axes();
        Self::new(
            view.eye,
            crate::smooth::yaw_of(forward).unwrap_or(0.0),
            hold_pitch(
                crate::smooth::pitch_of(forward),
                -config.pitch_limit.abs(),
                config.pitch_limit.abs(),
            ),
            config,
        )
    }

    /// The current velocity, metres per second.
    #[must_use]
    pub fn velocity(&self) -> Vec3 {
        self.velocity
    }

    /// Vertical field of view, radians.
    #[must_use]
    pub fn fov_y(&self) -> f32 {
        self.config.fov_y
    }

    /// The current view without advancing.
    #[must_use]
    pub fn view(&self) -> View {
        View::look_at(
            self.position,
            self.position + direction(self.yaw, self.pitch) * REACH,
        )
    }

    /// Applies a frame of input, advances by `dt` seconds and returns
    /// the view. Inputs that are not finite are ignored, the yaw is
    /// kept in `(−π, π]`, and the pitch stops a thousandth of a radian
    /// short of straight up or down whatever `pitch_limit` says.
    pub fn update(&mut self, dt: f32, input: &FlyInput) -> View {
        let dt = step(dt);
        let limit = self.config.pitch_limit.abs();
        let look = finite_vec2(input.look);
        self.yaw = wrap_yaw(self.yaw + look.x * yaw_toward_screen_right());
        self.pitch = hold_pitch(finite_or(self.pitch, 0.0) + look.y, -limit, limit);
        let cruise = finite_or(self.config.speed, 8.0).max(0.0);
        let steps = finite_or(input.speed_steps, 0.0);
        self.config.speed = if steps == 0.0 {
            cruise
        } else {
            let scale = (1.0 + finite_or(self.config.speed_step, 0.15).max(0.0)).powf(steps);
            finite_or(cruise * scale, cruise).bound(self.config.speed_min, self.config.speed_max)
        };

        let forward = direction(self.yaw, self.pitch);
        let (right, _, _) = self.view().axes();
        let movement = finite_vec_or(input.movement, Vec3::ZERO);
        let mut wish = right * movement.x + UP * movement.y + forward * movement.z;
        let length = wish.length();
        if length > 1.0 {
            wish *= 1.0 / length;
        }
        let boost = if input.boost {
            finite_or(self.config.boost, 1.0)
        } else {
            1.0
        };
        let goal = finite_vec_or(wish * (self.config.speed * boost), Vec3::ZERO);
        // The velocity eases toward its goal; the position is the exact
        // integral of that ease over the frame.
        let blend = factor(self.config.glide, dt);
        let offset = finite_vec_or(self.velocity, Vec3::ZERO) - goal;
        let glide = finite_or(self.config.glide, 0.0).max(0.0);
        let travel = goal * dt + offset * (glide * blend);
        if travel.is_finite() {
            self.position += travel;
        }
        self.velocity = goal + offset * (1.0 - blend);
        self.view()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_flies_where_it_looks_and_glides_to_a_stop() {
        let mut rig = FlyRig::new(Vec3::ZERO, 0.0, 0.0, FlyConfig::default());
        let forward = FlyInput {
            movement: Vec3::new(0.0, 0.0, 1.0),
            ..FlyInput::default()
        };
        for _ in 0..200 {
            rig.update(0.01, &forward);
        }
        assert!((rig.velocity() - Vec3::new(0.0, 0.0, 8.0)).length() < 1e-3);
        // Two seconds at 8 m/s, less the glide's start-up loss of
        // speed times the time constant.
        assert!(
            (rig.position.z - (16.0 - 8.0 * 0.08)).abs() < 1e-2,
            "{:?}",
            rig.position
        );
        let before = rig.position.z;
        for _ in 0..200 {
            rig.update(0.01, &FlyInput::default());
        }
        assert!(rig.velocity().length() < 1e-3);
        assert!((rig.position.z - before - 8.0 * 0.08).abs() < 1e-2);

        // One long step lands where many short ones do.
        let mut coarse = FlyRig::new(Vec3::ZERO, 0.3, 0.2, FlyConfig::default());
        let mut fine = coarse;
        let strafe = FlyInput {
            movement: Vec3::new(1.0, 0.5, 1.0),
            boost: true,
            ..FlyInput::default()
        };
        coarse.update(0.5, &strafe);
        for _ in 0..500 {
            fine.update(0.001, &strafe);
        }
        assert!((coarse.position - fine.position).length() < 1e-2);
    }

    /// M5: at a pitch limit of a right angle, right is still right.
    #[test]
    fn looking_straight_up_or_down_does_not_reverse_the_controls() {
        let config = FlyConfig {
            pitch_limit: core::f32::consts::FRAC_PI_2,
            glide: 0.0,
            ..FlyConfig::default()
        };
        for look in [9.0f32, -9.0] {
            let mut rig = FlyRig::new(Vec3::ZERO, 0.0, 0.0, config);
            let level_right = rig.view().axes().0;
            rig.update(
                0.016,
                &FlyInput {
                    look: Vec2::new(0.0, look),
                    ..FlyInput::default()
                },
            );
            assert!(rig.view().axes().0.dot(level_right) > 0.999);
            rig.update(
                1.0,
                &FlyInput {
                    movement: Vec3::new(1.0, 0.0, 0.0),
                    ..FlyInput::default()
                },
            );
            assert!(
                rig.position.dot(level_right) > 7.9,
                "strafing right went {:?}",
                rig.position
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
                let mut rig = FlyRig::new(Vec3::new(1.0, 2.0, 3.0), 0.2, 0.1, FlyConfig::default());
                rig.update(
                    dt,
                    &FlyInput {
                        movement: Vec3::new(x, dt, 1.0),
                        look: Vec2::new(dt, x),
                        boost: true,
                        speed_steps: x,
                    },
                );
                rig.config.glide = x;
                rig.config.speed = dt;
                rig.config.boost = x;
                rig.config.pitch_limit = dt;
                rig.update(0.016, &FlyInput::default());
                rig.config = FlyConfig::default();
                let view = rig.update(
                    0.016,
                    &FlyInput {
                        movement: Vec3::new(0.0, 0.0, 1.0),
                        ..FlyInput::default()
                    },
                );
                assert!(
                    view.eye.is_finite() && view.target.is_finite(),
                    "{dt} {x}: {view:?}"
                );
                assert!(rig.velocity().is_finite() && rig.yaw.abs() <= 3.2);
            }
        }
    }

    #[test]
    fn the_wheel_scales_speed_and_a_view_can_be_adopted() {
        let mut rig = FlyRig::new(Vec3::ZERO, 0.0, 0.0, FlyConfig::default());
        rig.update(
            0.016,
            &FlyInput {
                speed_steps: 2.0,
                ..FlyInput::default()
            },
        );
        assert!((rig.config.speed - 8.0 * 1.15 * 1.15).abs() < 1e-4);
        let view = View::look_at(Vec3::new(1.0, 2.0, 3.0), Vec3::new(4.0, 3.0, 7.0));
        let adopted = FlyRig::from_view(view, FlyConfig::default());
        let (_, _, forward) = view.axes();
        let (_, _, same) = adopted.view().axes();
        assert!((forward - same).length() < 1e-5 && (adopted.position - view.eye).length() < 1e-6);
    }

    #[test]
    fn a_frame_whose_travel_overflows_leaves_the_position_alone() {
        let mut rig = FlyRig::new(Vec3::new(1.0, 2.0, 3.0), 0.0, 0.0, FlyConfig::default());
        rig.velocity = Vec3::new(f32::MAX, 0.0, 0.0);
        rig.config.speed = f32::MAX;
        let backwards = FlyInput {
            movement: Vec3::new(-1.0, 0.0, 0.0),
            ..FlyInput::default()
        };
        rig.update(1.0, &backwards);
        assert_eq!(rig.position, Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(rig.fov_y(), rig.config.fov_y);
    }
}
