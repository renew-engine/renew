//! A view frustum as six inward-facing planes, for culling.

use core::borrow::Borrow;

use crate::{Aabb3, Mat4, Obb, Plane, Sphere, Vec3, Vec4};

/// The volume a view-projection matrix can see: six planes whose
/// normals point **inward**, so a point is inside when its signed
/// distance to every plane is not negative.
///
/// Plane order is [`LEFT`](Self::LEFT), [`RIGHT`](Self::RIGHT),
/// [`BOTTOM`](Self::BOTTOM), [`TOP`](Self::TOP), [`NEAR`](Self::NEAR),
/// [`FAR`](Self::FAR). The side names are clip-space sides — `LEFT` is
/// the `x = -w` boundary and `BOTTOM` the `y = -w` boundary — which is
/// all a culling test needs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Frustum {
    /// The six planes, unit normals pointing inward.
    pub planes: [Plane; 6],
}

impl Frustum {
    /// Index of the clip `x = -w` plane.
    pub const LEFT: usize = 0;
    /// Index of the clip `x = +w` plane.
    pub const RIGHT: usize = 1;
    /// Index of the clip `y = -w` plane.
    pub const BOTTOM: usize = 2;
    /// Index of the clip `y = +w` plane.
    pub const TOP: usize = 3;
    /// Index of the near plane (clip `z = w` under reversed depth).
    pub const NEAR: usize = 4;
    /// Index of the far plane (clip `z = 0` under reversed depth).
    pub const FAR: usize = 5;

    /// The frustum of a view-projection matrix under the engine's clip
    /// conventions: `-w <= x <= w`, `-w <= y <= w`, and **reversed
    /// depth** `0 <= z <= w` with the near plane at `z = w`.
    ///
    /// Pass `projection * view` for world-space planes, or a projection
    /// alone for view-space planes. A projection with its far plane at
    /// infinity has no far plane to extract; that slot is filled with a
    /// plane everything is inside.
    #[must_use]
    pub fn from_view_projection(view_projection: &Mat4) -> Self {
        let m = *view_projection;
        let (x, y, z, w) = (m.row(0), m.row(1), m.row(2), m.row(3));
        // A clip-space inequality `a . clip >= 0` is the world-space
        // plane `(a^T M) . p >= 0`: a combination of the matrix's rows.
        Self {
            planes: [
                plane_from_row(w + x),
                plane_from_row(w - x),
                plane_from_row(w + y),
                plane_from_row(w - y),
                plane_from_row(w - z),
                plane_from_row(z),
            ],
        }
    }

    /// Whether `point` is inside or on the boundary.
    #[must_use]
    pub fn contains_point(&self, point: Vec3) -> bool {
        self.planes
            .iter()
            .all(|plane| plane.signed_distance(point) >= 0.0)
    }

    /// Whether a sphere is at least partly inside.
    ///
    /// Conservative in the usual way: a sphere near a frustum corner but
    /// outside it can pass, never the reverse — nothing visible is
    /// culled.
    #[must_use]
    pub fn intersects_sphere(&self, sphere: impl Borrow<Sphere>) -> bool {
        let sphere = sphere.borrow();
        self.planes
            .iter()
            .all(|plane| plane.signed_distance(sphere.center) >= -sphere.radius)
    }

    /// Whether a sphere is entirely inside.
    #[must_use]
    pub fn contains_sphere(&self, sphere: impl Borrow<Sphere>) -> bool {
        let sphere = sphere.borrow();
        self.planes
            .iter()
            .all(|plane| plane.signed_distance(sphere.center) >= sphere.radius)
    }

    /// Whether a box is at least partly inside. Conservative like
    /// [`intersects_sphere`](Self::intersects_sphere): nothing visible
    /// is culled. Boxes with infinite or `f32::MAX` bounds (a sky, an
    /// ocean) are kept; a box with a NaN bound is culled.
    #[must_use]
    pub fn intersects_aabb(&self, aabb: impl Borrow<Aabb3>) -> bool {
        let aabb = aabb.borrow();
        // Per plane, the corner farthest along its normal: if even that
        // one is outside, the whole box is. Chosen by component, not as
        // centre plus reach, which turns infinite bounds into NaN.
        self.planes.iter().all(|plane| {
            let corner = select_corner(plane.normal, aabb.max, aabb.min);
            distance_to(plane, corner) >= 0.0
        })
    }

