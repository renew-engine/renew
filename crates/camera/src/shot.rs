//! A finished camera pose and the things done to one after a rig has
//! produced it: blending between rigs, shake, field-of-view kicks and a
//! damped look-at.

use crate::smooth::Bound;
use renew_math::{Mat4, Vec2, Vec3, Vec4};

use crate::smooth::{
    delta_angle, direction, factor, finite_or, pitch_of, rotate_about, sane_fov, smoothstep, step,
    turn_toward, unit_or, yaw_of,
};
use crate::{Camera, Projection, ShotCamera, View};

/// What a rig hands a renderer: where the eye is and what it looks at,
/// a roll about the line of sight, and the vertical field of view.
///
/// [`View`] alone cannot roll (its up is fixed); a `Shot` adds the roll
/// beside it rather than changing it, so everything built on `View`
/// keeps working and only consumers that want roll — shake, banking —
/// read [`Shot::matrix`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shot {
    /// Eye and target.
    pub view: View,
    /// Roll about the line of sight, radians. Positive tips the
    /// camera's up toward its right.
    pub roll: f32,
    /// Vertical field of view, radians.
    pub fov_y: f32,
}

impl Shot {
    /// A level shot.
    #[must_use]
    pub fn new(view: View, fov_y: f32) -> Self {
        Self {
            view,
            roll: 0.0,
            fov_y,
        }
    }

    /// The camera's right, up and forward axes with the roll applied.
    #[must_use]
    pub fn axes(&self) -> (Vec3, Vec3, Vec3) {
        let (right, up, forward) = self.view.axes();
        if self.roll == 0.0 {
            return (right, up, forward);
        }
        let (sine, cosine) = self.roll.sin_cos();
        (
            right * cosine - up * sine,
            up * cosine + right * sine,
            forward,
        )
    }

    /// The view matrix, roll included. Equal to [`View::matrix`] when
    /// the roll is zero.
    #[must_use]
    pub fn matrix(&self) -> Mat4 {
        if self.roll == 0.0 {
            return self.view.matrix();
        }
        let (right, up, forward) = self.axes();
        let eye = self.view.eye;
        Mat4::from_cols(
            Vec4::new(right.x, up.x, forward.x, 0.0),
            Vec4::new(right.y, up.y, forward.y, 0.0),
            Vec4::new(right.z, up.z, forward.z, 0.0),
            Vec4::new(-right.dot(eye), -up.dot(eye), -forward.dot(eye), 1.0),
        )
    }

    /// The perspective projection for this shot's field of view.
    ///
    /// This is where a lens becomes a matrix, so this is where it is
    /// made safe: the field of view is limited to `[0.01, 3.1]` radians
    /// (at π the picture turns inside out) and reads as 60° when it is
    /// not finite; an aspect that is not a positive number reads as 1,
    /// a near plane that is not as 0.1, and a far plane not beyond the
    /// near one as a thousand times it.
    #[must_use]
    pub fn projection(&self, aspect: f32, near: f32, far: f32) -> Projection {
        let aspect = if aspect > 0.0 && aspect.is_finite() {
            aspect
        } else {
            1.0
        };
        let near = if near > 0.0 && near.is_finite() {
            near
        } else {
            0.1
        };
        let far = if far > near && far.is_finite() {
            far
        } else {
            near * 1000.0
        };
        Projection::perspective(sane_fov(self.fov_y), aspect, near, far)
    }

    /// The shot with its lens completed: the camera to draw, pick and
    /// cull with, roll included. Use this rather than [`Shot::camera`]
    /// whenever the shot may have been shaken or rolled.
    #[must_use]
    pub fn with_lens(self, aspect: f32, near: f32, far: f32) -> ShotCamera {
        ShotCamera {
            shot: self,
            aspect,
            near,
            far,
        }
    }

    /// The view-projection matrix, roll included.
    #[must_use]
    pub fn view_projection(&self, aspect: f32, near: f32, far: f32) -> Mat4 {
        self.projection(aspect, near, far).matrix() * self.matrix()
    }

    /// The `(view, projection)` pair in the maths crate's convention —
    /// a right-handed view space with the eye looking down −Z, and
    /// [`Mat4::perspective`] — for consumers that take the two
    /// matrices separately and reason in view space (a scene renderer,
    /// a post-processing chain). Roll included. Their product equals
    /// [`Shot::view_projection`].
    #[must_use]
    pub fn matrices(&self, aspect: f32, near: f32, far: f32) -> (Mat4, Mat4) {
        (right_handed_view(self.view.eye, self.axes()), {
            let lens = self.projection(aspect, near, far);
            Mat4::perspective(lens.fov_y_radians, lens.aspect, lens.near, lens.far)
        })
    }

    /// The shot as a [`Camera`]. **The roll is dropped**, because a
    /// `Camera` cannot carry one: its picture, and everything picked or
    /// culled through it, is that of the level shot. For a shot with
    /// roll use [`Shot::with_lens`].
    #[must_use]
    pub fn camera(&self, aspect: f32, near: f32, far: f32) -> Camera {
        Camera {
            view: self.view,
            projection: self.projection(aspect, near, far),
        }
    }

