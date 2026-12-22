//! Fitting a fixed-size virtual screen into a window of any size.
//!
//! A game drawn at a virtual resolution (a pixel-art 320x180, a
//! 1920x1080 layout) has to land somewhere in a window of another size
//! and aspect. [`fit_screen`] decides where and how large by one of five
//! [`FitMode`]s, and the [`ScreenFit`] it returns maps window pixels to
//! virtual pixels and back. [`subpixel_camera`] keeps camera motion
//! smooth when a low-resolution image is upscaled by whole pixels.
//!
//! Window and virtual coordinates are pixels with the origin at the
//! top-left, y down. Pure arithmetic, no device.

use renew_math::{Rect, Vec2};

use crate::Camera2d;

/// How a virtual screen is fitted into a window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FitMode {
    /// Fill the window exactly, scaling each axis on its own: the image
    /// distorts when the aspects differ.
    Stretch,
    /// The largest uniform scale that shows the whole virtual image,
    /// centred, with bars on the spare axis.
    #[default]
    Contain,
    /// The largest whole-number scale, at least one, that shows the
    /// whole virtual image, centred on whole window pixels: crisp pixel
    /// art, with bars on both axes. A window smaller than the virtual
    /// size on either axis has no whole scale to offer and falls back to
    /// [`FitMode::Contain`].
    Integer,
    /// The smallest uniform scale that fills the window, centred: the
    /// image is cropped on the spare axis and the viewport reaches past
    /// the window there.
    Cover,
    /// [`FitMode::Contain`]'s scale with the virtual size grown along
    /// the spare axis until the image fills the window: no bars and no
    /// crop, and a wider window shows more of the world. The grown size
    /// can be fractional; a renderer sizing a target from it rounds up.
    Expand,
}

/// Where a virtual screen lands in a window, from [`fit_screen`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenFit {
    /// Window pixels per virtual pixel, per axis. The two are equal in
    /// every mode but [`FitMode::Stretch`]. Zero when the fit is
    /// degenerate (see [`fit_screen`]).
    pub scale: Vec2,
    /// Where the virtual image lands, in window pixels. Inside the
    /// window, except under [`FitMode::Cover`], where it reaches past
    /// the window on the cropped axis.
    pub viewport: Rect,
    /// The virtual size the image is drawn at, in virtual pixels: the
    /// size asked for, except under [`FitMode::Expand`], which grows it
    /// along the spare axis.
    pub virtual_size: Vec2,
}

/// Fit a virtual screen of `virtual_size` pixels into a window of
/// `window` pixels by `mode`.
///
/// A window of zero size (minimised) gives a zero scale and an empty
/// viewport, so nothing draws and no window point maps to the virtual
/// screen. So does a virtual size that is not positive and finite on
/// both axes, or a window size that is negative or not finite.
#[must_use]
pub fn fit_screen(virtual_size: Vec2, window: Vec2, mode: FitMode) -> ScreenFit {
    let valid = virtual_size.x > 0.0
        && virtual_size.y > 0.0
        && virtual_size.is_finite()
        && window.x >= 0.0
        && window.y >= 0.0
        && window.is_finite();
    if !valid {
        return ScreenFit {
            scale: Vec2::ZERO,
            viewport: Rect::ZERO,
            virtual_size,
        };
    }
    let ratio = window / virtual_size;
    let contain = ratio.min_element();
    match mode {
        FitMode::Stretch => ScreenFit {
            scale: ratio,
            viewport: Rect::from_min_size(Vec2::ZERO, window),
            virtual_size,
        },
        FitMode::Contain => centred(virtual_size, window, contain),
        FitMode::Cover => centred(virtual_size, window, ratio.max_element()),
        FitMode::Integer => {
            let whole = contain.floor();
            if whole < 1.0 {
                return centred(virtual_size, window, contain);
            }
            let size = virtual_size * whole;
            ScreenFit {
                scale: Vec2::splat(whole),
                viewport: Rect::from_min_size(((window - size) * 0.5).floor(), size),
                virtual_size,
            }
        }
        FitMode::Expand => {
            if contain <= 0.0 {
                return centred(virtual_size, window, contain);
            }
            // The tight axis keeps its size exactly; the spare one grows
            // to fill the window at the same scale.
            let grown = if ratio.x <= ratio.y {
                Vec2::new(virtual_size.x, (window.y / contain).max(virtual_size.y))
            } else {
                Vec2::new((window.x / contain).max(virtual_size.x), virtual_size.y)
            };
            ScreenFit {
                scale: Vec2::splat(contain),
                viewport: Rect::from_min_size(Vec2::ZERO, window),
                virtual_size: grown,
            }
        }
    }
}

