//! 4×4 matrix. Layout: **column-major** — four [`Vec4`] columns in order,
//! 64 bytes, 16-byte aligned (`#[repr(C)]` over aligned columns). Matches
//! the convention of the graphics APIs this engine targets.

use crate::{Mat3, Quat, Rect, Vec2, Vec3, Vec4};

/// A column-major 4×4 `f32` matrix.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat4 {
    /// Columns, in order: the basis vectors, then translation.
    pub cols: [Vec4; 4],
}

impl Mat4 {
    /// The transform that changes nothing.
    pub const IDENTITY: Self = Self {
        cols: [
            Vec4::new(1.0, 0.0, 0.0, 0.0),
            Vec4::new(0.0, 1.0, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 1.0, 0.0),
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        ],
    };

    /// Build from four columns.
    #[must_use]
    pub const fn from_cols(x: Vec4, y: Vec4, z: Vec4, w: Vec4) -> Self {
        Self { cols: [x, y, z, w] }
    }

    /// A pure translation.
    #[must_use]
    pub fn from_translation(translation: Vec3) -> Self {
        let mut matrix = Self::IDENTITY;
        matrix.cols[3] = translation.extend(1.0);
        matrix
    }

    /// A pure per-axis scale about the origin.
    #[must_use]
    pub fn from_scale(scale: Vec3) -> Self {
        Self::from_cols(
            Vec4::new(scale.x, 0.0, 0.0, 0.0),
            Vec4::new(0.0, scale.y, 0.0, 0.0),
            Vec4::new(0.0, 0.0, scale.z, 0.0),
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        )
    }

    /// Rotation matrix from a quaternion (which must be unit for the
    /// result to be a pure rotation).
    #[must_use]
    pub fn from_quat(rotation: Quat) -> Self {
        let (x, y, z, w) = (rotation.x, rotation.y, rotation.z, rotation.w);
        let (xx, yy, zz) = (x * x, y * y, z * z);
        let (xy, yz, zx) = (x * y, y * z, z * x);
        let (wx, wy, wz) = (w * x, w * y, w * z);
        Self::from_cols(
            Vec4::new(1.0 - 2.0 * (yy + zz), 2.0 * (xy + wz), 2.0 * (zx - wy), 0.0),
            Vec4::new(2.0 * (xy - wz), 1.0 - 2.0 * (xx + zz), 2.0 * (yz + wx), 0.0),
            Vec4::new(2.0 * (zx + wy), 2.0 * (yz - wx), 1.0 - 2.0 * (xx + yy), 0.0),
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        )
    }

    /// Rows become columns.
    #[must_use]
    pub fn transpose(self) -> Self {
        let [c0, c1, c2, c3] = self.cols;
        Self::from_cols(
            Vec4::new(c0.x, c1.x, c2.x, c3.x),
            Vec4::new(c0.y, c1.y, c2.y, c3.y),
            Vec4::new(c0.z, c1.z, c2.z, c3.z),
            Vec4::new(c0.w, c1.w, c2.w, c3.w),
        )
    }

    /// Transform a [`Vec4`].
    #[must_use]
    pub fn transform(self, vector: Vec4) -> Vec4 {
        let [c0, c1, c2, c3] = self.cols;
        c0 * vector.x + c1 * vector.y + c2 * vector.z + c3 * vector.w
    }

    /// Transform a point (`w = 1`: translation applies). Assumes an
    /// affine matrix (bottom row `0, 0, 0, 1`): the result's `w` is
    /// dropped without a perspective divide.
    #[must_use]
    pub fn transform_point(self, point: Vec3) -> Vec3 {
        self.transform(point.extend(1.0)).truncate()
    }

    /// Transform a direction (`w = 0`: translation does not apply).
    #[must_use]
    pub fn transform_vector(self, vector: Vec3) -> Vec3 {
        self.transform(vector.extend(0.0)).truncate()
    }

    /// The inverse of an **affine** matrix, or `None` when there is not
    /// one.
    ///
    /// # Affine, and named that way on purpose
    ///
    /// The general 4×4 inverse, [`inverse`](Self::inverse), is a larger
    /// and less accurate computation whose proper subjects are
    /// projective matrices (a view-projection to unproject through when
    /// picking). For a transform this is the cheaper and more accurate
    /// choice; its name says what it assumes, and the bottom-row check
    /// below turns the assumption into a refusal rather than a wrong
    /// answer.
    ///
    /// # What `None` means
    ///
    /// Either the bottom row is not `0, 0, 0, 1` — the matrix is not
    /// affine and this is the wrong function — or the basis is
    /// degenerate: a scale of zero on some axis flattens space onto a
    /// plane, and nothing maps that back. **A determinant that is merely
    /// small is not refused**, because "small" has no threshold that is
    /// right for every scene: a model in millimetres and one in metres
    /// differ by a factor of a thousand in each axis and a billion in
    /// the determinant, and a bound that rejected the first would be a
    /// bound about units rather than about invertibility.
    ///
    /// Each basis column is scaled by a power of two before the
    /// cofactors are formed, so a uniform scale of `1e-16` or `1e13`
    /// inverts instead of underflowing or overflowing, and a `Some` is
    /// always finite. Answers in the normal range are unchanged, bit for
    /// bit.
    #[must_use]
    pub fn affine_inverse(self) -> Option<Self> {
        let [c0, c1, c2, c3] = self.cols;
        // **Exact, and a tolerance here would be worse than the lint it
        // silences.** Every constructor of this type writes the bottom
        // row as literal zeros and a one, and a product of two such
        // matrices computes it as sums of exact zeros and one exact
        // product of ones -- so an affine matrix has exactly this row,
        // arrived at by construction or by arithmetic. A margin would
        // admit a matrix that is slightly projective and then return an
        // inverse that is wrong rather than absent, which is the failure
        // this check exists to prevent. (`-0.0 != 0.0` is false in IEEE,
        // so a negative zero passes, as it should.)
        #[expect(
            clippy::float_cmp,
            reason = "an affine bottom row is exact by construction; see the comment above"
        )]
        let projective = c0.w != 0.0 || c1.w != 0.0 || c2.w != 0.0 || c3.w != 1.0;
        if projective {
            return None;
        }

        // The upper-left basis, by columns, each scaled by a power of
        // two (exact) so a determinant of a very small or very large
        // basis neither underflows to zero nor has a reciprocal that
        // overflows. In the normal range this changes no bit of the
        // answer: the scaling cancels exactly.
        let s0 = crate::mat3::column_scale(c0.truncate().abs().max_element())?;
        let s1 = crate::mat3::column_scale(c1.truncate().abs().max_element())?;
        let s2 = crate::mat3::column_scale(c2.truncate().abs().max_element())?;
        let a = Vec3::new(c0.x, c0.y, c0.z) * s0;
        let b = Vec3::new(c1.x, c1.y, c1.z) * s1;
        let c = Vec3::new(c2.x, c2.y, c2.z) * s2;

        // Cofactors of the basis, which are its adjugate's rows and also
        // the cross products of its column pairs.
        let r0 = b.cross(c);
        let r1 = c.cross(a);
        let r2 = a.cross(b);

        let determinant = a.dot(r0);
        if determinant == 0.0 || !determinant.is_finite() {
            return None;
        }
        let scale = 1.0 / determinant;
        let r0 = r0 * (scale * s0);
        let r1 = r1 * (scale * s1);
        let r2 = r2 * (scale * s2);

        // The adjugate's rows become the inverse's columns, which is the
        // transpose the inverse of a column-major basis needs.
        let translation = Vec3::new(c3.x, c3.y, c3.z);
        let back = Vec3::new(
            -r0.dot(translation),
            -r1.dot(translation),
            -r2.dot(translation),
        );

        let inverse = Self::from_cols(
            Vec4::new(r0.x, r1.x, r2.x, 0.0),
            Vec4::new(r0.y, r1.y, r2.y, 0.0),
            Vec4::new(r0.z, r1.z, r2.z, 0.0),
            Vec4::new(back.x, back.y, back.z, 1.0),
        );
        // An inverse with an infinite element is not an inverse.
        inverse
            .cols
            .iter()
            .all(|col| col.is_finite())
            .then_some(inverse)
    }

    /// The matrix that transforms a **normal** the way this one
    /// transforms a point.
    ///
    /// **A normal is not a direction and does not transform like one.**
    /// Under a non-uniform scale a surface tilts one way and its normal
    /// tilts the other: flatten a sphere into a disc and its equator's
    /// normals should splay outward, while `transform_vector` would
    /// squash them flat with the surface. The inverse transpose is what
    /// separates the two, and it is the identity exactly when the basis
    /// is a rotation — which is why a reader that skipped it looks
    /// correct on every model whose transforms are rigid.
    ///
    /// Returns `None` for the same reasons [`Mat4::affine_inverse`]
    /// does. The result is **not** renormalised: a scale changes a
    /// normal's length, and whoever needs a unit vector knows better
    /// than this function whether a zero-length result is a refusal or a
    /// degenerate face.
    #[must_use]
    pub fn normal_matrix(self) -> Option<Self> {
        Some(self.affine_inverse()?.transpose())
    }
}

