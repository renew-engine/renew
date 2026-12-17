//! The crate's own maths: a joint's local transform, and the integer
//! kernels the per-joint loops run on.
//!
//! Model-space matrices are the shared `renew_fixed::Affine3`. The kernels
//! here compute the same products that type's operators do — whole dot
//! products accumulated in 128 bits and rounded once, bit for bit the same
//! result — but inline, in this crate, which is what the per-joint budget
//! needs. Anything that would not fit falls back to the saturating scalar
//! arithmetic, which keeps the saturation counter honest.
//!
//! A rotation matrix is built from its quaternion taken as unit length.
//! The shared constructor divides by the squared length first, so the two
//! can differ in the last place; the crate uses its own form throughout.

use renew_fixed::{Affine3, Digest, Fixed, Mat3, Quat, Transform3, Vec3};

/// Fractional bits of [`Fixed`].
const FRAC: u32 = 16;
/// Half a unit in the last place of a Q32 product.
const HALF: i128 = 1 << (FRAC - 1);
/// Components below this magnitude can be squared and summed in an `i64`.
const SMALL: i64 = 1 << 30;

/// Rounds a Q32 accumulator to Q16, ties away from zero.
#[inline]
fn round_q32(p: i128) -> Option<Fixed> {
    let r = (p + HALF - i128::from(p < 0)) >> FRAC;
    i64::try_from(r).ok().map(Fixed::from_bits)
}

#[inline]
fn wide(a: Fixed, b: Fixed) -> i128 {
    i128::from(a.to_bits()) * i128::from(b.to_bits())
}

/// `a0*b0 + a1*b1 + a2*b2`, rounded once.
#[inline]
pub(crate) fn dot3(a0: Fixed, b0: Fixed, a1: Fixed, b1: Fixed, a2: Fixed, b2: Fixed) -> Fixed {
    let sum = wide(a0, b0)
        .checked_add(wide(a1, b1))
        .and_then(|s| s.checked_add(wide(a2, b2)));
    match sum.and_then(round_q32) {
        Some(v) => v,
        None => a0 * b0 + a1 * b1 + a2 * b2,
    }
}

/// `a + (b - a) * t`, rounded once.
#[inline]
pub(crate) fn lerp(a: Fixed, b: Fixed, t: Fixed) -> Fixed {
    let fast = b
        .to_bits()
        .checked_sub(a.to_bits())
        .and_then(|d| round_q32(i128::from(d) * i128::from(t.to_bits())))
        .and_then(|d| a.checked_add(d));
    match fast {
        Some(v) => v,
        None => a + (b - a) * t,
    }
}

/// Component-wise [`lerp`].
#[inline]
pub(crate) fn lerp3(a: Vec3, b: Vec3, t: Fixed) -> Vec3 {
    Vec3::new(lerp(a.x, b.x, t), lerp(a.y, b.y, t), lerp(a.z, b.z, t))
}

/// Whether every component is small enough for the `i64` quaternion kernels.
#[inline]
fn small4(v: [i64; 4]) -> bool {
    v.iter().all(|c| (-SMALL..SMALL).contains(c))
}

#[inline]
fn bits(q: Quat) -> [i64; 4] {
    [q.x.to_bits(), q.y.to_bits(), q.z.to_bits(), q.w.to_bits()]
}

#[inline]
fn round_i64(p: i64, shift: u32) -> i64 {
    (p + (1i64 << (shift - 1)) - i64::from(p < 0)) >> shift
}

/// Hamilton product `a * b` (applies `b` first).
#[inline]
pub(crate) fn quat_mul(a: Quat, b: Quat) -> Quat {
    let (p, q) = (bits(a), bits(b));
    if !(small4(p) && small4(q)) {
        return a * b;
    }
    let [ax, ay, az, aw] = p;
    let [bx, by, bz, bw] = q;
    Quat::new(
        Fixed::from_bits(round_i64(aw * bx + ax * bw + ay * bz - az * by, FRAC)),
        Fixed::from_bits(round_i64(aw * by - ax * bz + ay * bw + az * bx, FRAC)),
        Fixed::from_bits(round_i64(aw * bz + ax * by - ay * bx + az * bw, FRAC)),
        Fixed::from_bits(round_i64(aw * bw - ax * bx - ay * by - az * bz, FRAC)),
    )
}

/// The inverse rotation of a unit quaternion.
#[inline]
pub(crate) fn quat_conj(q: Quat) -> Quat {
    Quat::new(-q.x, -q.y, -q.z, q.w)
}

