//! Matrix and frustum helpers the renderer needs beyond plain vector
//! algebra: a general inverse, unprojection, culling planes, and the
//! light-space matrices shadow maps are rendered with.
//!
//! Everything here is independent of which way a caller's view space
//! faces. A view is described by two matrices, and the eye position, the
//! viewing direction and the near and far distances are recovered from
//! them, so a camera that looks down `-Z` and one that looks down `+Z`
//! are drawn alike.

use renew_math::{Aabb3, Mat4, Ray, Vec3, Vec4};

/// The general inverse of a 4×4 matrix, or `None` when it is singular.
#[must_use]
pub(crate) fn inverse(m: &Mat4) -> Option<Mat4> {
    let a = to_array(m);
    let mut inv = [0.0_f32; 16];
    inv[0] = a[5] * a[10] * a[15] - a[5] * a[11] * a[14] - a[9] * a[6] * a[15]
        + a[9] * a[7] * a[14]
        + a[13] * a[6] * a[11]
        - a[13] * a[7] * a[10];
    inv[4] = -a[4] * a[10] * a[15] + a[4] * a[11] * a[14] + a[8] * a[6] * a[15]
        - a[8] * a[7] * a[14]
        - a[12] * a[6] * a[11]
        + a[12] * a[7] * a[10];
    inv[8] = a[4] * a[9] * a[15] - a[4] * a[11] * a[13] - a[8] * a[5] * a[15]
        + a[8] * a[7] * a[13]
        + a[12] * a[5] * a[11]
        - a[12] * a[7] * a[9];
    inv[12] = -a[4] * a[9] * a[14] + a[4] * a[10] * a[13] + a[8] * a[5] * a[14]
        - a[8] * a[6] * a[13]
        - a[12] * a[5] * a[10]
        + a[12] * a[6] * a[9];
    inv[1] = -a[1] * a[10] * a[15] + a[1] * a[11] * a[14] + a[9] * a[2] * a[15]
        - a[9] * a[3] * a[14]
        - a[13] * a[2] * a[11]
        + a[13] * a[3] * a[10];
    inv[5] = a[0] * a[10] * a[15] - a[0] * a[11] * a[14] - a[8] * a[2] * a[15]
        + a[8] * a[3] * a[14]
        + a[12] * a[2] * a[11]
        - a[12] * a[3] * a[10];
    inv[9] = -a[0] * a[9] * a[15] + a[0] * a[11] * a[13] + a[8] * a[1] * a[15]
        - a[8] * a[3] * a[13]
        - a[12] * a[1] * a[11]
        + a[12] * a[3] * a[9];
    inv[13] = a[0] * a[9] * a[14] - a[0] * a[10] * a[13] - a[8] * a[1] * a[14]
        + a[8] * a[2] * a[13]
        + a[12] * a[1] * a[10]
        - a[12] * a[2] * a[9];
    inv[2] = a[1] * a[6] * a[15] - a[1] * a[7] * a[14] - a[5] * a[2] * a[15]
        + a[5] * a[3] * a[14]
        + a[13] * a[2] * a[7]
        - a[13] * a[3] * a[6];
    inv[6] = -a[0] * a[6] * a[15] + a[0] * a[7] * a[14] + a[4] * a[2] * a[15]
        - a[4] * a[3] * a[14]
        - a[12] * a[2] * a[7]
        + a[12] * a[3] * a[6];
    inv[10] = a[0] * a[5] * a[15] - a[0] * a[7] * a[13] - a[4] * a[1] * a[15]
        + a[4] * a[3] * a[13]
        + a[12] * a[1] * a[7]
        - a[12] * a[3] * a[5];
    inv[14] = -a[0] * a[5] * a[14] + a[0] * a[6] * a[13] + a[4] * a[1] * a[14]
        - a[4] * a[2] * a[13]
        - a[12] * a[1] * a[6]
        + a[12] * a[2] * a[5];
    inv[3] = -a[1] * a[6] * a[11] + a[1] * a[7] * a[10] + a[5] * a[2] * a[11]
        - a[5] * a[3] * a[10]
        - a[9] * a[2] * a[7]
        + a[9] * a[3] * a[6];
    inv[7] = a[0] * a[6] * a[11] - a[0] * a[7] * a[10] - a[4] * a[2] * a[11]
        + a[4] * a[3] * a[10]
        + a[8] * a[2] * a[7]
        - a[8] * a[3] * a[6];
    inv[11] = -a[0] * a[5] * a[11] + a[0] * a[7] * a[9] + a[4] * a[1] * a[11]
        - a[4] * a[3] * a[9]
        - a[8] * a[1] * a[7]
        + a[8] * a[3] * a[5];
    inv[15] = a[0] * a[5] * a[10] - a[0] * a[6] * a[9] - a[4] * a[1] * a[10]
        + a[4] * a[2] * a[9]
        + a[8] * a[1] * a[6]
        - a[8] * a[2] * a[5];
    let det = a[0] * inv[0] + a[1] * inv[4] + a[2] * inv[8] + a[3] * inv[12];
    if det == 0.0 || !det.is_finite() {
        return None;
    }
    let scale = 1.0 / det;
    for value in &mut inv {
        *value *= scale;
    }
    Some(from_array(&inv))
}

