//! The orbit rig: a camera on a sphere around a point of interest.

use crate::smooth::Bound;
use crate::smooth::yaw_toward_screen_right;
use renew_math::{Vec2, Vec3};

use crate::View;
use crate::smooth::{
    approach, direction, factor, finite_or, finite_vec2, hold_pitch, sane_fov, step, wrap_yaw,
};

/// Limits and feel of an [`OrbitRig`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrbitConfig {
    /// Lowest pitch of the line of sight, radians (negative looks
    /// down on the target).
    pub pitch_min: f32,
    /// Highest pitch of the line of sight, radians.
    pub pitch_max: f32,
    /// Yaw range `(min, max)` in radians, or `None` to turn freely.
    pub yaw_limits: Option<(f32, f32)>,
    /// Closest the eye may come, metres.
    pub distance_min: f32,
    /// Furthest the eye may go, metres.
    pub distance_max: f32,
    /// Fraction of the distance one zoom step removes (0.1 = 10%
    /// closer per step); zooming is multiplicative so it feels even at
    /// every scale.
    pub zoom_step: f32,
    /// Time constant with which the distance eases to its goal,
    /// seconds.
    pub zoom_lag: f32,
    /// Time constant of the coast after a rotate or pan input stops,
    /// seconds. Zero stops dead.
    pub inertia: f32,
    /// Vertical field of view, radians.
    pub fov_y: f32,
}

impl Default for OrbitConfig {
    fn default() -> Self {
        Self {
            pitch_min: -1.5,
            pitch_max: 1.5,
            yaw_limits: None,
            distance_min: 0.5,
            distance_max: 500.0,
            zoom_step: 0.1,
            zoom_lag: 0.08,
            inertia: 0.25,
            fov_y: core::f32::consts::FRAC_PI_3,
        }
    }
}

/// The eye distance, metres, a rig falls back to when it has no usable
/// distance at all.
const DEFAULT_DISTANCE: f32 = 10.0;

/// One frame of input to an [`OrbitRig`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct OrbitInput {
    /// Turn this frame, radians: `x` yaws the line of sight toward
    /// screen right, `y` pitches it up. Scale pointer motion by a
    /// sensitivity before passing it in.
    pub rotate: Vec2,
    /// Zoom steps this frame; positive moves closer.
    pub zoom: f32,
    /// Pan this frame as a fraction of the visible height at the
    /// target: `x` moves the view toward screen right, `y` toward
    /// screen up. Dragging the scene is the negative of the pointer
    /// motion divided by the viewport height.
    pub pan: Vec2,
    /// Whether the control is being held — the drag button is down, a
    /// finger is on the screen. While it is, a frame without movement
    /// is just a frame without movement: pointers report less often
    /// than frames are drawn, and a held pointer may rest. The rig
    /// coasts only once this is `false`, and only if the pointer was
    /// still moving when it was let go.
    ///
    /// Leaving it `false` throughout also works for a pointer that
    /// reports less often than frames are drawn: a frame without a
    /// report coasts, and the next report within 0.1 s takes back what
    /// was coasted, so a drag turns exactly as far as the pointer
    /// moved at any cadence. What only `engaged` can tell the rig is
    /// that a pointer held still after a drag has not been let go —
    /// without it, that drag glides on.
    pub engaged: bool,
}

/// One steerable quantity: deltas are applied as they arrive, and their
/// rate is remembered so the motion can coast after release.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Glide {
    /// Remembered rate, per second.
    rate: Vec2,
    /// Seconds since the last frame that carried movement.
    since_delta: f32,
    /// How far the rig has coasted since the last movement: a guess
    /// that the next movement, if it comes soon, replaces.
    coasted: Vec2,
}

impl Glide {
    /// How long a held control may send nothing before it counts as
    /// resting, and its remembered rate is dropped.
    const REST: f32 = 0.1;