    /// The pose `t` of the way from `from` to `to`: the eye moves in a
    /// straight line; the line of sight turns by heading and pitch
    /// separately — the heading the short way round, the pitch
    /// directly — and the focus distance, roll and field of view
    /// interpolate. `t` is clamped to `[0, 1]` (not-a-number reads as
    /// 0); the ends are returned exactly.
    ///
    /// Heading and pitch are what a camera without roll can turn by.
    /// The shortest arc between two lines of sight is not: for two
    /// cameras on opposite sides of a subject it passes straight down
    /// through the floor, where the picture has no upright.
    #[must_use]
    pub fn blend(from: Self, to: Self, t: f32) -> Self {
        // `bound` puts a NaN on its lower limit.
        let t = t.bound(0.0, 1.0);
        if t <= 0.0 {
            return from;
        }
        if t >= 1.0 {
            return to;
        }
        let from_offset = from.view.target - from.view.eye;
        let to_offset = to.view.target - to.view.eye;
        let from_distance = from_offset.length();
        let to_distance = to_offset.length();
        let ahead = Vec3::new(0.0, 0.0, 1.0);
        let from_direction = unit_or(from_offset, ahead);
        let to_direction = unit_or(to_offset, ahead);
        // A line of sight straight up or down has no heading of its
        // own; it borrows the other end's, so only the pitch moves.
        let (from_yaw, to_yaw) = match (yaw_of(from_direction), yaw_of(to_direction)) {
            (Some(a), Some(b)) => (a, b),
            (Some(a), None) => (a, a),
            (None, Some(b)) => (b, b),
            (None, None) => (0.0, 0.0),
        };
        let from_pitch = pitch_of(from_direction);
        let yaw = from_yaw + delta_angle(from_yaw, to_yaw) * t;
        let pitch = from_pitch + (pitch_of(to_direction) - from_pitch) * t;
        let forward = direction(yaw, pitch);
        let eye = from.view.eye + (to.view.eye - from.view.eye) * t;
        let distance = from_distance + (to_distance - from_distance) * t;
        Self {
            view: View::look_at(eye, eye + forward * distance.max(1.0e-3)),
            roll: from.roll + (to.roll - from.roll) * t,
            fov_y: from.fov_y + (to.fov_y - from.fov_y) * t,
        }
    }

    /// The shot displaced by a shake sample.
    ///
    /// `offset` is metres along the camera's right, up and forward;
    /// `rotation` is radians of pitch (positive looks up), yaw
    /// (positive turns toward screen right) and roll (positive tips up
    /// toward right). The eye moves by the offset and the line of
    /// sight turns about the eye, so near and far objects shake
    /// differently, as they do through a real lens.
    #[must_use]
    pub fn shaken(self, offset: Vec3, rotation: Vec3) -> Self {
        let (right, up, forward) = self.view.axes();
        let eye = self.view.eye + right * offset.x + up * offset.y + forward * offset.z;
        let reach = (self.view.target - self.view.eye).length().max(1.0e-3);
        // Yaw toward screen right is a turn about up taking forward
        // toward right; pitch up is a turn about right taking forward
        // toward up.
        let turned = rotate_about(forward, up, rotation.y);
        let turned = rotate_about(turned, right, -rotation.x);
        Self {
            view: View::look_at(eye, eye + turned * reach),
            roll: self.roll + rotation.z,
            fov_y: self.fov_y,
        }
    }

    /// The shot with its field of view widened by `radians` (clamped
    /// to a usable lens; an offset that is not finite adds nothing).
    #[must_use]
    pub fn with_fov_offset(mut self, radians: f32) -> Self {
        self.fov_y = sane_fov(self.fov_y + finite_or(radians, 0.0));
        self
    }
}

/// The view matrix of the maths crate's convention for an eye with the
/// given screen axes (right, up, forward): view +X is `forward × up`
/// (screen left under this crate's basis), +Y is up, and the eye looks
/// down −Z.
pub(crate) fn right_handed_view(eye: Vec3, axes: (Vec3, Vec3, Vec3)) -> Mat4 {
    let (_, up, forward) = axes;
    let side = forward.cross(up);
    Mat4::from_cols(
        Vec4::new(side.x, up.x, -forward.x, 0.0),
        Vec4::new(side.y, up.y, -forward.y, 0.0),
        Vec4::new(side.z, up.z, -forward.z, 0.0),
        Vec4::new(-side.dot(eye), -up.dot(eye), forward.dot(eye), 1.0),
    )
}

impl Camera {
    /// The `(view, projection)` pair in the maths crate's convention —
    /// a right-handed view space with the eye looking down −Z, and
    /// [`Mat4::perspective`]. Their product equals
    /// [`Camera::view_projection`].
    #[must_use]
    pub fn matrices(&self) -> (Mat4, Mat4) {
        (
            right_handed_view(self.view.eye, self.view.axes()),
            Mat4::perspective(
                self.projection.fov_y_radians,
                self.projection.aspect,
                self.projection.near,
                self.projection.far,
            ),
        )
    }
}

impl crate::LightCamera {
    /// The `(view, projection)` pair in the maths crate's convention —
    /// a right-handed view space with the eye looking down −Z, and
    /// [`Mat4::orthographic`]. Their product equals
    /// [`LightCamera::view_projection`](crate::LightCamera::view_projection).
    #[must_use]
    pub fn matrices(&self) -> (Mat4, Mat4) {
        let (half_width, half_height) = (self.projection.half_width, self.projection.half_height);
        (
            right_handed_view(self.view.eye, self.view.axes()),
            Mat4::orthographic(
                -half_width,
                half_width,
                -half_height,
                half_height,
                self.projection.near,
                self.projection.far,
            ),
        )
    }
}

/// A timed cross-fade between two rigs' shots.
///
/// The blend owns only the clock and the easing; the caller keeps
/// updating both rigs and mixes their shots each frame, so the
/// outgoing rig keeps moving during the blend instead of freezing.
#[derive(Clone, Copy, Debug)]
pub struct Blend {
    /// Length of the blend, seconds. Zero is a cut.
    pub duration: f32,
    /// Shapes the weight; any `fn(f32) -> f32` mapping 0 to 0 and 1 to
    /// 1, such as an easing function.
    pub ease: fn(f32) -> f32,
    elapsed: f32,
}

