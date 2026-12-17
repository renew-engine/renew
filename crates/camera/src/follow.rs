//! The follow rig: a chase camera behind a moving target whose framing
//! reacts to speed.

use crate::smooth::Bound;
use renew_math::{Vec3, clamp01};

use crate::smooth::{
    UP, approach, approach_vec, delta_angle, direction, factor, finite_or, finite_vec_or, pitch_of,
    sane_fov, step, unit_or, wrap_yaw, yaw_of,
};
use crate::{Shot, View};

/// A quantity that depends on speed: one value at rest, another at
/// full speed, interpolated by the rig's *pull* (0 at rest, 1 at full
/// speed, beyond 1 if the rig is allowed to extrapolate).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Envelope {
    /// Value at pull 0.
    pub rest: f32,
    /// Value at pull 1.
    pub full: f32,
}

impl Envelope {
    /// An envelope from `rest` to `full`.
    #[must_use]
    pub const fn new(rest: f32, full: f32) -> Self {
        Self { rest, full }
    }

    /// An envelope that does not react to speed.
    #[must_use]
    pub const fn fixed(value: f32) -> Self {
        Self {
            rest: value,
            full: value,
        }
    }

    /// The value at `pull`. Not clamped: a pull above one extrapolates.
    #[must_use]
    pub fn at(self, pull: f32) -> f32 {
        self.rest + (self.full - self.rest) * pull
    }
}

/// Framing and feel of a [`FollowRig`]. Lengths are metres, angles
/// radians, lags are exponential time constants in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FollowConfig {
    /// How far behind the target the eye sits.
    pub distance: Envelope,
    /// How far above the target the eye sits.
    pub height: Envelope,
    /// How far ahead of the target the camera aims.
    pub look_ahead: Envelope,
    /// Vertical field of view.
    pub fov_y: Envelope,
    /// Height of the aim point above the target's origin.
    pub look_height: f32,
    /// Forward speed (metres per second) at which the pull reaches 1.
    pub full_speed: f32,
    /// Smallest pull: the framing never comes closer than this, even
    /// standing still.
    pub pull_floor: f32,
    /// Largest pull. 1 stops widening at full speed; a larger value
    /// (or `f32::INFINITY`) lets a boost past full speed pull further.
    pub pull_ceiling: f32,
    /// Lag of the pull behind the speed, so the framing breathes
    /// rather than twitches.
    pub pull_lag: f32,
    /// Lag of the eye behind where it should be.
    pub position_lag: f32,
    /// Lag of the rig's heading behind the target's.
    pub rotation_lag: f32,
    /// How much of the target's own pitch the rig tilts with, `[0, 1]`:
    /// at 0 the eye stays level behind the target; above it the whole
    /// rig leans with a slope, so a climb does not fill the picture
    /// with road and a descent does not lose the ground ahead.
    pub slope_follow: f32,
    /// Largest tilt `slope_follow` may produce, radians.
    pub slope_limit: f32,
    /// Lag of the aim point.
    pub look_lag: f32,
    /// How much of the target's own motion the camera is carried with,
    /// `[0, 1]`. At 1 the lags act in the frame moving with the target:
    /// no trailing at a steady speed, only on changes. At 0 they act in
    /// world space and the eye trails by speed times `position_lag`.
    pub carry: f32,
    /// Where the look-ahead points, `[0, 1]`: 0 along the rig's
    /// heading, 1 along the target's velocity (leans into slides).
    pub velocity_look: f32,
    /// Multiplies every length (distance, height, look-ahead) without
    /// touching angles — one knob for "closer" and "further" presets.
    pub scale: f32,
    /// The eye is never lower than this above the target's origin.
    pub min_eye_height: f32,
    /// A target that moves further than this in one update has
    /// teleported: the rig cuts instead of swinging across the world.
    pub teleport_distance: f32,
    /// The target is never allowed to appear smaller than this share
    /// of its size at the pull floor, `[0, 1]`; zero turns the rule
    /// off. Past that point the lengths stop growing while the lens
    /// keeps widening, so speed still reads but the target stays
    /// readable on a small screen.
    pub min_apparent_share: f32,
    /// Occlusion dodge: the most the eye may rise to clear an obstacle.
    pub dodge_rise: f32,
    /// Occlusion dodge: the smallest fraction of its distance to the
    /// target the eye may be pulled in to, `(0, 1]`.
    pub dodge_pull: f32,
    /// Occlusion dodge: how many positions are tried on the way up and
    /// on the way in (at least one, at most 32).
    pub dodge_steps: u32,
    /// Occlusion dodge: lag moving out of the way.
    pub dodge_in_lag: f32,
    /// Occlusion dodge: lag returning once the way is clear.
    pub dodge_out_lag: f32,
    /// Occlusion dodge: how long the way must stay clear before the
    /// eye starts to return, seconds — stops flicker behind railings.
    pub dodge_hold: f32,
}