/// The virtual image at a uniform `scale`, centred in the window.
fn centred(virtual_size: Vec2, window: Vec2, scale: f32) -> ScreenFit {
    let size = virtual_size * scale;
    ScreenFit {
        scale: Vec2::splat(scale),
        viewport: Rect::from_min_size((window - size) * 0.5, size),
        virtual_size,
    }
}

impl ScreenFit {
    /// The virtual pixel under the window point `point`, or `None` when
    /// it falls in the bars (outside the viewport; the viewport's top
    /// and left edges are inside, its bottom and right edges are not).
    /// Mouse and touch input go through this.
    #[must_use]
    pub fn window_to_virtual(&self, point: Vec2) -> Option<Vec2> {
        let view = self.viewport;
        let inside = point.x >= view.min.x
            && point.x < view.max.x
            && point.y >= view.min.y
            && point.y < view.max.y;
        inside.then(|| (point - view.min) / self.scale)
    }

    /// The window point where the virtual point `point` lands.
    #[must_use]
    pub fn virtual_to_window(&self, point: Vec2) -> Vec2 {
        self.viewport.min + point * self.scale
    }

    /// The part of the virtual image a window of `window` pixels shows,
    /// in virtual pixels: all of it, except under [`FitMode::Cover`],
    /// where the cropped axis loses its ends. Anchor screen-edge UI to
    /// this. `Rect::ZERO` when nothing shows.
    #[must_use]
    pub fn visible_virtual(&self, window: Vec2) -> Rect {
        let seen = self
            .viewport
            .intersection(Rect::from_min_size(Vec2::ZERO, window));
        match seen {
            Some(seen) if self.scale.x > 0.0 && self.scale.y > 0.0 => Rect::from_min_max(
                (seen.min - self.viewport.min) / self.scale,
                (seen.max - self.viewport.min) / self.scale,
            ),
            _ => Rect::ZERO,
        }
    }
}