/// The sign clip-space X takes relative to view-space X.
///
/// **Negative, to match `renew-camera` and the rasteriser's front-face
/// rule.** The engine's clip space is the one that crate's `View` and
/// `Projection` produce: view right-handed, world up at clip `-y`, and —
/// the part that is easy to miss — view `+X` at clip `-x`. Together with
/// the Y flip that makes clip space a half turn of the view plane about
/// the view axis, so a triangle wound counter-clockwise toward the eye in
/// view space is still counter-clockwise in clip coordinates, which is
/// what the pipeline treats as a front face. Every projection in this
/// file goes through this one constant.
const CLIP_X: f32 = -1.0;

impl Mat4 {
    /// Build from sixteen elements in column-major order.
    #[must_use]
    pub const fn from_cols_array(a: &[f32; 16]) -> Self {
        Self::from_cols(
            Vec4::new(a[0], a[1], a[2], a[3]),
            Vec4::new(a[4], a[5], a[6], a[7]),
            Vec4::new(a[8], a[9], a[10], a[11]),
            Vec4::new(a[12], a[13], a[14], a[15]),
        )
    }

    /// Build from four column arrays.
    #[must_use]
    pub const fn from_cols_array_2d(a: &[[f32; 4]; 4]) -> Self {
        Self::from_cols(
            Vec4::from_array(a[0]),
            Vec4::from_array(a[1]),
            Vec4::from_array(a[2]),
            Vec4::from_array(a[3]),
        )
    }

    /// The sixteen elements in column-major order — the layout a GPU
    /// uniform or push constant takes.
    #[must_use]
    pub const fn to_cols_array(self) -> [f32; 16] {
        let [a, b, c, d] = self.cols;
        [
            a.x, a.y, a.z, a.w, b.x, b.y, b.z, b.w, c.x, c.y, c.z, c.w, d.x, d.y, d.z, d.w,
        ]
    }

    /// The four columns as arrays.
    #[must_use]
    pub const fn to_cols_array_2d(self) -> [[f32; 4]; 4] {
        let [a, b, c, d] = self.cols;
        [a.to_array(), b.to_array(), c.to_array(), d.to_array()]
    }

    /// Column `i`. Caller contract: `i < 4` (debug assertion; wraps in
    /// release).
    #[must_use]
    pub const fn col(self, i: usize) -> Vec4 {
        debug_assert!(i < 4, "Mat4 column index out of range");
        self.cols[i % 4]
    }

    /// Row `i`. Caller contract: `i < 4` (debug assertion; wraps in
    /// release).
    #[must_use]
    pub fn row(self, i: usize) -> Vec4 {
        debug_assert!(i < 4, "Mat4 row index out of range");
        let [a, b, c, d] = self.cols;
        Vec4::new(a[i % 4], b[i % 4], c[i % 4], d[i % 4])
    }

    /// The translation column.
    #[must_use]
    pub const fn translation(self) -> Vec3 {
        self.cols[3].truncate()
    }

    /// A 3×3 linear map as a 4×4 with no translation.
    #[must_use]
    pub const fn from_mat3(m: &Mat3) -> Self {
        let [x, y, z] = m.cols;
        Self::from_cols(
            x.extend(0.0),
            y.extend(0.0),
            z.extend(0.0),
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        )
    }

    /// The transform that scales, then rotates, then translates:
    /// `T * R * S`. `rotation` must be unit.
    #[must_use]
    pub fn from_trs(translation: Vec3, rotation: Quat, scale: Vec3) -> Self {
        let [x, y, z] = Mat3::from_quat(rotation).cols;
        Self::from_cols(
            (x * scale.x).extend(0.0),
            (y * scale.y).extend(0.0),
            (z * scale.z).extend(0.0),
            translation.extend(1.0),
        )
    }

    /// The rigid transform that rotates, then translates.
    #[must_use]
    pub fn from_rotation_translation(rotation: Quat, translation: Vec3) -> Self {
        Self::from_trs(translation, rotation, Vec3::ONE)
    }

    /// Rotation of `r` radians about +X (turns +Y toward +Z).
    #[must_use]
    pub fn from_rotation_x(r: f32) -> Self {
        let (sin, cos) = r.sin_cos();
        Self::from_cols(
            Vec4::X,
            Vec4::new(0.0, cos, sin, 0.0),
            Vec4::new(0.0, -sin, cos, 0.0),
            Vec4::W,
        )
    }

    /// Rotation of `r` radians about +Y (turns +Z toward +X).
    #[must_use]
    pub fn from_rotation_y(r: f32) -> Self {
        let (sin, cos) = r.sin_cos();
        Self::from_cols(
            Vec4::new(cos, 0.0, -sin, 0.0),
            Vec4::Y,
            Vec4::new(sin, 0.0, cos, 0.0),
            Vec4::W,
        )
    }

    /// Rotation of `r` radians about +Z (turns +X toward +Y).
    #[must_use]
    pub fn from_rotation_z(r: f32) -> Self {
        let (sin, cos) = r.sin_cos();
        Self::from_cols(
            Vec4::new(cos, sin, 0.0, 0.0),
            Vec4::new(-sin, cos, 0.0, 0.0),
            Vec4::Z,
            Vec4::W,
        )
    }

    /// Rotation of `angle` radians about the unit `axis`.
    #[must_use]
    pub fn from_axis_angle(axis: Vec3, angle: f32) -> Self {
        Self::from_quat(Quat::from_axis_angle(axis, angle))
    }

    /// The view matrix of an eye at `eye` looking at `target`: world
    /// space into a right-handed view space where the eye sits at the
    /// origin looking down **-Z**, with +Y up and +X = `forward x up`.
    ///
    /// It is rigid (a rotation and a translation), so it is exactly the
    /// inverse of the eye's own transform. Degenerate inputs answer a
    /// finite matrix rather than NaN: an eye at its target looks down
    /// world -Z, and an `up` parallel to the view direction is replaced
    /// by an arbitrary perpendicular.
    #[must_use]
    pub fn look_at(eye: Vec3, target: Vec3, up: Vec3) -> Self {
        Self::look_to(eye, target - eye, up)
    }

    /// The view matrix of an eye at `eye` looking along `direction`
    /// (which need not be unit). See [`look_at`](Self::look_at).
    #[must_use]
    pub fn look_to(eye: Vec3, direction: Vec3, up: Vec3) -> Self {
        let forward = direction.try_normalize().unwrap_or(-Vec3::Z);
        let side = forward.cross(up);
        let right = if side.length_squared() > 1e-6 * up.length_squared() {
            side.normalize_or(forward.any_orthonormal_vector())
        } else {
            forward.any_orthonormal_vector()
        };
        let true_up = right.cross(forward);
        Self::from_cols(
            Vec4::new(right.x, true_up.x, -forward.x, 0.0),
            Vec4::new(right.y, true_up.y, -forward.y, 0.0),
            Vec4::new(right.z, true_up.z, -forward.z, 0.0),
            Vec4::new(-right.dot(eye), -true_up.dot(eye), forward.dot(eye), 1.0),
        )
    }

