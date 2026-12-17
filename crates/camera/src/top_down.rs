//! The top-down rig: a tilted camera high above a point on the ground —
//! strategy maps, city streets, isometric dioramas.

use crate::smooth::Bound;
use crate::smooth::{PITCH_LIMIT, yaw_toward_screen_right};
use renew_math::{Rect, Vec2, Vec3};

use crate::smooth::{
    approach, approach_vec, direction, finite_or, finite_vec_or, finite_vec2, sane_fov, step,
    wrap_yaw,
};
use crate::{Orthographic, View};

/// Geometry and feel of a [`TopDownRig`]. Lengths are metres, angles
/// radians, lags are exponential time constants in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TopDownConfig {
    /// Shallowest tilt the tilt input may reach (angle of the line of
    /// sight below the horizon).
    pub pitch_min: f32,
    /// Steepest tilt the tilt input may reach.
    pub pitch_max: f32,
    /// Closest zoom: smallest distance.
    pub distance_min: f32,
    /// Furthest zoom: largest distance.
    pub distance_max: f32,
    /// Fraction of the distance one zoom step removes.
    pub zoom_step: f32,
    /// Lag of the distance behind its goal. Keep it equal to
    /// `focus_lag` and the ground under the pointer stays put for the
    /// whole of a zoom, not only at its end.
    pub zoom_lag: f32,
    /// Lag of the focus point behind its goal.
    pub focus_lag: f32,
    /// Pan speed at full input, in visible screen heights per second —
    /// so panning feels the same at every zoom.
    pub pan_speed: f32,
    /// Width in pixels of the band along each viewport edge where the
    /// pointer pans the view; zero turns edge panning off.
    pub edge_margin: f32,
    /// Where the focus may go on the ground: `x` is world X, `y` is
    /// world Z. `None` is unbounded.
    pub bounds: Option<Rect>,
    /// Vertical field of view of the lens.
    pub fov_y: f32,
    /// The field of view the distances were tuned for, when different
    /// from the lens. A longer lens from further back keeps the same
    /// framing at the focus but flattens perspective, so figures near
    /// the screen edges stand upright; the eye then stands
    /// `tan(framing / 2) / tan(fov / 2)` times further than `distance`.
    pub framing_fov_y: Option<f32>,
    /// Whether the picture is orthographic (a true isometric view).
    /// Use [`TopDownRig::orthographic`] for the projection.
    pub orthographic: bool,
    /// Most the camera may steepen to see over an obstacle.
    pub lift_max: f32,
    /// Steepest tilt the lift may reach.
    pub lift_ceiling: f32,
    /// How fast the camera steepens while blocked, radians per second.
    pub lift_rise_rate: f32,
    /// How fast it settles back, radians per second.
    pub lift_fall_rate: f32,
    /// How long the way must be clear before it settles back, seconds.
    pub lift_fall_delay: f32,
    /// The camera only settles back if the view this much shallower
    /// is clear too — hysteresis against hunting at an obstacle's rim.
    pub lift_fall_check: f32,
}

impl Default for TopDownConfig {
    fn default() -> Self {
        Self {
            pitch_min: 0.52,
            pitch_max: 1.31,
            distance_min: 7.0,
            distance_max: 60.0,
            zoom_step: 0.1,
            zoom_lag: 0.125,
            focus_lag: 0.125,
            pan_speed: 0.8,
            edge_margin: 0.0,
            bounds: None,
            fov_y: core::f32::consts::FRAC_PI_3,
            framing_fov_y: None,
            orthographic: false,
            lift_max: 0.49,
            lift_ceiling: 1.43,
            lift_rise_rate: 0.56,
            lift_fall_rate: 0.24,
            lift_fall_delay: 0.9,
            lift_fall_check: 0.12,
        }
    }
}

/// One frame of input to a [`TopDownRig`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TopDownInput {
    /// A subject to keep centred. `None` leaves the focus to panning.
    pub follow: Option<Vec3>,
    /// Pan axes in `[-1, 1]`: `x` toward screen right, `y` toward
    /// screen up (away from the camera along the ground).
    pub pan: Vec2,
    /// Pointer position in viewport pixels (origin top-left), if the
    /// pointer is over the viewport. Drives edge panning and makes
    /// zoom keep the ground under the pointer fixed.
    pub cursor: Option<Vec2>,
    /// Viewport size in pixels.
    pub viewport: Vec2,
    /// Zoom steps this frame; positive moves closer.
    pub zoom: f32,
    /// Turn about the vertical this frame, radians, toward screen
    /// right.
    pub rotate: f32,
    /// Tilt change this frame, radians; positive is steeper.
    pub tilt: f32,
}