/// Four-component dot product.
#[inline]
pub(crate) fn quat_dot(a: Quat, b: Quat) -> Fixed {
    let (p, q) = (bits(a), bits(b));
    if small4(p) && small4(q) {
        Fixed::from_bits(round_i64(
            p[0] * q[0] + p[1] * q[1] + p[2] * q[2] + p[3] * q[3],
            FRAC,
        ))
    } else {
        a.dot(b)
    }
}

/// Normalises raw Q16 components, by Newton iteration on the inverse length
/// when the input is already near unit and by the exact root otherwise.
#[inline]
pub(crate) fn normalize_raw(v: [i64; 4]) -> Quat {
    let exact = || {
        Quat::new(
            Fixed::from_bits(v[0]),
            Fixed::from_bits(v[1]),
            Fixed::from_bits(v[2]),
            Fixed::from_bits(v[3]),
        )
        .normalize()
    };
    if !small4(v) {
        return exact();
    }
    // Squared length in Q32; unit is 1 << 32.
    let len2 = v[0] * v[0] + v[1] * v[1] + v[2] * v[2] + v[3] * v[3];
    if !((1i64 << 30)..=(1i64 << 33)).contains(&len2) {
        return exact();
    }
    if (len2 - (1i64 << 32)).abs() <= 2 {
        return Quat::new(
            Fixed::from_bits(v[0]),
            Fixed::from_bits(v[1]),
            Fixed::from_bits(v[2]),
            Fixed::from_bits(v[3]),
        );
    }
    // y converges on 1/sqrt(s), both in Q30: y <- y * (3 - s*y*y) / 2.
    let s = len2 >> 2;
    let three = 3i64 << 30;
    let mut y = 1i64 << 30;
    for _ in 0..10 {
        let y2 = (y * y) >> 30;
        let next = (y * (three - ((s * y2) >> 30))) >> 31;
        let done = (next - y).abs() <= 1;
        y = next;
        if done {
            break;
        }
    }
    Quat::new(
        Fixed::from_bits(round_i64(v[0] * y, 30)),
        Fixed::from_bits(round_i64(v[1] * y, 30)),
        Fixed::from_bits(round_i64(v[2] * y, 30)),
        Fixed::from_bits(round_i64(v[3] * y, 30)),
    )
}

/// Normalised linear interpolation along the shorter arc.
#[inline]
#[expect(
    clippy::many_single_char_names,
    reason = "components keep their conventional names"
)]
pub(crate) fn nlerp(a: Quat, b: Quat, t: Fixed) -> Quat {
    let (p, q) = (bits(a), bits(b));
    let tb = t.to_bits();
    if !(small4(p) && small4(q) && (-SMALL..SMALL).contains(&tb)) {
        return a.nlerp(b, t);
    }
    let dot = p[0] * q[0] + p[1] * q[1] + p[2] * q[2] + p[3] * q[3];
    nlerp_bits(p, q, tb, dot)
}

/// The body of [`nlerp`] once the components are known to be small and
/// their Q32 dot product is in hand.
#[inline]
fn nlerp_bits(p: [i64; 4], mut q: [i64; 4], tb: i64, dot: i64) -> Quat {
    if dot < 0 {
        q = [-q[0], -q[1], -q[2], -q[3]];
    }
    // Both inputs are below 2^30 in magnitude, so the product stays under 2^61.
    let mix = |i: usize| p[i] + round_i64((q[i] - p[i]) * tb, FRAC);
    normalize_raw([mix(0), mix(1), mix(2), mix(3)])
}

/// How a clip's linear rotation keys interpolate: [`nlerp`] when the keys
/// are within `min_dot` of each other (where its speed error is
/// invisible), a true slerp when they are further apart. One pass over
/// the components decides and interpolates.
#[inline]
#[expect(
    clippy::many_single_char_names,
    reason = "components keep their conventional names"
)]
pub(crate) fn nlerp_or_slerp(a: Quat, b: Quat, t: Fixed, min_dot: Fixed) -> Quat {
    let (p, q) = (bits(a), bits(b));
    let tb = t.to_bits();
    if !(small4(p) && small4(q) && (-SMALL..SMALL).contains(&tb)) {
        return if a.dot(b).abs() >= min_dot {
            a.nlerp(b, t)
        } else {
            a.slerp(b, t)
        };
    }
    let dot = p[0] * q[0] + p[1] * q[1] + p[2] * q[2] + p[3] * q[3];
    if round_i64(dot, FRAC).abs() >= min_dot.to_bits() {
        nlerp_bits(p, q, tb, dot)
    } else {
        a.slerp(b, t)
    }
}