    /// Perspective projection from right-handed view space (eye looking
    /// down -Z) into the engine's clip space: **reversed depth** in
    /// `[0, 1]` (the plane at distance `near` maps to 1, `far` to 0),
    /// **clip Y down** (view +Y lands at negative clip `y`), and view +X
    /// at negative clip `x` (see the note on handedness in the crate
    /// docs).
    ///
    /// `fov_y` is the full vertical field of view in radians, `aspect`
    /// is width over height, `near` and `far` are positive distances
    /// with `near < far`. `perspective(..) * look_at(eye, target, Y)`
    /// equals `renew-camera`'s view-projection for the same eye, target
    /// and lens.
    #[must_use]
    pub fn perspective(fov_y: f32, aspect: f32, near: f32, far: f32) -> Self {
        let focal = 1.0 / (fov_y * 0.5).tan();
        let range = far - near;
        // With d = -z the distance in front of the eye, clip z is
        // (A d + B) and clip w is d, where ndc(near) = 1 and
        // ndc(far) = 0 give A = -near / range and B = far near / range.
        Self::from_cols(
            Vec4::new(CLIP_X * focal / aspect, 0.0, 0.0, 0.0),
            Vec4::new(0.0, -focal, 0.0, 0.0),
            Vec4::new(0.0, 0.0, near / range, -1.0),
            Vec4::new(0.0, 0.0, (far * near) / range, 0.0),
        )
    }

    /// [`perspective`](Self::perspective) with the far plane at
    /// infinity: depth is `near / distance`, so `near` maps to 1 and
    /// depth approaches 0 without ever clipping. The usual choice for
    /// open scenes — reversed depth keeps its precision all the way out.
    #[must_use]
    pub fn perspective_infinite(fov_y: f32, aspect: f32, near: f32) -> Self {
        let focal = 1.0 / (fov_y * 0.5).tan();
        Self::from_cols(
            Vec4::new(CLIP_X * focal / aspect, 0.0, 0.0, 0.0),
            Vec4::new(0.0, -focal, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 0.0, -1.0),
            Vec4::new(0.0, 0.0, near, 0.0),
        )
    }

    /// Orthographic projection of the view-space box
    /// `x in [left, right]`, `y in [bottom, top]`, at distances
    /// `near..far` in front of the eye (view `z in [-far, -near]`), into
    /// the engine's clip space: **reversed depth** (`near` maps to 1,
    /// `far` to 0), **clip Y down** (`top` maps to clip `y = -1`), and —
    /// like [`perspective`](Self::perspective) — view +X toward negative
    /// clip `x`, so `left` maps to clip `x = +1` and `right` to `-1`.
    ///
    /// That last clause keeps a light's shadow pass wound the same way
    /// as the camera pass. For flat pixel-space drawing, where "left"
    /// should simply be the left of the screen, use
    /// [`screen_space`](Self::screen_space).
    #[must_use]
    pub fn orthographic(left: f32, right: f32, bottom: f32, top: f32, near: f32, far: f32) -> Self {
        let width = right - left;
        let height = top - bottom;
        let range = far - near;
        Self::from_cols(
            Vec4::new(CLIP_X * 2.0 / width, 0.0, 0.0, 0.0),
            Vec4::new(0.0, -2.0 / height, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 1.0 / range, 0.0),
            Vec4::new(
                -CLIP_X * (right + left) / width,
                (top + bottom) / height,
                far / range,
                1.0,
            ),
        )
    }

    /// Pixel coordinates to clip space for 2D drawing: `(0, 0)` is the
    /// top-left corner (clip `(-1, -1)`), `(width, height)` the
    /// bottom-right (clip `(1, 1)`), `z` passes through unchanged.
    #[must_use]
    pub fn screen_space(width: f32, height: f32) -> Self {
        Self::from_cols(
            Vec4::new(2.0 / width, 0.0, 0.0, 0.0),
            Vec4::new(0.0, 2.0 / height, 0.0, 0.0),
            Vec4::Z,
            Vec4::new(-1.0, -1.0, 0.0, 1.0),
        )
    }

    /// Transform a point and divide by the resulting `w`: world or view
    /// space to normalized device coordinates through a projective
    /// matrix. A point on the eye plane (`w = 0`) yields non-finite
    /// components.
    #[must_use]
    pub fn project_point(self, point: Vec3) -> Vec3 {
        self.transform(point.extend(1.0)).project()
    }

    /// Where a world point lands in a viewport, through a
    /// view-projection matrix: `x` and `y` in the viewport's own
    /// coordinates (pixels, Y down, like the rectangle), `z` the
    /// normalized depth (1 at the near plane, 0 at the far plane).
    ///
    /// `None` for a point on or behind the eye plane, which has no
    /// position on screen. Points off to the side or beyond the depth
    /// range are still answered — compare against the viewport and
    /// `0..=1` to cull them. The inverse of
    /// [`Ray::from_viewport`](crate::Ray::from_viewport).
    #[must_use]
    pub fn project_to_viewport(self, point: Vec3, viewport: Rect) -> Option<Vec3> {
        let clip = self.transform(point.extend(1.0));
        if clip.w.is_nan() || clip.w <= 0.0 {
            return None;
        }
        let ndc = clip.project();
        let pixel = viewport.point_at(Vec2::new(ndc.x * 0.5 + 0.5, ndc.y * 0.5 + 0.5));
        Some(pixel.extend(ndc.z))
    }

    /// This projection shifted by `ndc_offset` on screen: every point
    /// lands that much further toward +x and +y in normalized device
    /// coordinates (so one pixel is `2 / width` by `2 / height`). The
    /// sub-pixel jitter temporal anti-aliasing applies each frame; works
    /// for perspective and orthographic projections alike.
    #[must_use]
    pub fn jittered(self, ndc_offset: Vec2) -> Self {
        // Adding offset * w to clip x and y is adding a multiple of the
        // w row to the x and y rows.
        let shift = |column: Vec4| {
            Vec4::new(
                column.x + ndc_offset.x * column.w,
                column.y + ndc_offset.y * column.w,
                column.z,
                column.w,
            )
        };
        let [a, b, c, d] = self.cols;
        Self::from_cols(shift(a), shift(b), shift(c), shift(d))
    }

    /// The top three rows of an affine matrix: twelve floats, row by
    /// row — the 48-byte form instance and joint buffers store, since
    /// the fourth row of an affine matrix is always `0, 0, 0, 1`. A
    /// shader rebuilds the point transform as three dot products with
    /// `(position, 1)`.
    #[must_use]
    pub const fn to_affine_rows(self) -> [[f32; 4]; 3] {
        let [a, b, c, d] = self.cols;
        [
            [a.x, b.x, c.x, d.x],
            [a.y, b.y, c.y, d.y],
            [a.z, b.z, c.z, d.z],
        ]
    }

    /// The affine matrix whose top three rows are given (see
    /// [`to_affine_rows`](Self::to_affine_rows)).
    #[must_use]
    pub const fn from_affine_rows(rows: &[[f32; 4]; 3]) -> Self {
        Self::from_cols(
            Vec4::new(rows[0][0], rows[1][0], rows[2][0], 0.0),
            Vec4::new(rows[0][1], rows[1][1], rows[2][1], 0.0),
            Vec4::new(rows[0][2], rows[1][2], rows[2][2], 0.0),
            Vec4::new(rows[0][3], rows[1][3], rows[2][3], 1.0),
        )
    }

    /// The determinant.
    #[must_use]
    pub fn determinant(self) -> f32 {
        let m = self.to_cols_array_2d();
        let (s, c) = sub_determinants(&m);
        s[0] * c[5] - s[1] * c[4] + s[2] * c[3] + s[3] * c[2] - s[4] * c[1] + s[5] * c[0]
    }

