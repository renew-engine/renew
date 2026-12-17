//! Shadow-map helpers for a directional light: where to split the
//! view into cascades, and the orthographic light camera that covers
//! each one.

use renew_math::Vec3;

use crate::smooth::{Bound, unit_or};
use crate::{Camera, LightCamera, Orthographic, View};

/// Fills `out` with the far distance of each cascade for a view from
/// `near` to `far`, by the practical split scheme: `lambda` blends
/// between even spacing (0) and logarithmic spacing (1). Logarithmic
/// spacing gives every cascade the same texel density on screen but
/// spends most of the range on the first few metres; values around
/// 0.5–0.8 are usual. The last entry is exactly `far`.
pub fn cascade_splits(near: f32, far: f32, lambda: f32, out: &mut [f32]) {
    let count = out.len();
    let near = near.max(1.0e-4);
    let far = far.max(near);
    // `max` ignores a NaN operand: a blend that is not a number reads
    // as even spacing.
    let lambda = lambda.bound(0.0, 1.0);
    for (index, slot) in out.iter_mut().enumerate() {
        #[allow(clippy::cast_precision_loss, reason = "cascade counts are tiny")]
        let fraction = (index + 1) as f32 / count as f32;
        let even = near + (far - near) * fraction;
        let logarithmic = near * (far / near).powf(fraction);
        *slot = even + (logarithmic - even) * lambda;
    }
    if let Some(last) = out.last_mut() {
        *last = far;
    }
}

/// How a light camera is fitted around the region it must cover.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ShadowFit {
    /// A square box around the region's bounding sphere, moved in
    /// whole-texel steps. Its size does not change as the view turns,
    /// so shadow edges do not crawl. Wastes some resolution.
    #[default]
    Stable,
    /// The tightest box around the region in light space. Sharpest
    /// shadows; edges shimmer as the view turns because the box
    /// changes shape every frame.
    Tight,
}

/// One fitted shadow cascade.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cascade {
    /// The light's view and orthographic projection for this cascade.
    pub light: LightCamera,
    /// Distance in front of the eye where the cascade begins.
    pub near: f32,
    /// Distance in front of the eye where the cascade ends.
    pub far: f32,
    /// World units covered by one shadow-map texel (the larger axis) —
    /// what depth bias and filter radius should scale with.
    pub texel_size: f32,
}

/// The orthographic light camera covering `points` for a light
/// travelling along `light_direction`, and the world size of one of
/// its texels on a square map `resolution` texels across.
///
/// `caster_margin` extends the box toward the light by that many world
/// units so that casters outside the region still shadow it. Returns
/// `None` for no points.
#[must_use]
pub fn fit_light_to_points(
    points: &[Vec3],
    light_direction: Vec3,
    resolution: u32,
    fit: ShadowFit,
    caster_margin: f32,
) -> Option<(LightCamera, f32)> {
    let first = *points.first()?;
    let direction = unit_or(light_direction, Vec3::new(0.0, -1.0, 0.0));
    // The light's basis comes from the same code that will build its
    // view matrix, so snapping here is snapping there.
    let (right, up, forward) = View::look_at(Vec3::ZERO, direction).axes();
    #[allow(
        clippy::cast_precision_loss,
        reason = "shadow map sizes are far below f32's exact-integer range"
    )]
    let texels = resolution.max(1) as f32;
    let margin = caster_margin.max(0.0);
    let (centre_x, centre_y, start_z, half_width, half_height, depth) = match fit {
        ShadowFit::Stable => {
            let mut centre = Vec3::ZERO;
            for point in points {
                centre += *point;
            }
            #[allow(
                clippy::cast_precision_loss,
                reason = "point counts here are a handful of frustum corners"
            )]
            let centre = centre * (1.0 / points.len() as f32);
            let mut radius = 0.0f32;
            for point in points {
                radius = radius.max((*point - centre).length());
            }
            // Quantise the radius so float noise in the corners cannot
            // change the box size from frame to frame.
            let radius = ((radius * 16.0).ceil() / 16.0).max(1.0e-3);
            // Snapping moves the box by up to a texel; a constant pad
            // keeps the region inside it.
            let radius = radius * (1.0 + 2.0 / texels);
            let texel = 2.0 * radius / texels;
            (
                (centre.dot(right) / texel).floor() * texel,
                (centre.dot(up) / texel).floor() * texel,
                centre.dot(forward) - radius,
                radius,
                radius,
                2.0 * radius,
            )
        }
        ShadowFit::Tight => {
            let project = |p: Vec3| Vec3::new(p.dot(right), p.dot(up), p.dot(forward));
            let mut low = project(first);
            let mut high = low;
            for point in points {
                let p = project(*point);
                low = low.min(p);
                high = high.max(p);
            }
            let half_width = ((high.x - low.x) * 0.5).max(1.0e-3);
            let half_height = ((high.y - low.y) * 0.5).max(1.0e-3);
            (
                f32::midpoint(high.x, low.x),
                f32::midpoint(high.y, low.y),
                low.z,
                half_width,
                half_height,
                (high.z - low.z).max(1.0e-3),
            )
        }
    };
    let eye = right * centre_x + up * centre_y + forward * (start_z - margin);
    let light = LightCamera {
        view: View::look_at(eye, eye + forward),
        projection: Orthographic::new(half_width, half_height, 0.0, depth + margin),
    };
    Some((light, 2.0 * half_width.max(half_height) / texels))
}