/// Rotates `v` by the unit quaternion `q`.
#[inline]
pub(crate) fn rotate(q: Quat, v: Vec3) -> Vec3 {
    let m = quat_to_mat3(q);
    mat3_apply(&m, v)
}

/// The rotation matrix of a unit quaternion.
#[inline]
#[expect(
    clippy::many_single_char_names,
    reason = "components keep their conventional names"
)]
pub(crate) fn quat_to_mat3(q: Quat) -> Mat3 {
    let b = bits(q);
    if !small4(b) {
        return q.to_mat3();
    }
    let [x, y, z, w] = b;
    let one = 1i64 << FRAC;
    // Products are Q32 and every term is doubled, hence the shift by 15.
    let d = |p: i64| Fixed::from_bits(round_i64(p, FRAC - 1));
    let diag = |p: i64| Fixed::from_bits(one - round_i64(p, FRAC - 1));
    Mat3::from_cols(
        Vec3::new(diag(y * y + z * z), d(x * y + w * z), d(x * z - w * y)),
        Vec3::new(d(x * y - w * z), diag(x * x + z * z), d(y * z + w * x)),
        Vec3::new(d(x * z + w * y), d(y * z - w * x), diag(x * x + y * y)),
    )
}

/// `m * v`.
#[inline]
#[expect(
    clippy::many_single_char_names,
    reason = "components keep their conventional names"
)]
pub(crate) fn mat3_apply(m: &Mat3, v: Vec3) -> Vec3 {
    let [a, b, c] = m.cols;
    Vec3::new(
        dot3(a.x, v.x, b.x, v.y, c.x, v.z),
        dot3(a.y, v.x, b.y, v.y, c.y, v.z),
        dot3(a.z, v.x, b.z, v.y, c.z, v.z),
    )
}

/// `a * b`.
#[inline]
pub(crate) fn mat3_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    Mat3::from_cols(
        mat3_apply(a, b.cols[0]),
        mat3_apply(a, b.cols[1]),
        mat3_apply(a, b.cols[2]),
    )
}

/// Unit scale.
const ONE3: Vec3 = Vec3::new(Fixed::ONE, Fixed::ONE, Fixed::ONE);

/// A joint's local transform: translation, rotation, then per-axis scale.
///
/// A point is scaled first, rotated, then translated — the glTF node
/// convention. Translation is in the parent joint's space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Trs {
    /// Offset from the parent joint, in the parent's space.
    pub translation: Vec3,
    /// Unit rotation relative to the parent.
    pub rotation: Quat,
    /// Per-axis scale, applied before the rotation.
    pub scale: Vec3,
}

impl Default for Trs {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Trs {
    /// No translation, no rotation, unit scale.
    pub const IDENTITY: Self = Self {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: ONE3,
    };

    /// Builds a transform from its three parts.
    #[must_use]
    pub const fn new(translation: Vec3, rotation: Quat, scale: Vec3) -> Self {
        Self {
            translation,
            rotation,
            scale,
        }
    }

    /// A translation with no rotation and unit scale.
    #[must_use]
    pub const fn from_translation(translation: Vec3) -> Self {
        Self {
            translation,
            rotation: Quat::IDENTITY,
            scale: ONE3,
        }
    }

    /// A rotation with no translation and unit scale.
    #[must_use]
    pub const fn from_rotation(rotation: Quat) -> Self {
        Self {
            translation: Vec3::ZERO,
            rotation,
            scale: ONE3,
        }
    }

    /// Converts importer data: translation `[x, y, z]`, rotation
    /// `[x, y, z, w]` (normalised here), scale `[x, y, z]`.
    #[must_use]
    pub fn from_f32(translation: [f32; 3], rotation: [f32; 4], scale: [f32; 3]) -> Self {
        Self {
            translation: Vec3::from_f32(translation),
            rotation: Quat::from_f32(rotation).normalize(),
            scale: Vec3::from_f32(scale),
        }
    }

    /// The same transform as a matrix.
    #[must_use]
    pub fn to_affine(&self) -> Affine3 {
        affine_from_trs(self)
    }

    /// Translation and rotation only; scale is dropped.
    #[must_use]
    pub const fn to_rigid(&self) -> Transform3 {
        Transform3::new(self.translation, self.rotation)
    }

    /// A rigid transform with unit scale.
    #[must_use]
    pub const fn from_rigid(rigid: Transform3) -> Self {
        Self {
            translation: rigid.translation,
            rotation: rigid.rotation,
            scale: ONE3,
        }
    }

