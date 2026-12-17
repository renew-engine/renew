//! World anchoring: where a 3D point lands on the canvas, for labels,
//! health bars and markers drawn over a scene.

use renew_math::{Mat4, Rect, Vec2, Vec3, Vec4};

/// Clip-space `w` below which a point counts as behind the camera.
const NEAR_EPSILON: f32 = 1e-4;

/// A world point projected onto the canvas.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    /// Where the point lands, in logical canvas pixels. May lie outside
    /// the canvas.
    pub position: Vec2,
    /// Distance from the camera along its view direction, in world units;
    /// always positive. From [`project_point`] this is clip-space `w`,
    /// which is that distance under a perspective projection and a
    /// constant 1 under an orthographic one; [`project_point_view`] takes
    /// it from the view matrix and is right for both.
    pub depth: f32,
    /// A size factor for what is drawn at the anchor: 1 at the reference
    /// distance, smaller further away. 1 until
    /// [`Anchor::scaled_by_distance`] sets it.
    pub scale: f32,
}

/// Clip coordinates to an anchor: `None` outside the depth range or when
/// the divide has no finite answer.
fn anchor_from_clip(clip: Vec4, depth: f32, canvas_size: Vec2) -> Option<Anchor> {
    // Written so that a NaN anywhere fails.
    if !(clip.w.is_finite() && clip.w > NEAR_EPSILON && depth.is_finite() && depth > 0.0) {
        return None;
    }
    // Reversed depth: the near plane is at z = w. Beyond it the point is
    // behind the camera (the only way an orthographic projection can say
    // so) or inside the near plane. A point beyond the far plane is still
    // in front: a marker for something past the draw distance stays. The
    // slack absorbs rounding at the plane.
    let slack = 1e-5 * clip.w;
    if !(clip.z <= clip.w + slack) {
        return None;
    }
    let ndc = Vec2::new(clip.x / clip.w, clip.y / clip.w);
    let position = Vec2::new(
        (ndc.x * 0.5 + 0.5) * canvas_size.x,
        (ndc.y * 0.5 + 0.5) * canvas_size.y,
    );
    if !position.is_finite() {
        return None;
    }
    Some(Anchor {
        position,
        depth,
        scale: 1.0,
    })
}

/// Project `world` through `view_projection` into a canvas of
/// `canvas_size` logical pixels.
///
/// The matrix is a camera's projection times view, in the engine's clip
/// convention (clip Y down, depth reversed). `None` when the point is not
/// in front of the camera — at or behind the camera plane (the case a
/// naive divide turns into a label mirrored onto the screen) or nearer
/// than the near plane — and for any input that is not finite. A point
/// beyond the far plane is projected like any other.
///
/// The anchor's `depth` is clip-space `w`: the distance under a
/// perspective projection, 1 under an orthographic one. Use
/// [`project_point_view`] where the distance itself matters for an
/// orthographic camera.
#[must_use]
pub fn project_point(view_projection: &Mat4, world: Vec3, canvas_size: Vec2) -> Option<Anchor> {
    let clip = view_projection.transform(Vec4::new(world.x, world.y, world.z, 1.0));
    anchor_from_clip(clip, clip.w, canvas_size)
}

/// [`project_point`] from a camera's two matrices, for any projection:
/// `view` takes world to view space and `projection` takes view to clip
/// space. The anchor's `depth` is the distance along the view direction,
/// taken from the view matrix, so it is right for an orthographic camera
/// too.
///
/// Which way view space looks is read from the projection: a camera that
/// looks down -Z (as `Mat4::look_at` builds it) and one that looks down +Z
/// (as `renew_camera`'s `View` builds it) both work, perspective or
/// orthographic, provided the projection maps depth reversed (near to
/// 1, far to 0) as the engine's projections do.
///
/// `None` as for [`project_point`].
#[must_use]
pub fn project_point_view(
    view: &Mat4,
    projection: &Mat4,
    world: Vec3,
    canvas_size: Vec2,
) -> Option<Anchor> {
    let eye = view.transform(Vec4::new(world.x, world.y, world.z, 1.0));
    let clip = projection.transform(eye);
    anchor_from_clip(clip, forward_sign(projection) * eye.z, canvas_size)
}