/// The sixteen values of `m`, column by column.
#[must_use]
pub(crate) fn to_array(m: &Mat4) -> [f32; 16] {
    let [c0, c1, c2, c3] = m.cols;
    [
        c0.x, c0.y, c0.z, c0.w, c1.x, c1.y, c1.z, c1.w, c2.x, c2.y, c2.z, c2.w, c3.x, c3.y, c3.z,
        c3.w,
    ]
}

/// A matrix from sixteen values, column by column.
#[must_use]
pub(crate) fn from_array(a: &[f32; 16]) -> Mat4 {
    Mat4::from_cols(
        Vec4::new(a[0], a[1], a[2], a[3]),
        Vec4::new(a[4], a[5], a[6], a[7]),
        Vec4::new(a[8], a[9], a[10], a[11]),
        Vec4::new(a[12], a[13], a[14], a[15]),
    )
}

/// Row `index` of `m`.
#[must_use]
pub(crate) fn row(m: &Mat4, index: usize) -> Vec4 {
    let [c0, c1, c2, c3] = m.cols;
    match index {
        0 => Vec4::new(c0.x, c1.x, c2.x, c3.x),
        1 => Vec4::new(c0.y, c1.y, c2.y, c3.y),
        2 => Vec4::new(c0.z, c1.z, c2.z, c3.z),
        _ => Vec4::new(c0.w, c1.w, c2.w, c3.w),
    }
}

/// Transforms a point by a projective matrix and divides by `w`.
///
/// A `w` of zero (a point at infinity) is divided by a tiny value of the
/// same sign instead, so the result is very far away rather than NaN.
#[must_use]
pub(crate) fn project_point(m: &Mat4, point: Vec3) -> Vec3 {
    let clip = m.transform(point.extend(1.0));
    let w = if clip.w.abs() < 1.0e-12 {
        1.0e-12_f32.copysign(clip.w)
    } else {
        clip.w
    };
    Vec3::new(clip.x / w, clip.y / w, clip.z / w)
}

/// Any unit vector perpendicular to `v` (which must be unit length).
#[must_use]
pub(crate) fn any_perpendicular(v: Vec3) -> Vec3 {
    let other = if v.y.abs() < 0.99 { Vec3::Y } else { Vec3::X };
    other.cross(v).normalize()
}