    /// `self * child`: the child's transform expressed in this transform's
    /// parent space. Exact for uniform scale; with non-uniform scale under a
    /// rotation the shear a matrix would carry is dropped.
    #[must_use]
    pub fn compose(&self, child: &Trs) -> Trs {
        let scaled = if self.scale == ONE3 {
            child.translation
        } else {
            child.translation.component_mul(self.scale)
        };
        Trs {
            translation: self.translation + rotate(self.rotation, scaled),
            rotation: quat_mul(self.rotation, child.rotation),
            scale: if self.scale == ONE3 && child.scale == ONE3 {
                ONE3
            } else {
                self.scale.component_mul(child.scale)
            },
        }
    }
}

/// The matrix of a local transform.
#[must_use]
#[inline]
pub(crate) fn affine_from_trs(trs: &Trs) -> Affine3 {
    let mut linear = quat_to_mat3(trs.rotation);
    if trs.scale != ONE3 {
        linear.cols[0] *= trs.scale.x;
        linear.cols[1] *= trs.scale.y;
        linear.cols[2] *= trs.scale.z;
    }
    Affine3::new(linear, trs.translation)
}

/// `a * b` (applies `b` first), through the wide kernels: the same value
/// the shared type's own product gives, for the per-joint loops.
#[must_use]
#[inline]
pub(crate) fn affine_mul(a: &Affine3, b: &Affine3) -> Affine3 {
    Affine3::new(
        mat3_mul(&a.linear, &b.linear),
        mat3_apply(&a.linear, b.translation) + a.translation,
    )
}

/// `parent * local`: the hot path of local-to-model conversion. Exactly
/// the product of the parent with [`affine_from_trs`] of the local
/// transform, so a model pose is the same bits whichever way it is built.
#[must_use]
#[inline]
pub(crate) fn affine_mul_trs(parent: &Affine3, local: &Trs) -> Affine3 {
    affine_mul(parent, &affine_from_trs(local))
}

/// The shortest rotation taking `from` to `to`; neither needs to be unit.
/// Identity when either is too short to have a direction.
#[must_use]
pub(crate) fn arc(from: Vec3, to: Vec3) -> Quat {
    match (from.normalize(), to.normalize()) {
        (Some(a), Some(b)) => Quat::from_rotation_arc(a, b),
        _ => Quat::IDENTITY,
    }
}

/// The digest every state in this crate folds into: the shared FNV-1a
/// from `renew_fixed`, under the short method names the crate uses.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fnv(Digest);

impl Fnv {
    pub(crate) const fn new() -> Self {
        Self(Digest::new())
    }

    pub(crate) fn bytes(&mut self, bytes: &[u8]) {
        self.0.write_bytes(bytes);
    }

    pub(crate) fn u64(&mut self, v: u64) {
        self.0.write_u64(v);
    }

    pub(crate) fn u32(&mut self, v: u32) {
        self.0.write_u32(v);
    }

    pub(crate) fn usize(&mut self, v: usize) {
        self.0.write_len(v);
    }

    pub(crate) fn fixed(&mut self, v: Fixed) {
        self.0.write_fixed(v);
    }

    pub(crate) fn vec3(&mut self, v: Vec3) {
        self.0.write_vec3(v);
    }

    pub(crate) fn quat(&mut self, q: Quat) {
        self.0.write_quat(q);
    }

    pub(crate) fn trs(&mut self, t: &Trs) {
        self.vec3(t.translation);
        self.quat(t.rotation);
        self.vec3(t.scale);
    }

    pub(crate) fn str(&mut self, s: &str) {
        self.0.write_str(s);
    }

    pub(crate) fn finish(self) -> u64 {
        self.0.finish()
    }
}

/// `a * b` for rigid transforms: applies `b` first.
#[must_use]
pub(crate) fn rigid_mul(a: Transform3, b: Transform3) -> Transform3 {
    Transform3::new(
        a.translation + rotate(a.rotation, b.translation),
        quat_mul(a.rotation, b.rotation),
    )
}

/// The inverse of a rigid transform.
#[must_use]
pub(crate) fn rigid_inverse(t: Transform3) -> Transform3 {
    let rotation = quat_conj(t.rotation);
    Transform3::new(-rotate(rotation, t.translation), rotation)
}

/// Raw components of a quaternion, for [`normalize_raw`].
#[inline]
pub(crate) fn quat_bits(q: Quat) -> [i64; 4] {
    bits(q)
}