impl Default for FollowConfig {
    fn default() -> Self {
        Self {
            distance: Envelope::new(6.0, 10.0),
            height: Envelope::new(2.5, 3.5),
            look_ahead: Envelope::new(2.0, 6.0),
            fov_y: Envelope::new(core::f32::consts::FRAC_PI_3, 1.308_997),
            look_height: 1.0,
            full_speed: 30.0,
            pull_floor: 0.0,
            pull_ceiling: 1.0,
            pull_lag: 0.6,
            position_lag: 0.12,
            rotation_lag: 0.18,
            slope_follow: 0.0,
            slope_limit: 0.6,
            look_lag: 0.1,
            carry: 1.0,
            velocity_look: 0.0,
            scale: 1.0,
            min_eye_height: 0.5,
            teleport_distance: 25.0,
            min_apparent_share: 0.0,
            dodge_rise: 4.0,
            dodge_pull: 0.35,
            dodge_steps: 4,
            dodge_in_lag: 0.06,
            dodge_out_lag: 0.5,
            dodge_hold: 0.4,
        }
    }
}

/// The most positions one occlusion dodge tries in each direction,
/// whatever the configuration asks for: each is a probe into the
/// caller's world.
const MAX_DODGE_STEPS: u32 = 32;

/// What a [`FollowRig`] needs to know about its target each frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FollowTarget {
    /// The target's origin, world space.
    pub position: Vec3,
    /// The direction the camera should sit behind (only its horizontal
    /// part is used; need not be unit). Usually the target's facing;
    /// a caller may pass the travel direction while the target is
    /// airborne or tumbling so a flip never swings the view.
    pub forward: Vec3,
    /// The target's velocity, metres per second.
    pub velocity: Vec3,
}

/// A chase camera.
///
/// The eye sits behind and above the target along a smoothed heading;
/// the aim leads the target. Distance, height, look-ahead and field of
/// view are [`Envelope`]s over the *pull* — forward speed as a share of
/// [`FollowConfig::full_speed`], smoothed — so the picture tightens at
/// low speed and opens up at high speed. Reversing does not swing the
/// camera round: the heading follows `forward`, not the velocity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FollowRig {
    /// Framing and feel; may be changed between updates.
    pub config: FollowConfig,
    eye: Vec3,
    look: Vec3,
    heading: f32,
    tilt: f32,
    pull: f32,
    fov_y: f32,
    previous_position: Vec3,
    live: bool,
    dodge_rise: f32,
    dodge_keep: f32,
    dodge_timer: f32,
}

impl FollowRig {
    /// A rig that will start at its goal on the first update.
    #[must_use]
    pub fn new(config: FollowConfig) -> Self {
        Self {
            config,
            eye: Vec3::ZERO,
            look: Vec3::ZERO,
            heading: 0.0,
            tilt: 0.0,
            pull: config.pull_floor,
            fov_y: config.fov_y.at(config.pull_floor),
            previous_position: Vec3::ZERO,
            live: false,
            dodge_rise: 0.0,
            dodge_keep: 1.0,
            dodge_timer: 0.0,
        }
    }

    /// A clean cut: the next update starts at its goal with nothing in
    /// flight. Call after a respawn, a restart or a teleport.
    pub fn cut(&mut self) {
        self.live = false;
    }

    /// The current vertical field of view, radians.
    #[must_use]
    pub fn fov_y(&self) -> f32 {
        self.fov_y
    }

    /// The current smoothed pull.
    #[must_use]
    pub fn pull(&self) -> f32 {
        self.pull
    }