    /// The inverse of any invertible 4×4 matrix, projective ones
    /// included; `None` when the determinant is zero or the matrix or
    /// its inverse is not finite.
    ///
    /// Each column is first scaled by a power of two (exact), so very
    /// small or very large matrices invert without the determinant
    /// under- or overflowing; in the normal range the answer is bit for
    /// bit the plain adjugate formula. There is deliberately no relative
    /// singularity threshold here: a view-projection far from the origin
    /// has a translation column thousands of times longer than the
    /// others and is still exactly what picking needs inverted.
    ///
    /// For a matrix known to be affine,
    /// [`affine_inverse`](Self::affine_inverse) is cheaper and keeps the
    /// bottom row exact.
    #[must_use]
    pub fn inverse(self) -> Option<Self> {
        let scales = [
            crate::mat3::column_scale(self.cols[0].abs().max_element())?,
            crate::mat3::column_scale(self.cols[1].abs().max_element())?,
            crate::mat3::column_scale(self.cols[2].abs().max_element())?,
            crate::mat3::column_scale(self.cols[3].abs().max_element())?,
        ];
        let scaled = Self::from_cols(
            self.cols[0] * scales[0],
            self.cols[1] * scales[1],
            self.cols[2] * scales[2],
            self.cols[3] * scales[3],
        );
        let m = scaled.to_cols_array_2d();
        let (s, c) = sub_determinants(&m);
        let determinant =
            s[0] * c[5] - s[1] * c[4] + s[2] * c[3] + s[3] * c[2] - s[4] * c[1] + s[5] * c[0];
        if determinant == 0.0 || !determinant.is_finite() {
            return None;
        }
        let d = 1.0 / determinant;
        // Row i of the inverse carries the scale of column i.
        let unscale = Vec4::new(scales[0], scales[1], scales[2], scales[3]);
        // The adjugate, written out from the 2×2 sub-determinants of the
        // first two columns (`s`) and the last two (`c`).
        let inverse = Self::from_cols(
            Vec4::new(
                (m[1][1] * c[5] - m[1][2] * c[4] + m[1][3] * c[3]) * d,
                (-m[0][1] * c[5] + m[0][2] * c[4] - m[0][3] * c[3]) * d,
                (m[3][1] * s[5] - m[3][2] * s[4] + m[3][3] * s[3]) * d,
                (-m[2][1] * s[5] + m[2][2] * s[4] - m[2][3] * s[3]) * d,
            ) * unscale,
            Vec4::new(
                (-m[1][0] * c[5] + m[1][2] * c[2] - m[1][3] * c[1]) * d,
                (m[0][0] * c[5] - m[0][2] * c[2] + m[0][3] * c[1]) * d,
                (-m[3][0] * s[5] + m[3][2] * s[2] - m[3][3] * s[1]) * d,
                (m[2][0] * s[5] - m[2][2] * s[2] + m[2][3] * s[1]) * d,
            ) * unscale,
            Vec4::new(
                (m[1][0] * c[4] - m[1][1] * c[2] + m[1][3] * c[0]) * d,
                (-m[0][0] * c[4] + m[0][1] * c[2] - m[0][3] * c[0]) * d,
                (m[3][0] * s[4] - m[3][1] * s[2] + m[3][3] * s[0]) * d,
                (-m[2][0] * s[4] + m[2][1] * s[2] - m[2][3] * s[0]) * d,
            ) * unscale,
            Vec4::new(
                (-m[1][0] * c[3] + m[1][1] * c[1] - m[1][2] * c[0]) * d,
                (m[0][0] * c[3] - m[0][1] * c[1] + m[0][2] * c[0]) * d,
                (-m[3][0] * s[3] + m[3][1] * s[1] - m[3][2] * s[0]) * d,
                (m[2][0] * s[3] - m[2][1] * s[1] + m[2][2] * s[0]) * d,
            ) * unscale,
        );
        inverse
            .cols
            .iter()
            .all(|col| col.is_finite())
            .then_some(inverse)
    }

    /// Split an affine matrix into `(translation, rotation, scale)` such
    /// that [`from_trs`](Self::from_trs) rebuilds it.
    ///
    /// `None` when the matrix is not affine (its bottom row is not
    /// exactly `0, 0, 0, 1` — a projection is not a pose) or has a
    /// non-finite element. A mirrored basis (negative determinant) is
    /// reported as a negative `scale.x`.
    ///
    /// An axis scaled to zero — the usual way to hide a bone or pop an
    /// element in — keeps everything that survives: the translation,
    /// that axis's zero scale, and a rotation built from the axes that
    /// remain (any rotation when none does). Axis lengths are measured
    /// without squaring, so scales down to the smallest `f32` and up to
    /// the largest are reported as they are. Shear cannot be
    /// represented: for a sheared matrix the rotation is the nearest one
    /// found by orthonormalizing the axes in X, Y, Z order, and the
    /// rebuilt matrix will differ. An axis parallel to an earlier one
    /// (sheared flat, to within about `1e-6` rad) is treated like a
    /// zero-scaled one for the rotation, which then comes from the
    /// independent axes; its length is still reported as its scale.
    #[must_use]
    pub fn decompose(self) -> Option<(Vec3, Quat, Vec3)> {
        let [c0, c1, c2, c3] = self.cols;
        #[expect(
            clippy::float_cmp,
            reason = "an affine bottom row is exact by construction; see `affine_inverse`"
        )]
        let projective = c0.w != 0.0 || c1.w != 0.0 || c2.w != 0.0 || c3.w != 1.0;
        if projective || !self.cols.iter().all(|col| col.is_finite()) {
            return None;
        }
        let basis = Mat3::from_mat4(&self);
        let [x, y, z] = basis.cols;
        // Unit axes found by rescaling first, so neither 1e-30 nor 1e30
        // is lost to a squared length.
        let units = [x.try_normalize(), y.try_normalize(), z.try_normalize()];
        let mut scale = Vec3::new(
            units[0].map_or(0.0, |u| u.dot(x)),
            units[1].map_or(0.0, |u| u.dot(y)),
            units[2].map_or(0.0, |u| u.dot(z)),
        );
        let mut units = units;
        if let [Some(ux), Some(uy), Some(uz)] = units {
            // Mirrored, judged on the unit axes so a tiny basis whose
            // determinant underflows still reports its sign.
            if ux.dot(uy.cross(uz)) < 0.0 {
                scale.x = -scale.x;
                units[0] = Some(-ux);
            }
        }
        // Gram-Schmidt in axis order, so a slightly non-orthogonal basis
        // still yields a unit rotation. An axis that is zero, or parallel
        // to the one already taken, is skipped; the rotation's missing
        // columns then follow from the ones found.
        let mut found: [Option<Vec3>; 3] = [None; 3];
        let mut first: Option<Vec3> = None;
        let mut count = 0;
        for (slot, unit) in found.iter_mut().zip(units) {
            let Some(unit) = unit else { continue };
            match first {
                None => {
                    *slot = Some(unit);
                    first = Some(unit);
                    count = 1;
                }
                Some(taken) => {
                    let rest = unit - taken * taken.dot(unit);
                    // `rest` is the sine of the angle between two unit
                    // axes: below 1e-6 it is rounding, not a direction.
                    if rest.length_squared() > 1e-12
                        && let Some(second) = rest.try_normalize()
                    {
                        *slot = Some(second);
                        count = 2;
                        break;
                    }
                }
            }
        }
        let columns = match (count, found) {
            (2, [Some(rx), Some(ry), _]) => [rx, ry, rx.cross(ry)],
            (2, [Some(rx), None, Some(rz)]) => [rx, rz.cross(rx), rz],
            (2, [None, Some(ry), Some(rz)]) => [ry.cross(rz), ry, rz],
            (1, [Some(rx), None, None]) => {
                let (ry, rz) = rx.any_orthonormal_pair();
                [rx, ry, rz]
            }
            (1, [None, Some(ry), None]) => {
                let (rz, rx) = ry.any_orthonormal_pair();
                [rx, ry, rz]
            }
            (1, [None, None, Some(rz)]) => {
                let (rx, ry) = rz.any_orthonormal_pair();
                [rx, ry, rz]
            }
            _ => [Vec3::X, Vec3::Y, Vec3::Z],
        };
        let rotation = Mat3::from_cols(columns[0], columns[1], columns[2]);
        Some((self.translation(), Quat::from_mat3(&rotation), scale))
    }
}

