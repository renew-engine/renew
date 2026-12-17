//! Primitive solids and sheets with normals, tangents and texture
//! coordinates.
//!
//! Every shape is centred on the origin unless its documentation says
//! otherwise, and round shapes have `+Y` as their axis. Closed shapes are
//! watertight by position: where a hard edge or a texture seam needs two
//! vertices, both sit at exactly the same place.
//!
//! Any numbers may be passed. A size, radius, height or length means its
//! magnitude (a negative one is not a shape turned inside out), and one
//! that is NaN or infinite counts as zero. Counts (segments, rings,
//! cells, steps) are raised to the fewest that make the shape, lowered to
//! [`MAX_COUNT`] each, and then scaled down together where the mesh
//! would otherwise hold more than [`crate::MAX_VERTICES`] vertices.
//!
//! Sizes that leave a shape without its area or volume give an empty
//! mesh, never a broken one: a zero (or NaN, or too small to measure)
//! size the shape needs, a cone, frustum or pyramid of no height, an
//! arrow of no length, or a torus whose tube is as thick as its ring is
//! wide (a horn or spindle torus, whose surface meets itself).
//!
//! ```
//! use renew_geom::{ops, primitives};
//! use renew_math::{Mat4, Vec3};
//!
//! // A crate on a pillar, as one mesh.
//! let mut prop = primitives::cylinder(0.4, 2.0, 24, true);
//! let crate_box = primitives::rounded_box(Vec3::new(1.0, 1.0, 1.0), 0.08, 3);
//! ops::merge(&mut prop, &crate_box, &Mat4::from_translation(Vec3::new(0.0, 1.5, 0.0)));
//! assert_eq!(prop.validate(), Ok(()));
//!
//! // Two cheaper versions of it for the distance, and a collider.
//! let lods = ops::lod_chain(&prop, &[0.5, 0.2]);
//! assert!(lods[1].triangle_count() < lods[0].triangle_count());
//! let collider = ops::collision_soup(&prop);
//! assert!(collider.positions.len() < prop.vertex_count());
//! ```

use renew_math::{Vec2, Vec3};
use renew_mesh::MeshData;

use crate::MAX_VERTICES;
use crate::triangulate::triangulate;
use crate::util::{Builder, TAU, size, triangle_cross, unit_or, v3};

/// The most segments, rings, cells or steps any one count may ask for;
/// larger requests are lowered to it.
pub const MAX_COUNT: u32 = 4096;

/// Brings counts into range and within the vertex budget: each is first
/// limited to `least[i] ..= MAX_COUNT`, then all are scaled down together
/// until `vertices` of them is no more than [`MAX_VERTICES`].
fn fit<const N: usize>(
    counts: [u32; N],
    least: [u32; N],
    vertices: impl Fn(&[u32; N]) -> u64,
) -> [u32; N] {
    let mut counts = counts;
    for (count, &low) in counts.iter_mut().zip(&least) {
        *count = (*count).clamp(low, MAX_COUNT);
    }
    // Each round takes at least a twentieth off every count that can
    // still shrink, so the loop ends long before its bound.
    for _ in 0..256 {
        let total = vertices(&counts);
        if total <= MAX_VERTICES as u64 {
            break;
        }
        let ratio = (MAX_VERTICES as f64 / total as f64).sqrt().min(0.95);
        for (count, &low) in counts.iter_mut().zip(&least) {
            *count = ((f64::from(*count) * ratio) as u32).max(low);
        }
    }
    counts
}

/// The finished mesh, or an empty one when its sizes left it degenerate:
/// a triangle without area means a size the shape needed was zero (or
/// too small to measure), and such a mesh is neither the surface nor the
/// solid that was asked for.
fn whole(b: Builder) -> MeshData {
    let mesh = b.finish();
    let flat = mesh.indices.as_chunks::<3>().0.iter().any(|tri| {
        let [a, b, c] = tri.map(|i| v3(mesh.positions[i as usize]));
        triangle_cross(a, b, c) == Vec3::ZERO
    });
    if flat { MeshData::default() } else { mesh }
}

fn size2(v: Vec2) -> Vec2 {
    Vec2::new(size(v.x), size(v.y))
}

fn size3(v: Vec3) -> Vec3 {
    Vec3::new(size(v.x), size(v.y), size(v.z))
}

/// One ring of a surface of revolution about `+Y`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Row {
    /// Distance from the axis; zero makes the row a pole.
    pub radius: f32,
    /// Height of the ring.
    pub y: f32,
    /// The surface normal in the (radial, vertical) plane.
    pub normal: Vec2,
    /// The texture `v` of the ring.
    pub v: f32,
}

