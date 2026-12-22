//! Parallax layers: backgrounds and foregrounds that scroll and zoom at
//! their own rate against the main camera, optionally tiling forever.
//!
//! A layer is drawn with its own camera, derived from the main one by
//! [`ParallaxLayer::camera`]; [`ParallaxLayer::repeat_range`] says which
//! copies of a repeating layer's content are in view. Pure arithmetic,
//! no device. The world is y-down, as everywhere in this crate.

use renew_math::{Rect, Vec2};

use crate::Camera2d;

/// One parallax layer: how fast it scrolls and zooms relative to the
/// world, and whether its content repeats.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ParallaxLayer {
    /// Scroll rate per axis: `1.0` moves with the world, `0.0` is fixed
    /// to the screen, between is a distant layer, above one a near
    /// foreground.
    pub factor: Vec2,
    /// The world point where the layer and the world agree: with the
    /// main camera centred here, the layer is drawn exactly where its
    /// coordinates say. In world units.
    pub origin: Vec2,
    /// Zoom rate: the layer's zoom is the main zoom raised to this
    /// power, so `1.0` zooms with the world, `0.0` never zooms (one
    /// target pixel per layer unit) and `0.5` zooms half as much in
    /// log terms.
    pub zoom_factor: f32,
    /// The repeat period in layer units per axis, for endless tiling.
    /// `None`, or a component that is not positive and finite, does
    /// not repeat on that axis.
    pub repeat: Option<Vec2>,
}

impl ParallaxLayer {
    /// A layer scrolling at `factor` with its origin at the world
    /// origin, zooming with the world and not repeating.
    #[must_use]
    pub const fn new(factor: Vec2) -> Self {
        Self {
            factor,
            origin: Vec2::ZERO,
            zoom_factor: 1.0,
            repeat: None,
        }
    }

    /// The same layer agreeing with the world at `origin`.
    #[must_use]
    pub const fn with_origin(mut self, origin: Vec2) -> Self {
        self.origin = origin;
        self
    }

    /// The same layer zooming at `zoom_factor` (see
    /// [`ParallaxLayer::zoom_factor`]).
    #[must_use]
    pub const fn with_zoom_factor(mut self, zoom_factor: f32) -> Self {
        self.zoom_factor = zoom_factor;
        self
    }

    /// The same layer repeating every `period` layer units per axis; a
    /// zero component does not repeat on that axis.
    #[must_use]
    pub const fn with_repeat(mut self, period: Vec2) -> Self {
        self.repeat = Some(period);
        self
    }

    /// The camera to draw this layer with, given the `main` camera: its
    /// position is `origin + (main.position - origin) * factor`, its
    /// zoom `main.zoom ^ zoom_factor`, and its turn and offset are the
    /// main camera's, so shake and roll reach every layer.
    #[must_use]
    pub fn camera(&self, main: &Camera2d) -> Camera2d {
        let mut camera = *main;
        camera.position = self.origin + (main.position - self.origin) * self.factor;
        #[allow(
            clippy::float_cmp,
            reason = "a layer that zooms with the world keeps the main zoom bit for bit"
        )]
        let zooms_with_world = self.zoom_factor == 1.0;
        if !zooms_with_world {
            camera.zoom = main.zoom.powf(self.zoom_factor);
        }
        camera
    }

    /// Which copies of `content` (a rectangle in layer units) cover the
    /// view of `layer_camera` (from [`ParallaxLayer::camera`]) over a
    /// `viewport` of target pixels: inclusive copy-index ranges per
    /// axis, `[first, last]`, where copy `k` is `content` moved by
    /// `k * period` on that axis ([`ParallaxLayer::copy_offset`]).
    ///
    /// An axis that does not repeat answers `[0, 0]`. A range whose
    /// first index exceeds its last is empty: no copy is in view. A
    /// period much smaller than the view asks for that many copies; it
    /// is not capped.
    #[must_use]
    pub fn repeat_range(
        &self,
        layer_camera: &Camera2d,
        viewport: Vec2,
        content: Rect,
    ) -> ([i32; 2], [i32; 2]) {
        let view = layer_camera.visible_rect(viewport);
        let period = self.repeat.unwrap_or(Vec2::ZERO);
        (
            copies(
                view.min.x,
                view.max.x,
                content.min.x,
                content.max.x,
                period.x,
            ),
            copies(
                view.min.y,
                view.max.y,
                content.min.y,
                content.max.y,
                period.y,
            ),
        )
    }

    /// How far copy `index` (per axis, from
    /// [`ParallaxLayer::repeat_range`]) is moved from the content, in
    /// layer units; zero on an axis that does not repeat.
    #[must_use]
    pub fn copy_offset(&self, index: [i32; 2]) -> Vec2 {
        let period = self.repeat.unwrap_or(Vec2::ZERO);
        #[allow(
            clippy::cast_precision_loss,
            reason = "copy indices past 2^24 are far beyond any view; the offset degrades, never fails"
        )]
        let offset = |k: i32, p: f32| if repeats(p) { k as f32 * p } else { 0.0 };
        Vec2::new(offset(index[0], period.x), offset(index[1], period.y))
    }
}

