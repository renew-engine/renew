//! The 2D camera: which part of the world a view shows, and how.
//!
//! Pure arithmetic, no device. The world is y-down like the canvas
//! (`Sprite` coordinates are world coordinates on the world path), the
//! camera names the world point at the centre of the view, and a
//! viewport size in target pixels turns that into the transform the
//! shaders apply.

use renew_math::{Affine2, Rect, Vec2};

/// A 2D camera: where it looks, how close, and how it is turned.
///
/// The world is y-down: `+x` right, `+y` down, angles clockwise on
/// screen. A view of `viewport` pixels shows the world point `position`
/// at its centre, `zoom` target pixels per world unit, turned so the
/// world appears rotated by `-rotation`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera2d {
    /// The world point at the centre of the view.
    pub position: Vec2,
    /// Target pixels per world unit: `2.0` shows everything twice as
    /// large. Must be positive and finite.
    pub zoom: f32,
    /// The camera's turn in radians, clockwise on screen: the world on
    /// screen turns the other way. `0.0`, the default, is upright.
    pub rotation: f32,
    /// A shift in target pixels applied after everything else: shake,
    /// recoil, or a smooth sub-pixel offset. `(0, 0)` by default.
    pub offset: Vec2,
}

impl Default for Camera2d {
    fn default() -> Self {
        Self::new(Vec2::ZERO)
    }
}

impl Camera2d {
    /// An upright camera at `position`, one target pixel per world unit.
    #[must_use]
    pub const fn new(position: Vec2) -> Self {
        Self {
            position,
            zoom: 1.0,
            rotation: 0.0,
            offset: Vec2::ZERO,
        }
    }

    /// The same camera at `zoom` target pixels per world unit.
    #[must_use]
    pub const fn with_zoom(mut self, zoom: f32) -> Self {
        self.zoom = zoom;
        self
    }

    /// The same camera turned by `radians`, clockwise on screen.
    #[must_use]
    pub const fn with_rotation(mut self, radians: f32) -> Self {
        self.rotation = radians;
        self
    }

    /// The same camera with a target-pixel `offset` applied last.
    #[must_use]
    pub const fn with_offset(mut self, offset: Vec2) -> Self {
        self.offset = offset;
        self
    }

    /// World coordinates to target pixels of a `viewport`-sized view
    /// (origin at the view's top-left, y down).
    #[must_use]
    pub fn world_to_screen(&self, viewport: Vec2) -> Affine2 {
        let centre = viewport * 0.5 + self.offset;
        let (sin, cos) = (-self.rotation).sin_cos();
        let zoom = self.zoom;
        // T(centre) * S(zoom) * R(-rotation) * T(-position), written out.
        let x_axis = Vec2::new(cos, sin) * zoom;
        let y_axis = Vec2::new(-sin, cos) * zoom;
        let translation = centre - (x_axis * self.position.x + y_axis * self.position.y);
        Affine2::from_cols(x_axis, y_axis, translation)
    }

    /// Target pixels of a `viewport`-sized view back to world
    /// coordinates; `None` for a zero or non-finite zoom.
    #[must_use]
    pub fn screen_to_world(&self, viewport: Vec2) -> Option<Affine2> {
        self.world_to_screen(viewport).inverse()
    }

    /// Where the world point `world` lands in a `viewport`-sized view.
    #[must_use]
    pub fn world_point_to_screen(&self, world: Vec2, viewport: Vec2) -> Vec2 {
        self.world_to_screen(viewport).transform_point(world)
    }

    /// The world point under the target pixel `screen`; `None` for a
    /// zero or non-finite zoom. Picking, mouse aiming, drag selection.
    #[must_use]
    pub fn screen_point_to_world(&self, screen: Vec2, viewport: Vec2) -> Option<Vec2> {
        Some(self.screen_to_world(viewport)?.transform_point(screen))
    }

    /// World coordinates to normalized device coordinates of the view,
    /// as `[a, b, c, d, tx, ty]` (see [`Affine2`]): what the shaders
    /// multiply every vertex by.
    #[must_use]
    pub fn clip_from_world(&self, viewport: Vec2) -> [f32; 6] {
        let to_ndc = Affine2::from_cols(
            Vec2::new(2.0 / viewport.x, 0.0),
            Vec2::new(0.0, 2.0 / viewport.y),
            Vec2::new(-1.0, -1.0),
        );
        (to_ndc * self.world_to_screen(viewport)).to_cols_array()
    }