/// +1 when `projection` takes view-space +Z as forward, -1 when -Z: the
/// sign of clip `w` along view Z under perspective, else the opposite of
/// clip `z` along view Z (reversed depth falls with distance).
fn forward_sign(projection: &Mat4) -> f32 {
    let along = projection.transform(Vec4::new(0.0, 0.0, 1.0, 0.0));
    if along.w.abs() > 1e-6 {
        along.w.signum()
    } else if along.z > 0.0 {
        -1.0
    } else if along.z < 0.0 {
        1.0
    } else {
        -1.0
    }
}

/// [`project_point`] with a distance scale: `reference_distance / depth`,
/// held between `min_scale` and `max_scale`, so world-anchored widgets
/// shrink with distance without vanishing or filling the screen.
///
/// The limits may come in either order; a limit that is not a number
/// bounds nothing on its side. A reference distance that is not a
/// number leaves the scale at the lower limit, or at 1 when there is no
/// usable one. Under an orthographic projection the
/// depth is 1 for every point ([`project_point`]): project with
/// [`project_point_view`] and call [`Anchor::scaled_by_distance`] there.
#[must_use]
pub fn project_point_scaled(
    view_projection: &Mat4,
    world: Vec3,
    canvas_size: Vec2,
    reference_distance: f32,
    min_scale: f32,
    max_scale: f32,
) -> Option<Anchor> {
    project_point(view_projection, world, canvas_size)
        .map(|anchor| anchor.scaled_by_distance(reference_distance, min_scale, max_scale))
}

/// `value` held between `a` and `b`, whichever order they come in. A
/// bound that is not a number bounds nothing.
fn held(value: f32, a: f32, b: f32) -> f32 {
    if a.is_nan() || b.is_nan() {
        return value;
    }
    value.max(a.min(b)).min(a.max(b))
}

impl crate::Canvas {
    /// Save the state and move the origin to `anchor`, scaled by its
    /// distance factor: what is drawn next around `(0, 0)` appears at the
    /// world point, sized for its distance. Pair with
    /// [`Canvas::restore`](crate::Canvas::restore).
    ///
    /// Under a scale other than 1 text is drawn from the distance field,
    /// so that labels at many distances share one set of glyphs instead
    /// of each rasterising its own. A scale that is not a positive finite
    /// number counts as 1.
    pub fn push_anchor(&mut self, anchor: &Anchor) {
        self.save();
        self.translate(anchor.position);
        let scale = if anchor.scale.is_finite() && anchor.scale > 0.0 {
            anchor.scale
        } else {
            1.0
        };
        self.scale_by(Vec2::new(scale, scale));
        if (scale - 1.0).abs() > 1e-3 {
            self.set_field_text(true);
        }
    }
}

impl Anchor {
    /// The anchor with its `scale` set from its depth:
    /// `reference_distance / depth`, held between `min_scale` and
    /// `max_scale` (in either order; a limit that is not a number bounds
    /// nothing on its side). Where the ratio is not a positive number the
    /// scale is the lower limit, or 1 when there is no usable one.
    #[must_use]
    pub fn scaled_by_distance(
        mut self,
        reference_distance: f32,
        min_scale: f32,
        max_scale: f32,
    ) -> Self {
        let (low, high) = match (min_scale.is_nan(), max_scale.is_nan()) {
            (false, false) => (min_scale.min(max_scale), min_scale.max(max_scale)),
            (true, false) => (f32::NEG_INFINITY, max_scale),
            (false, true) => (min_scale, f32::INFINITY),
            (true, true) => (f32::NEG_INFINITY, f32::INFINITY),
        };
        let ratio = reference_distance / self.depth;
        // Written so that a NaN ratio takes the fallback.
        self.scale = if ratio > 0.0 && ratio.is_finite() {
            let scale = ratio.max(low).min(high);
            if scale > 0.0 && scale.is_finite() {
                scale
            } else {
                ratio
            }
        } else if low.is_finite() && low > 0.0 {
            low
        } else {
            1.0
        };
        self
    }