/// The normalized depth [`Mat4::perspective`] writes for a point at
/// `distance` in front of the eye (measured along the view axis):
/// 1 at `near`, 0 at `far`. Pass `f32::INFINITY` as `far` for
/// [`Mat4::perspective_infinite`].
#[must_use]
pub fn perspective_depth(distance: f32, near: f32, far: f32) -> f32 {
    if far.is_infinite() {
        near / distance
    } else {
        near * (far - distance) / (distance * (far - near))
    }
}

/// The distance in front of the eye (along the view axis) that a
/// perspective depth value stands for — the inverse of
/// [`perspective_depth`], and what "linearizing" a depth buffer means.
/// Pass `f32::INFINITY` as `far` for an infinite projection, where
/// depth zero is infinitely far.
#[must_use]
pub fn perspective_distance(depth: f32, near: f32, far: f32) -> f32 {
    if far.is_infinite() {
        near / depth
    } else {
        near * far / (near + depth * (far - near))
    }
}

/// The 2×2 sub-determinants a 4×4 determinant and adjugate are built
/// from: `s` over the first two columns, `c` over the last two, indexed
/// by row pair (01, 02, 03, 12, 13, 23). `m` is column-major.
fn sub_determinants(m: &[[f32; 4]; 4]) -> ([f32; 6], [f32; 6]) {
    let pair = |a: &[f32; 4], b: &[f32; 4]| {
        [
            a[0] * b[1] - a[1] * b[0],
            a[0] * b[2] - a[2] * b[0],
            a[0] * b[3] - a[3] * b[0],
            a[1] * b[2] - a[2] * b[1],
            a[1] * b[3] - a[3] * b[1],
            a[2] * b[3] - a[3] * b[2],
        ]
    };
    (pair(&m[0], &m[1]), pair(&m[2], &m[3]))
}

impl Default for Mat4 {
    /// The identity.
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl core::ops::Mul<Vec4> for Mat4 {
    type Output = Vec4;

    /// Transform a [`Vec4`] (the same as [`Mat4::transform`]).
    fn mul(self, vector: Vec4) -> Vec4 {
        self.transform(vector)
    }
}

impl core::ops::MulAssign for Mat4 {
    fn mul_assign(&mut self, other: Self) {
        *self = *self * other;
    }
}

// Layout is API (see the type docs); hold it at compile time.
const _: () = {
    assert!(core::mem::size_of::<Mat4>() == 64 && core::mem::align_of::<Mat4>() == 16);
};

impl core::ops::Mul for Mat4 {
    type Output = Self;

    /// `a * b` applies `b` first, then `a`.
    fn mul(self, other: Self) -> Self {
        let [c0, c1, c2, c3] = other.cols;
        Self::from_cols(
            self.transform(c0),
            self.transform(c1),
            self.transform(c2),
            self.transform(c3),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: Vec3, b: Vec3) -> bool {
        (a - b).length() < 1e-5
    }

    /// An inverse undoes what its matrix did, for every affine shape.
    #[test]
    fn an_affine_inverse_undoes_its_matrix() {
        let cases = [
            Mat4::IDENTITY,
            Mat4::from_translation(Vec3::new(10.0, -20.0, 30.0)),
            Mat4::from_scale(Vec3::new(2.0, 3.0, 4.0)),
            Mat4::from_quat(Quat::from_axis_angle(Vec3::new(0.6, 0.0, 0.8), 1.1)),
            // The composition a node transform actually is: scale, then
            // rotate, then translate.
            Mat4::from_translation(Vec3::new(1.0, 2.0, 3.0))
                * Mat4::from_quat(Quat::from_axis_angle(Vec3::Y, 0.7))
                * Mat4::from_scale(Vec3::new(2.0, 0.5, 4.0)),
        ];
        let point = Vec3::new(1.5, -2.5, 3.5);
        for m in cases {
            let inverse = m.affine_inverse().expect("these are all invertible");
            assert!(
                close(inverse.transform_point(m.transform_point(point)), point),
                "an inverse must return the point its matrix moved"
            );
            assert!(
                close(m.transform_point(inverse.transform_point(point)), point),
                "and it must work in the other order too"
            );
        }
    }

    /// A rotation's inverse is its transpose, which is the case an
    /// implementation gets right by accident and the others by design.
    #[test]
    fn a_rotations_inverse_is_its_transpose() {
        let m = Mat4::from_quat(Quat::from_axis_angle(Vec3::new(0.6, 0.0, 0.8), 1.1));
        let inverse = m.affine_inverse().expect("a rotation is invertible");
        let transpose = m.transpose();
        for column in 0..4 {
            let a = inverse.cols[column];
            let b = transpose.cols[column];
            assert!(
                close(Vec3::new(a.x, a.y, a.z), Vec3::new(b.x, b.y, b.z)),
                "column {column} of a rotation's inverse is its transpose"
            );
        }
    }

    /// **A basis that flattens space has no inverse, and neither does a
    /// matrix that is not affine.**
    #[test]
    fn what_cannot_be_inverted_says_so() {
        // A scale of zero on one axis maps everything onto a plane, and
        // nothing maps a plane back into space.
        assert_eq!(
            Mat4::from_scale(Vec3::new(1.0, 0.0, 1.0)).affine_inverse(),
            None
        );
        assert_eq!(Mat4::from_scale(Vec3::ZERO).affine_inverse(), None);

        // Two columns the same is a basis of two dimensions wearing
        // three, which the determinant catches without a special case.
        let flat = Mat4::from_cols(
            Vec4::new(1.0, 0.0, 0.0, 0.0),
            Vec4::new(1.0, 0.0, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 1.0, 0.0),
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        );
        assert_eq!(flat.affine_inverse(), None);

        // Not affine: this function is the wrong one for it, and says so
        // rather than answering with a matrix that is wrong in a way
        // nothing downstream would notice.
        let projective = Mat4::from_cols(
            Vec4::new(1.0, 0.0, 0.0, 0.0),
            Vec4::new(0.0, 1.0, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 1.0, -1.0),
            Vec4::new(0.0, 0.0, 0.0, 0.0),
        );
        assert_eq!(projective.affine_inverse(), None);
    }

    /// **A normal is not a direction, and a non-uniform scale is where
    /// the difference shows.**
    ///
    /// Flatten space along one axis and a surface tilts one way while
    /// its normal tilts the other. This pins it concretely: the
    /// transformed normal stays perpendicular to the transformed
    /// tangent, and transforming the normal as a direction does not.
    #[test]
    fn a_normal_matrix_keeps_normals_perpendicular_to_their_surface() {
        let squash = Mat4::from_scale(Vec3::new(2.0, 1.0, 1.0));
        let tangent = Vec3::new(-1.0, 1.0, 0.0);
        let normal = Vec3::new(1.0, 1.0, 0.0);
        assert!(
            tangent.dot(normal).abs() < 1e-6,
            "the fixture starts perpendicular"
        );

        let moved_tangent = squash.transform_vector(tangent);
        let correct = squash
            .normal_matrix()
            .expect("a scale is invertible")
            .transform_vector(normal);
        // **Computed into a name rather than called inside the message.**
        // A method call in a format argument runs only when the assert
        // fails, which makes it a line nothing executes on a green run;
        // the rest of this file captures variables inline for the same
        // reason.
        let kept = moved_tangent.dot(correct);
        assert!(
            kept.abs() < 1e-5,
            "the normal matrix keeps them perpendicular: {kept}"
        );

        // And the thing a reader does when it forgets: transforming the
        // normal as though it were a direction.
        let wrong = squash.transform_vector(normal);
        let tilted = moved_tangent.dot(wrong);
        assert!(
            tilted.abs() > 1.0,
            "transforming a normal as a direction tilts it the wrong way: {tilted}"
        );
    }

    /// Under a rotation the two agree, which is why skipping the normal
    /// matrix looks correct on every rigidly-placed model.
    #[test]
    fn a_rotation_needs_no_normal_matrix_and_that_is_the_trap() {
        let m = Mat4::from_quat(Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), 0.9));
        let normal = Vec3::new(0.6, 0.8, 0.0);
        let via_normal_matrix = m
            .normal_matrix()
            .expect("a rotation is invertible")
            .transform_vector(normal);
        assert!(
            close(via_normal_matrix, m.transform_vector(normal)),
            "identical under a rotation, which is what hides the bug"
        );
    }