impl Blend {
    /// A blend of `duration` seconds with a smoothstep ease.
    #[must_use]
    pub fn new(duration: f32) -> Self {
        Self::with_ease(duration, smoothstep)
    }

    /// A blend of `duration` seconds shaped by `ease`.
    #[must_use]
    pub fn with_ease(duration: f32, ease: fn(f32) -> f32) -> Self {
        Self {
            duration,
            ease,
            elapsed: 0.0,
        }
    }

    /// A blend that is already complete.
    #[must_use]
    pub fn finished() -> Self {
        Self {
            duration: 0.0,
            ease: smoothstep,
            elapsed: 0.0,
        }
    }

    /// Starts again from the outgoing shot.
    pub fn restart(&mut self) {
        self.elapsed = 0.0;
    }

    /// Advances by `dt` seconds and returns the eased weight of the
    /// incoming shot.
    pub fn update(&mut self, dt: f32) -> f32 {
        self.elapsed = (self.elapsed + step(dt)).min(self.length());
        self.weight()
    }

    /// The duration made safe: one that is not a number, or is
    /// negative, is a cut.
    fn length(&self) -> f32 {
        if self.duration > 0.0 {
            self.duration
        } else {
            0.0
        }
    }

    /// The eased weight of the incoming shot, `[0, 1]` at the ends.
    #[must_use]
    pub fn weight(&self) -> f32 {
        if self.is_done() {
            1.0
        } else {
            // The easing is the caller's function: whatever it returns
            // is kept inside the blend.
            (self.ease)(self.elapsed / self.length()).bound(0.0, 1.0)
        }
    }

    /// Whether the incoming shot has fully taken over.
    #[must_use]
    pub fn is_done(&self) -> bool {
        self.elapsed >= self.length()
    }

    /// The mixed shot at the current weight.
    #[must_use]
    pub fn mix(&self, from: Shot, to: Shot) -> Shot {
        if self.is_done() {
            to
        } else {
            Shot::blend(from, to, self.weight())
        }
    }
}

/// Keeps the picture continuous when the active rig changes.
///
/// Feed it the live shot of whichever rig is active each frame. When
/// the game switches rigs it calls [`ShotMixer::blend`] first; the
/// mixer then cross-fades from the last picture it showed to the new
/// rig's live shot. The outgoing picture is a frozen snapshot, which is
/// what a cut-scene or menu transition wants; to keep the outgoing rig
/// moving during the fade, update both rigs and use [`Blend::mix`].
#[derive(Clone, Copy, Debug)]
pub struct ShotMixer {
    blend: Blend,
    outgoing: Option<Shot>,
    shown: Option<Shot>,
}

impl Default for ShotMixer {
    fn default() -> Self {
        Self::new()
    }
}

impl ShotMixer {
    /// A mixer showing nothing yet; the first shot fed is shown as is.
    #[must_use]
    pub fn new() -> Self {
        Self {
            blend: Blend::finished(),
            outgoing: None,
            shown: None,
        }
    }

    /// Starts a cross-fade of `duration` seconds from the picture last
    /// shown to whatever is fed from now on, shaped by `ease`.
    pub fn blend(&mut self, duration: f32, ease: fn(f32) -> f32) {
        self.outgoing = self.shown;
        self.blend = Blend::with_ease(duration, ease);
    }

    /// Drops any cross-fade in progress: the next shot fed is shown as
    /// is.
    pub fn cut(&mut self) {
        self.outgoing = None;
        self.blend = Blend::finished();
    }

    /// Whether a cross-fade is in progress.
    #[must_use]
    pub fn is_blending(&self) -> bool {
        self.outgoing.is_some() && !self.blend.is_done()
    }

    /// The shot returned by the last update, if there has been one.
    #[must_use]
    pub fn shown(&self) -> Option<Shot> {
        self.shown
    }

    /// Advances by `dt` seconds and returns the shot to render given
    /// the active rig's `live` shot.
    pub fn update(&mut self, dt: f32, live: Shot) -> Shot {
        self.blend.update(dt);
        let shot = match self.outgoing {
            Some(outgoing) if !self.blend.is_done() => self.blend.mix(outgoing, live),
            _ => {
                self.outgoing = None;
                live
            }
        };
        self.shown = Some(shot);
        shot
    }
}

/// A momentary widening (or narrowing) of the field of view: a boost,
/// an impact, a dash.
///
/// A kick sets a goal that the offset rushes toward (`attack`) while
/// the goal itself drains away (`release`), which gives a fast punch
/// and a slow settle from two time constants.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FovKick {
    /// Time constant of the punch, seconds.
    pub attack: f32,
    /// Time constant of the settle, seconds.
    pub release: f32,
    /// Largest offset magnitude a pile of kicks may reach, radians
    /// (never more than 3.1, whatever this says).
    pub limit: f32,
    goal: f32,
    value: f32,
}

impl Default for FovKick {
    fn default() -> Self {
        Self::new(0.04, 0.35)
    }
}

impl FovKick {
    /// A kick at rest with the given time constants.
    #[must_use]
    pub fn new(attack: f32, release: f32) -> Self {
        Self {
            attack,
            release,
            limit: 0.6,
            goal: 0.0,
            value: 0.0,
        }
    }

    /// Adds `radians` to the goal (negative narrows).
    pub fn kick(&mut self, radians: f32) {
        // No lens can open by more than a half turn.
        let limit = finite_or(self.limit, 0.6).abs().min(3.1);
        self.goal = (self.goal + finite_or(radians, 0.0)).bound(-limit, limit);
    }