/// A tilted camera over a focus point on the ground.
///
/// Follows a subject or pans freely (axes and screen edges), zooms
/// multiplicatively toward the pointer, clamps to bounds, and can
/// steepen to keep the focus in sight behind tall obstacles — pitch
/// only, never a turn, so "up the screen" stays the same direction
/// under the player's hands.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TopDownRig {
    /// Yaw of the line of sight, radians.
    pub yaw: f32,
    /// Tilt: angle of the line of sight below the horizon, radians.
    pub pitch: f32,
    /// Geometry and feel; may be changed between updates.
    pub config: TopDownConfig,
    focus: Vec3,
    focus_goal: Vec3,
    distance: f32,
    distance_goal: f32,
    lift: f32,
    clear_for: f32,
    live: bool,
}

impl TopDownRig {
    /// A rig over `focus`, `distance` away along a line of sight
    /// turned `yaw` and tilted `pitch` below the horizon.
    #[must_use]
    pub fn new(focus: Vec3, yaw: f32, pitch: f32, distance: f32, config: TopDownConfig) -> Self {
        Self {
            yaw,
            pitch,
            config,
            focus,
            focus_goal: focus,
            distance,
            distance_goal: distance,
            lift: 0.0,
            clear_for: 0.0,
            live: false,
        }
    }

    /// Jumps to `focus` with nothing in flight — after a teleport or a
    /// scene change.
    pub fn cut(&mut self, focus: Vec3) {
        self.focus = focus;
        self.focus_goal = focus;
        self.distance = self.distance_goal;
        self.live = false;
    }

    /// The smoothed point on the ground the camera is looking at.
    #[must_use]
    pub fn focus(&self) -> Vec3 {
        self.focus
    }

    /// The smoothed zoom distance.
    #[must_use]
    pub fn distance(&self) -> f32 {
        self.distance
    }

    /// How far the camera has steepened to see over obstacles, radians.
    #[must_use]
    pub fn lift(&self) -> f32 {
        self.lift
    }

    /// Vertical field of view of the lens, radians.
    #[must_use]
    pub fn fov_y(&self) -> f32 {
        self.config.fov_y
    }

    /// World height visible at the focus.
    #[must_use]
    pub fn visible_height(&self) -> f32 {
        2.0 * self.half_height(self.distance)
    }

    /// The orthographic projection for an isometric picture at the
    /// current zoom.
    #[must_use]
    pub fn orthographic(&self, aspect: f32, near: f32, far: f32) -> Orthographic {
        let half_height = self.half_height(self.distance);
        Orthographic::new(half_height * aspect, half_height, near, far)
    }

    /// The current view with the orthographic projection, as one
    /// camera: what an isometric picture is drawn and picked with.
    #[must_use]
    pub fn ortho_camera(&self, aspect: f32, near: f32, far: f32) -> crate::OrthoCamera {
        crate::LightCamera {
            view: self.view(),
            projection: self.orthographic(aspect, near, far),
        }
    }

    /// The current view without advancing.
    #[must_use]
    pub fn view(&self) -> View {
        let forward = direction(self.yaw, -(self.pitch + self.lift));
        View::look_at(
            self.focus - forward * self.eye_distance(self.distance),
            self.focus,
        )
    }

    /// The point on the focus's ground plane under a viewport pixel.
    /// `None` when the pixel looks at the sky.
    #[must_use]
    pub fn ground_under(&self, cursor: Vec2, viewport: Vec2) -> Option<Vec3> {
        self.ground_point(self.focus, self.distance, cursor, viewport)
    }

    fn half_height(&self, distance: f32) -> f32 {
        let framing = sane_fov(self.config.framing_fov_y.unwrap_or(self.config.fov_y));
        distance * (framing * 0.5).tan()
    }

    fn eye_distance(&self, distance: f32) -> f32 {
        self.half_height(distance) / (sane_fov(self.config.fov_y) * 0.5).tan().max(1.0e-4)
    }