/// What a pair of view and projection matrices says about the eye.
///
/// Everything about the lens (the screen axes, the near and far
/// distances, the points of a view slice) is worked out relative to the
/// eye, with the projection and the camera's turn kept apart, so it keeps
/// its precision however far from the world origin the camera stands.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ViewBasis {
    /// World to clip: `projection * view`.
    pub view_projection: Mat4,
    /// Clip to view space.
    pub inverse_projection: Mat4,
    /// View to world.
    pub inverse_view: Mat4,
    /// View space to world offsets from `position`: `inverse_view`
    /// without its translation.
    pub camera_rotation: Mat4,
    /// Clip to world offsets from `position`: `camera_rotation *
    /// inverse_projection`. Rays and slices built from it are as precise
    /// at any distance from the origin as at the origin.
    pub relative_inverse_view_projection: Mat4,
    /// Whether `camera_rotation` is a rotation (or a mirrored one), so a
    /// view-space distance is a world distance.
    pub rigid: bool,
    /// The eye, in world space. For an orthographic view, the centre of
    /// the plane the view volume is measured from.
    pub position: Vec3,
    /// Unit vector towards screen right, in world space.
    pub right: Vec3,
    /// Unit vector towards screen up, in world space.
    pub up: Vec3,
    /// Unit vector into the scene, in world space.
    pub forward: Vec3,
    /// Distance along `forward` to the near plane, metres.
    pub near: f32,
    /// Distance along `forward` to the far plane; `f32::INFINITY` for a
    /// projection with no far plane.
    pub far: f32,
    /// Whether the projection foreshortens.
    pub perspective: bool,
}

/// Whether the first three columns of `m` are unit length and at right
/// angles to each other, and its last row is `(0, 0, 0, 1)`.
fn is_rigid(m: &Mat4) -> bool {
    let [c0, c1, c2, _] = m.cols;
    let (a, b, c) = (c0.truncate(), c1.truncate(), c2.truncate());
    let unit = |v: Vec3| (v.length_squared() - 1.0).abs() < 1.0e-4;
    let square = |u: Vec3, v: Vec3| u.dot(v).abs() < 1.0e-4;
    unit(a)
        && unit(b)
        && unit(c)
        && square(a, b)
        && square(b, c)
        && square(a, c)
        && row(m, 3) == Vec4::new(0.0, 0.0, 0.0, 1.0)
}

impl ViewBasis {
    /// Reads the eye out of `view` (world to view) and `projection` (view
    /// to clip, reversed depth, clip Y down). `None` when either matrix
    /// cannot be inverted or anything recovered from them is not finite.
    #[must_use]
    pub(crate) fn new(view: &Mat4, projection: &Mat4) -> Option<Self> {
        let view_projection = *projection * *view;
        let inverse_view_projection = inverse(&view_projection)?;
        let inverse_view = inverse(view)?;
        let inverse_projection = inverse(projection)?;
        let position = inverse_view.cols[3].truncate();
        let perspective = projection.cols[3].w.abs() < 0.5;
        let affine = row(&inverse_view, 3) == Vec4::new(0.0, 0.0, 0.0, 1.0);
        let camera_rotation = Mat4::from_cols(
            inverse_view.cols[0],
            inverse_view.cols[1],
            inverse_view.cols[2],
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        );
        // A view matrix that is not affine has no turn to keep apart; its
        // offsets are taken from the whole inverse instead.
        let relative_inverse_view_projection = if affine {
            camera_rotation * inverse_projection
        } else {
            Mat4::from_translation(-position) * inverse_view_projection
        };
        let rigid = affine && is_rigid(&camera_rotation);
        // Screen axes through the centre of the near plane (clip Y points
        // down), as offsets from the eye: the rays a picking query would
        // cast through those points start there.
        let near_point = |x: f32, y: f32| -> Option<Vec3> {
            if affine {
                Ray::from_camera_ndc(&inverse_projection, &camera_rotation, x, y)
                    .map(|ray| ray.origin)
            } else {
                let point = project_point(&relative_inverse_view_projection, Vec3::new(x, y, 1.0));
                point.is_finite().then_some(point)
            }
        };
        let centre = near_point(0.0, 0.0)?;
        let right = (near_point(1.0, 0.0)? - centre).try_normalize()?;
        let up = (near_point(0.0, -1.0)? - centre).try_normalize()?;
        let forward = right.cross(up).normalize();
        // A camera's screen axes and its viewing direction form a
        // left-handed triple seen from outside (right × up points back at
        // the viewer), so the cross product is turned around.
        let forward = -forward;
        let deeper = project_point(&relative_inverse_view_projection, Vec3::new(0.0, 0.0, 0.5));
        let forward = if (deeper - centre).dot(forward) < 0.0 {
            -forward
        } else {
            forward
        };
        let near = centre.dot(forward);
        let far_clip = relative_inverse_view_projection.transform(Vec4::new(0.0, 0.0, 0.0, 1.0));
        let far = if far_clip.w.abs() < 1.0e-7 {
            f32::INFINITY
        } else {
            let distance = (far_clip.truncate() / far_clip.w).dot(forward);
            if distance.is_finite() && distance > near {
                distance
            } else {
                f32::INFINITY
            }
        };
        // Every recovered quantity must be a number: matrices built from
        // hostile values can invert to something that is not.
        let finite = |v: Vec3| v.x.is_finite() && v.y.is_finite() && v.z.is_finite();
        let sound = finite(position)
            && finite(right)
            && finite(up)
            && finite(forward)
            && near.is_finite()
            && !far.is_nan()
            && far > near
            && [
                view_projection,
                inverse_view_projection,
                inverse_view,
                relative_inverse_view_projection,
            ]
            .iter()
            .all(|m| {
                m.cols.iter().all(|c| {
                    c.x.is_finite() && c.y.is_finite() && c.z.is_finite() && c.w.is_finite()
                })
            });
        if !sound {
            return None;
        }
        Some(Self {
            view_projection,
            inverse_projection,
            inverse_view,
            camera_rotation,
            relative_inverse_view_projection,
            rigid,
            position,
            right,
            up,
            forward,
            near,
            far,
            perspective,
        })
    }

