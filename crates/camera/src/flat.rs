//! The 2D camera: a rectangle of a flat world, following a subject
//! through a dead zone and a soft zone.

use crate::smooth::Bound;
use renew_math::{Mat4, Rect, Vec2, Vec4};

use crate::smooth::{approach, factor, step};

/// Framing and feel of a [`Camera2d`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera2dConfig {
    /// World units visible at zoom 1: width and height of the view.
    pub view_size: Vec2,
    /// Half-size of the dead zone as a fraction of the view (0 to
    /// 0.5 per axis). While the subject stays inside it the camera
    /// does not move at all.
    pub dead_zone: Vec2,
    /// Half-size of the soft zone as a fraction of the view (at least
    /// the dead zone). Between the two the camera drifts after the
    /// subject with `damping`; the subject is not allowed outside the
    /// soft zone, unless `bounds` hold the camera back.
    pub soft_zone: Vec2,
    /// Time constants of the drift per axis, seconds.
    pub damping: Vec2,
    /// World-space offset added to the subject before framing — look
    /// ahead in the facing direction, or keep the subject low on the
    /// screen.
    pub offset: Vec2,
    /// The world rectangle the view must stay inside. On an axis where
    /// the view is larger than the bounds the camera centres on them.
    pub bounds: Option<Rect>,
    /// Pixels per world unit at zoom 1. When set, the rendered
    /// position is rounded to whole pixels so sprites do not shimmer.
    pub pixels_per_unit: Option<f32>,
    /// Smallest zoom (furthest out).
    pub zoom_min: f32,
    /// Largest zoom (closest in).
    pub zoom_max: f32,
    /// Time constant with which the zoom eases to its goal, seconds.
    pub zoom_lag: f32,
    /// Whether world `y` grows downward, as in pixel-art coordinate
    /// systems. When false, world `y` is up, as in the 3D conventions.
    pub y_down: bool,
    /// How far ahead of a moving subject the camera frames, as seconds
    /// of the subject's current velocity. Zero turns look-ahead off.
    pub look_ahead: f32,
    /// Time constant with which the look-ahead follows changes of
    /// velocity, seconds — a turn swings the view round rather than
    /// snapping it.
    pub look_ahead_lag: f32,
}

impl Default for Camera2dConfig {
    fn default() -> Self {
        Self {
            view_size: Vec2::new(32.0, 18.0),
            dead_zone: Vec2::new(0.05, 0.08),
            soft_zone: Vec2::new(0.3, 0.3),
            damping: Vec2::new(0.15, 0.2),
            offset: Vec2::ZERO,
            bounds: None,
            pixels_per_unit: None,
            zoom_min: 0.25,
            zoom_max: 8.0,
            zoom_lag: 0.1,
            y_down: false,
            look_ahead: 0.0,
            look_ahead_lag: 0.35,
        }
    }
}

/// A camera over a flat world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera2d {
    /// Centre of the view, world units, before pixel snapping.
    pub position: Vec2,
    /// Current zoom: 2 shows half as much world, twice as large.
    pub zoom: f32,
    /// Rotation of the view about its centre, radians,
    /// counter-clockwise on screen for a `y`-up world.
    pub rotation: f32,
    /// Framing and feel; may be changed between updates.
    pub config: Camera2dConfig,
    zoom_goal: f32,
    previous_subject: Option<Vec2>,
    lead: Vec2,
}

impl Camera2d {
    /// A camera centred on `position` at zoom 1.
    #[must_use]
    pub fn new(position: Vec2, config: Camera2dConfig) -> Self {
        Self {
            position,
            zoom: 1.0,
            rotation: 0.0,
            config,
            zoom_goal: 1.0,
            previous_subject: None,
            lead: Vec2::ZERO,
        }
    }

    /// Centres on `subject` at once (bounds still apply).
    pub fn snap_to(&mut self, subject: Vec2) {
        self.position = self.clamp_to_bounds(subject + self.config.offset);
        self.previous_subject = Some(subject);
        self.lead = Vec2::ZERO;
    }

    /// Sets the zoom goal; the zoom eases toward it.
    pub fn set_zoom(&mut self, zoom: f32) {
        // A zoom that is not a positive number is not a zoom.
        if zoom > 0.0 && zoom.is_finite() {
            self.zoom_goal = zoom.bound(self.config.zoom_min, self.config.zoom_max);
        }
    }