    /// The rig's smoothed heading, as a yaw in radians.
    #[must_use]
    pub fn heading(&self) -> f32 {
        self.heading
    }

    /// `view` paired with the rig's current field of view.
    #[must_use]
    pub fn shot(&self, view: View) -> Shot {
        Shot::new(view, self.fov_y)
    }

    /// Advances by `dt` seconds and returns the view.
    pub fn update(&mut self, dt: f32, target: &FollowTarget) -> View {
        self.advance(dt, target, None)
    }

    /// Advances by `dt` seconds, keeping the target in sight.
    ///
    /// `occluded(from, to)` answers whether the straight line from the
    /// target's aim point to a candidate eye position is blocked by
    /// something that stays put. When the eye's line is blocked the eye
    /// first rises, then pulls in, to the first clear position; it
    /// moves out of the way quickly, holds for
    /// [`FollowConfig::dodge_hold`] once clear, and eases back. The
    /// probe is called at most `1 + 2 × dodge_steps` times per update
    /// (`dodge_steps` counting as at most 32).
    pub fn update_with_occlusion(
        &mut self,
        dt: f32,
        target: &FollowTarget,
        mut occluded: impl FnMut(Vec3, Vec3) -> bool,
    ) -> View {
        self.advance(dt, target, Some(&mut occluded))
    }

    fn advance(
        &mut self,
        dt: f32,
        target: &FollowTarget,
        occluded: Option<&mut dyn FnMut(Vec3, Vec3) -> bool>,
    ) -> View {
        let dt = step(dt);
        let config = self.config;
        // State that has been poisoned (by settings since corrected)
        // is rebuilt from the goal, as after a cut.
        if !(self.eye.is_finite()
            && self.look.is_finite()
            && self.heading.is_finite()
            && self.pull.is_finite()
            && self.tilt.is_finite()
            && self.dodge_rise.is_finite()
            && self.dodge_keep.is_finite())
        {
            self.live = false;
            self.heading = 0.0;
            self.dodge_rise = 0.0;
            self.dodge_keep = 1.0;
        }
        // A target that is not at a real place is read as not having
        // moved; a velocity that is not finite as standing still.
        let target = &FollowTarget {
            position: finite_vec_or(target.position, self.previous_position),
            forward: target.forward,
            velocity: finite_vec_or(target.velocity, Vec3::ZERO),
        };
        let travelled = target.position - self.previous_position;
        let snap = !self.live || travelled.length() > config.teleport_distance;

        // Heading: the target's facing on the ground plane, followed
        // the short way round.
        let facing = yaw_of(target.forward).unwrap_or(self.heading);
        if snap {
            self.heading = facing;
        } else {
            self.heading = wrap_yaw(
                self.heading + delta_angle(self.heading, facing) * factor(config.rotation_lag, dt),
            );
        }
        let level = direction(self.heading, 0.0);
        let limit = config.slope_limit.abs();
        let tilt_goal =
            (pitch_of(target.forward) * clamp01(config.slope_follow)).bound(-limit, limit);
        self.tilt = if snap {
            tilt_goal
        } else {
            approach(self.tilt, tilt_goal, config.rotation_lag, dt)
        };
        // The rig's own frame, leaned with the slope: `behind` points
        // from the eye's side toward the target's nose, `over` is the
        // rig's up.
        let (tilt_sine, tilt_cosine) = self.tilt.sin_cos();
        let behind = level * tilt_cosine + UP * tilt_sine;
        let over = UP * tilt_cosine - level * tilt_sine;

        // Pull: forward speed along the nose; backing up does not
        // widen the picture.
        let forward_speed = target.velocity.dot(direction(facing, 0.0)).max(0.0);
        let ceiling = config.pull_ceiling.max(config.pull_floor);
        let pull_goal =
            (forward_speed / config.full_speed.max(1.0e-3)).bound(config.pull_floor, ceiling);
        self.pull = if snap {
            pull_goal
        } else {
            // The pull lives between its floor and ceiling whatever it
            // was before the settings changed.
            approach(self.pull, pull_goal, config.pull_lag, dt).bound(config.pull_floor, ceiling)
        };

        // Lengths that settings have made meaningless fall back to
        // something that still gives a picture.
        let scale = finite_or(config.scale, 1.0);
        let mut distance = finite_or(config.distance.at(self.pull) * scale, 1.0);
        let mut height = finite_or(config.height.at(self.pull) * scale, 0.0);
        let mut ahead = finite_or(config.look_ahead.at(self.pull) * scale, 0.0);
        self.fov_y = sane_fov(config.fov_y.at(self.pull));
        if config.min_apparent_share > 0.0 {
            let floor = config.pull_floor;
            let rest = apparent_size(
                (config.distance.at(floor) * scale).hypot(config.height.at(floor) * scale),
                config.fov_y.at(floor),
            );
            let smallest = rest * config.min_apparent_share.min(1.0);
            let now = apparent_size(distance.hypot(height), self.fov_y);
            if now < smallest {
                let shrink = now / smallest;
                distance *= shrink;
                height *= shrink;
                ahead *= shrink;
            }
        }

        let eye_goal = target.position - behind * distance + over * height;
        let ground_velocity = Vec3::new(target.velocity.x, 0.0, target.velocity.z);
        let travel = if ground_velocity.length_squared() > 0.25 {
            unit_or(ground_velocity, level)
        } else {
            level
        };
        let lean = clamp01(config.velocity_look);
        let ahead_level = unit_or(level * (1.0 - lean) + travel * lean, level);
        let ahead_direction = ahead_level * tilt_cosine + UP * tilt_sine;
        let aim = target.position + UP * finite_or(config.look_height, 0.0);
        let look_goal = aim + ahead_direction * ahead;

        if snap {
            self.eye = eye_goal;
            self.look = look_goal;
        } else {
            let carried = travelled * clamp01(config.carry);
            self.eye = approach_vec(self.eye + carried, eye_goal, config.position_lag, dt);
            self.look = approach_vec(self.look + carried, look_goal, config.look_lag, dt);
        }
        self.eye.y = self.eye.y.max(target.position.y + config.min_eye_height);
        self.previous_position = target.position;
        self.live = true;

        let mut eye = self.dodge(dt, snap, aim, occluded);
        // Pulling in toward the target must not take the eye under it.
        eye.y = eye.y.max(target.position.y + config.min_eye_height);
        View::look_at(eye, self.look)
    }