/// Revolves `rows` (ordered from `v = 0` to `v = 1`, which is top to
/// bottom for a surface facing away from the axis) through `angle`
/// radians about `+Y`. `inward` builds the surface facing the axis.
pub(crate) fn revolve(b: &mut Builder, rows: &[Row], segments: u32, angle: f32, inward: bool) {
    let segments = segments.clamp(3, MAX_COUNT);
    let full = (angle.abs() - TAU).abs() < 1e-5;
    let columns = segments + 1;
    // Where each row's vertices start. A pole row has one vertex per
    // triangle that meets at the pole and none left over.
    let mut starts = Vec::with_capacity(rows.len());
    for row in rows {
        starts.push(b.mesh.positions.len() as u32);
        let pole = row.radius <= 0.0;
        for i in 0..if pole { segments } else { columns } {
            // The seam column of a full turn reuses the first column's
            // angle so both sit at exactly the same position.
            let k = if full && i == segments { 0 } else { i };
            let shift = if pole { 0.5 } else { 0.0 };
            let phi = angle * ((k as f32 + shift) / segments as f32);
            let (s, c) = phi.sin_cos();
            let u = (i as f32 + shift) / segments as f32;
            let position = Vec3::new(row.radius * s, row.y, row.radius * c);
            let normal = Vec3::new(row.normal.x * s, row.normal.y, row.normal.x * c);
            let around = Vec3::new(c, 0.0, -s);
            if inward {
                b.vertex(position, normal, -around, [1.0 - u, row.v]);
            } else {
                b.vertex(position, normal, around, [u, row.v]);
            }
        }
    }
    for j in 0..rows.len().saturating_sub(1) {
        let top_pole = rows[j].radius <= 0.0;
        let bottom_pole = rows[j + 1].radius <= 0.0;
        if top_pole && bottom_pole {
            continue;
        }
        for i in 0..segments {
            let a = starts[j] + i;
            let d = starts[j + 1] + i;
            let mut emit = |x: u32, y: u32, z: u32| {
                if inward {
                    b.triangle(x, z, y);
                } else {
                    b.triangle(x, y, z);
                }
            };
            if bottom_pole {
                emit(a, d, a + 1);
            } else if top_pole {
                emit(a, d, d + 1);
            } else {
                emit(a, d, d + 1);
                emit(a, d + 1, a + 1);
            }
        }
    }
}

/// A flat ring (or a disc when `inner` is zero) in the plane `y`, facing
/// up or down, with texture coordinates projected from above.
pub(crate) fn cap(b: &mut Builder, inner: f32, outer: f32, y: f32, up: bool, segments: u32) {
    let segments = segments.clamp(3, MAX_COUNT);
    let normal = if up { Vec3::Y } else { -Vec3::Y };
    let scale = if outer > 0.0 { 0.5 / outer } else { 0.0 };
    let ring = |b: &mut Builder, radius: f32| -> u32 {
        let first = b.mesh.positions.len() as u32;
        for i in 0..segments {
            let phi = TAU * (i as f32 / segments as f32);
            let (s, c) = phi.sin_cos();
            let (x, z) = (radius * s, radius * c);
            let v = if up { 0.5 + z * scale } else { 0.5 - z * scale };
            b.vertex(Vec3::new(x, y, z), normal, Vec3::X, [0.5 + x * scale, v]);
        }
        first
    };
    let emit = |b: &mut Builder, x: u32, y: u32, z: u32| {
        if up {
            b.triangle(x, y, z);
        } else {
            b.triangle(x, z, y);
        }
    };
    let rim = ring(b, outer);
    if inner > 0.0 {
        let hole = ring(b, inner);
        for i in 0..segments {
            let n = (i + 1) % segments;
            emit(b, hole + i, rim + i, rim + n);
            emit(b, hole + i, rim + n, hole + n);
        }
    } else {
        let centre = b.vertex(Vec3::new(0.0, y, 0.0), normal, Vec3::X, [0.5, 0.5]);
        for i in 0..segments {
            emit(b, centre, rim + i, rim + (i + 1) % segments);
        }
    }
}

/// The six faces of an axis-aligned box as (axis, sign) triples for the
/// texture `u` direction, the texture `v` direction and the normal.
const FACES: [[(usize, f32); 3]; 6] = [
    [(0, 1.0), (1, -1.0), (2, 1.0)],
    [(0, -1.0), (1, -1.0), (2, -1.0)],
    [(2, -1.0), (1, -1.0), (0, 1.0)],
    [(2, 1.0), (1, -1.0), (0, -1.0)],
    [(0, 1.0), (2, 1.0), (1, 1.0)],
    [(0, 1.0), (2, -1.0), (1, -1.0)],
];

fn axis_vector(axis: usize, sign: f32) -> Vec3 {
    let mut a = [0.0; 3];
    a[axis] = sign;
    Vec3::new(a[0], a[1], a[2])
}

/// A box with hard edges: four vertices per face.
#[must_use]
pub fn cuboid(size: Vec3) -> MeshData {
    cuboid_subdivided(size, [1, 1, 1])
}