    /// Sets the zoom goal so that `rect` (grown by `margin` world units
    /// on every side) fits the view, and returns its centre — the
    /// point to follow to keep a group of subjects on screen.
    pub fn zoom_to_fit(&mut self, rect: Rect, margin: f32) -> Vec2 {
        let wanted = rect.size() + Vec2::new(margin, margin) * 2.0;
        let fit = (self.config.view_size.x / wanted.x.max(1.0e-6))
            .min(self.config.view_size.y / wanted.y.max(1.0e-6));
        self.set_zoom(fit);
        rect.center()
    }

    /// Multiplies the zoom goal by `factor`.
    pub fn zoom_by(&mut self, factor: f32) {
        self.set_zoom(self.zoom_goal * factor);
    }

    /// Size of the visible world rectangle at the current zoom.
    #[must_use]
    pub fn view_size(&self) -> Vec2 {
        self.config.view_size * (1.0 / self.zoom.max(1.0e-6))
    }

    /// The visible world rectangle (ignoring rotation), centred on the
    /// rendered position.
    #[must_use]
    pub fn view_rect(&self) -> Rect {
        Rect::from_center_size(self.render_position(), self.view_size())
    }

    /// The centre to render from: the position, rounded to whole
    /// pixels when pixel snapping is on.
    #[must_use]
    pub fn render_position(&self) -> Vec2 {
        match self.config.pixels_per_unit {
            Some(pixels) if pixels > 0.0 => {
                let scale = pixels * self.zoom.max(1.0e-6);
                Vec2::new(
                    (self.position.x * scale).round() / scale,
                    (self.position.y * scale).round() / scale,
                )
            }
            _ => self.position,
        }
    }

    /// The offset to add to a layer drawn in world coordinates so that
    /// it scrolls at `factor` times the camera's speed: 1 moves with
    /// the world (offset zero), 0 stays fixed on screen, values between
    /// are distant backgrounds, above 1 a foreground. Per axis, so a
    /// layer can scroll horizontally only.
    #[must_use]
    pub fn parallax_offset(&self, factor: Vec2) -> Vec2 {
        let centre = self.render_position();
        Vec2::new(centre.x * (1.0 - factor.x), centre.y * (1.0 - factor.y))
    }

    /// The matrix from world units to clip space: the view rectangle
    /// maps to the whole viewport, `z` passes through. Clip `y` points
    /// down, so a `y`-up world is flipped and a `y`-down world is not.
    #[must_use]
    pub fn matrix(&self) -> Mat4 {
        let centre = self.render_position();
        let visible = self.view_size();
        let scale_x = 2.0 / visible.x.max(1.0e-6);
        let scale_y = 2.0 / visible.y.max(1.0e-6) * if self.config.y_down { 1.0 } else { -1.0 };
        // Rotating the view by an angle turns the world the other way.
        let (sine, cosine) = (-self.rotation).sin_cos();
        // clip = S · R · (world − centre)
        let (m00, m01) = (scale_x * cosine, -scale_x * sine);
        let (m10, m11) = (scale_y * sine, scale_y * cosine);
        Mat4::from_cols(
            Vec4::new(m00, m10, 0.0, 0.0),
            Vec4::new(m01, m11, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 1.0, 0.0),
            Vec4::new(
                -(m00 * centre.x + m01 * centre.y),
                -(m10 * centre.x + m11 * centre.y),
                0.0,
                1.0,
            ),
        )
    }

    /// A world point as a pixel position on a viewport of the given
    /// size (origin top-left).
    #[must_use]
    pub fn world_to_screen(&self, world: Vec2, viewport: Vec2) -> Vec2 {
        let clip = self
            .matrix()
            .transform(Vec4::new(world.x, world.y, 0.0, 1.0));
        Vec2::new(
            (clip.x * 0.5 + 0.5) * viewport.x,
            (clip.y * 0.5 + 0.5) * viewport.y,
        )
    }

