//! The third-person shoulder rig: an orbiting camera on a boom behind a
//! character, offset to one side, that pulls in when the world gets in
//! the way.

use crate::smooth::Bound;
use crate::smooth::{hold_pitch, yaw_toward_screen_right};
use renew_math::{Vec2, Vec3};

use crate::smooth::{
    REACH, UP, approach, approach_vec, delta_angle, direction, factor, finite_or, finite_vec_or,
    finite_vec2, pitch_of, step, wrap_yaw, yaw_of,
};
use crate::{Shot, View};

/// A swept-sphere query the shoulder rig asks the caller's collision
/// world to answer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SphereCast {
    /// Centre of the sphere at the start of the sweep.
    pub origin: Vec3,
    /// Unit direction of the sweep.
    pub direction: Vec3,
    /// How far the sphere travels, metres.
    pub max_distance: f32,
    /// Radius of the sphere, metres.
    pub radius: f32,
}

/// Geometry and feel of a [`ShoulderRig`]. Lengths are metres, angles
/// radians, lags are exponential time constants in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShoulderConfig {
    /// Height of the orbit pivot above the character's origin.
    pub pivot_height: f32,
    /// Sideways offset of the pivot, toward screen right when positive
    /// (the character then stands left of centre).
    pub shoulder_offset: f32,
    /// Boom length: how far behind the pivot the eye sits when nothing
    /// is in the way.
    pub distance: f32,
    /// Lowest pitch of the line of sight (negative looks down).
    pub pitch_min: f32,
    /// Highest pitch of the line of sight.
    pub pitch_max: f32,
    /// Lag of the pivot behind the character.
    pub pivot_lag: f32,
    /// Height above the character's origin of a point certainly inside
    /// it and never inside the world — where the first sweep starts.
    pub head_height: f32,
    /// Radius of the sweep from the head out to the pivot.
    pub pivot_cast_radius: f32,
    /// Radius of the sweep from the pivot back along the boom.
    pub cast_radius: f32,
    /// Gap kept between the eye and whatever the boom hit.
    pub skin: f32,
    /// Shortest the boom may become.
    pub min_distance: f32,
    /// Lag with which the boom shortens when blocked — short, so the
    /// eye never shows the inside of a wall.
    pub pull_in_lag: f32,
    /// Lag with which the boom recovers once the way is clear — long,
    /// so it does not pump in and out along a bumpy wall.
    pub recover_lag: f32,
    /// Below this boom length the eye rises to look over the
    /// character's head instead of through it.
    pub rise_below: f32,
    /// Metres of rise per metre the boom is shorter than `rise_below`.
    pub rise_factor: f32,
    /// The character should be hidden once the eye is closer to its
    /// head than this.
    pub hide_below: f32,
    /// …and shown again only once the eye is further than this
    /// (hysteresis, so it never flickers).
    pub show_above: f32,
    /// Vertical field of view.
    pub fov_y: f32,
    /// Lag of the field of view toward `fov_y` plus the input's offset.
    pub fov_lag: f32,
}

impl Default for ShoulderConfig {
    fn default() -> Self {
        Self {
            pivot_height: 1.55,
            shoulder_offset: 0.55,
            distance: 4.5,
            pitch_min: -1.13,
            pitch_max: 0.44,
            pivot_lag: 0.055,
            head_height: 1.0,
            pivot_cast_radius: 0.22,
            cast_radius: 0.28,
            skin: 0.1,
            min_distance: 0.12,
            pull_in_lag: 0.033,
            recover_lag: 0.25,
            rise_below: 1.1,
            rise_factor: 0.55,
            hide_below: 0.45,
            show_above: 0.6,
            fov_y: core::f32::consts::FRAC_PI_3,
            fov_lag: 0.1,
        }
    }
}

/// One frame of input to a [`ShoulderRig`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ShoulderInput {
    /// The character's origin (its feet), world space.
    pub position: Vec3,
    /// Look this frame, radians: `x` yaws toward screen right, `y`
    /// pitches up.
    pub look: Vec2,
    /// Added to the configured field of view (sprinting, aiming).
    pub fov_offset: f32,
    /// Added to the configured boom length (carrying something large,
    /// framing a second subject).
    pub distance_offset: f32,
}