    /// Whether an oriented box is at least partly inside. Conservative
    /// like [`intersects_sphere`](Self::intersects_sphere), and tighter
    /// than testing the oriented box's axis-aligned bounds. Like
    /// [`intersects_aabb`](Self::intersects_aabb), a box with infinite or
    /// `f32::MAX` half extents is kept and one with a NaN is culled.
    #[must_use]
    pub fn intersects_obb(&self, obb: impl Borrow<Obb>) -> bool {
        let obb = obb.borrow();
        let [x, y, z] = obb.axes();
        // A box axis perpendicular to the normal contributes nothing,
        // however long it is (not `0 * inf = NaN`).
        let term = |along: f32, half: f32| {
            if along == 0.0 {
                0.0
            } else {
                along.abs() * half
            }
        };
        self.planes.iter().all(|plane| {
            let reach = term(plane.normal.dot(x), obb.half_extents.x)
                + term(plane.normal.dot(y), obb.half_extents.y)
                + term(plane.normal.dot(z), obb.half_extents.z);
            plane.signed_distance(obb.center) >= -reach
        })
    }

    /// Whether a box is entirely inside.
    #[must_use]
    pub fn contains_aabb(&self, aabb: impl Borrow<Aabb3>) -> bool {
        let aabb = aabb.borrow();
        // Per plane, the corner farthest against its normal must be in.
        self.planes.iter().all(|plane| {
            let corner = select_corner(plane.normal, aabb.min, aabb.max);
            distance_to(plane, corner) >= 0.0
        })
    }

    /// The eight world-space corners of the volume an **inverse**
    /// view-projection matrix unprojects: the four near corners
    /// (clip `(-1,-1)`, `(1,-1)`, `(-1,1)`, `(1,1)`) then the same four
    /// on the far plane.
    ///
    /// `None` when a corner does not unproject to a finite point — in
    /// particular for a projection whose far plane is at infinity, which
    /// has no far corners; use [`corners_between`](Self::corners_between)
    /// with explicit depths for those.
    #[must_use]
    pub fn corners(inverse_view_projection: &Mat4) -> Option<[Vec3; 8]> {
        Self::corners_between(inverse_view_projection, 1.0, 0.0)
    }

    /// Like [`corners`](Self::corners), for the slice of the volume
    /// between two normalized depth values (reversed: 1 is the near
    /// plane, 0 the far plane). The first four corners are at
    /// `near_depth`, the last four at `far_depth`.
    #[must_use]
    pub fn corners_between(
        inverse_view_projection: &Mat4,
        near_depth: f32,
        far_depth: f32,
    ) -> Option<[Vec3; 8]> {
        const XY: [(f32, f32); 4] = [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)];
        let mut corners = [Vec3::ZERO; 8];
        for (slot, corner) in corners.iter_mut().enumerate() {
            let (x, y) = XY[slot % 4];
            let depth = if slot < 4 { near_depth } else { far_depth };
            let point = inverse_view_projection.project_point(Vec3::new(x, y, depth));
            if !point.is_finite() {
                return None;
            }
            *corner = point;
        }
        Some(corners)
    }

    /// The eight corners of the part of a perspective view volume
    /// between two **view distances** — the slice one shadow cascade
    /// covers.
    ///
    /// `inverse_view_projection` is the inverse of a perspective
    /// view-projection (jittered or not, finite or infinite far plane);
    /// `split_near` and `split_far` are distances in front of the eye
    /// along the view axis. The corner order is that of
    /// [`corners`](Self::corners). `None` when the matrix is not a
    /// perspective one (an orthographic projection has no eye) or does
    /// not unproject to finite points.
    ///
    /// The eye and the four corner directions are read from the matrix
    /// in homogeneous form, so nothing is extrapolated from points a
    /// near-plane distance apart. What remains is the `f32` spacing of
    /// world coordinates at the eye's distance from the origin; cascades
    /// kilometres from the origin should use
    /// [`camera_split_corners`](Self::camera_split_corners).
    #[must_use]
    pub fn split_corners(
        inverse_view_projection: &Mat4,
        split_near: f32,
        split_far: f32,
    ) -> Option<[Vec3; 8]> {
        slice_corners(inverse_view_projection, split_near, split_far)
    }

    /// [`split_corners`](Self::split_corners) for a camera given as its
    /// two matrices apart: the **inverse projection** alone and the
    /// camera's rigid `camera_to_world` transform (the inverse of its
    /// view matrix). Pass [`Mat4::IDENTITY`] for corners in view space,
    /// which is where a camera-relative cascade fit wants them.
    ///
    /// The slice is computed in view space, where every number is the
    /// size of the lens, and carried out by one rigid transform, so the
    /// corners keep their shape to a few ulps wherever the camera is.
    #[must_use]
    pub fn camera_split_corners(
        inverse_projection: &Mat4,
        camera_to_world: &Mat4,
        split_near: f32,
        split_far: f32,
    ) -> Option<[Vec3; 8]> {
        let mut corners = slice_corners(inverse_projection, split_near, split_far)?;
        for corner in &mut corners {
            *corner = camera_to_world.transform_point(*corner);
        }
        corners
            .iter()
            .all(|corner| corner.is_finite())
            .then_some(corners)
    }

    /// The frustum bounded by the same four sides but by different near
    /// and far planes: the slice between view distances `split_near`
    /// and `split_far`, given the distance `near` this frustum's near
    /// plane sits at.
    #[must_use]
    pub fn sub_frustum(&self, near: f32, split_near: f32, split_far: f32) -> Self {
        let near_plane = self.planes[Self::NEAR];
        let mut planes = self.planes;
        // The near plane faces along the view direction; sliding it
        // forward by a distance subtracts that distance from `d`.
        planes[Self::NEAR] = Plane::new(near_plane.normal, near_plane.d - (split_near - near));
        planes[Self::FAR] = Plane::new(-near_plane.normal, -near_plane.d + (split_far - near));
        Self { planes }
    }
}