    /// Whether the anchor lies on a canvas of `canvas_size`, allowing
    /// `margin` logical pixels beyond its edges (negative to require the
    /// anchor to be that far inside). False when anything is not a number.
    #[must_use]
    pub fn on_screen(&self, canvas_size: Vec2, margin: f32) -> bool {
        self.position.x >= -margin
            && self.position.y >= -margin
            && self.position.x <= canvas_size.x + margin
            && self.position.y <= canvas_size.y + margin
    }

    /// The anchor held inside `bounds`, for off-screen indicators.
    ///
    /// Returns the clamped position, whether clamping moved it, and the
    /// angle (radians, 0 = +X, clockwise on screen) from the centre of
    /// `bounds` towards the anchor — the direction an edge arrow points.
    ///
    /// The corners of `bounds` may come in either order. A bound that is
    /// not a number bounds nothing on its axis, and an angle that cannot
    /// be worked out is 0.
    #[must_use]
    pub fn clamped_to(&self, bounds: Rect) -> (Vec2, bool, f32) {
        let clamped = Vec2::new(
            held(self.position.x, bounds.min.x, bounds.max.x),
            held(self.position.y, bounds.min.y, bounds.max.y),
        );
        let center = Vec2::new(
            f32::midpoint(bounds.min.x, bounds.max.x),
            f32::midpoint(bounds.min.y, bounds.max.y),
        );
        let angle = (self.position.y - center.y).atan2(self.position.x - center.x);
        let angle = if angle.is_finite() { angle } else { 0.0 };
        (clamped, clamped != self.position, angle)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A matrix whose clip `w` is the distance along -Z and whose x/y pass
    /// through: enough to exercise the divide and the rejection.
    fn simple_projection() -> Mat4 {
        Mat4::from_cols(
            Vec4::new(1.0, 0.0, 0.0, 0.0),
            Vec4::new(0.0, 1.0, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 0.0, -1.0),
            Vec4::new(0.0, 0.0, 1.0, 0.0),
        )
    }

    #[test]
    fn a_point_ahead_lands_on_the_canvas_and_one_behind_is_rejected() {
        let vp = simple_projection();
        let size = Vec2::new(800.0, 600.0);
        let ahead = project_point(&vp, Vec3::new(0.0, 0.0, -10.0), size).unwrap();
        assert!((ahead.position.x - 400.0).abs() < 1e-3);
        assert!((ahead.position.y - 300.0).abs() < 1e-3);
        assert!((ahead.depth - 10.0).abs() < 1e-4);
        assert!(project_point(&vp, Vec3::new(0.0, 0.0, 10.0), size).is_none());
        assert!(project_point(&vp, Vec3::new(0.0, 0.0, 0.0), size).is_none());
    }

    #[test]
    fn an_orthographic_camera_rejects_what_is_behind_it_and_reports_distance() {
        // Reversed depth over 0.1..100 with w = 1: the far plane at clip
        // z = 0, the near plane at 1.
        let (near, far) = (0.1f32, 100.0f32);
        let k = 1.0 / (far - near);
        let projection = Mat4::from_cols(
            Vec4::new(0.25, 0.0, 0.0, 0.0),
            Vec4::new(0.0, 0.25, 0.0, 0.0),
            Vec4::new(0.0, 0.0, k, 0.0),
            Vec4::new(0.0, 0.0, far * k, 1.0),
        );
        let view = Mat4::IDENTITY;
        let size = Vec2::new(800.0, 600.0);
        let ahead = project_point_view(&view, &projection, Vec3::new(1.0, 0.0, -10.0), size);
        let ahead = ahead.unwrap();
        assert!((ahead.depth - 10.0).abs() < 1e-4, "{}", ahead.depth);
        assert!((ahead.position.x - 500.0).abs() < 1e-3);
        for z in [5.0, 500.0, -0.05] {
            let p = Vec3::new(1.0, 1.0, z);
            assert!(
                project_point_view(&view, &projection, p, size).is_none(),
                "{z}"
            );
            assert!(project_point(&projection, p, size).is_none(), "{z}");
        }
        // Beyond the far plane is still in front: a marker for something
        // past the draw distance stays on screen.
        let past = project_point_view(&view, &projection, Vec3::new(1.0, 0.0, -150.0), size);
        assert!((past.unwrap().depth - 150.0).abs() < 1e-3);
        assert!(project_point(&projection, Vec3::new(1.0, 0.0, -2000.0), size).is_some());
        // The distance, not the constant w, sets the scale.
        let scaled = ahead.scaled_by_distance(5.0, 0.25, 2.0);
        assert!((scaled.scale - 0.5).abs() < 1e-5);
    }

    /// A camera that looks down +Z in view space, built the way the
    /// engine's camera crate builds its view and projections: the eye at
    /// `(0, 0, 10)` looking towards the origin, near 0.1, far 100.
    fn plus_z_camera(orthographic: bool) -> (Mat4, Mat4) {
        let (right, up, forward) = (
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.0, 0.0, -1.0),
        );
        let eye = Vec3::new(0.0, 0.0, 10.0);
        let view = Mat4::from_cols(
            Vec4::new(right.x, up.x, forward.x, 0.0),
            Vec4::new(right.y, up.y, forward.y, 0.0),
            Vec4::new(right.z, up.z, forward.z, 0.0),
            Vec4::new(-right.dot(eye), -up.dot(eye), -forward.dot(eye), 1.0),
        );
        let (near, far) = (0.1f32, 100.0f32);
        let range = far - near;
        let projection = if orthographic {
            Mat4::from_cols(
                Vec4::new(0.1, 0.0, 0.0, 0.0),
                Vec4::new(0.0, -0.1, 0.0, 0.0),
                Vec4::new(0.0, 0.0, -1.0 / range, 0.0),
                Vec4::new(0.0, 0.0, far / range, 1.0),
            )
        } else {
            let focal = 1.0 / 0.5f32.tan();
            Mat4::from_cols(
                Vec4::new(focal, 0.0, 0.0, 0.0),
                Vec4::new(0.0, -focal, 0.0, 0.0),
                Vec4::new(0.0, 0.0, -near / range, 1.0),
                Vec4::new(0.0, 0.0, far * near / range, 0.0),
            )
        };
        (view, projection)
    }