/// An over-the-shoulder orbit camera with collision.
///
/// Each update makes at most three sweeps: from the character's head
/// out to the offset pivot (so the pivot never starts inside a wall the
/// character is hugging), from the pivot back along the boom, and — only
/// when the boom is very short — upward for the rise over the head.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShoulderRig {
    /// Yaw of the line of sight, radians.
    pub yaw: f32,
    /// Pitch of the line of sight, radians.
    pub pitch: f32,
    /// Geometry and feel; may be changed between updates.
    pub config: ShoulderConfig,
    pivot: Vec3,
    boom: f32,
    pivot_clear: f32,
    fov_y: f32,
    hide_target: bool,
    /// The last character position that was a real place.
    anchor: Vec3,
    live: bool,
}

impl ShoulderRig {
    /// A rig looking along `yaw`, level.
    #[must_use]
    pub fn new(yaw: f32, config: ShoulderConfig) -> Self {
        Self {
            yaw,
            pitch: hold_pitch(0.0, config.pitch_min, config.pitch_max),
            config,
            pivot: Vec3::ZERO,
            boom: config.distance,
            pivot_clear: 1.0,
            fov_y: config.fov_y,
            hide_target: false,
            anchor: Vec3::ZERO,
            live: false,
        }
    }

    /// Jumps to the character with nothing in flight on the next
    /// update — after a spawn or a teleport.
    pub fn cut(&mut self) {
        self.live = false;
    }

    /// Moves the camera to the other shoulder.
    pub fn swap_shoulder(&mut self) {
        self.config.shoulder_offset = -self.config.shoulder_offset;
    }

    /// The direction the camera is aiming: where a shot fired "at the
    /// crosshair" should go.
    #[must_use]
    pub fn aim_direction(&self) -> Vec3 {
        direction(self.yaw, self.pitch)
    }

    /// The current boom length after collision.
    #[must_use]
    pub fn boom_length(&self) -> f32 {
        self.boom
    }

    /// The current vertical field of view, radians.
    #[must_use]
    pub fn fov_y(&self) -> f32 {
        self.fov_y
    }

    /// Whether the eye is so close to the character's head that the
    /// character should not be drawn this frame.
    #[must_use]
    pub fn hide_target(&self) -> bool {
        self.hide_target
    }

    /// `view` paired with the rig's current field of view.
    #[must_use]
    pub fn shot(&self, view: View) -> Shot {
        Shot::new(view, self.fov_y)
    }

    /// Eases the orbit round so that `point` comes into view beside the
    /// character: yaw toward the point (kept `offset` radians off
    /// centre) and pitch toward `pitch`, with the given lag. Call it
    /// each frame an attention moment lasts, before `update`; stop
    /// calling it the moment the player moves the camera.
    pub fn attend(&mut self, dt: f32, point: Vec3, pitch: f32, offset: f32, lag: f32) {
        let toward = point - self.pivot;
        let Some(wanted) = yaw_of(Vec3::new(toward.x, 0.0, toward.z)) else {
            return;
        };
        let k = factor(lag, dt);
        let offset = finite_or(offset, 0.0);
        self.yaw = wrap_yaw(self.yaw + delta_angle(self.yaw, wanted + offset) * k);
        let pitch = hold_pitch(
            finite_or(pitch, self.pitch),
            self.config.pitch_min,
            self.config.pitch_max,
        );
        self.pitch += (pitch - self.pitch) * k;
    }

    /// Turns the orbit to look along `direction` at once.
    pub fn look_along(&mut self, direction: Vec3) {
        if let Some(yaw) = yaw_of(direction) {
            self.yaw = yaw;
        }
        self.pitch = hold_pitch(
            pitch_of(direction),
            self.config.pitch_min,
            self.config.pitch_max,
        );
    }

    /// Advances by `dt` seconds with no collision at all.
    pub fn update_free(&mut self, dt: f32, input: &ShoulderInput) -> View {
        self.update(dt, input, |_| None)
    }