/// A box whose faces are grids of `segments` cells along `x`, `y` and `z`.
#[must_use]
pub fn cuboid_subdivided(size: Vec3, segments: [u32; 3]) -> MeshData {
    let size = size3(size);
    let half = [size.x * 0.5, size.y * 0.5, size.z * 0.5];
    let full = [size.x, size.y, size.z];
    let n = fit(segments, [1; 3], |n| {
        let [a, b, c] = n.map(|k| u64::from(k) + 1);
        2 * (a * b + b * c + a * c)
    });
    // Coordinates are always measured from the negative side, so two
    // faces that share an edge compute identical positions along it.
    let coord = |axis: usize, k: u32| -half[axis] + full[axis] * (k as f32 / n[axis] as f32);
    let mut b = Builder::new();
    for [(ua, us), (va, vs), (wa, ws)] in FACES {
        let (nu, nv) = (n[ua], n[va]);
        let normal = axis_vector(wa, ws);
        let tangent = axis_vector(ua, us);
        let base = b.mesh.positions.len() as u32;
        for j in 0..=nv {
            for i in 0..=nu {
                let mut p = [0.0; 3];
                p[ua] = coord(ua, if us > 0.0 { i } else { nu - i });
                p[va] = coord(va, if vs > 0.0 { j } else { nv - j });
                p[wa] = ws * half[wa];
                b.vertex(
                    Vec3::new(p[0], p[1], p[2]),
                    normal,
                    tangent,
                    [i as f32 / nu as f32, j as f32 / nv as f32],
                );
            }
        }
        grid_indices(&mut b, base, nu, nv);
    }
    whole(b)
}

/// Triangles for a `(nu + 1) × (nv + 1)` vertex grid laid out row by row
/// with `u` running right and `v` running down as seen from the front.
fn grid_indices(b: &mut Builder, base: u32, nu: u32, nv: u32) {
    for j in 0..nv {
        for i in 0..nu {
            let a = base + j * (nu + 1) + i;
            let d = a + nu + 1;
            b.triangle(a, d, d + 1);
            b.triangle(a, d + 1, a + 1);
        }
    }
}

/// A box with rounded edges and corners, smooth all over. `radius` is
/// limited to the smallest half extent; `segments` is the number of
/// steps across each quarter-round.
#[must_use]
pub fn rounded_box(size: Vec3, radius: f32, segments: u32) -> MeshData {
    let size = size3(size);
    let half = [size.x * 0.5, size.y * 0.5, size.z * 0.5];
    let radius = crate::util::size(radius)
        .min(half[0])
        .min(half[1])
        .min(half[2]);
    if !(radius > 0.0) {
        return cuboid(size);
    }
    let [n] = fit([segments], [1], |n| {
        let across = 2 * u64::from(n[0]) + 2;
        6 * across * across
    });
    let pick = |sign: f32, i: u32, last: u32| (if sign > 0.0 { i } else { last - i }) as usize;
    // Per axis, the samples across a face from the negative side to the
    // positive: the slope of the direction used on the round part, and
    // the centre of the round it belongs to.
    let samples = |axis: usize| -> Vec<(f32, f32)> {
        let inner = half[axis] - radius;
        let mut list = Vec::with_capacity(2 * n as usize + 2);
        for k in 0..=n {
            let slope = if k == 0 {
                -1.0
            } else if k == n {
                0.0
            } else {
                (-core::f32::consts::FRAC_PI_4 * (1.0 - k as f32 / n as f32)).tan()
            };
            list.push((slope, -inner));
        }
        for k in 0..=n {
            if k == 0 && inner <= 1e-7 {
                continue;
            }
            let slope = if k == 0 {
                0.0
            } else if k == n {
                1.0
            } else {
                (core::f32::consts::FRAC_PI_4 * (k as f32 / n as f32)).tan()
            };
            list.push((slope, inner));
        }
        list
    };
    let lists = [samples(0), samples(1), samples(2)];
    let mut b = Builder::new();
    for [(ua, us), (va, vs), (wa, ws)] in FACES {
        let (lu, lv) = (&lists[ua], &lists[va]);
        let (nu, nv) = (lu.len() as u32 - 1, lv.len() as u32 - 1);
        let tangent = axis_vector(ua, us);
        let base = b.mesh.positions.len() as u32;
        for j in 0..=nv {
            let (sv, ov) = lv[pick(vs, j, nv)];
            for i in 0..=nu {
                let (su, ou) = lu[pick(us, i, nu)];
                let mut dir = [0.0; 3];
                let mut centre = [0.0; 3];
                dir[ua] = su;
                dir[va] = sv;
                dir[wa] = ws;
                centre[ua] = ou;
                centre[va] = ov;
                centre[wa] = ws * (half[wa] - radius);
                let normal = unit_or(Vec3::new(dir[0], dir[1], dir[2]), axis_vector(wa, ws));
                let p = Vec3::new(centre[0], centre[1], centre[2]) + normal * radius;
                let pa = [p.x, p.y, p.z];
                // A positive radius is no larger than any half-extent, so
                // none of them is zero here.
                let span = |axis: usize, sign: f32| 0.5 + sign * pa[axis] / (2.0 * half[axis]);
                b.vertex(p, normal, tangent, [span(ua, us), span(va, vs)]);
            }
        }
        grid_indices(&mut b, base, nu, nv);
    }
    whole(b)
}