    fn steer(&mut self, amount: Vec2, engaged: bool, inertia: f32, dt: f32) -> Vec2 {
        let amount = finite_vec2(amount);
        self.since_delta = (self.since_delta + dt).min(1.0e3);
        if amount.x != 0.0 || amount.y != 0.0 {
            // This delta covers all the time since the previous one —
            // unless that was long ago, in which case it starts afresh.
            let continuing = self.since_delta <= Self::REST;
            let window = if continuing { self.since_delta } else { dt };
            if window > 0.0 {
                let measured = amount * (1.0 / window);
                self.rate += (measured - self.rate) * factor(0.05, window);
            }
            // Frames between two reports of a moving pointer coasted
            // on a guess; this report is what really happened over
            // them, so the guess is taken back.
            let applied = if continuing {
                amount - self.coasted
            } else {
                amount
            };
            self.since_delta = 0.0;
            self.coasted = Vec2::ZERO;
            return finite_vec2(applied);
        }
        if engaged {
            self.coasted = Vec2::ZERO;
            if self.since_delta > Self::REST {
                self.rate = Vec2::ZERO;
            }
            return Vec2::ZERO;
        }
        // Released: the remembered rate decays, and the distance
        // covered is the exact integral of that decay.
        let coast = factor(inertia, dt);
        if inertia > 0.0 && self.rate.is_finite() {
            let travelled = self.rate * (inertia * coast);
            self.rate *= 1.0 - coast;
            // Only a report within the window can take it back.
            self.coasted = if self.since_delta <= Self::REST {
                finite_vec2(self.coasted + travelled)
            } else {
                Vec2::ZERO
            };
            travelled
        } else {
            self.rate = Vec2::ZERO;
            self.coasted = Vec2::ZERO;
            Vec2::ZERO
        }
    }
}

/// A camera orbiting a target: yaw, pitch and distance with limits,
/// multiplicative zoom, screen-space pan, and a coast when input stops.
///
/// The line of sight runs from the eye to the target, so a negative
/// pitch puts the eye above the target looking down.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrbitRig {
    /// The point orbited.
    pub target: Vec3,
    /// Yaw of the line of sight, radians.
    pub yaw: f32,
    /// Pitch of the line of sight, radians.
    pub pitch: f32,
    /// Current eye distance, metres.
    pub distance: f32,
    /// Limits and feel.
    pub config: OrbitConfig,
    distance_goal: f32,
    turn: Glide,
    pan: Glide,
}

impl OrbitRig {
    /// A rig looking at `target` from `distance` away.
    #[must_use]
    pub fn new(target: Vec3, yaw: f32, pitch: f32, distance: f32, config: OrbitConfig) -> Self {
        Self {
            target,
            yaw,
            pitch: hold_pitch(pitch, config.pitch_min, config.pitch_max),
            distance,
            config,
            distance_goal: distance,
            turn: Glide::default(),
            pan: Glide::default(),
        }
    }

    /// Sets the distance at once, with no easing.
    pub fn set_distance(&mut self, distance: f32) {
        let distance = distance.bound(self.config.distance_min, self.config.distance_max);
        self.distance = distance;
        self.distance_goal = distance;
    }

    /// Stops any coasting.
    pub fn stop(&mut self) {
        self.turn = Glide::default();
        self.pan = Glide::default();
    }

    /// Frames a sphere: aims at `centre` from far enough that a sphere
    /// of `radius` fills the vertical field of view.
    pub fn frame(&mut self, centre: Vec3, radius: f32) {
        self.target = centre;
        let half = (self.config.fov_y * 0.5).sin().max(1.0e-3);
        self.set_distance(radius.max(1.0e-3) / half);
    }

    /// Vertical field of view, radians.
    #[must_use]
    pub fn fov_y(&self) -> f32 {
        self.config.fov_y
    }

    /// The current view without advancing.
    #[must_use]
    pub fn view(&self) -> View {
        let forward = direction(self.yaw, self.pitch);
        View::look_at(self.target - forward * self.distance, self.target)
    }