    /// Applies a frame of input, advances by `dt` seconds and returns
    /// the view.
    ///
    /// `cast` sweeps a sphere through the caller's static world and
    /// returns the distance travelled before the first contact, or
    /// `None` when the sweep is clear. It should ignore the character
    /// itself and anything that does not block sight.
    pub fn update(
        &mut self,
        dt: f32,
        input: &ShoulderInput,
        mut cast: impl FnMut(&SphereCast) -> Option<f32>,
    ) -> View {
        let dt = step(dt);
        let config = self.config;
        // A sweep's answer is the caller's number: one that is not a
        // real distance is read as "nothing hit".
        let mut cast = |sweep: &SphereCast| {
            cast(sweep)
                .filter(|hit| hit.is_finite())
                .map(|hit| hit.max(0.0))
        };
        // State that has been poisoned (by settings since corrected)
        // is rebuilt from the goal, as after a cut.
        if !(self.pivot.is_finite()
            && self.boom.is_finite()
            && self.pivot_clear.is_finite()
            && self.fov_y.is_finite())
        {
            self.live = false;
        }
        let look = finite_vec2(input.look);
        self.yaw = wrap_yaw(self.yaw + look.x * yaw_toward_screen_right());
        self.pitch = hold_pitch(
            finite_or(self.pitch, 0.0) + look.y,
            config.pitch_min,
            config.pitch_max,
        );
        // A position that is not a real place leaves the camera where
        // the character last was.
        self.anchor = finite_vec_or(input.position, self.anchor);
        let position = self.anchor;
        let fov_goal = config.fov_y + finite_or(input.fov_offset, 0.0);

        let pivot_goal = position + UP * config.pivot_height;
        self.pivot = if self.live {
            approach_vec(self.pivot, pivot_goal, config.pivot_lag, dt)
        } else {
            pivot_goal
        };

        let forward = direction(self.yaw, self.pitch);
        let view = View::look_at(Vec3::ZERO, forward);
        let (right, _, _) = view.axes();

        // Stage one: from inside the character out to the offset pivot.
        let head = position + UP * config.head_height;
        let to_pivot = self.pivot + right * config.shoulder_offset - head;
        let reach = to_pivot.length();
        let mut clear = 1.0f32;
        if reach > 1.0e-3 {
            let sweep = SphereCast {
                origin: head,
                direction: to_pivot * (1.0 / reach),
                max_distance: reach,
                radius: config.pivot_cast_radius,
            };
            if let Some(hit) = cast(&sweep) {
                clear = renew_math::clamp01((hit - 0.05) / reach);
            }
        }
        // Eased like the boom, and like the boom never allowed to trail
        // the sweep by more than half its sphere: the boom's own sweep
        // must not start inside a wall.
        let slack = if reach > 1.0e-3 {
            0.5 * config.pivot_cast_radius / reach
        } else {
            0.0
        };
        self.pivot_clear = self.ease(self.pivot_clear, clear, dt).min(clear + slack);
        let pivot = head + to_pivot * self.pivot_clear;

        // Stage two: back along the boom.
        let wanted =
            (config.distance + finite_or(input.distance_offset, 0.0)).max(config.min_distance);
        let mut allowed = wanted;
        let sweep = SphereCast {
            origin: pivot,
            direction: -forward,
            max_distance: wanted,
            radius: config.cast_radius,
        };
        if let Some(hit) = cast(&sweep) {
            allowed = (hit - config.skin).bound(config.min_distance, wanted);
        }
        // The pull-in is eased, but never allowed to trail the sweep by
        // more than half the sphere: however fast the view turns, the
        // eye stays on the near side of what the sweep found.
        self.boom = self
            .ease(self.boom, allowed, dt)
            .min(allowed + config.cast_radius * 0.5);
        let mut eye = pivot - forward * self.boom;

        // Stage three: very close in, look over the head, not through
        // it — unless there is a ceiling.
        if self.boom < config.rise_below {
            let mut rise = (config.rise_below - self.boom) * config.rise_factor;
            let sweep = SphereCast {
                origin: eye,
                direction: UP,
                max_distance: rise,
                radius: config.cast_radius * 0.7,
            };
            if rise > 1.0e-4
                && let Some(hit) = cast(&sweep)
            {
                rise = (hit - 0.05).bound(0.0, rise);
            }
            eye += UP * rise;
        }

        let gap = (eye - head).length();
        self.hide_target = if self.hide_target {
            gap < config.show_above
        } else {
            gap < config.hide_below
        };
        self.fov_y = if self.live {
            approach(self.fov_y, fov_goal, config.fov_lag, dt)
        } else {
            fov_goal
        };
        // A pivot still easing back from the far edge of the number
        // range (a character briefly placed there) can put the eye past
        // it; such a frame is answered, and the next starts afresh from
        // the character, as after a cut.
        self.live = eye.is_finite();
        // The target is a point well ahead, so the aim stays exact far
        // from the origin.
        View::look_at(eye, eye + forward * REACH)
    }