/// An upright rectangle in the `XY` plane facing `+Z`: a signboard, a
/// card, a billboard's quad. `u` runs along `+X` and `v` down along
/// `-Y`.
#[must_use]
pub fn quad(size: Vec2) -> MeshData {
    let size = size2(size);
    let (hx, hy) = (size.x * 0.5, size.y * 0.5);
    let mut b = Builder::new();
    b.quad_face(
        Vec3::new(-hx, hy, 0.0),
        Vec3::new(hx, hy, 0.0),
        Vec3::new(hx, -hy, 0.0),
        Vec3::new(-hx, -hy, 0.0),
    );
    whole(b)
}

/// A rectangle in the `XZ` plane facing `+Y`; `size` is its extent along
/// `x` and `z`.
#[must_use]
pub fn plane(size: Vec2) -> MeshData {
    grid(size, 1, 1)
}

/// A rectangle in the `XZ` plane facing `+Y`, divided into
/// `cells_x × cells_z` quads. `u` runs along `+X` and `v` along `+Z`.
#[must_use]
pub fn grid(size: Vec2, cells_x: u32, cells_z: u32) -> MeshData {
    let size = size2(size);
    let [nx, nz] = fit([cells_x, cells_z], [1, 1], |n| {
        (u64::from(n[0]) + 1) * (u64::from(n[1]) + 1)
    });
    let mut b = Builder::new();
    for j in 0..=nz {
        let v = j as f32 / nz as f32;
        for i in 0..=nx {
            let u = i as f32 / nx as f32;
            b.vertex(
                Vec3::new((u - 0.5) * size.x, 0.0, (v - 0.5) * size.y),
                Vec3::Y,
                Vec3::X,
                [u, v],
            );
        }
    }
    grid_indices(&mut b, 0, nx, nz);
    whole(b)
}

/// A sphere of latitude rings and longitude segments. `u` wraps once
/// around the equator, from `0` at `+Z` increasing toward `+X`, and `v`
/// runs from the north pole to the south.
#[must_use]
pub fn uv_sphere(radius: f32, segments: u32, rings: u32) -> MeshData {
    let radius = size(radius);
    let [segments, rings] = fit([segments, rings], [3, 2], |n| {
        (u64::from(n[0]) + 1) * (u64::from(n[1]) + 1)
    });
    let mut rows = Vec::with_capacity(rings as usize + 1);
    for j in 0..=rings {
        let v = j as f32 / rings as f32;
        let (s, c) = (core::f32::consts::PI * v).sin_cos();
        let pole = j == 0 || j == rings;
        rows.push(Row {
            radius: if pole { 0.0 } else { radius * s },
            y: radius * c,
            normal: Vec2::new(if pole { 0.0 } else { s }, c),
            v,
        });
    }
    let mut b = Builder::new();
    revolve(&mut b, &rows, segments, TAU, false);
    whole(b)
}

/// A sphere made by subdividing an icosahedron `subdivisions` times
/// (each step quadruples the 20 faces; the count is capped at 7). Its
/// triangles are nearly uniform in size. Texture coordinates are the
/// same longitude/latitude mapping [`uv_sphere`] uses, with vertices
/// doubled along the seam.
#[must_use]
pub fn icosphere(radius: f32, subdivisions: u32) -> MeshData {
    use std::collections::HashMap;
    let radius = size(radius);
    let t = f32::midpoint(1.0, 5.0_f32.sqrt());
    let mut points: Vec<Vec3> = [
        (-1.0, t, 0.0),
        (1.0, t, 0.0),
        (-1.0, -t, 0.0),
        (1.0, -t, 0.0),
        (0.0, -1.0, t),
        (0.0, 1.0, t),
        (0.0, -1.0, -t),
        (0.0, 1.0, -t),
        (t, 0.0, -1.0),
        (t, 0.0, 1.0),
        (-t, 0.0, -1.0),
        (-t, 0.0, 1.0),
    ]
    .iter()
    .map(|&(x, y, z)| unit_or(Vec3::new(x, y, z), Vec3::Y))
    .collect();
    let mut faces: Vec<[u32; 3]> = vec![
        [0, 11, 5],
        [0, 5, 1],
        [0, 1, 7],
        [0, 7, 10],
        [0, 10, 11],
        [1, 5, 9],
        [5, 11, 4],
        [11, 10, 2],
        [10, 7, 6],
        [7, 1, 8],
        [3, 9, 4],
        [3, 4, 2],
        [3, 2, 6],
        [3, 6, 8],
        [3, 8, 9],
        [4, 9, 5],
        [2, 4, 11],
        [6, 2, 10],
        [8, 6, 7],
        [9, 8, 1],
    ];
    for _ in 0..subdivisions.min(7) {
        let mut midpoints: HashMap<(u32, u32), u32> = HashMap::new();
        let mut next = Vec::with_capacity(faces.len() * 4);
        for [a, b, c] in faces {
            let mut mid = |x: u32, y: u32| -> u32 {
                let key = (x.min(y), x.max(y));
                *midpoints.entry(key).or_insert_with(|| {
                    let p = unit_or(points[x as usize] + points[y as usize], Vec3::Y);
                    points.push(p);
                    points.len() as u32 - 1
                })
            };
            let (ab, bc, ca) = (mid(a, b), mid(b, c), mid(c, a));
            next.extend_from_slice(&[[a, ab, ca], [b, bc, ab], [c, ca, bc], [ab, bc, ca]]);
        }
        faces = next;
    }
    // Longitude wraps, so a corner's `u` depends on the triangle it is
    // seen from: corners are emitted per triangle and shared again
    // wherever position and `u` agree.
    let mut b = Builder::new();
    let mut emitted: HashMap<(u32, i32), u32> = HashMap::new();
    for face in faces {
        let p = [
            points[face[0] as usize],
            points[face[1] as usize],
            points[face[2] as usize],
        ];
        let polar = |q: Vec3| q.x * q.x + q.z * q.z < 1e-10;
        let mut u = [0.0_f32; 3];
        for k in 0..3 {
            u[k] = p[k].x.atan2(p[k].z) / TAU;
            if u[k] < 0.0 {
                u[k] += 1.0;
            }
        }
        let (mut low, mut high) = (f32::MAX, f32::MIN);
        for k in 0..3 {
            if !polar(p[k]) {
                low = low.min(u[k]);
                high = high.max(u[k]);
            }
        }
        if high - low > 0.5 {
            for value in &mut u {
                if *value < 0.5 {
                    *value += 1.0;
                }
            }
        }
        for k in 0..3 {
            if polar(p[k]) {
                u[k] = f32::midpoint(u[(k + 1) % 3], u[(k + 2) % 3]);
            }
        }
        let mut corner = [0_u32; 3];
        for k in 0..3 {
            let key = (face[k], (u[k] * 65536.0).round() as i32);
            corner[k] = *emitted.entry(key).or_insert_with(|| {
                let (s, c) = (u[k] * TAU).sin_cos();
                let v = p[k].y.clamp(-1.0, 1.0).acos() / core::f32::consts::PI;
                b.vertex(p[k] * radius, p[k], Vec3::new(c, 0.0, -s), [u[k], v])
            });
        }
        b.triangle(corner[0], corner[1], corner[2]);
    }
    whole(b)
}