    /// Advances by `dt` seconds and returns the field-of-view offset to
    /// add this frame, radians.
    ///
    /// The goal drains exponentially and the offset chases it
    /// exponentially; the pair is advanced by its exact solution (a
    /// difference of two exponentials), so the punch has the same
    /// height and timing at any frame rate.
    pub fn update(&mut self, dt: f32) -> f32 {
        let dt = step(dt);
        if dt <= 0.0 {
            return self.value;
        }
        let lag = |seconds: f32| if seconds > 0.0 { seconds } else { 0.0 };
        let (attack, release) = (lag(self.attack), lag(self.release));
        let goal = self.goal;
        let goal_kept = if release > 0.0 {
            (-dt / release).exp()
        } else {
            0.0
        };
        self.goal = goal * goal_kept;
        self.value = if attack <= 0.0 {
            self.goal
        } else if attack.is_infinite() {
            // An endless attack never gets anywhere.
            self.value
        } else {
            let value_kept = (-dt / attack).exp();
            let ratio = attack / release.max(f32::MIN_POSITIVE);
            if release <= 0.0 {
                self.value * value_kept
            } else if (ratio - 1.0).abs() < 1.0e-4 {
                // Equal time constants: the difference of exponentials
                // degenerates to t·e^(−t/τ) — which is zero, not
                // infinity times zero, once the step dwarfs the lag.
                let lags = dt / attack;
                let ramp = if lags < 100.0 { lags * value_kept } else { 0.0 };
                self.value * value_kept + goal * ramp
            } else {
                self.value * value_kept + goal * (goal_kept - value_kept) / (1.0 - ratio)
            }
        };
        // Time constants at the far ends of the number range can still
        // defeat the arithmetic; the offset then takes the goal.
        self.value = finite_or(self.value, self.goal);
        self.value
    }

    /// The current offset, radians.
    #[must_use]
    pub fn value(&self) -> f32 {
        self.value
    }
}

/// A line of sight that turns toward its subject with a lag, and
/// optionally no faster than a set rate — the aim of a turret camera, a
/// spectator, a dolly.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LookAt {
    /// Time constant of the turn, seconds. Zero locks on.
    pub time_constant: f32,
    /// Fastest turn, radians per second (`f32::INFINITY` for no limit).
    pub max_speed: f32,
    /// Half-angle of the dead zone, radians: while the subject is
    /// within this angle of the line of sight the aim does not move,
    /// and when it leaves, the aim turns only far enough to bring it
    /// back to the edge. Zero aims straight at the subject.
    pub dead_angle: f32,
    direction: Option<Vec3>,
}

impl LookAt {
    /// A look-at with the given lag and no speed limit. The first
    /// update aims straight at the subject.
    #[must_use]
    pub fn new(time_constant: f32) -> Self {
        Self {
            time_constant,
            max_speed: f32::INFINITY,
            dead_angle: 0.0,
            direction: None,
        }
    }

    /// Forgets the current aim, so the next update snaps to its
    /// subject.
    pub fn reset(&mut self) {
        self.direction = None;
    }

    /// The current aim direction, once there is one.
    #[must_use]
    pub fn direction(&self) -> Option<Vec3> {
        self.direction
    }

    /// Advances by `dt` seconds: turns the aim from `eye` toward
    /// `subject` and returns the resulting view, focused at the
    /// subject's distance.
    pub fn update(&mut self, dt: f32, eye: Vec3, subject: Vec3) -> View {
        let offset = subject - eye;
        let distance = offset.length().max(1.0e-3);
        let wanted = unit_or(offset, self.direction.unwrap_or(Vec3::new(0.0, 0.0, 1.0)));
        self.turn(dt, eye, wanted, distance)
    }

    /// Like [`LookAt::update`], but composes the picture: the aim
    /// settles where the subject appears at `frame_at` instead of the
    /// centre.
    ///
    /// `frame_at` is in normalised device coordinates (`x` right, `y`
    /// down, each in `[-1, 1]`): `(0, 0.33)` holds the subject a third
    /// of the way down from the centre, `(-0.33, 0)` on the left third
    /// line. The lens (`fov_y`, `aspect`) is needed to turn a place in
    /// the frame into an angle. The lag, speed limit and dead zone
    /// apply as usual, so this is a soft composition; follow it with
    /// [`keep_in_view`](crate::keep_in_view) for a hard limit.
    pub fn update_framed(
        &mut self,
        dt: f32,
        eye: Vec3,
        subject: Vec3,
        frame_at: Vec2,
        fov_y: f32,
        aspect: f32,
    ) -> View {
        let offset = subject - eye;
        let distance = offset.length().max(1.0e-3);
        let toward = unit_or(offset, self.direction.unwrap_or(Vec3::new(0.0, 0.0, 1.0)));
        let half_height = (fov_y * 0.5).tan();
        let across = frame_at.x * half_height * aspect;
        let above = -frame_at.y * half_height;
        // With the aim `a` and its screen axes `r`, `u`, the subject is
        // seen along `a + r·across + u·above`. Solve for `a` by fixed
        // point: the axes depend on the aim only weakly.
        let reach = (1.0 + across * across + above * above).sqrt();
        let mut wanted = toward;
        if across.is_finite() && above.is_finite() {
            for _ in 0..4 {
                let (right, up, _) = View::look_at(Vec3::ZERO, wanted).axes();
                wanted = unit_or(toward * reach - right * across - up * above, toward);
            }
        }
        self.turn(dt, eye, wanted, distance)
    }