    /// The eye after occlusion avoidance.
    fn dodge(
        &mut self,
        dt: f32,
        snap: bool,
        aim: Vec3,
        occluded: Option<&mut dyn FnMut(Vec3, Vec3) -> bool>,
    ) -> Vec3 {
        let config = self.config;
        let base = self.eye;
        let place = |rise: f32, keep: f32| aim + (base + UP * rise - aim) * keep;
        let max_rise = config.dodge_rise.max(0.0);
        let min_keep = config.dodge_pull.bound(0.05, 1.0);
        let mut wanted = (0.0f32, 1.0f32);
        if let Some(probe) = occluded
            && probe(aim, place(0.0, 1.0))
        {
            let steps = config.dodge_steps.clamp(1, MAX_DODGE_STEPS);
            #[allow(clippy::cast_precision_loss, reason = "step counts are tiny")]
            let fraction = |step: u32| step as f32 / steps as f32;
            wanted = (max_rise, min_keep);
            let mut found = false;
            for step in 1..=steps {
                let rise = max_rise * fraction(step);
                if !probe(aim, place(rise, 1.0)) {
                    wanted = (rise, 1.0);
                    found = true;
                    break;
                }
            }
            if !found {
                for step in 1..=steps {
                    let keep = 1.0 - (1.0 - min_keep) * fraction(step);
                    if !probe(aim, place(max_rise, keep)) {
                        wanted = (max_rise, keep);
                        break;
                    }
                }
            }
        }
        // The current dodge is still needed while the wanted one is at
        // least as large; the hold counts from when that stops.
        let needed = wanted.0 >= self.dodge_rise - 1.0e-3 && wanted.1 <= self.dodge_keep + 1.0e-3;
        if snap {
            // After a cut the eye starts where it would have dodged to,
            // with no climb to watch.
            self.dodge_rise = wanted.0;
            self.dodge_keep = wanted.1;
            self.dodge_timer = 0.0;
        } else if needed {
            self.dodge_timer = config.dodge_hold;
            self.dodge_rise = approach(self.dodge_rise, wanted.0, config.dodge_in_lag, dt);
            self.dodge_keep = approach(self.dodge_keep, wanted.1, config.dodge_in_lag, dt);
        } else {
            self.dodge_timer -= dt;
            if self.dodge_timer <= 0.0 {
                self.dodge_rise = approach(self.dodge_rise, wanted.0, config.dodge_out_lag, dt);
                self.dodge_keep = approach(self.dodge_keep, wanted.1, config.dodge_out_lag, dt);
            }
        }
        place(self.dodge_rise, self.dodge_keep)
    }
}