/// A unit-normal plane from a combined matrix row; a row with no normal
/// (the far plane of an infinite projection) becomes a plane that
/// contains everything.
fn plane_from_row(row: Vec4) -> Plane {
    let normal = row.truncate();
    let length = normal.length();
    if length > 1e-20 && length.is_finite() {
        Plane::new(normal / length, row.w / length)
    } else {
        Plane::new(Vec3::ZERO, f32::MAX)
    }
}

/// Per axis, `along` where the normal is not negative and `against`
/// where it is.
fn select_corner(normal: Vec3, along: Vec3, against: Vec3) -> Vec3 {
    let pick = |n: f32, a: f32, b: f32| if n >= 0.0 { a } else { b };
    Vec3::new(
        pick(normal.x, along.x, against.x),
        pick(normal.y, along.y, against.y),
        pick(normal.z, along.z, against.z),
    )
}

/// The plane's signed distance to `point`, with the terms of zero
/// normal components skipped so an infinite coordinate on an axis the
/// plane does not depend on contributes nothing (not `0 * inf = NaN`).
fn distance_to(plane: &Plane, point: Vec3) -> f32 {
    let term = |n: f32, p: f32| if n == 0.0 { 0.0 } else { n * p };
    term(plane.normal.x, point.x)
        + term(plane.normal.y, point.y)
        + term(plane.normal.z, point.z)
        + plane.d
}

/// The corners of the slice of a perspective volume between two view
/// distances, through an inverse (view-)projection `m`.
///
/// The eye is the one point the projection sends to clip `w = 0`:
/// `m * (0, 0, 1, 0)`. Each corner's line of sight is read toward its
/// far end in homogeneous form, `h = m * (x, y, 0, 1)`, as the vector
/// `h.xyz - eye * h.w` — the far point's offset from the eye scaled by
/// `h.w`, exact even when `h.w` is zero (a far plane at infinity). For
/// every perspective projection, jittered ones included, `h.w` is the
/// same for the four corners, so the four vectors end on one plane
/// parallel to the near plane; its normal is the view axis, and a view
/// distance is a fraction along each vector.
fn slice_corners(m: &Mat4, split_near: f32, split_far: f32) -> Option<[Vec3; 8]> {
    const XY: [(f32, f32); 4] = [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)];
    let eye = m.col(2).project();
    if !eye.is_finite() {
        return None;
    }
    let mut reach = [Vec3::ZERO; 4];
    for (vector, &(x, y)) in reach.iter_mut().zip(&XY) {
        let far = m.transform(Vec4::new(x, y, 0.0, 1.0));
        *vector = far.truncate() - eye * far.w;
    }
    // The sign of `h.w` depends on how the matrix is scaled: settle it
    // against a point inside the volume, which is in front of the eye.
    let inside = m.project_point(Vec3::new(0.0, 0.0, 0.5)) - eye;
    if inside.dot(reach[0] + reach[3]) < 0.0 {
        for vector in &mut reach {
            *vector = -*vector;
        }
    }
    let mut axis = (reach[1] - reach[0])
        .cross(reach[2] - reach[0])
        .try_normalize()?;
    if axis.dot(reach[0]) < 0.0 {
        axis = -axis;
    }
    let mut corners = [Vec3::ZERO; 8];
    for (slot, corner) in corners.iter_mut().enumerate() {
        let vector = reach[slot % 4];
        let depth = vector.dot(axis);
        let in_front = depth > 0.0;
        if !in_front {
            return None;
        }
        let distance = if slot < 4 { split_near } else { split_far };
        *corner = eye + vector * (distance / depth);
    }
    corners
        .iter()
        .all(|corner| corner.is_finite())
        .then_some(corners)
}