    /// Turns the aim toward the unit direction `wanted` under the lag,
    /// the speed limit and the dead zone.
    fn turn(&mut self, dt: f32, eye: Vec3, wanted: Vec3, distance: f32) -> View {
        let aim = match self.direction {
            None => wanted,
            Some(current) => {
                let angle = current.dot(wanted).clamp(-1.0, 1.0).acos();
                // Only the part of the gap outside the dead zone is
                // closed.
                let excess = (angle - self.dead_angle.max(0.0)).max(0.0);
                let mut turn = excess * factor(self.time_constant, dt);
                let limit = self.max_speed * step(dt);
                if turn > limit {
                    turn = limit;
                }
                if angle > 1.0e-6 && turn > 0.0 {
                    turn_toward(current, wanted, turn / angle)
                } else {
                    current
                }
            }
        };
        self.direction = Some(aim);
        View::look_at(eye, eye + aim * distance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn level(eye: Vec3, target: Vec3) -> Shot {
        Shot::new(View::look_at(eye, target), 1.0)
    }

    #[test]
    fn a_shot_without_roll_is_the_view_and_roll_tips_the_horizon() {
        let mut shot = level(Vec3::new(1.0, 2.0, 3.0), Vec3::new(4.0, 2.5, 9.0));
        assert_eq!(shot.matrix(), shot.view.matrix());
        shot.roll = 0.3;
        let (right, up, forward) = shot.axes();
        assert!(right.dot(up).abs() < 1e-6 && right.dot(forward).abs() < 1e-6);
        assert!(
            up.dot(shot.view.axes().0) > 0.0,
            "positive roll tips up toward right"
        );
        // A point along the rolled up axis lands straight above centre.
        let above = shot
            .matrix()
            .transform_point(shot.view.eye + forward * 5.0 + up);
        assert!(above.x.abs() < 1e-4 && (above.y - 1.0).abs() < 1e-4);
    }

    #[test]
    fn the_maths_convention_pair_multiplies_to_the_same_picture() {
        fn same(a: Mat4, b: Mat4) -> bool {
            a.cols.iter().zip(b.cols).all(|(x, y)| {
                let d = *x - y;
                d.x.abs() + d.y.abs() + d.z.abs() + d.w.abs() < 1e-4
            })
        }
        let view = View::look_at(Vec3::new(3.0, 4.0, -2.0), Vec3::new(-1.0, 0.5, 6.0));
        let mut shot = Shot::new(view, 1.1);
        for roll in [0.0, 0.4] {
            shot.roll = roll;
            let (view_matrix, projection) = shot.matrices(1.6, 0.2, 300.0);
            assert!(same(
                projection * view_matrix,
                shot.view_projection(1.6, 0.2, 300.0)
            ));
            // Right-handed, looking down -Z: a point ahead has negative z.
            let ahead = view_matrix.transform_point(view.target);
            assert!(ahead.z < 0.0 && ahead.x.abs() < 1e-4 && ahead.y.abs() < 1e-4);
        }
        let camera = shot.camera(1.6, 0.2, 300.0);
        let (view_matrix, projection) = camera.matrices();
        assert!(same(projection * view_matrix, camera.view_projection()));
        assert!(same(
            view_matrix,
            Mat4::look_at(view.eye, view.target, Vec3::Y)
        ));
        let light = crate::LightCamera {
            view,
            projection: crate::Orthographic::new(8.0, 5.0, 0.5, 60.0),
        };
        let (view_matrix, projection) = light.matrices();
        assert!(same(projection * view_matrix, light.view_projection()));
    }

    #[test]
    fn blending_returns_the_ends_exactly_and_turns_the_short_way() {
        let a = level(Vec3::ZERO, Vec3::new(0.0, 0.0, 10.0));
        let mut b = level(Vec3::new(4.0, 0.0, 0.0), Vec3::new(14.0, 0.0, 0.0));
        b.fov_y = 2.0;
        assert_eq!(Shot::blend(a, b, 0.0), a);
        assert_eq!(Shot::blend(a, b, 1.0), b);
        let half = Shot::blend(a, b, 0.5);
        assert!((half.view.eye.x - 2.0).abs() < 1e-5);
        assert!((half.fov_y - 1.5).abs() < 1e-5);
        let direction = (half.view.target - half.view.eye).normalize();
        let diagonal = core::f32::consts::FRAC_1_SQRT_2;
        assert!((direction.x - diagonal).abs() < 1e-4 && (direction.z - diagonal).abs() < 1e-4);
        let mut blend = Blend::new(2.0);
        assert!(blend.update(1.0) > 0.49 && !blend.is_done());
        assert!((blend.update(5.0) - 1.0).abs() < 1e-6 && blend.is_done());
        assert_eq!(blend.mix(a, b), b);
    }

    #[test]
    fn the_mixer_fades_from_the_last_picture_to_the_live_shot() {
        let a = level(Vec3::ZERO, Vec3::new(0.0, 0.0, 10.0));
        let b = level(Vec3::new(8.0, 0.0, 0.0), Vec3::new(8.0, 0.0, 10.0));
        let mut mixer = ShotMixer::new();
        assert_eq!(mixer.update(0.1, a), a);
        mixer.blend(1.0, |t| t);
        assert!(mixer.is_blending());
        let quarter = mixer.update(0.25, b);
        assert!((quarter.view.eye.x - 2.0).abs() < 1e-4);
        mixer.update(0.5, b);
        assert_eq!(mixer.update(0.5, b), b);
        assert!(!mixer.is_blending());
        // A blend interrupted by another starts from the mixed picture.
        mixer.blend(1.0, |t| t);
        let mid = mixer.update(0.5, a);
        mixer.blend(1.0, |t| t);
        let next = mixer.update(0.5, b);
        assert!((next.view.eye.x - f32::midpoint(mid.view.eye.x, 8.0)).abs() < 1e-4);
    }

    /// M6: two cameras facing each other across a subject blend round
    /// the horizon, not through the floor.
    #[test]
    fn blending_opposite_shots_turns_by_heading_and_never_dives() {
        let subject = Vec3::new(0.0, 1.0, 0.0);
        for (a_eye, b_eye) in [
            (Vec3::new(0.0, 2.0, -5.0), Vec3::new(0.0, 2.0, 5.0)),
            (Vec3::new(0.0, 2.0, -5.0), Vec3::new(0.44, 2.0, 4.98)),
            (Vec3::new(3.0, 6.0, -1.0), Vec3::new(-4.0, 1.5, 2.0)),
        ] {
            let a = level(a_eye, subject);
            let b = level(b_eye, subject);
            let pitch = |shot: Shot| pitch_of(shot.view.axes().2);
            let (low, high) = (pitch(a).min(pitch(b)), pitch(a).max(pitch(b)));
            let mut previous = a;
            for step in 1..=200u8 {
                let shot = Shot::blend(a, b, f32::from(step) / 200.0);
                let now = pitch(shot);
                assert!(
                    now >= low - 1e-3 && now <= high + 1e-3,
                    "pitch {now} at step {step}"
                );
                let (right, _, forward) = shot.view.axes();
                let (was_right, _, was_forward) = previous.view.axes();
                assert!(
                    right.dot(was_right) > 0.99,
                    "the picture flipped at step {step}"
                );
                // A uniform turn: no frame turns more than twice the
                // average.
                assert!(
                    forward.dot(was_forward) > (2.0 * core::f32::consts::PI / 200.0).cos() - 1e-4
                );
                previous = shot;
            }
        }
        // A blend that starts looking straight down keeps the other
        // end's heading and only raises its pitch.
        let down = level(Vec3::new(0.0, 9.0, 0.0), Vec3::ZERO);
        let ahead = level(Vec3::new(0.0, 2.0, 0.0), Vec3::new(5.0, 2.0, 0.0));
        let half = Shot::blend(down, ahead, 0.5).view.axes().2;
        assert!(half.x > 0.5 && half.z.abs() < 1e-3, "{half:?}");
    }

    /// M4: a rolled shot is projected and picked where it is drawn.
    #[test]
    fn a_rolled_shot_projects_and_picks_where_it_is_drawn() {
        let viewport = renew_math::Rect::from_xywh(0.0, 0.0, 1920.0, 1080.0);
        let mut shot = level(Vec3::new(1.0, 2.0, -3.0), Vec3::new(2.0, 1.5, 10.0));
        let point = shot.view.eye
            + shot.view.axes().2 * 13.5
            + shot.view.axes().0 * 4.0
            + Vec3::new(0.0, 2.0, 0.0);
        for roll in [0.0f32, 0.004, 0.035, 0.2, -1.0] {
            shot.roll = roll;
            let lens = shot.with_lens(16.0 / 9.0, 0.1, 500.0);
            // Where the renderer draws the point: through the matrix.
            let clip = shot
                .view_projection(16.0 / 9.0, 0.1, 500.0)
                .transform(point.extend(1.0));
            let drawn = Vec2::new(
                (clip.x / clip.w * 0.5 + 0.5) * 1920.0,
                (clip.y / clip.w * 0.5 + 0.5) * 1080.0,
            );
            let helper = lens.world_to_screen(viewport, point).unwrap();
            assert!(
                (Vec2::new(helper.x, helper.y) - drawn).length() < 0.05,
                "roll {roll}"
            );
            let ray = lens.screen_to_ray(viewport, drawn);
            let along = (point - ray.origin).dot(ray.direction);
            let miss = (ray.origin + ray.direction * along - point).length();
            assert!(miss < 2e-3, "roll {roll}: the pick misses by {miss}");
            let depth = (point - shot.view.eye).dot(shot.axes().2);
            assert!((lens.screen_to_world(viewport, drawn, depth) - point).length() < 2e-3);
            assert!(lens.frustum().contains_point(point));
            for corner in lens.frustum_corners(1.0, 50.0) {
                let ndc = lens.world_to_ndc(corner).unwrap();
                assert!((ndc.x.abs() - 1.0).abs() < 1e-3 && (ndc.y.abs() - 1.0).abs() < 1e-3);
            }
            assert_eq!(
                lens.view_projection(),
                shot.view_projection(16.0 / 9.0, 0.1, 500.0)
            );
            if roll == 0.0 {
                let plain = shot
                    .camera(16.0 / 9.0, 0.1, 500.0)
                    .world_to_screen(viewport, point)
                    .unwrap();
                assert!((plain - helper).length() < 1e-3);
            }
        }
    }

    /// m12: whatever a rig hands over, the lens that reaches the
    /// matrix is a usable one.
    #[test]
    fn the_lens_is_limited_where_the_matrix_is_built() {
        let mut shot = level(Vec3::ZERO, Vec3::new(0.0, 0.0, 5.0));
        for fov in [
            3.5f32,
            core::f32::consts::PI,
            100.0,
            -1.0,
            0.0,
            f32::NAN,
            f32::INFINITY,
        ] {
            shot.fov_y = fov;
            let lens = shot.projection(f32::NAN, -1.0, 0.0);
            assert!((0.01..=3.1).contains(&lens.fov_y_radians), "{fov}");
            assert!(lens.aspect > 0.0 && lens.near > 0.0 && lens.far > lens.near);
            // A point up and to the right stays up and to the right.
            let ndc = shot
                .with_lens(1.0, 0.1, 100.0)
                .world_to_ndc(Vec3::new(0.01, 0.01, 5.0))
                .unwrap();
            assert!(ndc.x > 0.0 && ndc.y < 0.0, "{fov}: {ndc:?}");
        }
    }

    #[test]
    fn hostile_numbers_never_panic_and_never_poison_a_blend_or_a_kick() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            0.0,
            -1.0,
            1.0e30,
        ];
        let a = level(Vec3::ZERO, Vec3::new(0.0, 0.0, 10.0));
        let b = level(Vec3::new(4.0, 0.0, 0.0), Vec3::new(14.0, 0.0, 0.0));
        for dt in bad {
            for x in bad {
                assert!(Shot::blend(a, b, x).view.eye.is_finite());
                let mut blend = Blend::with_ease(x, |t| 1.0 / t);
                let weight = blend.update(dt);
                assert!((0.0..=1.0).contains(&weight), "{x} {dt}: {weight}");
                assert!(blend.mix(a, b).view.eye.is_finite());
                assert!(blend.update(0.016).is_finite());
                let mut mixer = ShotMixer::new();
                mixer.update(dt, a);
                mixer.blend(x, |t| t * f32::NAN);
                assert!(mixer.update(dt, b).view.eye.is_finite());
                assert!(mixer.update(0.016, b).view.target.is_finite());

                let mut kick = FovKick::new(x, dt);
                kick.limit = x;
                kick.kick(x);
                kick.kick(0.1);
                assert!(kick.update(dt).is_finite(), "{x} {dt}");
                assert!(kick.update(0.016).is_finite() && kick.value().abs() <= 3.2);
                // Equal, vanishing time constants once made 0 × ∞.
                let mut instant = FovKick::new(f32::MIN_POSITIVE, f32::MIN_POSITIVE);
                instant.kick(0.3);
                assert!(instant.update(dt).is_finite() && instant.update(0.016).is_finite());

                let mut aim = LookAt::new(x);
                aim.max_speed = dt;
                aim.dead_angle = x;
                aim.update(dt, Vec3::ZERO, Vec3::new(0.0, 0.0, 5.0));
                let view = aim.update(dt, Vec3::ZERO, Vec3::new(5.0, 1.0, 0.0));
                assert!(view.target.is_finite());
                let framed = aim.update_framed(
                    dt,
                    Vec3::ZERO,
                    Vec3::new(5.0, 1.0, 0.0),
                    Vec2::new(x, dt),
                    x,
                    dt,
                );
                assert!(framed.target.is_finite());

                let shot = Shot {
                    view: a.view,
                    roll: x,
                    fov_y: dt,
                };
                let _ = (
                    shot.matrix(),
                    shot.shaken(Vec3::new(x, dt, x), Vec3::new(dt, x, dt)),
                );
                let lens = shot.with_lens(x, dt, x);
                let viewport = renew_math::Rect::from_xywh(x, dt, x, dt);
                let _ = (
                    lens.view_projection(),
                    lens.matrices(),
                    lens.columns(),
                    lens.world_to_screen(viewport, Vec3::new(x, dt, 1.0)),
                    lens.screen_to_ray(viewport, Vec2::new(x, dt)),
                    lens.screen_to_world(viewport, Vec2::new(dt, x), x),
                    lens.frustum(),
                    lens.frustum_corners(x, dt),
                    lens.projected_size(x, dt, x),
                );
            }
        }
    }