/// A cylinder of `height` along `+Y`, with or without its end discs.
#[must_use]
pub fn cylinder(radius: f32, height: f32, segments: u32, caps: bool) -> MeshData {
    frustum(radius, radius, height, segments, 1, caps)
}

/// A cone with its base at `-height / 2` and its apex at `+height / 2`.
#[must_use]
pub fn cone(radius: f32, height: f32, segments: u32, cap: bool) -> MeshData {
    frustum(radius, 0.0, height, segments, 1, cap)
}

/// A truncated cone: `bottom_radius` at `-height / 2`, `top_radius` at
/// `+height / 2` (either may be zero), its side split into
/// `height_segments` bands. `caps` adds the end discs.
#[must_use]
pub fn frustum(
    bottom_radius: f32,
    top_radius: f32,
    height: f32,
    segments: u32,
    height_segments: u32,
    caps: bool,
) -> MeshData {
    let mut b = Builder::new();
    let (bottom, top, height) = (size(bottom_radius), size(top_radius), size(height));
    if !(height > 0.0) {
        // Flat: a ring or disc lying on itself, not a solid.
        return MeshData::default();
    }
    let [segments, height_segments] = fit([segments, height_segments], [3, 1], |n| {
        (u64::from(n[0]) + 1) * (u64::from(n[1]) + 3)
    });
    side(
        &mut b,
        top,
        height * 0.5,
        bottom,
        -height * 0.5,
        segments,
        height_segments,
    );
    if caps {
        if top > 0.0 {
            cap(&mut b, 0.0, top, height * 0.5, true, segments);
        }
        if bottom > 0.0 {
            cap(&mut b, 0.0, bottom, -height * 0.5, false, segments);
        }
    }
    whole(b)
}

/// The outward-facing side of a cone section from an upper ring to a
/// lower one.
fn side(
    b: &mut Builder,
    top_radius: f32,
    top_y: f32,
    bottom_radius: f32,
    bottom_y: f32,
    segments: u32,
    bands: u32,
) {
    let bands = bands.clamp(1, MAX_COUNT);
    let slope = Vec2::new(top_y - bottom_y, bottom_radius - top_radius);
    let length = slope.length();
    let normal = if length > 0.0 {
        slope / length
    } else {
        Vec2::new(1.0, 0.0)
    };
    let rows: Vec<Row> = (0..=bands)
        .map(|j| {
            let v = j as f32 / bands as f32;
            let radius = if j == 0 {
                top_radius
            } else if j == bands {
                bottom_radius
            } else {
                top_radius + (bottom_radius - top_radius) * v
            };
            Row {
                radius,
                y: top_y + (bottom_y - top_y) * v,
                normal,
                v,
            }
        })
        .collect();
    revolve(b, &rows, segments, TAU, false);
}