#[cfg(test)]
#[expect(
    clippy::needless_borrows_for_generic_args,
    reason = "shapes are accepted by value or by reference, and both call forms are exercised"
)]
mod tests {
    use super::*;
    use crate::Quat;

    fn camera() -> (Mat4, Mat4) {
        let view = Mat4::look_at(Vec3::new(1.0, 2.0, 3.0), Vec3::new(1.0, 2.0, -7.0), Vec3::Y);
        let projection = Mat4::perspective(core::f32::consts::FRAC_PI_2, 2.0, 0.5, 50.0);
        (view, projection)
    }

    /// The eye is at (1, 2, 3) looking down -Z with a 90 degree vertical
    /// field of view at aspect 2: at distance d the volume reaches d up
    /// and down and 2d to each side.
    #[test]
    fn the_frustum_contains_what_the_camera_sees() {
        let (view, projection) = camera();
        let frustum = Frustum::from_view_projection(&(projection * view));
        assert!(frustum.contains_point(Vec3::new(1.0, 2.0, -7.0)));
        assert!(frustum.contains_point(Vec3::new(1.0 + 19.0, 2.0, -7.0)));
        assert!(!frustum.contains_point(Vec3::new(1.0 + 21.0, 2.0, -7.0)));
        assert!(frustum.contains_point(Vec3::new(1.0, 2.0 - 9.0, -7.0)));
        assert!(!frustum.contains_point(Vec3::new(1.0, 2.0 + 11.0, -7.0)));
        assert!(
            !frustum.contains_point(Vec3::new(1.0, 2.0, 3.0 - 0.4)),
            "nearer than near"
        );
        assert!(frustum.contains_point(Vec3::new(1.0, 2.0, 3.0 - 0.6)));
        assert!(
            !frustum.contains_point(Vec3::new(1.0, 2.0, 3.0 - 51.0)),
            "past far"
        );
        assert!(
            !frustum.contains_point(Vec3::new(1.0, 2.0, 8.0)),
            "behind the eye"
        );
        for plane in frustum.planes {
            assert!((plane.normal.length() - 1.0).abs() < 1e-5);
        }
        // The near plane faces along the view direction, at the near
        // distance from the eye.
        let near = frustum.planes[Frustum::NEAR];
        assert!((near.normal + Vec3::Z).length() < 1e-5);
        assert!((near.signed_distance(Vec3::new(1.0, 2.0, 3.0)) + 0.5).abs() < 1e-4);
    }

    #[test]
    fn spheres_and_boxes_are_culled_only_when_fully_outside() {
        let (view, projection) = camera();
        let frustum = Frustum::from_view_projection(&(projection * view));
        // A long thin box lying along the frustum's right-hand side
        // plane, just outside it: its axis-aligned bounds reach inside,
        // the box itself does not.
        let side = frustum.planes[Frustum::RIGHT];
        let along = side.normal.cross(Vec3::Y).normalize();
        let on_plane = side.project_point(Vec3::new(1.0, 2.0, -17.0));
        let sliver = Obb::new(
            on_plane - side.normal * 0.5,
            Vec3::new(0.2, 0.2, 6.0),
            crate::Quat::look_rotation(along, Vec3::Y),
        );
        assert!(!frustum.intersects_obb(sliver));
        assert!(
            frustum.intersects_aabb(sliver.aabb()),
            "the loose test keeps it"
        );
        assert!(frustum.intersects_obb(&Obb {
            center: on_plane + side.normal * 0.5,
            ..sliver
        }));
        let straddling = Sphere::new(Vec3::new(1.0 + 21.0, 2.0, -7.0), 2.0);
        assert!(frustum.intersects_sphere(straddling));
        assert!(!frustum.contains_sphere(straddling));
        assert!(!frustum.intersects_sphere(&Sphere::new(Vec3::new(40.0, 2.0, -7.0), 2.0)));
        assert!(frustum.contains_sphere(Sphere::new(Vec3::new(1.0, 2.0, -7.0), 2.0)));
        let inside = Aabb3::from_center_half_extents(Vec3::new(1.0, 2.0, -7.0), Vec3::ONE);
        assert!(frustum.intersects_aabb(inside) && frustum.contains_aabb(inside));
        let edge = Aabb3::from_center_half_extents(Vec3::new(21.0, 2.0, -7.0), Vec3::splat(2.0));
        assert!(frustum.intersects_aabb(&edge) && !frustum.contains_aabb(edge));
        let behind = Aabb3::from_center_half_extents(Vec3::new(1.0, 2.0, 9.0), Vec3::ONE);
        assert!(!frustum.intersects_aabb(behind));
    }