    #[test]
    fn shake_moves_the_eye_in_camera_space_and_turns_about_it() {
        let shot = level(Vec3::ZERO, Vec3::new(0.0, 0.0, 10.0));
        let moved = shot.shaken(Vec3::new(0.5, 0.25, 1.0), Vec3::ZERO);
        // Looking along +Z, screen right is +X.
        assert!((moved.view.eye - Vec3::new(0.5, 0.25, 1.0)).length() < 1e-5);
        let turned = shot.shaken(Vec3::ZERO, Vec3::new(0.1, 0.2, 0.3));
        let direction = (turned.view.target - turned.view.eye).normalize();
        assert!(direction.x > 0.15, "yaw turns toward screen right");
        assert!(direction.y > 0.05, "pitch looks up");
        assert!((turned.roll - 0.3).abs() < 1e-6);
        assert!(((turned.view.target - turned.view.eye).length() - 10.0).abs() < 1e-3);
    }

    #[test]
    fn a_framed_look_at_holds_the_subject_off_centre() {
        let (fov, aspect) = (1.0, 16.0 / 9.0);
        let eye = Vec3::new(2.0, 3.0, -4.0);
        let subject = Vec3::new(-3.0, 1.0, 9.0);
        for frame_at in [
            Vec2::new(0.0, 0.0),
            Vec2::new(-0.33, 0.33),
            Vec2::new(0.6, -0.5),
        ] {
            let mut look = LookAt::new(0.1);
            let mut view = look.update_framed(0.016, eye, subject, frame_at, fov, aspect);
            for _ in 0..200 {
                view = look.update_framed(0.016, eye, subject, frame_at, fov, aspect);
            }
            let camera = Camera {
                view,
                projection: Projection::perspective(fov, aspect, 0.1, 100.0),
            };
            let ndc = camera.world_to_ndc(subject).unwrap();
            assert!(
                (ndc.x - frame_at.x).abs() < 2e-3 && (ndc.y - frame_at.y).abs() < 2e-3,
                "{frame_at:?} -> {ndc:?}"
            );
        }
    }