    #[test]
    fn a_camera_looking_down_plus_z_projects_by_its_own_view() {
        let size = Vec2::new(800.0, 600.0);
        for orthographic in [false, true] {
            let (view, projection) = plus_z_camera(orthographic);
            for ahead in [50.0f32, 99.0, 150.0] {
                let anchor =
                    project_point_view(&view, &projection, Vec3::new(0.0, 0.0, 10.0 - ahead), size);
                let anchor =
                    anchor.unwrap_or_else(|| panic!("{ahead} ahead, ortho {orthographic}"));
                assert!((anchor.depth - ahead).abs() < 1e-3, "{}", anchor.depth);
                assert!((anchor.position.x - 400.0).abs() < 1e-2);
            }
            for behind in [1.0f32, 40.0] {
                let p = Vec3::new(0.0, 0.0, 10.0 + behind);
                assert!(
                    project_point_view(&view, &projection, p, size).is_none(),
                    "{behind} behind, ortho {orthographic}"
                );
                assert!(project_point(&(projection * view), p, size).is_none());
            }
        }
    }

    #[test]
    fn hostile_numbers_never_panic_and_give_stated_answers() {
        let anchor = Anchor {
            position: Vec2::new(1000.0, 300.0),
            depth: 5.0,
            scale: 1.0,
        };
        let nan = f32::NAN;
        // A bound that is not a number bounds nothing on its axis.
        let (p, moved, angle) = anchor.clamped_to(Rect::from_min_max(
            Vec2::new(nan, 0.0),
            Vec2::new(800.0, 600.0),
        ));
        assert_eq!((p, moved), (anchor.position, false));
        assert_eq!(angle, 0.0);
        let (p, _, _) = anchor.clamped_to(Rect::from_min_max(
            Vec2::new(0.0, nan),
            Vec2::new(800.0, nan),
        ));
        assert_eq!(p, Vec2::new(800.0, 300.0));
        // Reversed corners are put in order.
        let (p, _, _) = anchor.clamped_to(Rect::from_min_max(
            Vec2::new(800.0, 600.0),
            Vec2::new(0.0, 0.0),
        ));
        assert_eq!(p, Vec2::new(800.0, 300.0));
        let lost = Anchor {
            position: Vec2::new(nan, f32::INFINITY),
            ..anchor
        };
        let (_, _, angle) = lost.clamped_to(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));
        assert!(angle.is_finite());
        assert!(!lost.on_screen(Vec2::new(800.0, 600.0), nan));