/// Fits one cascade: the light camera covering the slice of `camera`'s
/// view between `split_near` and `split_far` (distances in front of
/// the eye).
#[must_use]
pub fn fit_cascade(
    camera: &Camera,
    split_near: f32,
    split_far: f32,
    light_direction: Vec3,
    resolution: u32,
    fit: ShadowFit,
    caster_margin: f32,
) -> Cascade {
    let corners = camera.frustum_corners(split_near, split_far);
    let (light, texel_size) =
        fit_light_to_points(&corners, light_direction, resolution, fit, caster_margin).unwrap_or((
            LightCamera {
                view: View::look_at(camera.view.eye, camera.view.eye + light_direction),
                projection: Orthographic::new(1.0, 1.0, 0.0, 1.0),
            },
            1.0,
        ));
    Cascade {
        light,
        near: split_near,
        far: split_far,
        texel_size,
    }
}

/// Fits every cascade of a split scheme: `splits[i]` is the far
/// distance of cascade `i` (as [`cascade_splits`] writes them) and the
/// first cascade starts at the camera's near plane. Writes as many
/// cascades as fit in both slices and returns how many.
#[allow(
    clippy::too_many_arguments,
    reason = "a cascade set is described by exactly these independent choices"
)]
pub fn fit_cascades(
    camera: &Camera,
    splits: &[f32],
    light_direction: Vec3,
    resolution: u32,
    fit: ShadowFit,
    caster_margin: f32,
    out: &mut [Cascade],
) -> usize {
    let mut near = camera.projection.near;
    let mut written = 0;
    for (slot, far) in out.iter_mut().zip(splits) {
        *slot = fit_cascade(
            camera,
            near,
            *far,
            light_direction,
            resolution,
            fit,
            caster_margin,
        );
        near = *far;
        written += 1;
    }
    written
}