    #[test]
    fn a_fov_kick_punches_then_settles() {
        let mut kick = FovKick::default();
        kick.kick(0.2);
        let mut peak = 0.0f32;
        for _ in 0..30 {
            peak = peak.max(kick.update(1.0 / 60.0));
        }
        assert!(peak > 0.08 && peak < 0.2, "{peak}");
        // m13: the same punch at any frame rate.
        let run = |fps: u16| {
            let mut kick = FovKick::default();
            kick.kick(0.2);
            let (mut peak, mut at_third) = (0.0f32, 0.0f32);
            for frame in 1..=fps {
                let value = kick.update(1.0 / f32::from(fps));
                peak = peak.max(value);
                if u32::from(frame) * 10 == u32::from(fps) * 3 {
                    at_third = value;
                }
            }
            (peak, at_third)
        };
        let (slow, fast) = (run(30), run(1000));
        assert!((slow.1 - fast.1).abs() < 1e-4, "{slow:?} {fast:?}");
        assert!((slow.0 - fast.0).abs() < 2e-3, "{slow:?} {fast:?}");
        assert!((fast.0 - 0.1512).abs() < 1e-3, "the analytic peak");
        for _ in 0..600 {
            kick.update(1.0 / 60.0);
        }
        assert!(kick.value().abs() < 1e-3);
    }