    /// Fast toward a tighter value, slow toward a looser one; a cut
    /// takes the value directly.
    fn ease(&self, current: f32, allowed: f32, dt: f32) -> f32 {
        if !self.live {
            return allowed;
        }
        let lag = if allowed < current {
            self.config.pull_in_lag
        } else {
            self.config.recover_lag
        };
        approach(current, allowed, lag, dt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_eye_sits_behind_the_offset_pivot() {
        let config = ShoulderConfig::default();
        let mut rig = ShoulderRig::new(0.0, config);
        let input = ShoulderInput {
            position: Vec3::new(2.0, 0.0, 3.0),
            ..ShoulderInput::default()
        };
        let view = rig.update_free(0.016, &input);
        // Looking along +Z, screen right is +X.
        let expected = Vec3::new(2.0 + 0.55, 1.55, 3.0 - 4.5);
        assert!((view.eye - expected).length() < 1e-4, "{:?}", view.eye);
        assert!((view.target - view.eye).normalize().z > 0.999);
        assert!(((view.target - view.eye).length() - 256.0).abs() < 1e-2);
        assert!(!rig.hide_target());
        rig.swap_shoulder();
        let view = rig.update_free(0.016, &input);
        assert!((view.eye.x - (2.0 - 0.55)).abs() < 1e-4);
    }

    #[test]
    fn the_orbit_can_be_pointed_and_eased_toward_a_point_of_interest() {
        let mut rig = ShoulderRig::new(0.0, ShoulderConfig::default());
        let input = ShoulderInput::default();
        rig.update_free(0.016, &input);
        rig.look_along(Vec3::new(3.0, -1.0, 0.0));
        assert!((rig.yaw - core::f32::consts::FRAC_PI_2).abs() < 1e-5);
        assert!((rig.aim_direction() - Vec3::new(3.0, -1.0, 0.0).normalize()).length() < 1e-5);
        // Attend to something off toward -X, keeping it 0.1 rad off
        // centre and the pitch at 0.2.
        let point = Vec3::new(-20.0, 1.55, 0.0);
        for _ in 0..300 {
            rig.attend(0.016, point, 0.2, 0.1, 0.2);
            rig.update_free(0.016, &input);
        }
        let toward = -core::f32::consts::FRAC_PI_2 + 0.1;
        assert!(
            crate::smooth::delta_angle(rig.yaw, toward).abs() < 1e-3,
            "{}",
            rig.yaw
        );
        assert!((rig.pitch - 0.2).abs() < 1e-3);
    }

    /// M5: a pitch limit of a right angle must not swap shoulders.
    #[test]
    fn looking_straight_down_keeps_the_camera_on_its_shoulder() {
        let config = ShoulderConfig {
            pitch_min: -core::f32::consts::FRAC_PI_2,
            pitch_max: core::f32::consts::FRAC_PI_2,
            ..ShoulderConfig::default()
        };
        for look in [9.0f32, -9.0] {
            let mut rig = ShoulderRig::new(0.0, config);
            let level = rig.update_free(0.016, &ShoulderInput::default());
            let steep = rig.update_free(
                0.016,
                &ShoulderInput {
                    look: Vec2::new(0.0, look),
                    ..ShoulderInput::default()
                },
            );
            assert!(
                (steep.eye.x - 0.55).abs() < 0.01,
                "the eye went to x = {}",
                steep.eye.x
            );
            assert!(steep.axes().0.dot(level.axes().0) > 0.999);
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
        let place = Vec3::new(1.0, 0.0, 2.0);
        for dt in bad {
            for x in bad {
                let mut rig = ShoulderRig::new(0.3, ShoulderConfig::default());
                rig.update_free(
                    0.016,
                    &ShoulderInput {
                        position: place,
                        ..ShoulderInput::default()
                    },
                );
                let nonsense = ShoulderInput {
                    position: Vec3::new(x, dt, f32::NAN),
                    look: Vec2::new(dt, x),
                    fov_offset: x,
                    distance_offset: dt,
                };
                rig.update(dt, &nonsense, |sweep| Some(sweep.max_distance * x));
                rig.update(x, &nonsense, |_| Some(dt));
                rig.attend(dt, Vec3::new(x, 0.0, dt), x, dt, x);
                rig.look_along(Vec3::new(x, dt, x));
                // Wild settings for a frame, then sane ones again.
                rig.config = ShoulderConfig {
                    pitch_min: x,
                    pitch_max: dt,
                    pivot_height: x,
                    distance: dt,
                    min_distance: x,
                    cast_radius: dt,
                    fov_y: x,
                    ..ShoulderConfig::default()
                };
                rig.update(0.016, &nonsense, |_| None);
                rig.config = ShoulderConfig::default();
                let sane = ShoulderInput {
                    position: place,
                    ..ShoulderInput::default()
                };
                // Wild but finite settings can leave the camera far
                // away; it comes back at the pace of its own lags.
                for _ in 0..600 {
                    rig.update_free(0.016, &sane);
                }
                let view = rig.update_free(0.016, &sane);
                assert!(
                    view.eye.is_finite() && view.target.is_finite(),
                    "{dt} {x}: {view:?}"
                );
                assert!(
                    (view.eye - place).length() < 10.0,
                    "{dt} {x}: {:?}",
                    view.eye
                );
                assert!(rig.fov_y().is_finite() && rig.boom_length().is_finite());
            }
        }
    }

    #[test]
    fn a_character_briefly_at_the_edge_of_the_number_range_is_followed_back_at_once() {
        let mut rig = ShoulderRig::new(0.3, ShoulderConfig::default());
        let at = |position| ShoulderInput {
            position,
            ..ShoulderInput::default()
        };
        rig.update_free(0.016, &at(Vec3::ZERO));
        for far in [f32::MAX, -f32::MAX] {
            rig.update_free(0.016, &at(Vec3::new(far, far, -far)));
            // Whatever the extreme frame produced, the one after it is a
            // real picture, and a cut brings the camera home at once.
            let view = rig.update_free(0.016, &at(Vec3::ZERO));
            assert!(view.eye.is_finite() && view.target.is_finite(), "{view:?}");
            rig.cut();
            let view = rig.update_free(0.016, &at(Vec3::ZERO));
            assert!(view.eye.length() < 10.0, "{view:?}");
        }
    }

    #[test]
    fn look_input_is_clamped_in_pitch() {
        let mut rig = ShoulderRig::new(0.0, ShoulderConfig::default());
        let input = ShoulderInput {
            look: Vec2::new(0.3, 9.0),
            ..ShoulderInput::default()
        };
        rig.update_free(0.016, &input);
        assert!((rig.pitch - 0.44).abs() < 1e-6);
        assert!((rig.yaw - 0.3).abs() < 1e-6);
        assert!(rig.aim_direction().x > 0.0 && rig.aim_direction().y > 0.0);
    }

    #[test]
    fn a_wall_pulls_the_boom_in_fast_and_lets_it_out_slowly() {
        let config = ShoulderConfig {
            shoulder_offset: 0.0,
            ..ShoulderConfig::default()
        };
        let mut rig = ShoulderRig::new(0.0, config);
        let input = ShoulderInput::default();
        rig.update_free(0.016, &input);
        // A wall 2 m behind the pivot (the plane z = -2).
        let wall = |sweep: &SphereCast| {
            if sweep.direction.z >= -1.0e-6 {
                return None;
            }
            let travel = (sweep.origin.z + 2.0 - sweep.radius) / -sweep.direction.z;
            (travel >= 0.0 && travel <= sweep.max_distance).then_some(travel)
        };
        let mut view = rig.update(0.016, &input, wall);
        assert!(rig.boom_length() < 4.5, "it starts pulling in at once");
        for _ in 0..20 {
            view = rig.update(0.016, &input, wall);
        }
        // Hit at 2 − radius, less the skin.
        let expected = 2.0 - 0.28 - 0.1;
        assert!(
            (rig.boom_length() - expected).abs() < 1e-2,
            "{}",
            rig.boom_length()
        );
        assert!(
            view.eye.z > -2.0 + 0.28,
            "the eye stays in front of the wall"
        );

        // The wall goes away: recovery is much slower than pull-in.
        rig.update_free(0.016, &input);
        let after_one = rig.boom_length();
        assert!(after_one - expected < 0.3, "{after_one}");
        for _ in 0..300 {
            rig.update_free(0.016, &input);
        }
        assert!((rig.boom_length() - 4.5).abs() < 1e-2);
    }

    /// The travel of a sphere swept through a box room before it
    /// touches a wall, the floor or the ceiling.
    fn room(sweep: &SphereCast) -> Option<f32> {
        const LOW: Vec3 = Vec3::new(-3.0, 0.0, -3.0);
        const HIGH: Vec3 = Vec3::new(3.0, 3.2, 3.0);
        let mut nearest: Option<f32> = None;
        let axes = [
            (sweep.origin.x, sweep.direction.x, LOW.x, HIGH.x),
            (sweep.origin.y, sweep.direction.y, LOW.y, HIGH.y),
            (sweep.origin.z, sweep.direction.z, LOW.z, HIGH.z),
        ];
        for (origin, direction, low, high) in axes {
            let travel = if direction > 1.0e-6 {
                (high - sweep.radius - origin) / direction
            } else if direction < -1.0e-6 {
                (low + sweep.radius - origin) / direction
            } else {
                continue;
            };
            let travel = travel.max(0.0);
            if travel <= sweep.max_distance && nearest.is_none_or(|best| travel < best) {
                nearest = Some(travel);
            }
        }
        nearest
    }

    #[test]
    fn spinning_the_view_in_a_small_room_never_puts_the_eye_outside() {
        let mut rig = ShoulderRig::new(0.0, ShoulderConfig::default());
        // Standing near a corner; the room is smaller than the boom.
        let position = Vec3::new(1.8, 0.0, -2.0);
        let mut steps = 0u32;
        for frame in 0..1500u16 {
            let t = f32::from(frame) / 60.0;
            // A fast, uneven spin with the pitch swinging through its
            // whole range.
            let input = ShoulderInput {
                position,
                look: Vec2::new(0.09 + 0.08 * (t * 3.1).sin(), 0.03 * (t * 1.7).cos()),
                ..ShoulderInput::default()
            };
            let view = rig.update(1.0 / 60.0, &input, room);
            let margin = 0.05;
            assert!(
                view.eye.x > -3.0 + margin
                    && view.eye.x < 3.0 - margin
                    && view.eye.z > -3.0 + margin
                    && view.eye.z < 3.0 - margin
                    && view.eye.y > margin
                    && view.eye.y < 3.2 - margin,
                "frame {frame}: eye {:?} left the room",
                view.eye
            );
            steps += 1;
        }
        assert_eq!(steps, 1500);
        assert!(
            rig.boom_length() < 4.5,
            "the room is too small for the full boom"
        );
    }

    #[test]
    fn a_boom_jammed_short_rises_over_the_head_and_hides_the_character() {
        let config = ShoulderConfig {
            shoulder_offset: 0.0,
            ..ShoulderConfig::default()
        };
        let mut rig = ShoulderRig::new(0.0, config);
        let input = ShoulderInput::default();
        // Everything behind the pivot is solid from 0.3 m.
        let jam = |sweep: &SphereCast| (sweep.direction.z < -0.5).then_some(0.3);
        let mut view = rig.update(0.016, &input, jam);
        for _ in 0..60 {
            view = rig.update(0.016, &input, jam);
        }
        assert!((rig.boom_length() - 0.2).abs() < 1e-2);
        let rise = (1.1 - 0.2) * 0.55;
        assert!((view.eye.y - (1.55 + rise)).abs() < 2e-2, "{:?}", view.eye);
        // 0.2 m behind and ~1 m above the head: not hidden; force it
        // closer with no rise to see the flag.
        rig.config.rise_factor = 0.0;
        rig.config.pivot_height = 1.0;
        for _ in 0..60 {
            rig.update(0.016, &input, jam);
        }
        assert!(rig.hide_target());
    }

    #[test]
    fn a_shot_carries_the_rigs_lens() {
        let mut rig = ShoulderRig::new(0.0, ShoulderConfig::default());
        let view = rig.update_free(0.016, &ShoulderInput::default());
        let shot = rig.shot(view);
        assert_eq!(shot.view, view);
        assert_eq!(shot.fov_y, rig.fov_y);
    }
}