/// Which cascade a point `view_distance` in front of the eye falls in,
/// given the cascades' far distances; `None` beyond the last.
#[must_use]
pub fn cascade_index(splits: &[f32], view_distance: f32) -> Option<usize> {
    splits.iter().position(|far| view_distance <= *far)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Projection;

    fn camera(eye: Vec3, target: Vec3) -> Camera {
        Camera {
            view: View::look_at(eye, target),
            projection: Projection::perspective(1.0, 16.0 / 9.0, 0.1, 200.0),
        }
    }

    #[test]
    fn splits_run_from_even_to_logarithmic_and_end_at_far() {
        let mut even = [0.0; 4];
        cascade_splits(1.0, 81.0, 0.0, &mut even);
        assert!((even[0] - 21.0).abs() < 1e-4 && (even[3] - 81.0).abs() < 1e-4);
        let mut log = [0.0; 4];
        cascade_splits(1.0, 81.0, 1.0, &mut log);
        assert!((log[0] - 3.0).abs() < 1e-4 && (log[1] - 9.0).abs() < 1e-3);
        let mut mixed = [0.0; 4];
        cascade_splits(1.0, 81.0, 0.5, &mut mixed);
        assert!(mixed.windows(2).all(|pair| pair[0] < pair[1]));
        assert!((mixed[0] - 12.0).abs() < 1e-3);
        assert_eq!(cascade_index(&log, 5.0), Some(1));
        assert_eq!(cascade_index(&log, 500.0), None);
    }

    #[test]
    fn hostile_numbers_never_panic_and_sane_inputs_stay_finite() {
        let bad = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::MAX,
            0.0,
            -1.0,
            1.0e30,
        ];
        let sane = camera(Vec3::new(3.0, 2.0, -4.0), Vec3::new(10.0, 0.0, 20.0));
        for x in bad {
            for y in bad {
                let mut splits = [0.0f32; 4];
                cascade_splits(x, y, x, &mut splits);
                cascade_splits(0.1, 100.0, x, &mut splits);
                assert!(splits.iter().all(|s| s.is_finite()) && (splits[3] - 100.0).abs() < 1e-3);
                cascade_splits(x, y, y, &mut []);
                let _ = cascade_index(&splits, x);
                let direction = Vec3::new(x, y, x);
                for fit in [ShadowFit::Stable, ShadowFit::Tight] {
                    // A light direction that is not a direction falls
                    // back to straight down.
                    let cascade = fit_cascade(&sane, 0.1, 25.0, direction, 1024, fit, 5.0);
                    assert!(cascade.light.view.eye.is_finite(), "{direction:?}");
                    assert!(cascade.texel_size.is_finite() && cascade.texel_size > 0.0);
                    let _ = fit_cascade(&sane, x, y, direction, 0, fit, x);
                    let _ = fit_light_to_points(
                        &[Vec3::new(x, y, 0.0), Vec3::ZERO],
                        direction,
                        u32::MAX,
                        fit,
                        y,
                    );
                    assert!(fit_light_to_points(&[], direction, 16, fit, y).is_none());
                    let mut out = [cascade; 2];
                    assert_eq!(
                        fit_cascades(&sane, &[x, y, x], direction, 64, fit, x, &mut out),
                        2
                    );
                }
            }
        }
    }

    #[test]
    fn a_fitted_light_contains_its_slice_in_both_modes() {
        let camera = camera(Vec3::new(3.0, 2.0, -4.0), Vec3::new(10.0, 0.0, 20.0));
        let direction = Vec3::new(-0.4, -1.0, 0.3);
        for fit in [ShadowFit::Stable, ShadowFit::Tight] {
            let cascade = fit_cascade(&camera, 0.1, 25.0, direction, 2048, fit, 30.0);
            for corner in camera.frustum_corners(0.1, 25.0) {
                let ndc = cascade.light.world_to_ndc(corner);
                assert!(
                    ndc.x.abs() <= 1.001 && ndc.y.abs() <= 1.001,
                    "{fit:?} {ndc:?}"
                );
                assert!((0.0..=1.0).contains(&ndc.z), "{fit:?} depth {}", ndc.z);
            }
            assert!(cascade.texel_size > 0.0);
            // A caster well above the slice, toward the light, is
            // still inside the depth range.
            let above = camera.view.eye - direction.normalize() * 20.0;
            assert!((0.0..=1.0).contains(&cascade.light.world_to_ndc(above).z));
        }
    }

    #[test]
    fn a_stable_fit_keeps_its_size_and_moves_in_whole_texels() {
        let direction = Vec3::new(0.3, -1.0, 0.2);
        let fit = |eye: Vec3, target: Vec3| {
            fit_cascade(
                &camera(eye, target),
                0.1,
                30.0,
                direction,
                1024,
                ShadowFit::Stable,
                10.0,
            )
        };
        let a = fit(Vec3::ZERO, Vec3::new(0.0, 0.0, 10.0));
        let b = fit(Vec3::new(0.37, 0.0, 0.11), Vec3::new(4.0, 1.0, 9.0));
        assert!((a.light.projection.half_width - b.light.projection.half_width).abs() < 1e-6);
        let (right, up, _) = a.light.view.axes();
        for cascade in [a, b] {
            let texel = cascade.texel_size;
            for axis in [right, up] {
                let steps = cascade.light.view.eye.dot(axis) / texel;
                assert!((steps - steps.round()).abs() < 1e-2, "off the texel grid");
            }
        }
        let mut cascades = [a; 3];
        let written = fit_cascades(
            &camera(Vec3::ZERO, Vec3::new(0.0, 0.0, 10.0)),
            &[10.0, 40.0, 200.0],
            direction,
            1024,
            ShadowFit::Tight,
            5.0,
            &mut cascades,
        );
        assert_eq!(written, 3);
        assert!((cascades[1].near - 10.0).abs() < 1e-6 && (cascades[2].far - 200.0).abs() < 1e-6);
    }
}