    /// What cannot be inverted has no normal matrix either.
    #[test]
    fn a_degenerate_basis_has_no_normal_matrix() {
        assert_eq!(
            Mat4::from_scale(Vec3::new(1.0, 0.0, 1.0)).normal_matrix(),
            None
        );
    }

    fn close4(a: Mat4, b: Mat4, epsilon: f32) -> bool {
        a.to_cols_array()
            .iter()
            .zip(b.to_cols_array())
            .all(|(x, y)| (x - y).abs() <= epsilon)
    }

    fn lens() -> Mat4 {
        Mat4::perspective(core::f32::consts::FRAC_PI_2, 2.0, 0.5, 50.0)
    }

    /// The general inverse undoes affine and projective matrices alike,
    /// and agrees with the affine inverse where both apply.
    #[test]
    fn the_general_inverse_undoes_any_invertible_matrix() {
        let affine = Mat4::from_trs(
            Vec3::new(1.0, 2.0, 3.0),
            Quat::from_axis_angle(Vec3::new(0.6, 0.0, 0.8), 1.1),
            Vec3::new(2.0, 0.5, 4.0),
        );
        let view = Mat4::look_at(Vec3::new(3.0, 4.0, 5.0), Vec3::new(-1.0, 0.5, 2.0), Vec3::Y);
        for m in [affine, view, lens(), lens() * view, lens() * view * affine] {
            let inverse = m.inverse().expect("invertible");
            assert!(close4(m * inverse, Mat4::IDENTITY, 2e-4), "{m:?}");
            assert!(close4(inverse * m, Mat4::IDENTITY, 2e-4), "{m:?}");
        }
        assert!(close4(
            affine.inverse().expect("invertible"),
            affine.affine_inverse().expect("invertible"),
            1e-5
        ));
        assert!((affine.determinant() - 4.0).abs() < 1e-4);
        assert!((Mat4::from_scale(Vec3::new(-2.0, 3.0, 1.0)).determinant() + 6.0).abs() < 1e-5);
        assert_eq!(Mat4::from_scale(Vec3::new(1.0, 0.0, 1.0)).inverse(), None);
    }

    /// A node scaled to zero on some axes keeps its translation and the
    /// rest of its pose; extreme scales are reported as they are; a
    /// projection is not a pose.
    #[test]
    fn decompose_keeps_what_survives_a_zero_scale_and_refuses_projections() {
        let rotation = Quat::from_euler_yxz(0.7, -0.4, 2.1);
        let translation = Vec3::new(4.0, -5.0, 6.0);
        for scale in [
            Vec3::new(1.0, 0.0, 2.0),
            Vec3::new(0.0, 3.0, 0.5),
            Vec3::new(2.0, 3.0, 0.0),
            Vec3::new(0.0, 0.0, 1.5),
            Vec3::new(1.5, 0.0, 0.0),
            Vec3::new(0.0, 1.5, 0.0),
            Vec3::ZERO,
            Vec3::new(1e-30, 1.0, 1.0),
            Vec3::new(1e30, 1e-30, 1.0),
        ] {
            let m = Mat4::from_trs(translation, rotation, scale);
            let (t, r, s) = m.decompose().expect("affine and finite");
            assert_eq!(t, translation);
            for axis in 0..3 {
                let (got, want) = (s[axis], scale[axis]);
                assert!(
                    (got - want).abs() <= 1e-5 * want.abs(),
                    "{s:?} vs {scale:?}"
                );
            }
            assert!(r.is_normalized(), "{r:?}");
            assert!(close4(
                Mat4::from_trs(t, r, s),
                m,
                1e-4 * m.cols[0].abs().max_element().max(1.0)
            ));
        }
        let projection = Mat4::perspective(1.0, 1.5, 0.1, 100.0);
        assert_eq!(projection.decompose(), None);
        let mut nan = Mat4::IDENTITY;
        nan.cols[1].y = f32::NAN;
        assert_eq!(nan.decompose(), None);
        // Axes sheared flat onto each other: the translation and the
        // lengths survive, and the rotation keeps the independent axes.
        let turn = Quat::from_rotation_y(0.6);
        for (x, y, z) in [
            (Vec3::X, Vec3::X * 2.0, Vec3::Z),
            (Vec3::X, Vec3::Y, Vec3::X * -3.0),
            (Vec3::Z, Vec3::Y, Vec3::Y * 0.5),
            (Vec3::X, Vec3::X * 2.0, Vec3::X * 4.0),
        ] {
            let m = Mat4::from_cols(
                turn.rotate(x).extend(0.0),
                turn.rotate(y).extend(0.0),
                turn.rotate(z).extend(0.0),
                Vec4::new(5.0, 6.0, 7.0, 1.0),
            );
            let (t, r, s) = m.decompose().expect("collinear axes still decompose");
            assert_eq!(t, Vec3::new(5.0, 6.0, 7.0));
            assert!(r.is_normalized(), "{r:?}");
            assert!((s.abs() - Vec3::new(x.length(), y.length(), z.length())).length() < 1e-5);
            // The first axis is always independent: it rebuilds exactly.
            let rebuilt = r.rotate(Vec3::X * s.x);
            assert!((rebuilt - turn.rotate(x)).length() < 1e-5, "{rebuilt:?}");
        }
    }

    /// Inverses do not depend on the scene's scale: tiny and huge
    /// uniform scales invert (they used to answer infinities or `None`),
    /// a `Some` is always finite, and a basis dependent up to rounding
    /// is refused by the 3x3 inverse.
    #[test]
    fn inverses_are_scale_free_and_never_infinite() {
        for factor in [1e-16_f32, 1e-14, 1e-13, 1e13, 1e30] {
            let m = Mat4::from_trs(
                Vec3::new(1.0, 2.0, 3.0) * factor,
                Quat::from_euler_yxz(0.3, 0.2, 0.1),
                Vec3::splat(factor),
            );
            for inverse in [
                m.affine_inverse().expect("invertible at any scale"),
                m.inverse().expect("invertible at any scale"),
            ] {
                assert!(inverse.cols.iter().all(|c| c.is_finite()), "{factor}");
                let back = inverse.transform_point(m.transform_point(Vec3::new(0.5, -1.0, 2.0)));
                assert!(
                    (back - Vec3::new(0.5, -1.0, 2.0)).length() < 1e-4,
                    "{factor}: {back:?}"
                );
            }
            let basis = Mat3::from_mat4(&m);
            let inverse = basis.inverse().expect("invertible at any scale");
            let product = inverse * basis;
            assert!((product.col(0) - Vec3::X).length() < 1e-5, "{factor}");
        }
        let dependent = Mat3::from_cols(
            Vec3::new(0.1, 0.2, 0.3),
            Vec3::new(0.3, 0.6, 0.9),
            Vec3::new(1.0, 0.0, 0.0),
        );
        assert_eq!(dependent.inverse(), None);
        let thin = Mat3::from_diagonal(Vec3::new(1.0, 1e-6, 1e6));
        assert!(thin.inverse().is_some(), "a thin but sound basis inverts");
        let mut infinite = Mat4::IDENTITY;
        infinite.cols[3].x = f32::INFINITY;
        assert_eq!(infinite.inverse(), None);
        assert_eq!(infinite.affine_inverse(), None);
    }