    /// Distance of `point` along the viewing direction, metres.
    #[must_use]
    pub(crate) fn depth_of(&self, point: Vec3) -> f32 {
        (point - self.position).dot(self.forward)
    }

    /// The offset from the eye of the point at normalised device
    /// coordinates (`x`, `y` in `-1..=1`, Y down) and `depth` metres along
    /// the viewing direction.
    #[must_use]
    pub(crate) fn offset_at(&self, x: f32, y: f32, depth: f32) -> Vec3 {
        let on_near = project_point(&self.relative_inverse_view_projection, Vec3::new(x, y, 1.0));
        if self.perspective {
            on_near * (depth / self.near.max(1.0e-6))
        } else {
            on_near + self.forward * (depth - self.near)
        }
    }

    /// The world-space point at normalised device coordinates
    /// (`x`, `y` in `-1..=1`, Y down) and `depth` metres along the
    /// viewing direction.
    #[must_use]
    pub(crate) fn point_at(&self, x: f32, y: f32, depth: f32) -> Vec3 {
        self.position + self.offset_at(x, y, depth)
    }
}

/// Six inward-facing planes (`xyz` normal, `w` offset: a point is inside
/// when `dot(normal, p) + w >= 0`) around everything a view-projection
/// matrix keeps.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CullPlanes {
    /// Left, right, bottom, top, far, near. A plane a projection does not
    /// have (the far plane of an infinite projection) is all zero and
    /// passes everything.
    pub planes: [Vec4; 6],
}

impl CullPlanes {
    /// The planes of `view_projection` (clip depth in `0..=w`).
    #[must_use]
    pub(crate) fn new(view_projection: &Mat4) -> Self {
        let r0 = row(view_projection, 0);
        let r1 = row(view_projection, 1);
        let r2 = row(view_projection, 2);
        let r3 = row(view_projection, 3);
        let raw = [r3 + r0, r3 - r0, r3 + r1, r3 - r1, r2, r3 - r2];
        let mut planes = [Vec4::ZERO; 6];
        for (plane, source) in planes.iter_mut().zip(raw) {
            let length = source.truncate().length();
            if length > 1.0e-9 && length.is_finite() {
                *plane = source / length;
            }
        }
        Self { planes }
    }

    /// Whether a sphere touches the kept volume.
    #[must_use]
    pub(crate) fn intersects_sphere(&self, centre: Vec3, radius: f32) -> bool {
        self.planes
            .iter()
            .all(|plane| plane.truncate().dot(centre) + plane.w >= -radius)
    }