    /// The world point under a pixel of a viewport of the given size.
    #[must_use]
    pub fn screen_to_world(&self, pixel: Vec2, viewport: Vec2) -> Vec2 {
        let centre = self.render_position();
        let visible = self.view_size();
        let flip = if self.config.y_down { 1.0 } else { -1.0 };
        let local = Vec2::new(
            (pixel.x / viewport.x.max(1.0e-6) - 0.5) * visible.x,
            (pixel.y / viewport.y.max(1.0e-6) - 0.5) * visible.y * flip,
        );
        let (sine, cosine) = self.rotation.sin_cos();
        Vec2::new(
            centre.x + local.x * cosine - local.y * sine,
            centre.y + local.x * sine + local.y * cosine,
        )
    }

    /// Advances by `dt` seconds following `subject`, and returns the
    /// position to render from.
    pub fn update(&mut self, dt: f32, subject: Vec2) -> Vec2 {
        let dt = step(dt);
        // A subject that is not at a real place is read as not having
        // moved; state that has been poisoned starts again from it.
        let subject = if subject.is_finite() {
            subject
        } else {
            self.previous_subject.unwrap_or(self.position)
        };
        if !self.position.is_finite() {
            self.position = if subject.is_finite() {
                subject
            } else {
                Vec2::ZERO
            };
            self.lead = Vec2::ZERO;
        }
        if !(self.zoom > 0.0 && self.zoom.is_finite()) {
            self.zoom = 1.0;
        }
        if !(self.zoom_goal > 0.0 && self.zoom_goal.is_finite()) {
            self.zoom_goal = self.zoom;
        }
        if !self.lead.is_finite() {
            self.lead = Vec2::ZERO;
        }
        let config = self.config;
        self.zoom_goal = self.zoom_goal.bound(config.zoom_min, config.zoom_max);
        self.zoom = approach(self.zoom, self.zoom_goal, config.zoom_lag, dt);

        let view = self.view_size();
        if config.look_ahead > 0.0 && dt > 0.0 {
            let velocity = self
                .previous_subject
                .map_or(Vec2::ZERO, |previous| (subject - previous) * (1.0 / dt));
            let goal = velocity * config.look_ahead;
            self.lead += (goal - self.lead) * factor(config.look_ahead_lag, dt);
        } else if config.look_ahead <= 0.0 {
            self.lead = Vec2::ZERO;
        }
        self.previous_subject = Some(subject);
        let wanted = subject + config.offset + self.lead;
        self.position.x = follow_axis(
            self.position.x,
            wanted.x,
            config.dead_zone.x * view.x,
            config.soft_zone.x * view.x,
            factor(config.damping.x, dt),
        );
        self.position.y = follow_axis(
            self.position.y,
            wanted.y,
            config.dead_zone.y * view.y,
            config.soft_zone.y * view.y,
            factor(config.damping.y, dt),
        );
        self.position = self.clamp_to_bounds(self.position);
        self.render_position()
    }

    fn clamp_to_bounds(&self, centre: Vec2) -> Vec2 {
        let Some(bounds) = self.config.bounds else {
            return centre;
        };
        let half = self.view_size() * 0.5;
        let axis = |value: f32, low: f32, high: f32, half: f32| {
            if high - low <= 2.0 * half {
                f32::midpoint(low, high)
            } else {
                value.bound(low + half, high - half)
            }
        };
        Vec2::new(
            axis(centre.x, bounds.min.x, bounds.max.x, half.x),
            axis(centre.y, bounds.min.y, bounds.max.y, half.y),
        )
    }
}