    #[test]
    fn decompose_and_from_trs_are_inverses() {
        let cases = [
            (
                Vec3::new(1.0, -2.0, 3.0),
                Quat::from_euler_yxz(0.7, -0.4, 2.1),
                Vec3::new(2.0, 0.5, 4.0),
            ),
            (Vec3::ZERO, Quat::IDENTITY, Vec3::ONE),
            (
                Vec3::new(9.0, 0.0, -9.0),
                Quat::from_axis_angle(Vec3::X, 3.1),
                Vec3::splat(0.01),
            ),
            // A mirrored basis comes back as a negative X scale.
            (
                Vec3::new(0.5, 0.5, 0.5),
                Quat::from_rotation_y(1.0),
                Vec3::new(-3.0, 2.0, 1.0),
            ),
        ];
        for (translation, rotation, scale) in cases {
            let m = Mat4::from_trs(translation, rotation, scale);
            let (t, r, s) = m.decompose().expect("affine");
            assert!((t - translation).length() < 1e-5);
            assert!((s - scale).length() < 1e-4, "{s:?} vs {scale:?}");
            assert!(r.dot(rotation).abs() > 1.0 - 1e-5, "{r:?} vs {rotation:?}");
            assert!(close4(Mat4::from_trs(t, r, s), m, 1e-4));
        }
        let m = Mat4::from_translation(Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(m.translation(), Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(Mat4::from_cols_array(&m.to_cols_array()), m);
        assert_eq!(Mat4::from_cols_array_2d(&m.to_cols_array_2d()), m);
        assert_eq!(m.row(0), Vec4::new(1.0, 0.0, 0.0, 1.0));
        assert_eq!(m.col(3), Vec4::new(1.0, 2.0, 3.0, 1.0));
    }

    #[test]
    fn axis_rotations_are_right_handed() {
        let quarter = core::f32::consts::FRAC_PI_2;
        assert!(close(
            Mat4::from_rotation_x(quarter).transform_vector(Vec3::Y),
            Vec3::Z
        ));
        assert!(close(
            Mat4::from_rotation_y(quarter).transform_vector(Vec3::Z),
            Vec3::X
        ));
        assert!(close(
            Mat4::from_rotation_z(quarter).transform_vector(Vec3::X),
            Vec3::Y
        ));
        let q = Quat::from_rotation_y(0.3);
        assert!(close4(Mat4::from_rotation_y(0.3), Mat4::from_quat(q), 1e-6));
    }

    /// The view matrix: right-handed, the eye at the origin looking
    /// down -Z, rigid.
    #[test]
    fn look_at_puts_the_target_straight_ahead_on_minus_z() {
        let eye = Vec3::new(3.0, 4.0, 5.0);
        let target = Vec3::new(-1.0, 0.5, 2.0);
        let view = Mat4::look_at(eye, target, Vec3::Y);
        assert!(close(view.transform_point(eye), Vec3::ZERO));
        let ahead = view.transform_point(target);
        assert!(ahead.x.abs() < 1e-5 && ahead.y.abs() < 1e-5);
        assert!((ahead.z + eye.distance(target)).abs() < 1e-5);
        // World up stays in the upper half of the view.
        assert!(view.transform_vector(Vec3::Y).y > 0.0);
        // Rigid and right-handed: determinant +1, inverse is the eye's
        // own transform.
        assert!((view.determinant() - 1.0).abs() < 1e-5);
        let eye_transform = view.affine_inverse().expect("rigid");
        assert!(close(eye_transform.transform_point(Vec3::ZERO), eye));
        assert!(close(
            eye_transform.transform_vector(-Vec3::Z),
            (target - eye).normalize()
        ));
        // Degenerate inputs still answer finite matrices.
        for m in [
            Mat4::look_at(eye, eye, Vec3::Y),
            Mat4::look_at(eye, eye + Vec3::Y, Vec3::Y),
        ] {
            assert!(m.to_cols_array().iter().all(|v| v.is_finite()));
            assert!((m.determinant() - 1.0).abs() < 1e-4);
        }
    }

    /// The clip conventions, on hand-computed points. With a 90 degree
    /// vertical field of view the focal length is 1, so at aspect 2 a
    /// view point (x, y, -d) lands at ndc (-x / 2d, -y / d).
    #[test]
    fn perspective_follows_the_engine_clip_conventions() {
        let p = lens();
        let near = p.project_point(Vec3::new(0.0, 0.0, -0.5));
        assert!((near.z - 1.0).abs() < 1e-6, "near maps to one: {near:?}");
        let far = p.project_point(Vec3::new(0.0, 0.0, -50.0));
        assert!(far.z.abs() < 1e-6, "far maps to zero: {far:?}");
        // d = 2: depth = near (far - d) / (d (far - near)) = 24 / 99.
        let mid = p.project_point(Vec3::new(1.0, 1.0, -2.0));
        assert!((mid.z - 24.0 / 99.0).abs() < 1e-6, "{mid:?}");
        assert!((mid.y + 0.5).abs() < 1e-6, "view up is clip -y: {mid:?}");
        assert!((mid.x + 0.25).abs() < 1e-6, "view +x is clip -x: {mid:?}");
        // The divide really is by distance.
        let clip = p.transform(Vec4::new(1.0, 1.0, -2.0, 1.0));
        assert_eq!(clip.w.to_bits(), 2.0_f32.to_bits());

        // Through a view matrix: a point above the target is above the
        // centre of the picture, which is negative clip y.
        let view = Mat4::look_at(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y);
        let above = (p * view).project_point(Vec3::new(0.0, 1.0, 0.0));
        assert!(above.y < 0.0 && above.x.abs() < 1e-6, "{above:?}");
        assert!(above.z > 0.0 && above.z < 1.0);

        // Infinite far plane: depth is near / distance.
        let infinite = Mat4::perspective_infinite(core::f32::consts::FRAC_PI_2, 2.0, 0.5);
        assert!((infinite.project_point(Vec3::new(0.0, 0.0, -0.5)).z - 1.0).abs() < 1e-6);
        assert!((infinite.project_point(Vec3::new(3.0, 1.0, -4.0)).z - 0.125).abs() < 1e-6);
        let far_away = infinite.project_point(Vec3::new(0.0, 0.0, -1.0e9));
        assert!(far_away.z > 0.0 && far_away.z < 1e-6);
        let same_xy = infinite.project_point(Vec3::new(1.0, 1.0, -2.0));
        assert!((same_xy.x - mid.x).abs() < 1e-6 && (same_xy.y - mid.y).abs() < 1e-6);
    }

    /// The rasteriser treats a triangle that is counter-clockwise in
    /// clip coordinates as a front face. A triangle wound
    /// counter-clockwise as seen from the eye — the outside of a
    /// right-handed mesh — must arrive that way through every
    /// projection here, or back-face culling removes what is visible.
    #[test]
    fn outward_counter_clockwise_triangles_stay_counter_clockwise_in_clip_space() {
        // Facing the eye (normal +Z) and wound counter-clockwise from it.
        let triangle = [
            Vec3::new(-1.0, -1.0, -5.0),
            Vec3::new(1.0, -1.0, -5.0),
            Vec3::new(0.0, 1.0, -5.0),
        ];
        let normal = (triangle[1] - triangle[0]).cross(triangle[2] - triangle[0]);
        assert!(normal.z > 0.0, "the fixture faces the eye");
        for projection in [
            lens(),
            Mat4::perspective_infinite(1.0, 1.5, 0.1),
            Mat4::orthographic(-4.0, 4.0, -3.0, 3.0, 1.0, 9.0),
        ] {
            let [a, b, c] = triangle.map(|vertex| projection.project_point(vertex).truncate());
            let signed_area = (b - a).perp_dot(c - a);
            assert!(signed_area > 0.0, "clockwise in clip space: {signed_area}");
        }
    }

    #[test]
    fn depth_jitter_and_row_packing_agree_with_the_matrices() {
        // The depth helpers are the closed form of what the matrix does.
        for distance in [0.5_f32, 2.0, 17.0, 50.0] {
            let depth = lens().project_point(Vec3::new(0.3, -0.2, -distance)).z;
            assert!((perspective_depth(distance, 0.5, 50.0) - depth).abs() < 1e-6);
            assert!((perspective_distance(depth, 0.5, 50.0) - distance).abs() < 2e-3 * distance);
        }
        let infinite = Mat4::perspective_infinite(1.0, 1.5, 0.25);
        let depth = infinite.project_point(Vec3::new(0.0, 0.0, -8.0)).z;
        assert!((perspective_depth(8.0, 0.25, f32::INFINITY) - depth).abs() < 1e-7);
        assert!((perspective_distance(depth, 0.25, f32::INFINITY) - 8.0).abs() < 1e-4);

        // A jitter moves every point by the same amount on screen.
        let offset = Vec2::new(0.01, -0.02);
        for projection in [lens(), Mat4::orthographic(-4.0, 4.0, -3.0, 3.0, 1.0, 9.0)] {
            for point in [Vec3::new(0.5, 0.25, -3.0), Vec3::new(-2.0, 1.0, -8.0)] {
                let plain = projection.project_point(point);
                let moved = projection.jittered(offset).project_point(point);
                assert!((moved.truncate() - plain.truncate() - offset).length() < 1e-6);
                assert!((moved.z - plain.z).abs() < 1e-7);
            }
        }

        let m = Mat4::from_trs(
            Vec3::new(1.0, 2.0, 3.0),
            Quat::from_rotation_y(0.4),
            Vec3::new(2.0, 3.0, 4.0),
        );
        let rows = m.to_affine_rows();
        assert_eq!(Mat4::from_affine_rows(&rows), m);
        let p = Vec3::new(0.5, -1.5, 2.5);
        let by_rows = Vec3::new(
            Vec4::from_array(rows[0]).dot(p.extend(1.0)),
            Vec4::from_array(rows[1]).dot(p.extend(1.0)),
            Vec4::from_array(rows[2]).dot(p.extend(1.0)),
        );
        assert!(close(by_rows, m.transform_point(p)));
    }

    #[test]
    fn orthographic_follows_the_engine_clip_conventions() {
        let o = Mat4::orthographic(-4.0, 6.0, -1.0, 3.0, 1.0, 9.0);
        let corner = o.transform(Vec4::new(-4.0, 3.0, -1.0, 1.0));
        assert!((corner.x - 1.0).abs() < 1e-6, "left is clip +x: {corner:?}");
        assert!((corner.y + 1.0).abs() < 1e-6, "top is clip -y: {corner:?}");
        assert!((corner.z - 1.0).abs() < 1e-6, "near is one: {corner:?}");
        assert_eq!(corner.w.to_bits(), 1.0_f32.to_bits());
        let opposite = o.transform(Vec4::new(6.0, -1.0, -9.0, 1.0));
        assert!((opposite.x + 1.0).abs() < 1e-6 && (opposite.y - 1.0).abs() < 1e-6);
        assert!(opposite.z.abs() < 1e-6, "far is zero: {opposite:?}");
        let middle = o.transform(Vec4::new(1.0, 1.0, -5.0, 1.0));
        assert!(middle.x.abs() < 1e-6 && middle.y.abs() < 1e-6 && (middle.z - 0.5).abs() < 1e-6);

        let pixels = Mat4::screen_space(800.0, 600.0);
        assert!(close(
            pixels.transform_point(Vec3::ZERO),
            Vec3::new(-1.0, -1.0, 0.0)
        ));
        assert!(close(
            pixels.transform_point(Vec3::new(800.0, 600.0, 0.5)),
            Vec3::new(1.0, 1.0, 0.5)
        ));
    }

    /// The camera crate's matrices, restated from its definitions: a
    /// basis of (up x forward, forward x right, forward) looking down
    /// its own +Z, and projections that divide by that +Z. The products
    /// here must reproduce them, or two cameras in one engine disagree.
    #[test]
    fn the_projections_reproduce_the_camera_crates_clip_space() {
        let eye = Vec3::new(3.0, 4.0, 5.0);
        let target = Vec3::new(-1.0, 0.5, 2.0);
        let forward = (target - eye).normalize();
        let right = Vec3::Y.cross(forward).normalize();
        let up = forward.cross(right);
        let reference_view = Mat4::from_cols(
            Vec4::new(right.x, up.x, forward.x, 0.0),
            Vec4::new(right.y, up.y, forward.y, 0.0),
            Vec4::new(right.z, up.z, forward.z, 0.0),
            Vec4::new(-right.dot(eye), -up.dot(eye), -forward.dot(eye), 1.0),
        );
        let (fov, aspect, near, far) = (1.1_f32, 1.6_f32, 0.1_f32, 100.0_f32);
        let focal = 1.0 / (fov * 0.5).tan();
        let range = far - near;
        let reference_perspective = Mat4::from_cols(
            Vec4::new(focal / aspect, 0.0, 0.0, 0.0),
            Vec4::new(0.0, -focal, 0.0, 0.0),
            Vec4::new(0.0, 0.0, -near / range, 1.0),
            Vec4::new(0.0, 0.0, (far * near) / range, 0.0),
        );
        let view = Mat4::look_at(eye, target, Vec3::Y);
        assert!(close4(
            Mat4::perspective(fov, aspect, near, far) * view,
            reference_perspective * reference_view,
            1e-5
        ));

        let (half_width, half_height) = (8.0_f32, 6.0_f32);
        let reference_orthographic = Mat4::from_cols(
            Vec4::new(1.0 / half_width, 0.0, 0.0, 0.0),
            Vec4::new(0.0, -1.0 / half_height, 0.0, 0.0),
            Vec4::new(0.0, 0.0, -1.0 / range, 0.0),
            Vec4::new(0.0, 0.0, far / range, 1.0),
        );
        assert!(close4(
            Mat4::orthographic(
                -half_width,
                half_width,
                -half_height,
                half_height,
                near,
                far
            ) * view,
            reference_orthographic * reference_view,
            1e-5
        ));
    }

    #[test]
    fn identity_transforms_are_bit_exact() {
        let v = Vec4::new(1.5, -2.5, 3.5, 1.0);
        let out = Mat4::IDENTITY.transform(v);
        assert_eq!(out.x.to_bits(), v.x.to_bits());
        assert_eq!(out.y.to_bits(), v.y.to_bits());
        assert_eq!(out.z.to_bits(), v.z.to_bits());
        assert_eq!(out.w.to_bits(), v.w.to_bits());
    }

    #[test]
    fn translation_moves_points_but_not_vectors() {
        let m = Mat4::from_translation(Vec3::new(10.0, 20.0, 30.0));
        assert_eq!(m.transform_point(Vec3::ZERO), Vec3::new(10.0, 20.0, 30.0));
        assert_eq!(m.transform_vector(Vec3::X), Vec3::X);
    }

    #[test]
    fn scale_scales() {
        let m = Mat4::from_scale(Vec3::new(2.0, 3.0, 4.0));
        assert_eq!(
            m.transform_point(Vec3::new(1.0, 1.0, 1.0)),
            Vec3::new(2.0, 3.0, 4.0)
        );
    }

    #[test]
    fn matrix_rotation_matches_quaternion_rotation() {
        let q = Quat::from_axis_angle(Vec3::new(0.6, 0.0, 0.8), 1.1);
        let m = Mat4::from_quat(q);
        let v = Vec3::new(1.0, -2.0, 0.5);
        assert!(close(m.transform_vector(v), q.rotate(v)));
    }

    #[test]
    fn multiplication_composes_right_to_left() {
        let scale = Mat4::from_scale(Vec3::splat(2.0));
        let translate = Mat4::from_translation(Vec3::X);
        // translate * scale: scale first, then translate.
        let composed = translate * scale;
        assert_eq!(
            composed.transform_point(Vec3::new(1.0, 0.0, 0.0)),
            Vec3::new(3.0, 0.0, 0.0)
        );
    }

    #[test]
    fn transpose_swaps_rows_and_columns() {
        let m = Mat4::from_translation(Vec3::new(1.0, 2.0, 3.0));
        let t = m.transpose();
        assert_eq!(t.cols[0].w.to_bits(), 1.0f32.to_bits());
        assert_eq!(t.cols[1].w.to_bits(), 2.0f32.to_bits());
        assert_eq!(t.cols[2].w.to_bits(), 3.0f32.to_bits());
        assert_eq!(t.transpose(), m);
    }
}