/// A capsule along `+Y`: a cylinder of `cylinder_height` closed by two
/// hemispheres of `radius`, each with `rings` latitude bands. Its total
/// height is `cylinder_height + 2 * radius`.
#[must_use]
pub fn capsule(radius: f32, cylinder_height: f32, segments: u32, rings: u32) -> MeshData {
    let radius = size(radius);
    let [segments, rings] = fit([segments, rings], [3, 1], |n| {
        (u64::from(n[0]) + 1) * (2 * u64::from(n[1]) + 2)
    });
    let straight = size(cylinder_height);
    let half = straight * 0.5;
    let quarter = core::f32::consts::FRAC_PI_2 * radius;
    let total = 2.0 * quarter + straight;
    let mut rows = Vec::with_capacity(2 * rings as usize + 2);
    for j in 0..=rings {
        let f = j as f32 / rings as f32;
        let (s, c) = (core::f32::consts::FRAC_PI_2 * f).sin_cos();
        rows.push(Row {
            radius: if j == 0 {
                0.0
            } else if j == rings {
                radius
            } else {
                radius * s
            },
            y: half + if j == rings { 0.0 } else { radius * c },
            normal: if j == rings {
                Vec2::new(1.0, 0.0)
            } else {
                Vec2::new(s, c)
            },
            v: if total > 0.0 {
                quarter * f / total
            } else {
                0.0
            },
        });
    }
    for j in 0..=rings {
        if j == 0 && straight <= 0.0 {
            continue;
        }
        let f = j as f32 / rings as f32;
        let (s, c) = (core::f32::consts::FRAC_PI_2 * f).sin_cos();
        // The lower hemisphere runs from the equator (radius, 0) down.
        rows.push(Row {
            radius: if j == rings {
                0.0
            } else if j == 0 {
                radius
            } else {
                radius * c
            },
            y: -half - if j == 0 { 0.0 } else { radius * s },
            normal: if j == 0 {
                Vec2::new(1.0, 0.0)
            } else {
                Vec2::new(c, -s)
            },
            v: if total > 0.0 {
                (quarter + straight + quarter * f) / total
            } else {
                1.0
            },
        });
    }
    let mut b = Builder::new();
    revolve(&mut b, &rows, segments, TAU, false);
    whole(b)
}

/// A torus around `+Y`: `major_radius` from the centre to the middle of
/// the tube, `minor_radius` the tube's own. `u` runs around the ring and
/// `v` around the tube, starting on the outer equator and going down.
#[must_use]
pub fn torus(
    major_radius: f32,
    minor_radius: f32,
    major_segments: u32,
    minor_segments: u32,
) -> MeshData {
    let (major_radius, minor_radius) = (size(major_radius), size(minor_radius));
    if !(minor_radius < major_radius) {
        // A horn or spindle torus: the tube reaches the axis and the
        // surface runs through itself.
        return MeshData::default();
    }
    let [nu, nv] = fit([major_segments, minor_segments], [3, 3], |n| {
        (u64::from(n[0]) + 1) * (u64::from(n[1]) + 1)
    });
    let mut b = Builder::new();
    for j in 0..=nv {
        let v = j as f32 / nv as f32;
        let (ps, pc) = (TAU * ((j % nv) as f32 / nv as f32)).sin_cos();
        for i in 0..=nu {
            let u = i as f32 / nu as f32;
            let (s, c) = (TAU * ((i % nu) as f32 / nu as f32)).sin_cos();
            let out = Vec3::new(s, 0.0, c);
            let normal = out * pc - Vec3::Y * ps;
            b.vertex(
                out * major_radius + normal * minor_radius,
                normal,
                Vec3::new(c, 0.0, -s),
                [u, v],
            );
        }
    }
    grid_indices(&mut b, 0, nu, nv);
    whole(b)
}

/// A dome: the upper half of a sphere standing on the `XZ` plane, its
/// pole at `+radius`, with `rings` latitude bands. `cap_base` closes
/// the underside with a disc.
#[must_use]
pub fn hemisphere(radius: f32, segments: u32, rings: u32, cap_base: bool) -> MeshData {
    let radius = size(radius);
    let [segments, rings] = fit([segments, rings], [3, 1], |n| {
        (u64::from(n[0]) + 1) * (u64::from(n[1]) + 2)
    });
    let rows: Vec<Row> = (0..=rings)
        .map(|j| {
            let v = j as f32 / rings as f32;
            let (s, c) = (core::f32::consts::FRAC_PI_2 * v).sin_cos();
            Row {
                radius: if j == 0 {
                    0.0
                } else if j == rings {
                    radius
                } else {
                    radius * s
                },
                y: if j == rings { 0.0 } else { radius * c },
                normal: if j == 0 {
                    Vec2::new(0.0, 1.0)
                } else {
                    Vec2::new(s, c)
                },
                v,
            }
        })
        .collect();
    let mut b = Builder::new();
    revolve(&mut b, &rows, segments, TAU, false);
    if cap_base {
        cap(&mut b, 0.0, radius, 0.0, false, segments);
    }
    whole(b)
}