    #[test]
    fn a_damped_look_at_converges_on_its_subject() {
        let mut look = LookAt::new(0.2);
        let eye = Vec3::new(0.0, 1.0, 0.0);
        let first = look.update(0.016, eye, Vec3::new(0.0, 1.0, 5.0));
        assert!((first.target - Vec3::new(0.0, 1.0, 5.0)).length() < 1e-4);
        let subject = Vec3::new(5.0, 1.0, 0.0);
        let early = look.update(0.016, eye, subject);
        assert!((early.target - subject).length() > 1.0, "it lags");
        let mut view = early;
        for _ in 0..300 {
            view = look.update(0.016, eye, subject);
        }
        assert!((view.target - subject).length() < 1e-2);

        // With a dead zone the aim ignores small moves and stops at the
        // zone's edge for large ones; a speed limit caps the turn.
        let mut lazy = LookAt::new(0.0);
        lazy.dead_angle = 0.2;
        let ahead = Vec3::new(0.0, 1.0, 10.0);
        lazy.update(0.016, eye, ahead);
        let nudged = lazy.update(0.016, eye, Vec3::new(1.0, 1.0, 10.0));
        assert!((nudged.target - nudged.eye).normalize().x.abs() < 1e-6);
        lazy.update(0.016, eye, Vec3::new(10.0, 1.0, 10.0));
        let aim = lazy.direction().unwrap();
        let off = aim.dot(Vec3::new(1.0, 0.0, 1.0).normalize()).acos();
        assert!((off - 0.2).abs() < 1e-4, "{off}");
        let mut slow = LookAt::new(0.0);
        slow.max_speed = 1.0;
        slow.update(0.1, eye, ahead);
        slow.update(0.1, eye, Vec3::new(10.0, 1.0, 0.0));
        let turned = slow
            .direction()
            .unwrap()
            .dot(Vec3::new(0.0, 0.0, 1.0))
            .acos();
        assert!((turned - 0.1).abs() < 1e-4, "{turned}");
    }

    #[test]
    fn a_straight_up_line_of_sight_borrows_the_others_heading() {
        let side = level(Vec3::ZERO, Vec3::new(10.0, 0.0, 0.0));
        let up = level(Vec3::ZERO, Vec3::new(0.0, 10.0, 0.0));
        // Only the pitch moves: the heading stays along +X throughout.
        for (a, b) in [(side, up), (up, side)] {
            let mid = Shot::blend(a, b, 0.5);
            let look = (mid.view.target - mid.view.eye).normalize();
            assert!(
                look.x > 0.5 && look.z.abs() < 1e-4 && look.y > 0.5,
                "{look:?}"
            );
        }
        // Both straight up: nothing to turn, the line stays vertical.
        let other = level(Vec3::new(1.0, 0.0, 0.0), Vec3::new(1.0, 5.0, 0.0));
        let mid = Shot::blend(up, other, 0.5);
        let look = (mid.view.target - mid.view.eye).normalize();
        assert!(look.y > 0.999, "{look:?}");
    }

    #[test]
    fn the_lens_can_be_widened_and_stays_usable() {
        let shot = level(Vec3::ZERO, Vec3::new(0.0, 0.0, 1.0));
        assert!((shot.with_fov_offset(0.25).fov_y - 1.25).abs() < 1e-6);
        assert_eq!(shot.with_fov_offset(f32::NAN).fov_y, 1.0);
        let wide = shot.with_fov_offset(100.0).fov_y;
        assert!(wide < core::f32::consts::PI && wide > 1.0);
    }

    #[test]
    fn a_blend_can_be_restarted_and_a_mixer_and_look_at_can_be_reset() {
        let mut blend = Blend::with_ease(1.0, |t| t);
        blend.update(1.0);
        assert!(blend.is_done());
        blend.restart();
        assert!(!blend.is_done());
        assert_eq!(blend.weight(), 0.0);

        assert!(!ShotMixer::default().is_blending());

        let mut aim = LookAt::new(0.5);
        let eye = Vec3::ZERO;
        aim.update(0.016, eye, Vec3::new(0.0, 0.0, 10.0));
        assert!(aim.direction().is_some());
        aim.reset();
        assert!(aim.direction().is_none());
        let view = aim.update(0.016, eye, Vec3::new(10.0, 0.0, 0.0));
        assert!((view.target - view.eye).normalize().x > 0.999);
    }
}