/// How large a target appears, as a relative number, from an eye
/// `distance` away through a lens of vertical field of view `fov_y`:
/// `1 / (distance × tan(fov_y / 2))`. Comparing two framings' values
/// tells how much smaller the target got — useful for capping how far
/// a speed envelope may shrink it.
#[must_use]
pub fn apparent_size(distance: f32, fov_y: f32) -> f32 {
    1.0 / (distance.max(1.0e-6) * (fov_y * 0.5).tan().max(1.0e-6))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn racing() -> FollowConfig {
        FollowConfig {
            distance: Envelope::new(15.0, 58.0),
            height: Envelope::new(5.5, 16.0),
            look_ahead: Envelope::new(8.0, 26.0),
            fov_y: Envelope::new(54f32.to_radians(), 84f32.to_radians()),
            full_speed: 60.0,
            ..FollowConfig::default()
        }
    }

    fn still(position: Vec3) -> FollowTarget {
        FollowTarget {
            position,
            forward: Vec3::new(0.0, 0.0, 1.0),
            velocity: Vec3::ZERO,
        }
    }

    #[test]
    fn the_rig_starts_at_its_goal_and_converges_after_a_turn() {
        let mut rig = FollowRig::new(racing());
        let at = Vec3::new(10.0, 1.0, -4.0);
        let view = rig.update(0.016, &still(at));
        assert!((view.eye - (at + Vec3::new(0.0, 5.5, -15.0))).length() < 1e-4);
        assert!((view.target - (at + Vec3::new(0.0, 1.0, 8.0))).length() < 1e-4);
        assert!((rig.fov_y() - 54f32.to_radians()).abs() < 1e-6);

        // The target turns to face +X: the eye swings round behind it.
        let turned = FollowTarget {
            forward: Vec3::new(1.0, 0.0, 0.0),
            ..still(at)
        };
        let early = rig.update(0.016, &turned);
        assert!(
            (early.eye - (at + Vec3::new(-15.0, 5.5, 0.0))).length() > 5.0,
            "it lags"
        );
        let mut view = early;
        for _ in 0..600 {
            view = rig.update(0.016, &turned);
        }
        assert!((view.eye - (at + Vec3::new(-15.0, 5.5, 0.0))).length() < 1e-2);
        assert!((view.target - (at + Vec3::new(8.0, 1.0, 0.0))).length() < 1e-2);
    }

    #[test]
    fn speed_opens_the_framing_along_the_envelopes() {
        let mut rig = FollowRig::new(racing());
        let mut position = Vec3::ZERO;
        let mut view = rig.update(0.016, &still(position));
        let velocity = Vec3::new(0.0, 0.0, 60.0);
        for _ in 0..1200 {
            position += velocity * 0.01;
            view = rig.update(
                0.01,
                &FollowTarget {
                    position,
                    forward: Vec3::new(0.0, 0.0, 1.0),
                    velocity,
                },
            );
        }
        assert!((rig.pull() - 1.0).abs() < 1e-3);
        assert!((rig.fov_y() - 84f32.to_radians()).abs() < 1e-3);
        // Carried with the target: no trailing at a steady speed.
        assert!((view.eye - (position + Vec3::new(0.0, 16.0, -58.0))).length() < 0.05);
        assert!((view.target - (position + Vec3::new(0.0, 1.0, 26.0))).length() < 0.05);

        // In world space the same lag trails by speed times lag.
        let mut trailing = FollowRig::new(FollowConfig {
            carry: 0.0,
            pull_lag: 0.0,
            ..racing()
        });
        let mut position = Vec3::ZERO;
        let mut view = trailing.update(0.01, &still(position));
        for _ in 0..600 {
            position += velocity * 0.01;
            view = trailing.update(
                0.01,
                &FollowTarget {
                    position,
                    forward: Vec3::new(0.0, 0.0, 1.0),
                    velocity,
                },
            );
        }
        let behind = position.z - view.eye.z - 58.0;
        assert!((behind - 60.0 * 0.12).abs() < 0.5, "{behind}");
    }

    #[test]
    fn the_apparent_size_floor_stops_the_target_shrinking() {
        let config = FollowConfig {
            min_apparent_share: 0.72,
            pull_lag: 0.0,
            ..racing()
        };
        let mut rig = FollowRig::new(config);
        let rest = rig.update(0.016, &still(Vec3::ZERO));
        let rest_size = apparent_size((rest.eye - Vec3::ZERO).length(), rig.fov_y());
        rig.cut();
        let fast = rig.update(
            0.016,
            &FollowTarget {
                position: Vec3::ZERO,
                forward: Vec3::new(0.0, 0.0, 1.0),
                velocity: Vec3::new(0.0, 0.0, 60.0),
            },
        );
        let fast_size = apparent_size((fast.eye - Vec3::ZERO).length(), rig.fov_y());
        assert!(
            (rig.fov_y() - 84f32.to_radians()).abs() < 1e-5,
            "the lens still widens"
        );
        assert!(
            (fast_size / rest_size - 0.72).abs() < 1e-3,
            "{}",
            fast_size / rest_size
        );
        assert!(fast.eye.z > -58.0, "the lengths pulled in");
    }

    #[test]
    fn the_rig_leans_with_a_slope_when_asked() {
        let mut rig = FollowRig::new(FollowConfig {
            slope_follow: 1.0,
            ..racing()
        });
        // Climbing at 0.3 rad.
        let climbing = FollowTarget {
            position: Vec3::ZERO,
            forward: Vec3::new(0.0, 0.3f32.sin(), 0.3f32.cos()),
            velocity: Vec3::ZERO,
        };
        let view = rig.update(0.016, &climbing);
        // The eye is the level eye rotated 0.3 rad about the target's
        // side axis: lower and still 15 behind, 5.5 over.
        let behind = Vec3::new(0.0, 0.3f32.sin(), 0.3f32.cos());
        let over = Vec3::new(0.0, 0.3f32.cos(), -(0.3f32.sin()));
        assert!((view.eye - (over * 5.5 - behind * 15.0)).length() < 1e-4);
        assert!(view.target.y > 1.0, "it looks up the slope");
        let level = FollowRig::new(racing()).update(0.016, &climbing);
        assert!((level.eye - Vec3::new(0.0, 5.5, -15.0)).length() < 1e-4);
    }

    /// m14: a probe count from configuration is capped.
    #[test]
    fn the_occlusion_dodge_makes_a_bounded_number_of_probes() {
        let mut rig = FollowRig::new(FollowConfig {
            dodge_steps: u32::MAX,
            ..racing()
        });
        rig.update(0.016, &still(Vec3::ZERO));
        let mut probes = 0u32;
        rig.update_with_occlusion(0.016, &still(Vec3::ZERO), |_, _| {
            probes += 1;
            true
        });
        assert_eq!(probes, 65);
    }

    /// m11 and the class: the heading stays wrapped, and no input
    /// poisons the rig.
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
                let mut rig = FollowRig::new(racing());
                rig.update(0.016, &still(Vec3::new(1.0, 0.0, 2.0)));
                let nonsense = FollowTarget {
                    position: Vec3::new(x, dt, f32::NAN),
                    forward: Vec3::new(dt, x, dt),
                    velocity: Vec3::new(x, x, dt),
                };
                rig.update(dt, &nonsense);
                rig.update_with_occlusion(x, &nonsense, |from, to| from.x > to.x);
                rig.config = FollowConfig {
                    distance: Envelope::new(x, dt),
                    fov_y: Envelope::new(dt, x),
                    scale: x,
                    full_speed: dt,
                    pull_floor: x,
                    pull_ceiling: dt,
                    slope_follow: x,
                    slope_limit: dt,
                    teleport_distance: x,
                    min_apparent_share: 0.7,
                    dodge_rise: dt,
                    dodge_pull: x,
                    ..racing()
                };
                rig.update_with_occlusion(0.016, &nonsense, |_, _| true);
                rig.config = racing();
                let place = Vec3::new(1.0, 0.0, 2.0);
                // Wild but finite settings can leave the camera
                // anywhere; a cut brings it straight back.
                rig.cut();
                rig.update(0.016, &still(place));
                let view = rig.update(0.016, &still(place));
                assert!(
                    view.eye.is_finite() && view.target.is_finite(),
                    "{dt} {x}: {view:?}"
                );
                assert!((view.eye - place).length() < 100.0 && rig.fov_y().is_finite());
                assert!(rig.heading().abs() <= 3.2 && rig.pull().is_finite());
            }
        }
    }

    #[test]
    fn reversing_does_not_widen_and_a_teleport_cuts() {
        let mut rig = FollowRig::new(racing());
        let mut position = Vec3::ZERO;
        rig.update(0.016, &still(position));
        for _ in 0..300 {
            position.z -= 0.2;
            rig.update(
                0.016,
                &FollowTarget {
                    position,
                    forward: Vec3::new(0.0, 0.0, 1.0),
                    velocity: Vec3::new(0.0, 0.0, -12.5),
                },
            );
        }
        assert!(rig.pull().abs() < 1e-6);
        let far = Vec3::new(500.0, 0.0, 500.0);
        let view = rig.update(0.016, &still(far));
        assert!((view.eye - (far + Vec3::new(0.0, 5.5, -15.0))).length() < 1e-3);
    }

    #[test]
    fn a_blocked_eye_rises_then_returns_after_the_hold() {
        let mut rig = FollowRig::new(FollowConfig {
            dodge_rise: 8.0,
            ..racing()
        });
        let target = still(Vec3::ZERO);
        rig.update(0.016, &target);
        // A wall whose top is 9 units up blocks any eye below it.
        let wall = |_from: Vec3, to: Vec3| to.y < 9.0;
        let mut view = rig.update_with_occlusion(0.016, &target, wall);
        for _ in 0..120 {
            view = rig.update_with_occlusion(0.016, &target, wall);
        }
        assert!(view.eye.y >= 9.0 - 0.05, "{:?}", view.eye);
        // Clear again: held for a moment, then back down.
        let held = rig.update_with_occlusion(0.016, &target, |_, _| false);
        assert!(held.eye.y >= 9.0 - 0.05);
        for _ in 0..600 {
            view = rig.update_with_occlusion(0.016, &target, |_, _| false);
        }
        assert!((view.eye.y - 5.5).abs() < 1e-2);
        assert!(apparent_size(10.0, 1.0) > apparent_size(20.0, 1.0));
    }

    #[test]
    fn a_wall_that_rising_cannot_clear_makes_the_eye_pull_in() {
        let mut rig = FollowRig::new(FollowConfig {
            dodge_rise: 4.0,
            dodge_pull: 0.25,
            dodge_steps: 8,
            ..racing()
        });
        let target = still(Vec3::ZERO);
        let clear = rig.update(0.016, &target);
        let from_aim = |eye: Vec3| (eye - Vec3::ZERO).length();
        // Anything farther than ten units from the target is blocked,
        // however high the eye goes.
        let wall = |_from: Vec3, to: Vec3| to.length() > 10.0;
        let mut view = clear;
        for _ in 0..120 {
            view = rig.update_with_occlusion(0.016, &target, wall);
        }
        assert!(from_aim(clear.eye) > 10.0);
        assert!(
            from_aim(view.eye) < from_aim(clear.eye) - 3.0,
            "{:?} vs {:?}",
            view.eye,
            clear.eye
        );
        let _ = rig.shot(view);
    }

    #[test]
    fn a_shot_carries_the_rigs_lens() {
        let mut rig = FollowRig::new(racing());
        let view = rig.update(0.016, &still(Vec3::ZERO));
        assert_eq!(rig.shot(view).fov_y, rig.fov_y());
        assert_eq!(Envelope::fixed(3.0).at(0.7), 3.0);
        assert_eq!(Envelope::fixed(3.0), Envelope::new(3.0, 3.0));
    }
}
