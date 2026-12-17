//! Small shared helpers: array conversions, robust unit vectors and the
//! vertex-by-vertex mesh builder the generators share.

use renew_math::Vec3;
use renew_mesh::MeshData;

/// A full turn in radians.
pub(crate) const TAU: f32 = core::f32::consts::TAU;

/// The largest coordinate magnitude geometry is built from. Squares and
/// products of numbers this size still fit an `f32`, so lengths, areas
/// and dot products of usable points are always finite.
pub(crate) const REACH: f32 = 1.0e15;

/// Whether every coordinate of `p` is a number no larger than [`REACH`].
pub(crate) fn usable(p: Vec3) -> bool {
    p.x.abs() <= REACH && p.y.abs() <= REACH && p.z.abs() <= REACH
}

/// `x`, or `fallback` when `x` is NaN or infinite.
pub(crate) fn finite_or(x: f32, fallback: f32) -> f32 {
    if x.is_finite() { x } else { fallback }
}

/// The magnitude of a size, radius or length: negative means its
/// absolute value, and a number that is not finite means zero.
pub(crate) fn size(x: f32) -> f32 {
    if x.is_finite() { x.abs() } else { 0.0 }
}

/// `x` limited to `low ..= high`, for any three numbers: NaN gives
/// `low`, and so does a range that is inside out or itself NaN.
pub(crate) fn clamp(x: f32, low: f32, high: f32) -> f32 {
    if x > low {
        if x < high {
            x
        } else if high > low {
            high
        } else {
            low
        }
    } else {
        low
    }
}

/// An array as a vector.
pub(crate) fn v3(a: [f32; 3]) -> Vec3 {
    Vec3::new(a[0], a[1], a[2])
}

/// A vector as an array.
pub(crate) fn arr(v: Vec3) -> [f32; 3] {
    [v.x, v.y, v.z]
}

/// A count as a mesh index.
pub(crate) fn index(n: usize) -> u32 {
    n as u32
}

/// `v` normalised, or `fallback` when it has no direction.
pub(crate) fn unit_or(v: Vec3, fallback: Vec3) -> Vec3 {
    v.try_normalize().unwrap_or(fallback)
}

/// Some unit vector perpendicular to the unit vector `v`.
pub(crate) fn perpendicular(v: Vec3) -> Vec3 {
    let other = if v.x.abs() < 0.57 { Vec3::X } else { Vec3::Y };
    unit_or(v.cross(other), Vec3::Z)
}

/// `up` with its component along the unit `tangent` removed, normalised;
/// an arbitrary perpendicular when the two are parallel.
pub(crate) fn perpendicular_up(tangent: Vec3, up: Vec3) -> Vec3 {
    let flat = up - tangent * up.dot(tangent);
    flat.try_normalize()
        .unwrap_or_else(|| perpendicular(tangent))
}

/// `v` rotated by `angle` radians about the unit `axis` (right-handed).
pub(crate) fn rotate_about(v: Vec3, axis: Vec3, angle: f32) -> Vec3 {
    let (sin, cos) = angle.sin_cos();
    v * cos + axis.cross(v) * sin + axis * (axis.dot(v) * (1.0 - cos))
}

/// The geometric normal of a triangle, scaled by twice its area.
pub(crate) fn triangle_cross(a: Vec3, b: Vec3, c: Vec3) -> Vec3 {
    (b - a).cross(c - a)
}

/// The positions of triangle `t` of an index list.
pub(crate) fn corners(positions: &[[f32; 3]], indices: &[u32], t: usize) -> [Vec3; 3] {
    [
        v3(positions[indices[t * 3] as usize]),
        v3(positions[indices[t * 3 + 1] as usize]),
        v3(positions[indices[t * 3 + 2] as usize]),
    ]
}

/// A deterministic 64-bit generator (`SplitMix64`) for seeded point sets.
pub(crate) struct SplitMix(pub u64);

impl SplitMix {
    /// The next 64 random bits.
    pub(crate) fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A uniform value in `[0, 1)`.
    pub(crate) fn unit(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) * (1.0 / 16_777_216.0)
    }
}

/// Appends vertices and triangles to a mesh that carries positions,
/// normals, tangents and one texture coordinate set.
#[derive(Default)]
pub(crate) struct Builder {
    /// The mesh under construction.
    pub mesh: MeshData,
}

impl Builder {
    /// An empty builder.
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// Adds a vertex and returns its index. `tangent` is the direction of
    /// increasing `u`; it is made perpendicular to `normal` here.
    pub(crate) fn vertex(
        &mut self,
        position: Vec3,
        normal: Vec3,
        tangent: Vec3,
        uv: [f32; 2],
    ) -> u32 {
        let at = index(self.mesh.positions.len());
        let normal = unit_or(normal, Vec3::Y);
        let flat = tangent - normal * tangent.dot(normal);
        let tangent = flat
            .try_normalize()
            .unwrap_or_else(|| perpendicular(normal));
        self.mesh.positions.push(arr(position));
        self.mesh.normals.push(arr(normal));
        self.mesh
            .tangents
            .push([tangent.x, tangent.y, tangent.z, 1.0]);
        self.mesh.uv0.push(uv);
        at
    }

    /// Adds one triangle.
    pub(crate) fn triangle(&mut self, a: u32, b: u32, c: u32) {
        self.mesh.indices.extend_from_slice(&[a, b, c]);
    }

    /// Adds a flat quad from its corners as seen from the front: top
    /// left, top right, bottom right, bottom left. Texture coordinates
    /// span the unit square.
    pub(crate) fn quad_face(&mut self, tl: Vec3, tr: Vec3, br: Vec3, bl: Vec3) {
        let normal = (bl - tl).cross(tr - tl);
        let tangent = tr - tl;
        let a = self.vertex(tl, normal, tangent, [0.0, 0.0]);
        let b = self.vertex(tr, normal, tangent, [1.0, 0.0]);
        let c = self.vertex(br, normal, tangent, [1.0, 1.0]);
        let d = self.vertex(bl, normal, tangent, [0.0, 1.0]);
        self.triangle(a, d, c);
        self.triangle(a, c, b);
    }

    /// The finished mesh.
    pub(crate) fn finish(self) -> MeshData {
        self.mesh
    }
}