    fn ground_point(
        &self,
        focus: Vec3,
        distance: f32,
        cursor: Vec2,
        viewport: Vec2,
    ) -> Option<Vec3> {
        if viewport.x <= 0.0 || viewport.y <= 0.0 {
            return None;
        }
        let ndc = Vec2::new(
            cursor.x / viewport.x * 2.0 - 1.0,
            cursor.y / viewport.y * 2.0 - 1.0,
        );
        let aspect = viewport.x / viewport.y;
        let forward = direction(self.yaw, -(self.pitch + self.lift));
        let (right, up, _) = View::look_at(Vec3::ZERO, forward).axes();
        let eye = focus - forward * self.eye_distance(distance);
        let (origin, through) = if self.config.orthographic {
            let half = self.half_height(distance);
            (
                eye + right * (ndc.x * half * aspect) - up * (ndc.y * half),
                forward,
            )
        } else {
            let half = (self.config.fov_y * 0.5).tan();
            (
                eye,
                forward + right * (ndc.x * half * aspect) - up * (ndc.y * half),
            )
        };
        if through.y >= -1.0e-6 {
            return None;
        }
        let along = (focus.y - origin.y) / through.y;
        let point = origin + through * along;
        // A pointer or viewport that is not made of real numbers has
        // nothing under it.
        point.is_finite().then_some(point)
    }

    /// Applies a frame of input, advances by `dt` seconds and returns
    /// the view.
    pub fn update(&mut self, dt: f32, input: &TopDownInput) -> View {
        self.advance(dt, input, None)
    }

    /// Like [`TopDownRig::update`], also steepening the camera while
    /// something blocks the line from the focus to the eye.
    ///
    /// `blocked(from, to)` answers whether the straight line from the
    /// focus to a candidate eye position is cut by something worth
    /// rising over (walls and buildings; a caller will usually ignore
    /// posts and other thin things). It is called at most twice per
    /// update, and a handful of times after a cut.
    pub fn update_with_occlusion(
        &mut self,
        dt: f32,
        input: &TopDownInput,
        mut blocked: impl FnMut(Vec3, Vec3) -> bool,
    ) -> View {
        self.advance(dt, input, Some(&mut blocked))
    }

    fn advance(
        &mut self,
        dt: f32,
        input: &TopDownInput,
        blocked: Option<&mut dyn FnMut(Vec3, Vec3) -> bool>,
    ) -> View {
        let dt = step(dt);
        let config = self.config;
        // State that has been poisoned (by settings since corrected)
        // is rebuilt from the goal, as after a cut.
        if !self.focus_goal.is_finite() {
            self.focus_goal = finite_vec_or(self.focus, Vec3::ZERO);
        }
        if !self.distance_goal.is_finite() {
            self.distance_goal = finite_or(self.distance, config.distance_min);
        }
        if !(self.focus.is_finite() && self.distance.is_finite() && self.lift.is_finite()) {
            self.live = false;
            self.lift = 0.0;
        }
        // Inputs that are not finite are read as "nothing this frame".
        let input = &TopDownInput {
            follow: input.follow.filter(|subject| subject.is_finite()),
            pan: finite_vec2(input.pan),
            cursor: input.cursor.filter(|cursor| cursor.is_finite()),
            viewport: input.viewport,
            zoom: finite_or(input.zoom, 0.0),
            rotate: finite_or(input.rotate, 0.0),
            tilt: finite_or(input.tilt, 0.0),
        };
        self.pitch = finite_or(self.pitch, config.pitch_min);
        self.yaw = wrap_yaw(self.yaw + input.rotate * yaw_toward_screen_right());
        if input.tilt != 0.0 {
            // A pitch set outside the range by the caller is left
            // alone until the input moves it toward the range.
            let wanted = self.pitch + input.tilt;
            self.pitch = if input.tilt > 0.0 {
                wanted.min(config.pitch_max.max(self.pitch))
            } else {
                wanted.max(config.pitch_min.min(self.pitch))
            };
        }
        // Never past the pole, so tilting back from a limit set beyond
        // it answers at once.
        self.pitch = self.pitch.bound(-PITCH_LIMIT, PITCH_LIMIT);

        // Zoom, keeping the ground under the pointer where it is.
        if input.zoom != 0.0 {
            let before = self.distance_goal;
            let step = (1.0 - finite_or(config.zoom_step, 0.1).clamp(0.0, 0.95)).powf(input.zoom);
            let after = (before * step).bound(config.distance_min, config.distance_max);
            if input.follow.is_none()
                && before > 0.0
                && let Some(cursor) = input.cursor
                && let Some(under) =
                    self.ground_point(self.focus_goal, before, cursor, input.viewport)
            {
                // Everything on the ground scales about the focus with
                // the distance, so moving the focus by this share of
                // the offset leaves the point under the pointer fixed.
                self.focus_goal =
                    self.focus_goal + (under - self.focus_goal) * (1.0 - after / before);
            }
            self.distance_goal = after;
        }
        self.distance_goal = self
            .distance_goal
            .bound(config.distance_min, config.distance_max);

        // Pan: axes plus the screen edges.
        let mut pan = input.pan;
        if config.edge_margin > 0.0
            && let Some(cursor) = input.cursor
            && cursor.x >= 0.0
            && cursor.y >= 0.0
            && cursor.x <= input.viewport.x
            && cursor.y <= input.viewport.y
        {
            let margin = config.edge_margin;
            let band = |from_edge: f32| renew_math::clamp01(1.0 - from_edge / margin);
            pan.x += band(input.viewport.x - cursor.x) - band(cursor.x);
            pan.y += band(cursor.y) - band(input.viewport.y - cursor.y);
        }
        pan = Vec2::new(pan.x.bound(-1.0, 1.0), pan.y.bound(-1.0, 1.0));
        match input.follow {
            Some(subject) => self.focus_goal = subject,
            None if pan.x != 0.0 || pan.y != 0.0 => {
                let ahead = direction(self.yaw, 0.0);
                let (right, _, _) = View::look_at(Vec3::ZERO, ahead).axes();
                let speed = config.pan_speed * 2.0 * self.half_height(self.distance_goal);
                self.focus_goal += (right * pan.x + ahead * pan.y) * (speed * dt);
            }
            None => {}
        }
        if let Some(bounds) = config.bounds {
            self.focus_goal.x = self.focus_goal.x.bound(bounds.min.x, bounds.max.x);
            self.focus_goal.z = self.focus_goal.z.bound(bounds.min.y, bounds.max.y);
        }

        let snapped = !self.live;
        if snapped {
            self.focus = self.focus_goal;
            self.distance = self.distance_goal;
        } else {
            self.focus = approach_vec(self.focus, self.focus_goal, config.focus_lag, dt);
            self.distance = approach(self.distance, self.distance_goal, config.zoom_lag, dt);
        }
        self.live = true;

        match blocked {
            Some(probe) => self.update_lift(dt, snapped, probe),
            None => self.lift = (self.lift - config.lift_fall_rate * dt).max(0.0),
        }
        self.view()
    }