        for (reference, low, high) in [
            (nan, 0.5, 2.0),
            (10.0, nan, 2.0),
            (10.0, nan, nan),
            (f32::INFINITY, 2.0, 0.5),
            (-10.0, -1.0, 0.0),
            (0.0, 0.0, 0.0),
        ] {
            let scale = anchor.scaled_by_distance(reference, low, high).scale;
            assert!(
                scale.is_finite() && scale > 0.0,
                "{reference} {low} {high}: {scale}"
            );
        }
        // A limit that is not a number leaves the other one in force.
        assert_eq!(anchor.scaled_by_distance(10.0, nan, 1.5).scale, 1.5);
        assert_eq!(anchor.scaled_by_distance(1.0, 0.5, nan).scale, 0.5);
        let vp = simple_projection();
        for world in [
            Vec3::new(nan, 0.0, -10.0),
            Vec3::new(0.0, f32::INFINITY, -10.0),
            Vec3::new(0.0, 0.0, f32::NEG_INFINITY),
            Vec3::new(1.0e30, 1.0e30, -1.0e-30),
            // And one sane point, which must come through whole.
            Vec3::new(0.0, 0.0, -10.0),
        ] {
            for size in [
                Vec2::new(800.0, 600.0),
                Vec2::new(nan, 600.0),
                Vec2::splat(f32::MAX),
            ] {
                if let Some(found) = project_point(&vp, world, size) {
                    assert!(found.position.is_finite() && found.depth > 0.0);
                }
                let _ = project_point_scaled(&vp, world, size, nan, nan, 1.0);
                let _ = project_point_view(&vp, &vp, world, size);
            }
        }
        let broken = Mat4::from_cols(
            Vec4::splat(nan),
            Vec4::splat(nan),
            Vec4::splat(nan),
            Vec4::splat(nan),
        );
        assert!(project_point(&broken, Vec3::ZERO, Vec2::new(800.0, 600.0)).is_none());
    }

    #[test]
    fn scale_follows_distance_between_its_limits() {
        let vp = simple_projection();
        let size = Vec2::new(800.0, 600.0);
        let near = project_point_scaled(&vp, Vec3::new(0.0, 0.0, -5.0), size, 10.0, 0.5, 1.5);
        let far = project_point_scaled(&vp, Vec3::new(0.0, 0.0, -100.0), size, 10.0, 0.5, 1.5);
        let mid = project_point_scaled(&vp, Vec3::new(0.0, 0.0, -10.0), size, 10.0, 0.5, 1.5);
        assert_eq!(near.unwrap().scale, 1.5);
        assert_eq!(far.unwrap().scale, 0.5);
        assert!((mid.unwrap().scale - 1.0).abs() < 1e-5);
    }

    #[test]
    fn an_off_screen_anchor_clamps_to_the_edge_with_a_direction() {
        let anchor = Anchor {
            position: Vec2::new(1000.0, 300.0),
            depth: 5.0,
            scale: 1.0,
        };
        let size = Vec2::new(800.0, 600.0);
        assert!(!anchor.on_screen(size, 0.0));
        let (p, moved, angle) = anchor.clamped_to(Rect::from_xywh(0.0, 0.0, 800.0, 600.0));
        assert!(moved);
        assert!((p.x - 800.0).abs() < 1e-4 && (p.y - 300.0).abs() < 1e-4);
        assert!(angle.abs() < 1e-4);
    }

    #[test]
    fn a_point_whose_canvas_position_overflows_is_rejected() {
        let vp = simple_projection();
        let world = Vec3::new(1000.0, 0.0, -1.0);
        assert!(project_point(&vp, world, Vec2::new(800.0, 600.0)).is_some());
        assert!(project_point(&vp, world, Vec2::splat(f32::MAX)).is_none());
    }

    #[test]
    fn a_projection_that_says_nothing_about_depth_takes_minus_z_as_forward() {
        // Clip z and w ignore view z entirely.
        let flat = Mat4::from_cols(
            Vec4::new(1.0, 0.0, 0.0, 0.0),
            Vec4::new(0.0, 1.0, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 0.5, 1.0),
        );
        let size = Vec2::new(800.0, 600.0);
        let ahead = project_point_view(&Mat4::IDENTITY, &flat, Vec3::new(0.0, 0.0, -10.0), size);
        assert!((ahead.unwrap().depth - 10.0).abs() < 1e-5);
        let behind = Vec3::new(0.0, 0.0, 10.0);
        assert!(project_point_view(&Mat4::IDENTITY, &flat, behind, size).is_none());
    }

    #[test]
    fn limits_that_allow_no_positive_scale_leave_the_ratio() {
        let anchor = Anchor {
            position: Vec2::ZERO,
            depth: 5.0,
            scale: 1.0,
        };
        assert_eq!(anchor.scaled_by_distance(10.0, -1.0, 0.0).scale, 2.0);
    }

    #[test]
    fn on_screen_checks_every_edge() {
        let size = Vec2::new(800.0, 600.0);
        let at = |x: f32, y: f32| Anchor {
            position: Vec2::new(x, y),
            depth: 1.0,
            scale: 1.0,
        };
        assert!(at(400.0, 300.0).on_screen(size, 0.0));
        assert!(at(800.0, 600.0).on_screen(size, 0.0));
        assert!(!at(400.0, 601.0).on_screen(size, 0.0));
        assert!(at(400.0, 601.0).on_screen(size, 2.0));
        assert!(!at(400.0, -1.0).on_screen(size, 0.0));
    }

    #[test]
    fn an_anchor_moves_and_scales_what_is_drawn_next_until_restored() {
        let mut canvas = crate::Canvas::new();
        canvas.begin_frame(Vec2::new(800.0, 600.0), 1.0);
        let anchor = Anchor {
            position: Vec2::new(100.0, 50.0),
            depth: 20.0,
            scale: 2.0,
        };
        canvas.push_anchor(&anchor);
        let m = canvas.device_transform();
        assert_eq!(m.transform_point(Vec2::ZERO), Vec2::new(100.0, 50.0));
        assert_eq!(
            m.transform_point(Vec2::new(1.0, 1.0)),
            Vec2::new(102.0, 52.0)
        );
        // Scaled text shares the distance field rather than rasterising
        // at every size.
        assert!(canvas.field_text());
        canvas.restore();
        assert_eq!(
            canvas.device_transform().transform_point(Vec2::ZERO),
            Vec2::ZERO
        );
        assert!(!canvas.field_text());
        // A scale that is not a positive number counts as one: moved, not
        // scaled, and text stays rasterised at size.
        for scale in [f32::NAN, -2.0, 0.0, 1.0] {
            canvas.push_anchor(&Anchor { scale, ..anchor });
            let m = canvas.device_transform();
            assert_eq!(
                m.transform_point(Vec2::new(1.0, 1.0)),
                Vec2::new(101.0, 51.0)
            );
            assert!(!canvas.field_text(), "{scale}");
            canvas.restore();
        }
    }
}