    /// Whether an axis-aligned box touches the kept volume.
    #[must_use]
    pub(crate) fn intersects_aabb(&self, bounds: &Aabb3) -> bool {
        let centre = bounds.center();
        let half = (bounds.max() - bounds.min()) * 0.5;
        self.planes.iter().all(|plane| {
            let normal = plane.truncate();
            let reach = half.x * normal.x.abs() + half.y * normal.y.abs() + half.z * normal.z.abs();
            normal.dot(centre) + plane.w >= -reach
        })
    }
}

/// The box around `bounds` after `transform` (affine) is applied to it,
/// or `None` when the result is not finite (a transform holding a value
/// that is not a number, or one so large the box overflows).
#[must_use]
pub(crate) fn transform_aabb(transform: &Mat4, bounds: &Aabb3) -> Option<Aabb3> {
    let centre = transform.transform_point(bounds.center());
    let half = (bounds.max() - bounds.min()) * 0.5;
    let [c0, c1, c2, _] = transform.cols;
    let reach = Vec3::new(
        c0.x.abs() * half.x + c1.x.abs() * half.y + c2.x.abs() * half.z,
        c0.y.abs() * half.x + c1.y.abs() * half.y + c2.y.abs() * half.z,
        c0.z.abs() * half.x + c1.z.abs() * half.y + c2.z.abs() * half.z,
    );
    let (low, high) = (centre - reach, centre + reach);
    let finite = |v: Vec3| v.x.is_finite() && v.y.is_finite() && v.z.is_finite();
    // Checked before the box is built: its constructor asserts order,
    // which nothing that is not a number satisfies.
    (finite(low) && finite(high)).then(|| Aabb3::new(low, high))
}

/// A world-to-view matrix for a light or probe at `eye` looking along
/// `direction` (unit): view space has `+X` right, `+Y` up and looks down
/// `-Z`.
#[must_use]
pub(crate) fn look_to(eye: Vec3, direction: Vec3, up_hint: Vec3) -> Mat4 {
    let forward = direction;
    let hint = if forward.cross(up_hint).length_squared() < 1.0e-6 {
        any_perpendicular(forward)
    } else {
        up_hint
    };
    let right = forward.cross(hint).normalize();
    let up = right.cross(forward);
    Mat4::from_cols(
        Vec4::new(right.x, up.x, -forward.x, 0.0),
        Vec4::new(right.y, up.y, -forward.y, 0.0),
        Vec4::new(right.z, up.z, -forward.z, 0.0),
        Vec4::new(-right.dot(eye), -up.dot(eye), forward.dot(eye), 1.0),
    )
}

/// An orthographic projection for a `-Z`-forward view space: clip Y
/// down, depth reversed (`near` maps to one, `far` to zero).
#[must_use]
pub(crate) fn orthographic(
    left: f32,
    right: f32,
    bottom: f32,
    top: f32,
    near: f32,
    far: f32,
) -> Mat4 {
    let width = right - left;
    let height = top - bottom;
    let range = far - near;
    Mat4::from_cols(
        Vec4::new(2.0 / width, 0.0, 0.0, 0.0),
        Vec4::new(0.0, -2.0 / height, 0.0, 0.0),
        Vec4::new(0.0, 0.0, 1.0 / range, 0.0),
        Vec4::new(
            -(right + left) / width,
            (top + bottom) / height,
            far / range,
            1.0,
        ),
    )
}