    fn update_lift(&mut self, dt: f32, snapped: bool, probe: &mut dyn FnMut(Vec3, Vec3) -> bool) {
        let config = self.config;
        let room = (config.lift_ceiling - self.pitch).bound(0.0, config.lift_max.max(0.0));
        let focus = self.focus;
        let reach = self.eye_distance(self.distance);
        let yaw = self.yaw;
        let pitch = self.pitch;
        let mut is_blocked =
            |lift: f32| probe(focus, focus - direction(yaw, -(pitch + lift)) * reach);
        if snapped {
            // After a cut the camera starts where it would have risen
            // to, with no climb to watch.
            self.lift = 0.0;
            self.clear_for = 0.0;
            for _ in 0..32 {
                if self.lift >= room || !is_blocked(self.lift) {
                    break;
                }
                self.lift = (self.lift + 0.07).min(room);
            }
            return;
        }
        self.lift = self.lift.min(room);
        if is_blocked(self.lift) {
            self.clear_for = 0.0;
            self.lift = (self.lift + config.lift_rise_rate * dt).min(room);
        } else {
            self.clear_for += dt;
            if self.lift > 0.0
                && self.clear_for > config.lift_fall_delay
                && !is_blocked((self.lift - config.lift_fall_check).max(0.0))
            {
                self.lift = (self.lift - config.lift_fall_rate * dt).max(0.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rig(config: TopDownConfig) -> TopDownRig {
        TopDownRig::new(Vec3::ZERO, 0.6, 0.9, 14.0, config)
    }

    fn input() -> TopDownInput {
        TopDownInput {
            viewport: Vec2::new(1280.0, 720.0),
            ..TopDownInput::default()
        }
    }

    #[test]
    fn the_view_looks_down_at_the_focus_and_follows_a_subject() {
        let mut rig = rig(TopDownConfig::default());
        let view = rig.update(0.016, &input());
        assert!((view.target - Vec3::ZERO).length() < 1e-6);
        assert!((view.eye.y - 14.0 * 0.9f32.sin()).abs() < 1e-4);
        assert!(((view.eye - view.target).length() - 14.0).abs() < 1e-4);
        let subject = Vec3::new(5.0, 0.0, -3.0);
        let follow = TopDownInput {
            follow: Some(subject),
            ..input()
        };
        let early = rig.update(0.016, &follow);
        assert!((early.target - subject).length() > 4.0, "it lags");
        for _ in 0..300 {
            rig.update(0.016, &follow);
        }
        assert!((rig.focus() - subject).length() < 1e-3);
    }

    #[test]
    fn zoom_keeps_the_ground_under_the_pointer_in_both_projections() {
        for orthographic in [false, true] {
            let mut rig = rig(TopDownConfig {
                orthographic,
                zoom_lag: 0.0,
                focus_lag: 0.0,
                ..TopDownConfig::default()
            });
            rig.update(0.016, &input());
            let cursor = Vec2::new(1000.0, 200.0);
            let before = rig.ground_under(cursor, Vec2::new(1280.0, 720.0)).unwrap();
            rig.update(
                0.016,
                &TopDownInput {
                    cursor: Some(cursor),
                    zoom: 3.0,
                    ..input()
                },
            );
            assert!((rig.distance() - 14.0 * 0.729).abs() < 1e-3);
            let after = rig.ground_under(cursor, Vec2::new(1280.0, 720.0)).unwrap();
            assert!(
                (after - before).length() < 1e-3,
                "ortho {orthographic}: {before:?} -> {after:?}"
            );
            if orthographic {
                // The rig's own picking agrees with the camera's.
                let camera = rig.ortho_camera(1280.0 / 720.0, 0.1, 500.0);
                let ray = camera.screen_to_ray(Rect::from_xywh(0.0, 0.0, 1280.0, 720.0), cursor);
                let along = (after.y - ray.origin.y) / ray.direction.y;
                assert!((ray.origin + ray.direction * along - after).length() < 1e-2);
            }
            // And the centre of the screen is the focus.
            let centre = rig
                .ground_under(Vec2::new(640.0, 360.0), Vec2::new(1280.0, 720.0))
                .unwrap();
            assert!((centre - rig.focus()).length() < 1e-3);
        }
    }

    #[test]
    fn panning_moves_along_the_screen_axes_and_stops_at_the_bounds() {
        let mut rig = rig(TopDownConfig {
            edge_margin: 20.0,
            focus_lag: 0.0,
            bounds: Some(Rect::from_xywh(-5.0, -5.0, 10.0, 10.0)),
            ..TopDownConfig::default()
        });
        rig.yaw = 0.0;
        rig.update(0.016, &input());
        // Pointer at the right edge: the focus moves toward screen
        // right, which is +X when looking along +Z.
        let edge = TopDownInput {
            cursor: Some(Vec2::new(1279.0, 360.0)),
            ..input()
        };
        rig.update(0.1, &edge);
        assert!(rig.focus().x > 0.5 && rig.focus().z.abs() < 1e-5);
        for _ in 0..200 {
            rig.update(0.1, &edge);
        }
        assert!((rig.focus().x - 5.0).abs() < 1e-5, "clamped to the bounds");
        let up = TopDownInput {
            pan: Vec2::new(0.0, 1.0),
            ..input()
        };
        rig.update(0.1, &up);
        assert!(rig.focus().z > 0.5, "screen up is away from the camera");
    }

    /// M5: a literal top-down view pans the way the screen shows.
    #[test]
    fn a_straight_down_view_pans_the_way_the_picture_shows() {
        let config = TopDownConfig {
            focus_lag: 0.0,
            ..TopDownConfig::default()
        };
        let mut rig = TopDownRig::new(Vec3::ZERO, 0.0, core::f32::consts::FRAC_PI_2, 14.0, config);
        let view = rig.update(0.016, &input());
        let (right, _, forward) = view.axes();
        assert!(forward.y < -0.9999, "it looks straight down: {forward:?}");
        assert!(right.x > 0.999, "screen right is world +X: {right:?}");
        rig.update(
            0.1,
            &TopDownInput {
                pan: Vec2::new(1.0, 0.0),
                ..input()
            },
        );
        assert!(
            rig.focus().dot(right) > 0.5,
            "panning right moved {:?}",
            rig.focus()
        );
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
                let mut rig = rig(TopDownConfig::default());
                rig.update(0.016, &input());
                let nonsense = TopDownInput {
                    follow: if x > 0.0 {
                        Some(Vec3::new(x, dt, f32::NAN))
                    } else {
                        None
                    },
                    pan: Vec2::new(x, dt),
                    cursor: Some(Vec2::new(dt, x)),
                    viewport: Vec2::new(x, dt),
                    zoom: x,
                    rotate: dt,
                    tilt: x,
                };
                rig.update(dt, &nonsense);
                rig.update_with_occlusion(x, &nonsense, |_, _| true);
                rig.config = TopDownConfig {
                    edge_margin: x,
                    bounds: Some(Rect::from_xywh(x, dt, x, dt)),
                    orthographic: x > 0.0,
                    lift_max: x,
                    distance_min: x,
                    distance_max: dt,
                    fov_y: dt,
                    framing_fov_y: Some(x),
                    zoom_step: dt,
                    ..TopDownConfig::default()
                };
                rig.update_with_occlusion(0.016, &nonsense, |_, _| true);
                let _ = rig.ground_under(Vec2::new(x, dt), Vec2::new(dt, x));
                let _ = rig.orthographic(x, dt, x);
                rig.config = TopDownConfig::default();
                let home = TopDownInput {
                    follow: Some(Vec3::new(1.0, 0.0, 2.0)),
                    ..input()
                };
                // Wild but finite settings can leave the camera
                // anywhere; a cut brings it straight back.
                rig.cut(Vec3::new(1.0, 0.0, 2.0));
                rig.update(0.016, &home);
                let view = rig.update(0.016, &home);
                assert!(
                    view.eye.is_finite() && view.target.is_finite(),
                    "{dt} {x}: {view:?}"
                );
                assert!((rig.focus() - Vec3::new(1.0, 0.0, 2.0)).length() < 1e-2);
                assert!(rig.yaw.abs() <= 3.2 && rig.distance().is_finite());
            }
        }
    }

    #[test]
    fn tilt_and_turn_respect_their_limits() {
        let mut rig = rig(TopDownConfig::default());
        let steeper = TopDownInput {
            tilt: 5.0,
            rotate: 0.25,
            ..input()
        };
        let view = rig.update(0.016, &steeper);
        assert!((rig.pitch - 1.31).abs() < 1e-6 && (rig.yaw - 0.85).abs() < 1e-6);
        assert!((view.eye.y - 14.0 * 1.31f32.sin()).abs() < 1e-3);
        rig.update(
            0.016,
            &TopDownInput {
                tilt: -5.0,
                ..input()
            },
        );
        assert!((rig.pitch - 0.52).abs() < 1e-6);
        // A pitch the caller set beyond the range is left alone until
        // input moves it back toward the range.
        rig.pitch = 1.5;
        rig.update(
            0.016,
            &TopDownInput {
                tilt: 0.01,
                ..input()
            },
        );
        assert!((rig.pitch - 1.5).abs() < 1e-6);
        rig.update(
            0.016,
            &TopDownInput {
                tilt: -0.05,
                ..input()
            },
        );
        assert!((rig.pitch - 1.45).abs() < 1e-6);
        assert!((rig.visible_height() - 2.0 * 14.0 * (rig.fov_y() * 0.5).tan()).abs() < 1e-3);
    }

    #[test]
    fn the_camera_steepens_over_a_wall_and_settles_after_a_delay() {
        let mut rig = rig(TopDownConfig::default());
        rig.update(0.016, &input());
        // Blocked whenever the eye is lower than 12.5 units.
        let wall = |_from: Vec3, to: Vec3| to.y < 12.5;
        for _ in 0..120 {
            rig.update_with_occlusion(0.016, &input(), wall);
        }
        let lifted = rig.lift();
        assert!(lifted > 0.1, "{lifted}");
        assert!(rig.view().eye.y >= 12.5 - 0.2);
        // While the wall stands the camera holds its lift: the view a
        // little shallower is still blocked, so it does not hunt.
        for _ in 0..200 {
            rig.update_with_occlusion(0.016, &input(), wall);
        }
        assert!((rig.lift() - lifted).abs() < 1e-6);
        // Clear: it settles back.
        for _ in 0..200 {
            rig.update_with_occlusion(0.05, &input(), |_, _| false);
        }
        assert!(rig.lift().abs() < 1e-6);
        // A cut starts already lifted.
        rig.cut(Vec3::ZERO);
        rig.update_with_occlusion(0.016, &input(), wall);
        assert!(rig.view().eye.y >= 12.5 - 0.6);
    }
}