    /// A cascade slice of a camera kilometres from the origin: every
    /// corner at its view distance and lateral reach to within the
    /// spacing of `f32` coordinates there. The slice used to be off by
    /// 1.9 units (finite far) and 4.3 units (infinite far).
    #[test]
    fn cascade_corners_stay_accurate_far_from_the_origin() {
        let eye = Vec3::new(5000.0, 100.0, -3000.0);
        let view = Mat4::look_at(eye, Vec3::new(5060.0, 90.0, -3080.0), Vec3::Y);
        let camera_to_world = view.affine_inverse().expect("rigid");
        let [right, up, back, _] = camera_to_world.cols.map(Vec4::truncate);
        let (fov, aspect) = (1.0_f32, 16.0 / 9.0);
        let tan = (fov * 0.5).tan();
        for projection in [
            Mat4::perspective(fov, aspect, 0.05, 1000.0),
            Mat4::perspective_infinite(fov, aspect, 0.05),
            Mat4::perspective_infinite(fov, aspect, 0.05)
                .jittered(crate::Vec2::new(0.3 / 960.0, -0.2 / 540.0)),
        ] {
            let combined = (projection * view).inverse().expect("invertible");
            let apart = projection.inverse().expect("invertible");
            for corners in [
                Frustum::split_corners(&combined, 100.0, 300.0).expect("perspective"),
                Frustum::camera_split_corners(&apart, &camera_to_world, 100.0, 300.0)
                    .expect("perspective"),
            ] {
                for (slot, corner) in corners.iter().enumerate() {
                    let distance = if slot < 4 { 100.0 } else { 300.0 };
                    let offset = *corner - eye;
                    assert!(
                        (-offset.dot(back) - distance).abs() < 4e-3,
                        "{slot}: {corner:?}"
                    );
                    assert!(
                        (offset.dot(right).abs() - distance * tan * aspect).abs() < 0.15,
                        "{slot}: {corner:?}"
                    );
                    assert!(
                        (offset.dot(up).abs() - distance * tan).abs() < 0.15,
                        "{slot}: {corner:?}"
                    );
                }
            }
        }
    }

    /// Boxes with unbounded extent — a sky, an ocean — are never culled,
    /// whichever way the camera faces.
    #[test]
    fn unbounded_boxes_are_never_culled() {
        let (view, projection) = camera();
        let frustum = Frustum::from_view_projection(&(projection * view));
        let infinite = Aabb3::new(Vec3::splat(f32::NEG_INFINITY), Vec3::splat(f32::INFINITY));
        let huge = Aabb3::new(Vec3::splat(-f32::MAX), Vec3::splat(f32::MAX));
        let ocean = Aabb3::new(
            Vec3::new(f32::NEG_INFINITY, -1.0, f32::NEG_INFINITY),
            Vec3::new(f32::INFINITY, 0.0, f32::INFINITY),
        );
        for b in [infinite, huge, ocean] {
            assert!(frustum.intersects_aabb(b), "{b:?}");
            assert!(!frustum.contains_aabb(b), "{b:?}");
        }
        let nan = Aabb3 {
            min: Vec3::splat(f32::NAN),
            max: Vec3::splat(f32::NAN),
        };
        assert!(!frustum.intersects_aabb(nan));
        // The same as oriented boxes, also for a camera looking straight
        // down -Z, whose planes have exactly zero normal components.
        let straight = Mat4::perspective(1.0, 1.5, 0.1, 100.0)
            * Mat4::look_at(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y);
        for frustum in [frustum, Frustum::from_view_projection(&straight)] {
            for half in [f32::INFINITY, f32::MAX] {
                for rotation in [Quat::IDENTITY, Quat::from_rotation_y(0.3)] {
                    let obb = Obb::new(Vec3::ZERO, Vec3::splat(half), rotation);
                    assert!(frustum.intersects_obb(obb), "{half} {rotation:?}");
                }
                let flat = Obb::new(Vec3::ZERO, Vec3::new(half, 1.0, half), Quat::IDENTITY);
                assert!(frustum.intersects_obb(flat));
            }
            let nan = Obb::new(Vec3::ZERO, Vec3::splat(f32::NAN), Quat::IDENTITY);
            assert!(!frustum.intersects_obb(nan));
        }
    }