    /// Applies a frame of input, advances by `dt` seconds and returns
    /// the view. The yaw is kept in `(−π, π]` (or inside its limits),
    /// and the pitch stops a thousandth of a radian short of straight
    /// up or down whatever the limits say.
    pub fn update(&mut self, dt: f32, input: &OrbitInput) -> View {
        let dt = step(dt);
        let config = self.config;
        let turn = self
            .turn
            .steer(input.rotate, input.engaged, config.inertia, dt);
        let pan = self.pan.steer(input.pan, input.engaged, config.inertia, dt);

        self.yaw += turn.x * yaw_toward_screen_right();
        self.yaw = match config.yaw_limits {
            Some((low, high)) => finite_or(self.yaw, 0.0).bound(low, high),
            None => wrap_yaw(self.yaw),
        };
        self.pitch = hold_pitch(self.pitch + turn.y, config.pitch_min, config.pitch_max);

        let zoom = finite_or(input.zoom, 0.0);
        if zoom != 0.0 {
            let step = (1.0 - finite_or(config.zoom_step, 0.1).clamp(0.0, 0.95)).powf(zoom);
            self.distance_goal *= step;
        }
        // A distance that is not finite (limits that are both not a
        // number, a caller's assignment) is rebuilt from the goal, or
        // from the default when neither is usable.
        let fallback = finite_or(
            self.distance,
            finite_or(self.distance_goal, DEFAULT_DISTANCE),
        );
        self.distance_goal =
            finite_or(self.distance_goal, fallback).bound(config.distance_min, config.distance_max);
        self.distance_goal = finite_or(self.distance_goal, fallback);
        self.distance = finite_or(self.distance, self.distance_goal);
        self.distance = approach(self.distance, self.distance_goal, config.zoom_lag, dt);

        if pan.x != 0.0 || pan.y != 0.0 {
            let (right, up, _) = self.view().axes();
            let visible = 2.0 * self.distance * (sane_fov(config.fov_y) * 0.5).tan();
            let moved = self.target + (right * pan.x + up * pan.y) * visible;
            // A pan too large to represent leaves the target where it
            // was rather than at infinity.
            if moved.is_finite() {
                self.target = moved;
            }
        }
        self.view()
    }