    /// The world-space bounding box of everything a `viewport`-sized
    /// view shows. Exact for an upright camera; for a turned one, the
    /// box around the turned view. `Rect::ZERO` for a zero zoom.
    #[must_use]
    pub fn visible_rect(&self, viewport: Vec2) -> Rect {
        let Some(inverse) = self.screen_to_world(viewport) else {
            return Rect::ZERO;
        };
        let corners = Rect::from_min_size(Vec2::ZERO, viewport)
            .corners()
            .map(|corner| inverse.transform_point(corner));
        Rect::from_points(&corners).unwrap_or(Rect::ZERO)
    }

    /// The same camera moved by less than a target pixel so that the
    /// world grid lands on whole target pixels of a `viewport`-sized
    /// view: art at an integer zoom then never straddles a pixel
    /// boundary, which is what stops pixel art shimmering while the
    /// camera moves. The offset is kept; snap it yourself if it carries
    /// fractions. A turned camera has no pixel grid to land on and is
    /// returned unchanged, as is one with a zero or non-finite zoom.
    #[must_use]
    pub fn pixel_snapped(&self, viewport: Vec2) -> Self {
        // Exactly upright, or the grid has nothing to line up with.
        if self.rotation != 0.0 || !self.zoom.is_finite() || self.zoom == 0.0 {
            return *self;
        }
        // The translation is `centre - position * zoom`; snapping it to
        // whole pixels moves the position by at most half a pixel.
        let centre = viewport * 0.5 + self.offset;
        let translation = centre - self.position * self.zoom;
        let snapped = Vec2::new(translation.x.round(), translation.y.round());
        let mut camera = *self;
        camera.position = (centre - snapped) / self.zoom;
        camera
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec2, b: Vec2) -> bool {
        (a - b).length() < 1e-3
    }

    #[test]
    fn the_position_lands_at_the_centre_and_zoom_scales_about_it() {
        let viewport = Vec2::new(640.0, 360.0);
        let camera = Camera2d::new(Vec2::new(100.0, 50.0)).with_zoom(2.0);
        assert!(close(
            camera.world_point_to_screen(Vec2::new(100.0, 50.0), viewport),
            Vec2::new(320.0, 180.0)
        ));
        assert!(close(
            camera.world_point_to_screen(Vec2::new(110.0, 50.0), viewport),
            Vec2::new(340.0, 180.0)
        ));
        let back = camera
            .screen_point_to_world(Vec2::new(340.0, 200.0), viewport)
            .unwrap();
        assert!(close(back, Vec2::new(110.0, 60.0)));
    }

    #[test]
    fn a_clockwise_camera_turns_the_world_the_other_way() {
        let viewport = Vec2::new(200.0, 200.0);
        let camera = Camera2d::new(Vec2::ZERO).with_rotation(core::f32::consts::FRAC_PI_2);
        // A point to the camera's right (world +x) appears above the
        // centre once the camera turns a quarter clockwise.
        let p = camera.world_point_to_screen(Vec2::new(10.0, 0.0), viewport);
        assert!(close(p, Vec2::new(100.0, 90.0)), "{p:?}");
    }

    #[test]
    fn clip_space_spans_the_viewport() {
        let viewport = Vec2::new(320.0, 180.0);
        let camera = Camera2d::new(Vec2::new(160.0, 90.0));
        let m = Affine2::from_cols_array(&camera.clip_from_world(viewport));
        assert!(close(m.transform_point(Vec2::ZERO), Vec2::new(-1.0, -1.0)));
        assert!(close(
            m.transform_point(Vec2::new(320.0, 180.0)),
            Vec2::new(1.0, 1.0)
        ));
    }

    #[test]
    fn visible_rect_covers_a_turned_view() {
        let viewport = Vec2::new(100.0, 100.0);
        let upright = Camera2d::new(Vec2::ZERO).visible_rect(viewport);
        assert!(close(upright.min, Vec2::new(-50.0, -50.0)));
        assert!(close(upright.max, Vec2::new(50.0, 50.0)));
        let turned = Camera2d::new(Vec2::ZERO)
            .with_rotation(core::f32::consts::FRAC_PI_4)
            .visible_rect(viewport);
        let half = 50.0 * core::f32::consts::SQRT_2;
        assert!(close(turned.max, Vec2::new(half, half)), "{turned:?}");
    }

    #[test]
    fn pixel_snapping_lands_the_grid_on_whole_pixels() {
        let viewport = Vec2::new(321.0, 180.0);
        let camera = Camera2d::new(Vec2::new(10.3, 7.77)).with_zoom(3.0);
        let snapped = camera.pixel_snapped(viewport);
        let t = snapped.world_to_screen(viewport).translation;
        assert!((t.x - t.x.round()).abs() < 1e-3 && (t.y - t.y.round()).abs() < 1e-3);
        assert!((snapped.position - camera.position).length() <= 0.5 / 3.0 * 1.5);
        let turned = camera.with_rotation(0.1);
        assert_eq!(turned.pixel_snapped(viewport), turned);
    }
}