/// One axis of dead-zone / soft-zone following: no motion inside the
/// dead zone, a damped drift toward its edge outside it, and a hard
/// limit at the soft zone.
fn follow_axis(camera: f32, subject: f32, dead: f32, soft: f32, blend: f32) -> f32 {
    let dead = dead.max(0.0);
    let soft = soft.max(dead);
    let mut camera = camera;
    let offset = subject - camera;
    if offset.abs() > dead {
        camera += (offset - dead.copysign(offset)) * blend;
    }
    let offset = subject - camera;
    if offset.abs() > soft {
        camera += offset - soft.copysign(offset);
    }
    camera
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dead_zone_holds_and_the_soft_zone_is_never_left() {
        let config = Camera2dConfig {
            view_size: Vec2::new(20.0, 10.0),
            dead_zone: Vec2::new(0.1, 0.1),
            soft_zone: Vec2::new(0.25, 0.25),
            damping: Vec2::new(0.2, 0.2),
            ..Camera2dConfig::default()
        };
        let mut camera = Camera2d::new(Vec2::ZERO, config);
        // Inside the dead zone (±2 by ±1): nothing moves.
        camera.update(0.016, Vec2::new(1.9, -0.9));
        assert!(camera.position.length() < 1e-6);
        // Between the zones: a damped drift.
        camera.update(0.016, Vec2::new(4.0, 0.0));
        assert!(camera.position.x > 0.0 && camera.position.x < 0.5);
        // A jump far outside: clamped so the subject sits on the soft
        // zone's edge (±5).
        camera.update(0.016, Vec2::new(40.0, 0.0));
        assert!((40.0 - camera.position.x) <= 5.0 + 1e-4);
        // Holding still, the camera settles with the subject on the
        // dead zone's edge.
        for _ in 0..400 {
            camera.update(0.016, Vec2::new(40.0, 0.0));
        }
        assert!((camera.position.x - 38.0).abs() < 1e-3);
    }

    #[test]
    fn look_ahead_leads_a_moving_subject_and_a_group_is_zoomed_to_fit() {
        let config = Camera2dConfig {
            view_size: Vec2::new(20.0, 10.0),
            dead_zone: Vec2::ZERO,
            damping: Vec2::ZERO,
            look_ahead: 0.5,
            look_ahead_lag: 0.1,
            ..Camera2dConfig::default()
        };
        let mut camera = Camera2d::new(Vec2::ZERO, config);
        let mut subject = Vec2::ZERO;
        for _ in 0..200 {
            subject.x += 4.0 * 0.01;
            camera.update(0.01, subject);
        }
        // Moving at 4 units a second with half a second of lead.
        assert!((camera.position.x - subject.x - 2.0).abs() < 1e-2);
        for _ in 0..200 {
            camera.update(0.01, subject);
        }
        assert!(
            (camera.position.x - subject.x).abs() < 1e-3,
            "the lead decays at rest"
        );

        camera.config.zoom_lag = 0.0;
        let centre = camera.zoom_to_fit(Rect::from_xywh(10.0, 0.0, 36.0, 6.0), 2.0);
        camera.update(0.01, centre);
        assert!((centre - Vec2::new(28.0, 3.0)).length() < 1e-6);
        assert!(
            (camera.zoom - 0.5).abs() < 1e-6,
            "40 wide into a 20 wide view"
        );
    }

    #[test]
    fn hostile_numbers_never_panic_and_never_poison_the_camera() {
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
                let mut camera = Camera2d::new(Vec2::new(1.0, 2.0), Camera2dConfig::default());
                camera.update(0.016, Vec2::new(1.0, 2.0));
                camera.update(dt, Vec2::new(x, f32::NAN));
                camera.set_zoom(x);
                camera.zoom_by(dt);
                camera.update(x, Vec2::new(dt, x));
                camera.config = Camera2dConfig {
                    look_ahead: x,
                    look_ahead_lag: dt,
                    pixels_per_unit: Some(dt),
                    bounds: Some(Rect::from_xywh(x, dt, x, dt)),
                    zoom_min: x,
                    zoom_max: dt,
                    dead_zone: Vec2::new(x, dt),
                    damping: Vec2::new(dt, x),
                    ..Camera2dConfig::default()
                };
                camera.update(0.016, Vec2::new(3.0, 4.0));
                let _ = (
                    camera.matrix(),
                    camera.parallax_offset(Vec2::new(x, dt)),
                    camera.screen_to_world(Vec2::new(x, dt), Vec2::new(dt, x)),
                    camera.world_to_screen(Vec2::new(dt, x), Vec2::new(x, dt)),
                    camera.zoom_to_fit(Rect::from_xywh(x, dt, x, dt), dt),
                    camera.view_rect(),
                );
                camera.config = Camera2dConfig::default();
                camera.zoom = 1.0;
                camera.set_zoom(1.0);
                camera.snap_to(Vec2::new(3.0, 4.0));
                for _ in 0..600 {
                    camera.update(0.016, Vec2::new(3.0, 4.0));
                }
                let shown = camera.update(0.016, Vec2::new(3.0, 4.0));
                assert!(shown.is_finite(), "{dt} {x}: {shown:?}");
                assert!(
                    (shown - Vec2::new(3.0, 4.0)).length() < 2.0,
                    "{dt} {x}: {shown:?}"
                );
                assert!(camera.zoom.is_finite() && camera.zoom > 0.0);
            }
        }
    }

    #[test]
    fn bounds_keep_the_view_inside_and_centre_when_too_small() {
        let config = Camera2dConfig {
            view_size: Vec2::new(20.0, 10.0),
            dead_zone: Vec2::ZERO,
            damping: Vec2::ZERO,
            bounds: Some(Rect::from_xywh(0.0, 0.0, 100.0, 6.0)),
            ..Camera2dConfig::default()
        };
        let mut camera = Camera2d::new(Vec2::ZERO, config);
        camera.update(0.016, Vec2::new(-50.0, 1.0));
        assert!((camera.position.x - 10.0).abs() < 1e-5, "left edge");
        assert!((camera.position.y - 3.0).abs() < 1e-5, "centred vertically");
        camera.update(0.016, Vec2::new(500.0, 1.0));
        assert!((camera.position.x - 90.0).abs() < 1e-5, "right edge");
        assert!((camera.view_rect().max.x - 100.0).abs() < 1e-4);
    }

    #[test]
    fn pixel_snap_parallax_and_screen_mapping() {
        let config = Camera2dConfig {
            view_size: Vec2::new(20.0, 10.0),
            pixels_per_unit: Some(16.0),
            ..Camera2dConfig::default()
        };
        let mut camera = Camera2d::new(Vec2::new(3.02, 1.49), config);
        let rendered = camera.render_position();
        assert!((rendered.x - 3.0).abs() < 1e-6 && (rendered.y - 1.5).abs() < 1e-6);
        let far = camera.parallax_offset(Vec2::new(0.25, 1.0));
        assert!((far.x - 2.25).abs() < 1e-6 && far.y.abs() < 1e-6);

        let viewport = Vec2::new(320.0, 160.0);
        let centre = camera.world_to_screen(rendered, viewport);
        assert!((centre - Vec2::new(160.0, 80.0)).length() < 1e-3);
        // World y is up: a point above the centre is higher on screen.
        let above = camera.world_to_screen(rendered + Vec2::new(0.0, 1.0), viewport);
        assert!((above.y - 64.0).abs() < 1e-3 && (above.x - 160.0).abs() < 1e-3);
        camera.rotation = 0.4;
        camera.zoom = 2.0;
        let point = Vec2::new(4.5, -0.25);
        let pixel = camera.world_to_screen(point, viewport);
        assert!((camera.screen_to_world(pixel, viewport) - point).length() < 1e-3);
        camera.config.y_down = true;
        let pixel = camera.world_to_screen(point, viewport);
        assert!((camera.screen_to_world(pixel, viewport) - point).length() < 1e-3);
    }

    #[test]
    fn poisoned_state_starts_again_from_the_subject() {
        let mut camera = Camera2d::new(Vec2::ZERO, Camera2dConfig::default());
        camera.position = Vec2::new(f32::NAN, 1.0);
        camera.lead = Vec2::new(f32::INFINITY, 0.0);
        let at = camera.update(0.016, Vec2::new(3.0, 4.0));
        assert!(at.is_finite());
        assert!((at - Vec2::new(3.0, 4.0)).length() < 1e-3, "{at:?}");

        // With nothing finite to go on, it restarts at the origin.
        let mut camera = Camera2d::new(Vec2::ZERO, Camera2dConfig::default());
        camera.position = Vec2::new(f32::NAN, f32::NAN);
        let at = camera.update(0.016, Vec2::new(f32::NAN, 0.0));
        assert_eq!(at, Vec2::ZERO);

        // A lead that has gone bad is dropped, the position kept.
        let mut camera = Camera2d::new(Vec2::new(2.0, 2.0), Camera2dConfig::default());
        camera.lead = Vec2::new(f32::NAN, f32::NAN);
        let at = camera.update(0.016, Vec2::new(2.0, 2.0));
        assert!(at.is_finite() && (at - Vec2::new(2.0, 2.0)).length() < 1e-3);
        assert!(camera.lead.is_finite());
    }
}