    /// Where the eye is now.
    #[must_use]
    pub fn eye(&self) -> Vec3 {
        self.target - direction(self.yaw, self.pitch) * self.distance
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orbiting_keeps_the_distance_and_respects_limits() {
        let config = OrbitConfig {
            pitch_min: -1.0,
            pitch_max: 0.2,
            inertia: 0.0,
            ..OrbitConfig::default()
        };
        let mut rig = OrbitRig::new(Vec3::new(1.0, 2.0, 3.0), 0.0, -0.3, 10.0, config);
        let view = rig.view();
        assert!(
            (view.eye - Vec3::new(1.0, 2.0 + 10.0 * 0.3f32.sin(), 3.0 - 10.0 * 0.3f32.cos()))
                .length()
                < 1e-4
        );
        let input = OrbitInput {
            rotate: Vec2::new(0.5, 5.0),
            ..OrbitInput::default()
        };
        let view = rig.update(0.016, &input);
        assert!((rig.pitch - 0.2).abs() < 1e-6, "pitch is clamped");
        assert!(((view.eye - view.target).length() - 10.0).abs() < 1e-4);
        // Yaw toward screen right swings the eye toward -X.
        assert!(view.eye.x < 1.0);
    }

    /// M7: turning must not depend on how often the pointer reports,
    /// and a held pointer at rest must not drift.
    #[test]
    fn a_held_drag_turns_exactly_as_far_as_the_pointer_moved_at_any_cadence() {
        let mut coasts = Vec::new();
        for (fps, every) in [(60u16, 1u16), (144, 2), (240, 4), (500, 4)] {
            let mut rig = OrbitRig::new(Vec3::ZERO, 0.0, 0.0, 5.0, OrbitConfig::default());
            let dt = 1.0 / f32::from(fps);
            for frame in 0..fps {
                let rotate = if frame % every == 0 {
                    Vec2::new(1.2 * dt * f32::from(every), 0.0)
                } else {
                    Vec2::ZERO
                };
                rig.update(
                    dt,
                    &OrbitInput {
                        rotate,
                        engaged: true,
                        ..OrbitInput::default()
                    },
                );
            }
            assert!(
                (rig.yaw - 1.2).abs() < 2e-3,
                "{fps} fps, every {every}: {}",
                rig.yaw
            );
            // Let go while moving: the coast is the same whatever the
            // cadence was.
            let mut released = rig;
            for _ in 0..(fps * 3) {
                released.update(dt, &OrbitInput::default());
            }
            coasts.push(released.yaw - rig.yaw);
            // Hold still, then let go: nothing moves at all.
            let held = OrbitInput {
                engaged: true,
                ..OrbitInput::default()
            };
            for _ in 0..fps {
                rig.update(dt, &held);
            }
            assert!(
                (rig.yaw - 1.2).abs() < 2e-3,
                "a resting pointer drifted to {}",
                rig.yaw
            );
            for _ in 0..fps {
                rig.update(dt, &OrbitInput::default());
            }
            assert!(
                (rig.yaw - 1.2).abs() < 2e-3,
                "a rested pointer coasted to {}",
                rig.yaw
            );
        }
        for coast in &coasts {
            assert!((coast - 1.2 * 0.25).abs() < 0.06, "coasts {coasts:?}");
        }
    }

    /// N6: without `engaged` — the field's default — a pointer that
    /// reports less often than frames are drawn still turns the rig
    /// exactly as far as it moved.
    #[test]
    fn a_drag_turns_as_far_as_the_pointer_moved_without_saying_it_is_held() {
        for (fps, every) in [(60u16, 1u16), (144, 2), (240, 2), (240, 4), (500, 4)] {
            let mut rig = OrbitRig::new(Vec3::ZERO, 0.0, 0.0, 5.0, OrbitConfig::default());
            let dt = 1.0 / f32::from(fps);
            let mut sent = 0.0f32;
            let mut at_last_report = 0.0f32;
            for frame in 0..fps {
                let report = frame % every == every - 1;
                let rotate = if report {
                    Vec2::new(1.2 * dt * f32::from(every), 0.0)
                } else {
                    Vec2::ZERO
                };
                sent += rotate.x;
                rig.update(
                    dt,
                    &OrbitInput {
                        rotate,
                        ..OrbitInput::default()
                    },
                );
                if report {
                    at_last_report = rig.yaw;
                }
            }
            assert!(
                (at_last_report - sent).abs() < 1e-3,
                "{fps} fps, every {every}: turned {at_last_report} for {sent}"
            );
            // Let go: it glides on, as before.
            let before = rig.yaw;
            for _ in 0..fps {
                rig.update(dt, &OrbitInput::default());
            }
            assert!(rig.yaw - before > 0.1, "{fps}/{every}: no glide");
        }
    }

    /// m11: a turntable left spinning keeps its resolution.
    #[test]
    fn yaw_stays_wrapped_however_far_the_rig_has_turned() {
        let mut rig = OrbitRig::new(Vec3::ZERO, 1.0e5, 0.0, 5.0, OrbitConfig::default());
        let before = rig.update(0.016, &OrbitInput::default()).eye;
        assert!(rig.yaw.abs() <= core::f32::consts::PI);
        let nudge = OrbitInput {
            rotate: Vec2::new(0.001, 0.0),
            engaged: true,
            ..OrbitInput::default()
        };
        let after = rig.update(0.016, &nudge).eye;
        assert!(
            (after - before).length() > 1e-3,
            "a small turn must register"
        );
    }

    #[test]
    fn a_distance_lost_to_bad_limits_is_rebuilt_once_they_are_sane() {
        let mut rig = OrbitRig::new(
            Vec3::ZERO,
            0.0,
            0.0,
            f32::NAN,
            OrbitConfig {
                distance_min: f32::NAN,
                distance_max: f32::NAN,
                ..OrbitConfig::default()
            },
        );
        rig.set_distance(f32::NAN);
        rig.update(0.016, &OrbitInput::default());
        rig.config = OrbitConfig::default();
        let view = rig.update(0.016, &OrbitInput::default());
        assert!(view.eye.is_finite() && rig.distance.is_finite(), "{view:?}");
        // A pan too large to represent leaves the target in place.
        rig.update(
            0.016,
            &OrbitInput {
                pan: Vec2::new(f32::MAX, f32::MAX),
                engaged: true,
                ..OrbitInput::default()
            },
        );
        assert!(rig.target.is_finite());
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
                let config = OrbitConfig {
                    pitch_min: x,
                    pitch_max: dt,
                    yaw_limits: if x > 0.0 { Some((x, dt)) } else { None },
                    zoom_step: x,
                    zoom_lag: dt,
                    inertia: x,
                    ..OrbitConfig::default()
                };
                let mut wild = OrbitRig::new(Vec3::new(1.0, 2.0, 3.0), x, dt, 5.0, config);
                wild.update(
                    dt,
                    &OrbitInput {
                        rotate: Vec2::new(x, dt),
                        zoom: x,
                        pan: Vec2::new(dt, x),
                        engaged: x > 0.0,
                    },
                );
                wild.update(x, &OrbitInput::default());
                // A rig with sane settings shrugs off a bad frame.
                let mut rig = OrbitRig::new(
                    Vec3::new(1.0, 2.0, 3.0),
                    0.3,
                    -0.4,
                    5.0,
                    OrbitConfig::default(),
                );
                let nonsense = OrbitInput {
                    rotate: Vec2::new(x, f32::NAN),
                    zoom: if x.is_finite() { 0.0 } else { x },
                    pan: Vec2::new(f32::INFINITY, x),
                    engaged: false,
                };
                rig.update(dt, &nonsense);
                let view = rig.update(0.016, &OrbitInput::default());
                assert!(
                    view.eye.is_finite() && view.target.is_finite(),
                    "dt {dt} x {x}: {view:?}"
                );
                assert!(((view.eye - view.target).length() - rig.distance).abs() < 1e-2);
            }
        }
    }

    #[test]
    fn framing_a_sphere_backs_off_until_it_fits() {
        let mut rig = OrbitRig::new(Vec3::ZERO, 0.4, -0.3, 3.0, OrbitConfig::default());
        rig.frame(Vec3::new(5.0, 1.0, -2.0), 2.0);
        let view = rig.view();
        assert!((view.target - Vec3::new(5.0, 1.0, -2.0)).length() < 1e-6);
        let distance = (view.eye - view.target).length();
        assert!((distance - 2.0 / (rig.fov_y() * 0.5).sin()).abs() < 1e-4);
        assert!((rig.eye() - view.eye).length() < 1e-6);
    }

    #[test]
    fn zoom_is_multiplicative_eased_and_clamped() {
        let mut rig = OrbitRig::new(Vec3::ZERO, 0.0, 0.0, 10.0, OrbitConfig::default());
        rig.update(
            0.016,
            &OrbitInput {
                zoom: 2.0,
                ..OrbitInput::default()
            },
        );
        assert!(
            rig.distance < 10.0 && rig.distance > 8.1,
            "eases: {}",
            rig.distance
        );
        for _ in 0..200 {
            rig.update(0.016, &OrbitInput::default());
        }
        assert!((rig.distance - 8.1).abs() < 1e-3);
        rig.update(
            0.016,
            &OrbitInput {
                zoom: -500.0,
                ..OrbitInput::default()
            },
        );
        for _ in 0..400 {
            rig.update(0.016, &OrbitInput::default());
        }
        assert!((rig.distance - 500.0).abs() < 0.1);
    }

    #[test]
    fn a_released_drag_coasts_to_a_stop_and_pan_moves_the_target() {
        let mut rig = OrbitRig::new(Vec3::ZERO, 0.0, 0.0, 10.0, OrbitConfig::default());
        for _ in 0..20 {
            rig.update(
                0.016,
                &OrbitInput {
                    rotate: Vec2::new(0.02, 0.0),
                    ..OrbitInput::default()
                },
            );
        }
        let released = rig.yaw;
        rig.update(0.016, &OrbitInput::default());
        assert!(rig.yaw > released, "it keeps turning");
        for _ in 0..600 {
            rig.update(0.016, &OrbitInput::default());
        }
        let settled = rig.yaw;
        rig.update(0.016, &OrbitInput::default());
        assert!((rig.yaw - settled).abs() < 1e-5, "and stops");
        // The whole coast is about rate times the time constant.
        assert!((settled - released) < 1.25 * 0.25 * 1.1 + 1e-3);

        let mut rig = OrbitRig::new(Vec3::ZERO, 0.0, 0.0, 10.0, OrbitConfig::default());
        rig.stop();
        let view = rig.update(
            0.016,
            &OrbitInput {
                pan: Vec2::new(0.5, 0.0),
                ..OrbitInput::default()
            },
        );
        let visible = 2.0 * 10.0 * (rig.fov_y() * 0.5).tan();
        assert!(
            (view.target.x - 0.5 * visible).abs() < 1e-3,
            "{:?}",
            view.target
        );
    }
}