/// A right prism over a regular polygon of `sides` sides inscribed in a
/// circle of `radius`, with flat faces and hard edges: a hexagonal
/// column, a triangular bar.
#[must_use]
pub fn prism(sides: u32, radius: f32, height: f32) -> MeshData {
    let sides = sides.clamp(3, MAX_COUNT);
    let (radius, height) = (size(radius), size(height));
    let half = height * 0.5;
    let corner = |i: u32, y: f32| {
        let (s, c) = (TAU * ((i % sides) as f32 / sides as f32)).sin_cos();
        Vec3::new(radius * s, y, radius * c)
    };
    let mut b = Builder::new();
    for i in 0..sides {
        b.quad_face(
            corner(i, half),
            corner(i + 1, half),
            corner(i + 1, -half),
            corner(i, -half),
        );
    }
    cap(&mut b, 0.0, radius, half, true, sides);
    cap(&mut b, 0.0, radius, -half, false, sides);
    whole(b)
}

/// A pyramid over a rectangular base of `base` (its extent along `x`
/// and `z`), `height` tall: the base at `-height / 2`, the apex above
/// its centre at `+height / 2`. Flat faces, hard edges.
#[must_use]
pub fn pyramid(base: Vec2, height: f32) -> MeshData {
    let (base, height) = (size2(base), size(height));
    if !(height > 0.0) {
        return MeshData::default();
    }
    let (hx, hz, half) = (base.x * 0.5, base.y * 0.5, height * 0.5);
    let apex = Vec3::new(0.0, half, 0.0);
    // The base's corners, counter-clockwise seen from above.
    let ring = [
        Vec3::new(-hx, -half, hz),
        Vec3::new(hx, -half, hz),
        Vec3::new(hx, -half, -hz),
        Vec3::new(-hx, -half, -hz),
    ];
    let mut b = Builder::new();
    for i in 0..4 {
        let (left, right) = (ring[i], ring[(i + 1) % 4]);
        let normal = (right - left).cross(apex - left);
        let tangent = right - left;
        let v0 = b.vertex(left, normal, tangent, [0.0, 1.0]);
        let v1 = b.vertex(right, normal, tangent, [1.0, 1.0]);
        let v2 = b.vertex(apex, normal, tangent, [0.5, 0.0]);
        b.triangle(v0, v1, v2);
    }
    b.quad_face(ring[0], ring[1], ring[2], ring[3]);
    whole(b)
}

/// A disc in the `XZ` plane facing `+Y`.
#[must_use]
pub fn disc(radius: f32, segments: u32) -> MeshData {
    let mut b = Builder::new();
    cap(&mut b, 0.0, size(radius), 0.0, true, segments);
    whole(b)
}

/// A flat ring in the `XZ` plane facing `+Y`.
#[must_use]
pub fn annulus(inner_radius: f32, outer_radius: f32, segments: u32) -> MeshData {
    // Whichever radius is larger is the outer one.
    let (a, c) = (size(inner_radius), size(outer_radius));
    let mut b = Builder::new();
    cap(&mut b, a.min(c), a.max(c), 0.0, true, segments);
    whole(b)
}

/// A ramp filling the box `size`: its slope climbs from the bottom edge
/// at `-Z` to the top edge at `+Z`.
#[must_use]
pub fn wedge(size: Vec3) -> MeshData {
    let size = size3(size);
    let (hx, hy, hz) = (size.x * 0.5, size.y * 0.5, size.z * 0.5);
    let p = Vec3::new;
    let mut b = Builder::new();
    // Bottom, back and slope.
    b.quad_face(
        p(-hx, -hy, hz),
        p(hx, -hy, hz),
        p(hx, -hy, -hz),
        p(-hx, -hy, -hz),
    );
    b.quad_face(
        p(-hx, hy, hz),
        p(hx, hy, hz),
        p(hx, -hy, hz),
        p(-hx, -hy, hz),
    );
    b.quad_face(
        p(hx, hy, hz),
        p(-hx, hy, hz),
        p(-hx, -hy, -hz),
        p(hx, -hy, -hz),
    );
    // The two triangular sides.
    for sign in [1.0_f32, -1.0] {
        let x = sign * hx;
        let normal = Vec3::new(sign, 0.0, 0.0);
        let tangent = Vec3::new(0.0, 0.0, -sign);
        let low_front = b.vertex(
            p(x, -hy, -hz),
            normal,
            tangent,
            [if sign > 0.0 { 1.0 } else { 0.0 }, 1.0],
        );
        let low_back = b.vertex(
            p(x, -hy, hz),
            normal,
            tangent,
            [if sign > 0.0 { 0.0 } else { 1.0 }, 1.0],
        );
        let high_back = b.vertex(
            p(x, hy, hz),
            normal,
            tangent,
            [if sign > 0.0 { 0.0 } else { 1.0 }, 0.0],
        );
        if sign > 0.0 {
            b.triangle(low_front, high_back, low_back);
        } else {
            b.triangle(low_front, low_back, high_back);
        }
    }
    whole(b)
}