/// A perspective projection for a `-Z`-forward view space: clip Y down,
/// depth reversed (`near` maps to one, `far` to zero). `fov_y` is the
/// full vertical angle in radians.
#[must_use]
pub(crate) fn perspective(fov_y: f32, aspect: f32, near: f32, far: f32) -> Mat4 {
    let focal = 1.0 / (fov_y * 0.5).tan();
    let range = far - near;
    Mat4::from_cols(
        Vec4::new(focal / aspect, 0.0, 0.0, 0.0),
        Vec4::new(0.0, -focal, 0.0, 0.0),
        Vec4::new(0.0, 0.0, near / range, -1.0),
        Vec4::new(0.0, 0.0, far * near / range, 0.0),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1.0e-3
    }

    #[test]
    fn inverse_undoes_a_projective_matrix() {
        let view = look_to(Vec3::new(1.0, 2.0, 3.0), Vec3::new(0.0, 0.0, -1.0), Vec3::Y);
        let m = perspective(1.0, 1.5, 0.1, 100.0) * view;
        let inv = inverse(&m).unwrap();
        let p = Vec3::new(0.3, -0.4, -5.0);
        let back = project_point(&inv, project_point(&m, p));
        assert!(close(back, p), "{back:?}");
    }

    #[test]
    fn projections_map_near_to_one_and_far_to_zero() {
        let p = perspective(1.0, 1.0, 0.5, 50.0);
        assert!((project_point(&p, Vec3::new(0.0, 0.0, -0.5)).z - 1.0).abs() < 1.0e-5);
        assert!(project_point(&p, Vec3::new(0.0, 0.0, -50.0)).z.abs() < 1.0e-5);
        let o = orthographic(-2.0, 2.0, -1.0, 1.0, 0.0, 10.0);
        assert!((project_point(&o, Vec3::new(0.0, 0.0, 0.0)).z - 1.0).abs() < 1.0e-6);
        assert!(project_point(&o, Vec3::new(0.0, 0.0, -10.0)).z.abs() < 1.0e-6);
        // Y up in view space is Y down in clip space.
        assert!(project_point(&o, Vec3::new(0.0, 1.0, -1.0)).y < 0.0);
    }

    #[test]
    fn the_eye_is_recovered_from_either_handedness() {
        let eye = Vec3::new(2.0, 3.0, 4.0);
        let dir = Vec3::new(-1.0, -0.5, -2.0).normalize();
        // -Z forward.
        let view = look_to(eye, dir, Vec3::Y);
        let basis = ViewBasis::new(&view, &perspective(1.2, 1.6, 0.25, 80.0)).unwrap();
        assert!(close(basis.position, eye));
        assert!(close(basis.forward, dir), "{:?}", basis.forward);
        assert!((basis.near - 0.25).abs() < 1.0e-3 && (basis.far - 80.0).abs() < 0.5);
        assert!(basis.up.y > 0.5 && basis.perspective);
        // +Z forward: flip view-space Z in both matrices.
        let flip = Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0));
        let basis =
            ViewBasis::new(&(flip * view), &(perspective(1.2, 1.6, 0.25, 80.0) * flip)).unwrap();
        assert!(close(basis.forward, dir) && close(basis.position, eye));
        let p = basis.point_at(0.0, 0.0, 10.0);
        assert!(close(p, eye + dir * 10.0), "{p:?}");
    }

    #[test]
    fn the_basis_keeps_its_precision_far_from_the_origin() {
        let direction = Vec3::new(-0.3, -0.2, -1.0).normalize();
        let projection = perspective(1.0, 16.0 / 9.0, 0.05, 2000.0);
        let here = ViewBasis::new(
            &look_to(Vec3::new(1.0, 2.0, 3.0), direction, Vec3::Y),
            &projection,
        )
        .unwrap();
        // About 36 km out, where world coordinates are 4 mm apart: more
        // than a tenth of the near plane's width.
        let eye = Vec3::new(20000.0, 50.0, -30000.0);
        let there = ViewBasis::new(&look_to(eye, direction, Vec3::Y), &projection).unwrap();
        for (a, b) in [
            (here.right, there.right),
            (here.up, there.up),
            (here.forward, there.forward),
        ] {
            assert!((a - b).length() < 1.0e-5, "{a:?} against {b:?}");
        }
        assert!((here.near - there.near).abs() < 1.0e-6);
        assert!(there.rigid && here.rigid);
        for (x, y, depth) in [(1.0, 1.0, 500.0), (-1.0, 0.3, 0.05), (0.0, -1.0, 1999.0)] {
            let a = here.offset_at(x, y, depth);
            let b = there.offset_at(x, y, depth);
            assert!(
                (a - b).length() < 1.0e-6 * depth.max(1.0),
                "{a:?} against {b:?}"
            );
        }
        // The sky's per-pixel directions come from the camera-relative
        // inverse, which does not depend on where the camera stands.
        let ray = |basis: &ViewBasis| {
            let far = project_point(
                &basis.relative_inverse_view_projection,
                Vec3::new(0.7, -0.4, 0.25),
            );
            let near = project_point(
                &basis.relative_inverse_view_projection,
                Vec3::new(0.7, -0.4, 1.0),
            );
            (far - near).normalize()
        };
        assert!((ray(&here) - ray(&there)).length() < 1.0e-6);
    }

    #[test]
    fn cull_planes_keep_what_is_in_front_and_drop_what_is_behind() {
        let view = look_to(Vec3::ZERO, Vec3::new(0.0, 0.0, -1.0), Vec3::Y);
        let planes = CullPlanes::new(&(perspective(1.0, 1.0, 0.1, 100.0) * view));
        assert!(planes.intersects_sphere(Vec3::new(0.0, 0.0, -10.0), 1.0));
        assert!(!planes.intersects_sphere(Vec3::new(0.0, 0.0, 10.0), 1.0));
        assert!(!planes.intersects_sphere(Vec3::new(50.0, 0.0, -10.0), 1.0));
        let inside = Aabb3::new(Vec3::new(-1.0, -1.0, -6.0), Vec3::new(1.0, 1.0, -4.0));
        let outside = Aabb3::new(Vec3::new(-1.0, 40.0, -6.0), Vec3::new(1.0, 42.0, -4.0));
        assert!(planes.intersects_aabb(&inside) && !planes.intersects_aabb(&outside));
    }

    #[test]
    fn hostile_matrices_give_no_basis_and_no_box() {
        let good_view = look_to(Vec3::ZERO, Vec3::new(0.0, 0.0, -1.0), Vec3::Y);
        let good_projection = perspective(1.0, 1.0, 0.1, 100.0);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0] {
            let mut view = good_view;
            view.cols[3].x = bad;
            if bad != 0.0 {
                assert!(ViewBasis::new(&view, &good_projection).is_none(), "{bad}");
            }
            let scaled = Mat4::from_scale(Vec3::new(bad, bad, bad));
            assert!(ViewBasis::new(&scaled, &good_projection).is_none(), "{bad}");
            assert!(ViewBasis::new(&good_view, &scaled).is_none(), "{bad}");
        }
        // Degenerate lenses: no depth range, no width.
        assert!(ViewBasis::new(&good_view, &perspective(1.0, 1.0, 0.1, 0.1)).is_none());
        assert!(ViewBasis::new(&good_view, &perspective(1.0, 0.0, 0.1, 10.0)).is_none());
        let unit = Aabb3::new(Vec3::new(-1.0, -1.0, -1.0), Vec3::new(1.0, 1.0, 1.0));
        let mut broken = Mat4::IDENTITY;
        broken.cols[3].x = f32::NAN;
        assert!(transform_aabb(&broken, &unit).is_none());
        assert!(
            transform_aabb(&Mat4::from_scale(Vec3::new(f32::INFINITY, 1.0, 1.0)), &unit).is_none()
        );
        // Finite inputs whose box overflows.
        let far_and_huge = Mat4::from_translation(Vec3::new(f32::MAX, 0.0, 0.0))
            * Mat4::from_scale(Vec3::new(f32::MAX, 1.0, 1.0));
        assert!(transform_aabb(&far_and_huge, &unit).is_none());
        assert!(transform_aabb(&Mat4::IDENTITY, &unit).is_some());
    }

    #[test]
    fn a_point_on_the_eye_plane_projects_far_away_rather_than_to_nan() {
        let m = perspective(1.0, 1.0, 0.5, 50.0);
        // View depth zero: clip w is zero on either side of the axis.
        for (x, sign) in [(1.0, 1.0), (-1.0, -1.0)] {
            let p = project_point(&m, Vec3::new(x, 0.0, 0.0));
            assert!(p.is_finite(), "{p:?}");
            assert!(p.x.abs() > 1.0e9, "{p:?}");
            // The divisor keeps the sign of w, which is zero here, so the
            // point keeps the side it was on.
            assert_eq!(p.x.signum(), sign);
        }
    }

    #[test]
    fn a_projective_view_matrix_still_gives_the_eye_its_axes() {
        let eye = Vec3::new(1.0, 2.0, 3.0);
        let view = look_to(eye, Vec3::new(0.0, 0.0, -1.0), Vec3::Y);
        let lens = perspective(1.0, 1.0, 0.5, 50.0);
        let split = ViewBasis::new(&view, &lens).unwrap();
        // The whole camera handed over as the view, with no lens.
        let folded = ViewBasis::new(&(lens * view), &Mat4::IDENTITY).unwrap();
        for (a, b) in [
            (split.right, folded.right),
            (split.up, folded.up),
            (split.forward, folded.forward),
        ] {
            assert!(close(a, b), "{a:?} against {b:?}");
        }
        // Points straight ahead stay on the eye's axis.
        let ahead = folded.point_at(0.0, 0.0, 10.0);
        assert!((ahead.x - eye.x).abs() < 1.0e-3 && (ahead.y - eye.y).abs() < 1.0e-3);
        assert!(ahead.z < eye.z && folded.far > folded.near);
    }

    #[test]
    fn a_lens_without_a_far_plane_reaches_to_infinity() {
        let near = 0.25;
        // Reversed depth with the far plane at infinity: depth = near / distance.
        let infinite = Mat4::from_cols(
            Vec4::new(1.0, 0.0, 0.0, 0.0),
            Vec4::new(0.0, -1.0, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 0.0, -1.0),
            Vec4::new(0.0, 0.0, near, 0.0),
        );
        let view = look_to(Vec3::ZERO, Vec3::new(0.0, 0.0, -1.0), Vec3::Y);
        let basis = ViewBasis::new(&view, &infinite).unwrap();
        assert!((basis.near - near).abs() < 1.0e-5);
        assert_eq!(basis.far, f32::INFINITY);
        assert!(basis.perspective);
        // A far plane placed behind the eye bounds nothing either.
        let behind = ViewBasis::new(&view, &perspective(1.0, 1.0, 1.0, -3.0)).unwrap();
        assert!((behind.near - 1.0).abs() < 1.0e-4, "{}", behind.near);
        assert_eq!(behind.far, f32::INFINITY);
    }

    #[test]
    fn an_orthographic_slice_is_a_box_measured_from_its_near_plane() {
        let view = look_to(Vec3::new(0.0, 5.0, 0.0), Vec3::new(0.0, -1.0, 0.0), Vec3::Z);
        let basis = ViewBasis::new(&view, &orthographic(-4.0, 4.0, -2.0, 2.0, 1.0, 21.0)).unwrap();
        assert!(!basis.perspective);
        assert!((basis.near - 1.0).abs() < 1.0e-5 && (basis.far - 21.0).abs() < 1.0e-3);
        // The same screen corner at two depths: moved along the view only.
        let shallow = basis.offset_at(1.0, 1.0, 2.0);
        let deep = basis.offset_at(1.0, 1.0, 12.0);
        assert!(
            close(deep - shallow, basis.forward * 10.0),
            "{shallow:?} {deep:?}"
        );
        assert!((shallow.dot(basis.right) - 4.0).abs() < 1.0e-4);
    }

    #[test]
    fn a_view_scaled_past_what_floats_hold_gives_no_basis() {
        let view = look_to(Vec3::new(1.0, 2.0, 3.0), Vec3::new(0.0, 0.0, -1.0), Vec3::Y);
        let lens = perspective(1.0, 1.0, 0.5, 50.0);
        // Each matrix still inverts, but what is recovered from them does not
        // survive as numbers.
        let shrunk = Mat4::from_scale(Vec3::new(1.0e-15, 1.0e-15, 1.0e-15)) * view;
        assert!(inverse(&shrunk).is_some() && inverse(&(lens * shrunk)).is_some());
        assert!(ViewBasis::new(&shrunk, &lens).is_none());
        // One axis squashed to the smallest normal float: the eye's turn
        // inverts, but the matrices recovered from it overflow.
        let mut squashed = view;
        squashed.cols[1].y = 1.0e-38;
        assert!(inverse(&squashed).is_some());
        assert!(ViewBasis::new(&squashed, &lens).is_none());
    }
}