    /// An infinite far plane leaves five real planes and one that
    /// contains everything.
    #[test]
    fn an_infinite_projection_has_no_far_plane_to_cull_against() {
        let (view, _) = camera();
        let projection = Mat4::perspective_infinite(core::f32::consts::FRAC_PI_2, 2.0, 0.5);
        let frustum = Frustum::from_view_projection(&(projection * view));
        assert!(frustum.contains_point(Vec3::new(1.0, 2.0, -1.0e6)));
        assert!(!frustum.contains_point(Vec3::new(1.0, 2.0, 2.8)));
        assert!(frustum.intersects_aabb(Aabb3::from_center_half_extents(
            Vec3::new(1.0, 2.0, -5000.0),
            Vec3::ONE
        )));
    }

    #[test]
    fn corners_and_cascade_slices_sit_where_the_lens_puts_them() {
        let (view, projection) = camera();
        let inverse = (projection * view).inverse().expect("invertible");
        let corners = Frustum::corners(&inverse).expect("finite far plane");
        for corner in &corners[..4] {
            assert!(
                (corner.z - 2.5).abs() < 1e-3,
                "near corners at 0.5: {corner:?}"
            );
            assert!(((corner.x - 1.0).abs() - 1.0).abs() < 1e-3);
            assert!(((corner.y - 2.0).abs() - 0.5).abs() < 1e-3);
        }
        for corner in &corners[4..] {
            assert!(
                (corner.z + 47.0).abs() < 0.05,
                "far corners at 50: {corner:?}"
            );
        }
        let frustum = Frustum::from_view_projection(&(projection * view));
        for corner in corners {
            // Every corner lies on three planes and inside the others.
            let centre = Vec3::new(1.0, 2.0, -20.0);
            assert!(frustum.contains_point(corner + (centre - corner) * 1e-3));
        }

        // A cascade from 5 to 10 units, through an infinite projection.
        let infinite = Mat4::perspective_infinite(core::f32::consts::FRAC_PI_2, 2.0, 0.5);
        let inverse = (infinite * view).inverse().expect("invertible");
        assert!(
            Frustum::corners(&inverse).is_none(),
            "no far corners at infinity"
        );
        let slice = Frustum::split_corners(&inverse, 5.0, 10.0).expect("perspective");
        for corner in &slice[..4] {
            assert!((corner.z + 2.0).abs() < 1e-5, "{corner:?}");
            assert!(((corner.x - 1.0).abs() - 10.0).abs() < 1e-5, "{corner:?}");
        }
        for corner in &slice[4..] {
            assert!((corner.z + 7.0).abs() < 1e-5, "{corner:?}");
            assert!(((corner.y - 2.0).abs() - 10.0).abs() < 1e-5, "{corner:?}");
        }
        let apart = Frustum::camera_split_corners(
            &infinite.inverse().expect("invertible"),
            &view.affine_inverse().expect("rigid"),
            5.0,
            10.0,
        )
        .expect("perspective");
        for (a, b) in apart.iter().zip(&slice) {
            assert!(a.distance(*b) < 1e-5, "{a:?} {b:?}");
        }
        let cascade = frustum.sub_frustum(0.5, 5.0, 10.0);
        assert!(cascade.contains_point(Vec3::new(1.0, 2.0, 3.0 - 7.0)));
        assert!(!cascade.contains_point(Vec3::new(1.0, 2.0, 3.0 - 4.0)));
        assert!(!cascade.contains_point(Vec3::new(1.0, 2.0, 3.0 - 11.0)));
    }
}