/// A closed flight of `steps` stairs filling the box `size`, climbing
/// toward `+Z`.
#[must_use]
pub fn stairs(size: Vec3, steps: u32) -> MeshData {
    let size = size3(size);
    let n = steps.clamp(1, MAX_COUNT);
    let (hx, hy, hz) = (size.x * 0.5, size.y * 0.5, size.z * 0.5);
    let z_at = |k: u32| {
        if k == n {
            hz
        } else {
            -hz + size.z * (k as f32 / n as f32)
        }
    };
    let y_at = |k: u32| {
        if k == n {
            hy
        } else {
            -hy + size.y * (k as f32 / n as f32)
        }
    };
    let p = Vec3::new;
    let mut b = Builder::new();
    for k in 0..n {
        let (z0, z1, y0, y1) = (z_at(k), z_at(k + 1), y_at(k), y_at(k + 1));
        // Riser, facing -Z, then the tread above it.
        b.quad_face(p(hx, y1, z0), p(-hx, y1, z0), p(-hx, y0, z0), p(hx, y0, z0));
        b.quad_face(p(-hx, y1, z0), p(hx, y1, z0), p(hx, y1, z1), p(-hx, y1, z1));
    }
    b.quad_face(
        p(-hx, hy, hz),
        p(hx, hy, hz),
        p(hx, -hy, hz),
        p(-hx, -hy, hz),
    );
    b.quad_face(
        p(-hx, -hy, hz),
        p(hx, -hy, hz),
        p(hx, -hy, -hz),
        p(-hx, -hy, -hz),
    );
    // The stepped side outline in (z, y), counter-clockwise seen from -X.
    let mut outline = vec![Vec2::new(-hz, -hy), Vec2::new(hz, -hy), Vec2::new(hz, hy)];
    for k in (0..n).rev() {
        outline.push(Vec2::new(z_at(k), y_at(k + 1)));
        if k > 0 {
            outline.push(Vec2::new(z_at(k), y_at(k)));
        }
    }
    let side = triangulate(&outline, &[]);
    for sign in [-1.0_f32, 1.0] {
        let base = b.mesh.positions.len() as u32;
        let normal = Vec3::new(sign, 0.0, 0.0);
        let tangent = Vec3::new(0.0, 0.0, -sign);
        for q in &side.points {
            let across = if size.z > 0.0 {
                (q.x + hz) / size.z
            } else {
                0.0
            };
            let down = if size.y > 0.0 {
                (hy - q.y) / size.y
            } else {
                0.0
            };
            let u = if sign < 0.0 { across } else { 1.0 - across };
            b.vertex(p(sign * hx, q.y, q.x), normal, tangent, [u, down]);
        }
        for tri in side.indices.as_chunks::<3>().0 {
            if sign < 0.0 {
                b.triangle(base + tri[0], base + tri[1], base + tri[2]);
            } else {
                b.triangle(base + tri[0], base + tri[2], base + tri[1]);
            }
        }
    }
    whole(b)
}

/// A hollow cylinder along `+Y`: outer and inner walls joined by flat
/// rings at both ends.
#[must_use]
pub fn tube(outer_radius: f32, inner_radius: f32, height: f32, segments: u32) -> MeshData {
    let half = size(height) * 0.5;
    // Whichever radius is larger is the outer one.
    let (a, c) = (size(inner_radius), size(outer_radius));
    let (inner, outer_radius) = (a.min(c), a.max(c));
    let mut b = Builder::new();
    side(&mut b, outer_radius, half, outer_radius, -half, segments, 1);
    if inner > 0.0 {
        let rows = [
            Row {
                radius: inner,
                y: half,
                normal: Vec2::new(-1.0, 0.0),
                v: 0.0,
            },
            Row {
                radius: inner,
                y: -half,
                normal: Vec2::new(-1.0, 0.0),
                v: 1.0,
            },
        ];
        revolve(&mut b, &rows, segments, TAU, true);
    }
    cap(&mut b, inner, outer_radius, half, true, segments);
    cap(&mut b, inner, outer_radius, -half, false, segments);
    whole(b)
}

/// An arrow standing on the origin and pointing along `+Y`: a shaft of
/// `shaft_radius` topped by a cone `head_length` long and `head_radius`
/// wide, `length` in all.
#[must_use]
pub fn arrow(
    length: f32,
    shaft_radius: f32,
    head_length: f32,
    head_radius: f32,
    segments: u32,
) -> MeshData {
    let (length, shaft_radius) = (size(length), size(shaft_radius));
    if !(length > 0.0) {
        return MeshData::default();
    }
    let head_length = size(head_length).min(length);
    let neck = length - head_length;
    let head_radius = size(head_radius).max(shaft_radius);
    let mut b = Builder::new();
    if neck > 0.0 {
        side(&mut b, shaft_radius, neck, shaft_radius, 0.0, segments, 1);
        cap(&mut b, 0.0, shaft_radius, 0.0, false, segments);
        // The underside of the head, where there is a head.
        if head_length > 0.0 && head_radius > shaft_radius {
            cap(&mut b, shaft_radius, head_radius, neck, false, segments);
        }
    } else {
        cap(&mut b, 0.0, head_radius, 0.0, false, segments);
    }
    if head_length > 0.0 {
        side(&mut b, 0.0, length, head_radius, neck, segments, 1);
    } else {
        cap(&mut b, 0.0, shaft_radius, length, true, segments);
    }
    whole(b)
}