/// `camera` moved by less than a pixel so the world grid lands on whole
/// pixels of a `target_size` target, and the fraction it moved by, in
/// target pixels: a world point the original camera puts at pixel `p`
/// the returned one puts at `p - fraction`.
///
/// This is how a pixel-perfect game keeps smooth camera motion. Draw
/// the world into a low-resolution target one pixel larger than the
/// virtual size on each axis, with the returned camera and that larger
/// size as `target_size`, so every world texel lands on whole target
/// pixels. Then draw the target upscaled by [`ScreenFit::scale`], its
/// top-left at `viewport.min + (fraction - 0.5) * scale` and scissored to
/// [`ScreenFit::viewport`]: the art stays crisp squares while the
/// picture moves in window pixels rather than whole virtual pixels, and
/// the spare pixel covers the edge the shift uncovers.
///
/// The arithmetic matches [`Camera2d::pixel_snapped`]. A turned camera,
/// or one with a zero or non-finite zoom, has no grid to land on and
/// comes back unchanged with a zero fraction.
#[must_use]
pub fn subpixel_camera(camera: &Camera2d, target_size: Vec2) -> (Camera2d, Vec2) {
    if camera.rotation != 0.0 || !camera.zoom.is_finite() || camera.zoom == 0.0 {
        return (*camera, Vec2::ZERO);
    }
    let centre = target_size * 0.5 + camera.offset;
    let translation = centre - camera.position * camera.zoom;
    let snapped = translation.round();
    let mut moved = *camera;
    moved.position = (centre - snapped) / camera.zoom;
    (moved, translation - snapped)
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIRTUAL: Vec2 = Vec2::new(320.0, 180.0);

    #[test]
    fn contain_letterboxes_and_cover_crops() {
        // 16:10 window around a 16:9 screen: bars top and bottom.
        let fit = fit_screen(VIRTUAL, Vec2::new(1280.0, 800.0), FitMode::Contain);
        assert_eq!(fit.scale, Vec2::splat(4.0));
        assert_eq!(fit.viewport, Rect::from_xywh(0.0, 40.0, 1280.0, 720.0));
        assert_eq!(fit.window_to_virtual(Vec2::new(10.0, 20.0)), None);
        assert_eq!(
            fit.window_to_virtual(Vec2::new(640.0, 400.0)),
            Some(Vec2::new(160.0, 90.0))
        );
        let cover = fit_screen(VIRTUAL, Vec2::new(1280.0, 800.0), FitMode::Cover);
        assert!((cover.scale.x - 800.0 / 180.0).abs() < 1e-5);
        assert!(cover.viewport.min.x < 0.0 && cover.viewport.min.y.abs() < 1e-3);
        let seen = cover.visible_virtual(Vec2::new(1280.0, 800.0));
        assert!((seen.height() - 180.0).abs() < 1e-3 && seen.width() < 320.0);
    }

    #[test]
    fn integer_scales_by_whole_pixels_and_falls_back_when_too_small() {
        let fit = fit_screen(VIRTUAL, Vec2::new(1366.0, 768.0), FitMode::Integer);
        assert_eq!(fit.scale, Vec2::splat(4.0));
        assert_eq!(fit.viewport, Rect::from_xywh(43.0, 24.0, 1280.0, 720.0));
        let small = fit_screen(VIRTUAL, Vec2::new(160.0, 120.0), FitMode::Integer);
        assert_eq!(small.scale, Vec2::splat(0.5));
        let gone = fit_screen(VIRTUAL, Vec2::ZERO, FitMode::Integer);
        assert_eq!(gone.window_to_virtual(Vec2::ZERO), None);
    }

    #[test]
    fn expand_grows_the_spare_axis_and_stretch_fills() {
        let fit = fit_screen(VIRTUAL, Vec2::new(1280.0, 800.0), FitMode::Expand);
        assert_eq!(fit.scale, Vec2::splat(4.0));
        assert_eq!(fit.virtual_size, Vec2::new(320.0, 200.0));
        assert_eq!(fit.viewport, Rect::from_xywh(0.0, 0.0, 1280.0, 800.0));
        let stretch = fit_screen(VIRTUAL, Vec2::new(640.0, 540.0), FitMode::Stretch);
        assert_eq!(stretch.scale, Vec2::new(2.0, 3.0));
        assert_eq!(
            stretch.virtual_to_window(Vec2::new(10.0, 10.0)),
            Vec2::new(20.0, 30.0)
        );
    }

    #[test]
    fn subpixel_camera_lands_the_grid_and_returns_what_it_removed() {
        let target = Vec2::new(321.0, 181.0);
        let camera = Camera2d::new(Vec2::new(10.3, -7.6)).with_zoom(2.0);
        let (snapped, fraction) = subpixel_camera(&camera, target);
        let t = snapped.world_to_screen(target).translation;
        assert!((t - t.round()).length() < 1e-4);
        let world = Vec2::new(3.0, 4.0);
        let moved = camera.world_point_to_screen(world, target)
            - snapped.world_point_to_screen(world, target);
        assert!((moved - fraction).length() < 1e-4, "{moved:?} {fraction:?}");
        assert!(fraction.x.abs() <= 0.5 && fraction.y.abs() <= 0.5);
    }
}