/// Whether a period component tiles.
fn repeats(period: f32) -> bool {
    period > 0.0 && period.is_finite()
}

/// The inclusive range of `k` for which `[lo, hi] + k * period` meets
/// the open interval `(view_min, view_max)`.
fn copies(view_min: f32, view_max: f32, lo: f32, hi: f32, period: f32) -> [i32; 2] {
    if !repeats(period) {
        return [0, 0];
    }
    // `hi + k p > view_min` and `lo + k p < view_max`.
    let first = ((view_min - hi) / period).floor() + 1.0;
    let last = ((view_max - lo) / period).ceil() - 1.0;
    #[allow(
        clippy::cast_possible_truncation,
        reason = "whole values; the cast saturates past the i32 range, which no view reaches"
    )]
    let range = [first as i32, last as i32];
    range
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layers_scroll_at_their_factor_about_the_origin() {
        let main = Camera2d::new(Vec2::new(110.0, 20.0)).with_zoom(4.0);
        let far = ParallaxLayer::new(Vec2::new(0.5, 0.0))
            .with_origin(Vec2::new(10.0, 0.0))
            .with_zoom_factor(0.5);
        let camera = far.camera(&main);
        assert_eq!(camera.position, Vec2::new(60.0, 0.0));
        assert!((camera.zoom - 2.0).abs() < 1e-6);
        let screen = ParallaxLayer::new(Vec2::ZERO)
            .with_zoom_factor(0.0)
            .camera(&main);
        assert_eq!(screen.position, Vec2::ZERO);
        assert_eq!(screen.zoom, 1.0);
        assert_eq!(ParallaxLayer::new(Vec2::ONE).camera(&main), main);
    }

    #[test]
    fn repeat_range_covers_the_view_and_no_more() {
        let layer = ParallaxLayer::new(Vec2::splat(0.5)).with_repeat(Vec2::new(100.0, 0.0));
        let content = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
        let viewport = Vec2::new(100.0, 100.0);
        // View [0, 100]: exactly one copy.
        let camera = Camera2d::new(Vec2::new(50.0, 0.0));
        assert_eq!(
            layer.repeat_range(&camera, viewport, content),
            ([0, 0], [0, 0])
        );
        // View [-130, -30]: copies -2 and -1.
        let camera = Camera2d::new(Vec2::new(-80.0, 0.0));
        let (x, y) = layer.repeat_range(&camera, viewport, content);
        assert_eq!((x, y), ([-2, -1], [0, 0]));
        for k in x[0]..=x[1] {
            let copy = content.translate(layer.copy_offset([k, 0]));
            assert!(copy.max.x > -130.0 && copy.min.x < -30.0);
        }
    }
}
