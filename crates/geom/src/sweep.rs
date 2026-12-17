//! Sweeps, extrusions, lathes and lofts: surfaces made by moving a 2D
//! profile through space.
//!
//! A [`Profile`] is a cross-section drawn in a plane with `x` to the
//! right and `y` up, as seen from behind looking along the direction of
//! travel. [`sweep`] carries it along a [`Path`] — a strip makes a road
//! or a ribbon, a circle a pipe, a kerbed outline a whole carriageway —
//! with per-vertex colour, texture coordinates that run with distance,
//! and optional caps, taper and twist.

use renew_math::{Mat4, Vec2, Vec3};
use renew_mesh::MeshData;

use crate::MAX_VERTICES;
use crate::path::{Frame, Path};
use crate::primitives::{MAX_COUNT, Row, revolve};
use crate::triangulate::signed_area;
pub use crate::triangulate::{Triangulation, triangulate};
use crate::util::{Builder, REACH, TAU, clamp, finite_or, triangle_cross, unit_or, v3};

/// One vertex of a cross-section.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProfileVertex {
    /// Where, in the profile plane: `x` right, `y` up, metres.
    pub position: Vec2,
    /// Unit normal in the profile plane: the side the surface faces.
    pub normal: Vec2,
    /// Texture `u` across the profile.
    pub u: f32,
    /// Linear RGBA colour.
    pub color: [f32; 4],
}

/// A 2D cross-section: vertices and the segments that join them.
///
/// Segments, not a single polyline, so a hard corner can be two vertices
/// at one position with different normals, and a profile can be several
/// separate pieces (a deck and two rails).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profile {
    /// The vertices.
    pub vertices: Vec<ProfileVertex>,
    /// Pairs of vertex numbers, each swept into a strip of quads facing
    /// the side its vertices' normals point to.
    pub segments: Vec<[u32; 2]>,
    /// Whether the ends of a sweep may be capped. A cap is built for
    /// every closed outline among the segments: a run of consecutive
    /// segments, each starting where the one before ended, that returns
    /// to its first point.
    pub closed: bool,
}

const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 1.0];

fn left_of(direction: Vec2) -> Vec2 {
    let n = Vec2::new(-direction.y, direction.x);
    n.try_normalize().unwrap_or(Vec2::new(0.0, 1.0))
}

impl Profile {
    /// Shared construction: `side` is `1` to face the left of the
    /// direction the points run in, `-1` to face the right.
    fn chain(points: &[Vec2], closed: bool, smooth: bool, side: f32) -> Self {
        let n = points.len();
        let mut profile = Self {
            closed: closed && n >= 3,
            ..Self::default()
        };
        if n < 2 {
            return profile;
        }
        let edges = if profile.closed { n } else { n - 1 };
        let total: f32 = (0..edges)
            .map(|i| (points[(i + 1) % n] - points[i]).length())
            .sum();
        let total = if total > 0.0 { total } else { 1.0 };
        let edge_normal = |i: usize| left_of(points[(i + 1) % n] - points[i % n]) * side;
        let mut run = 0.0;
        if smooth {
            // One vertex per point; a closed outline repeats its first
            // point at the end so `u` can run from zero to one.
            let count = if profile.closed { n + 1 } else { n };
            for k in 0..count {
                let i = k % n;
                let before = if profile.closed {
                    Some((i + n - 1) % n)
                } else if i > 0 {
                    Some(i - 1)
                } else {
                    None
                };
                let after = if profile.closed || i + 1 < n {
                    Some(i)
                } else {
                    None
                };
                let mut normal = Vec2::ZERO;
                if let Some(e) = before {
                    normal += edge_normal(e);
                }
                if let Some(e) = after {
                    normal += edge_normal(e);
                }
                profile.vertices.push(ProfileVertex {
                    position: points[i],
                    normal: normal.try_normalize().unwrap_or(Vec2::new(0.0, 1.0)),
                    u: run / total,
                    color: WHITE,
                });
                if k + 1 < count {
                    run += (points[(i + 1) % n] - points[i]).length();
                    profile.segments.push([k as u32, k as u32 + 1]);
                }
            }
        } else {
            for i in 0..edges {
                let (a, b) = (points[i], points[(i + 1) % n]);
                let normal = edge_normal(i);
                let first = profile.vertices.len() as u32;
                profile.vertices.push(ProfileVertex {
                    position: a,
                    normal,
                    u: run / total,
                    color: WHITE,
                });
                run += (b - a).length();
                profile.vertices.push(ProfileVertex {
                    position: b,
                    normal,
                    u: run / total,
                    color: WHITE,
                });
                profile.segments.push([first, first + 1]);
            }
        }
        profile
    }

    /// A closed outline with a hard corner at every point, facing
    /// outward whichever way the points wind. `u` runs once around.
    #[must_use]
    pub fn polygon(points: &[Vec2]) -> Self {
        let side = if signed_area(points) >= 0.0 {
            -1.0
        } else {
            1.0
        };
        Self::chain(points, true, false, side)
    }

    /// A closed outline shaded smoothly all the way round, facing
    /// outward.
    #[must_use]
    pub fn smooth_polygon(points: &[Vec2]) -> Self {
        let side = if signed_area(points) >= 0.0 {
            -1.0
        } else {
            1.0
        };
        Self::chain(points, true, true, side)
    }

    /// An open strip with a hard corner at every point, facing the left
    /// of the direction the points run in — so points given from left to
    /// right (increasing `x`) make a surface that faces up. `u` runs from
    /// zero at the first point to one at the last.
    #[must_use]
    pub fn polyline(points: &[Vec2]) -> Self {
        Self::chain(points, false, false, 1.0)
    }

    /// An open strip shaded smoothly along its length; faces as
    /// [`Profile::polyline`] does.
    #[must_use]
    pub fn smooth_polyline(points: &[Vec2]) -> Self {
        Self::chain(points, false, true, 1.0)
    }

    /// A circle of `segments` sides, smooth, facing outward: a pipe.
    #[must_use]
    pub fn circle(radius: f32, segments: u32) -> Self {
        let n = segments.clamp(3, crate::primitives::MAX_COUNT);
        let points: Vec<Vec2> = (0..n)
            .map(|i| {
                let (s, c) = (TAU * i as f32 / n as f32).sin_cos();
                Vec2::new(radius * c, radius * s)
            })
            .collect();
        Self::smooth_polygon(&points)
    }

    /// A rectangle centred on the path, hard-edged, facing outward.
    #[must_use]
    pub fn rectangle(width: f32, height: f32) -> Self {
        let (w, h) = (width * 0.5, height * 0.5);
        Self::polygon(&[
            Vec2::new(-w, -h),
            Vec2::new(w, -h),
            Vec2::new(w, h),
            Vec2::new(-w, h),
        ])
    }

    /// A flat strip `width` wide centred on the path, facing up: a road,
    /// a ribbon, a trail.
    #[must_use]
    pub fn ribbon(width: f32) -> Self {
        Self::polyline(&[Vec2::new(-width * 0.5, 0.0), Vec2::new(width * 0.5, 0.0)])
    }

    /// The profile with every vertex given `color`.
    #[must_use]
    pub fn with_color(mut self, color: [f32; 4]) -> Self {
        for vertex in &mut self.vertices {
            vertex.color = color;
        }
        self
    }

    /// The profile moved by `offset` in its plane.
    #[must_use]
    pub fn translated(mut self, offset: Vec2) -> Self {
        for vertex in &mut self.vertices {
            vertex.position += offset;
        }
        self
    }

    /// This profile and `other` side by side as one: `other`'s pieces
    /// are added with their own colours and normals, so a deck, its
    /// kerbs and its rails can go down in a single sweep. Closed pieces
    /// are still capped, each on its own.
    #[must_use]
    pub fn combined(mut self, other: &Self) -> Self {
        let base = self.vertices.len() as u32;
        self.vertices.extend_from_slice(&other.vertices);
        self.segments
            .extend(other.segments.iter().map(|s| [s[0] + base, s[1] + base]));
        self.closed = self.closed || other.closed;
        self
    }

    fn has_color(&self) -> bool {
        self.vertices.iter().any(|vertex| vertex.color != WHITE)
    }

    /// Whether every segment names vertices the profile has.
    fn is_valid(&self) -> bool {
        let n = self.vertices.len() as u32;
        self.segments
            .iter()
            .all(|segment| segment[0] < n && segment[1] < n)
    }

    /// Finds the closed outlines among the segments, for capping. Each
    /// outline is the start vertex of every segment of a run that
    /// returns to where it began; they are written one after another
    /// into `vertices`, with each one's `(first, count)` in `runs`.
    fn outlines_into(&self, vertices: &mut Vec<u32>, runs: &mut Vec<(u32, u32)>) {
        vertices.clear();
        runs.clear();
        let at = |v: u32| self.vertices[v as usize].position;
        // The run being followed: where it starts in `vertices` and the
        // vertex its last segment ended on.
        let mut start = 0;
        let mut end: Option<u32> = None;
        let mut close = |vertices: &mut Vec<u32>, start: usize, end: Option<u32>| {
            let count = vertices.len() - start;
            let closed = count >= 3 && end.is_some_and(|end| at(end) == at(vertices[start]));
            if closed {
                runs.push((start as u32, count as u32));
            } else {
                vertices.truncate(start);
            }
        };
        for segment in &self.segments {
            if !end.is_some_and(|end| end == segment[0] || at(end) == at(segment[0])) {
                close(vertices, start, end);
                start = vertices.len();
            }
            vertices.push(segment[0]);
            end = Some(segment[1]);
        }
        close(vertices, start, end);
    }
}

/// How [`sweep`] carries a profile along a path.
#[derive(Clone, Debug, PartialEq)]
pub struct SweepOptions {
    /// Close the start of a closed profile with a flat cap.
    pub cap_start: bool,
    /// Close the end of a closed profile with a flat cap.
    pub cap_end: bool,
    /// Taper: `(fraction of the swept length, scale of x and y)` keys,
    /// interpolated linearly; before the first and after the last key
    /// the nearest holds. Empty means unscaled.
    pub scale: Vec<(f32, Vec2)>,
    /// Twist: `(fraction of the swept length, radians)` keys, added to
    /// the path's own frames (positive clockwise seen from behind).
    pub twist: Vec<(f32, f32)>,
    /// Texture `v` per metre of the path: `v` is the distance along the
    /// path (from the path's start, whatever range is swept) times this,
    /// so a path swept in several ranges — a long road cut into pieces
    /// for culling — tiles without a break where the pieces meet. Zero
    /// stretches `v` from `0` at the start of the sweep to `1` at its
    /// end instead.
    pub uv_per_metre: f32,
    /// Multiplier on the profile's own `u`.
    pub uv_u_scale: f32,
    /// Colour along the length: `(fraction of the swept length, linear
    /// RGBA)` keys, interpolated linearly and multiplied into the
    /// profile's vertex colours — a trail that fades out, a cable that
    /// darkens toward one end. Empty means untinted.
    pub tint: Vec<(f32, [f32; 4])>,
    /// Mitring: where the path turns between cross-sections, each
    /// section is laid in the plane that halves the turn (so a polyline
    /// corner joins its two legs squarely whatever their lengths) and
    /// lengthened across the turn so that what is swept keeps its full
    /// width round the corner, by at most this factor (the default, 4,
    /// mitres corners up to about 150°). `1.0` turns it off: each section
    /// then stands square to the path's own tangent.
    pub mitre_limit: f32,
    /// Sweep only the part of the path between these two distances.
    pub range: Option<(f32, f32)>,
    /// Distance between cross-sections. Zero uses the path's own
    /// samples.
    pub spacing: f32,
}

impl Default for SweepOptions {
    fn default() -> Self {
        Self {
            cap_start: false,
            cap_end: false,
            scale: Vec::new(),
            twist: Vec::new(),
            uv_per_metre: 0.0,
            uv_u_scale: 1.0,
            tint: Vec::new(),
            mitre_limit: 4.0,
            range: None,
            spacing: 0.0,
        }
    }
}

/// Linear interpolation over `(fraction, value)` keys.
fn key_at<T>(keys: &[(f32, T)], at: f32, neutral: T) -> T
where
    T: Copy
        + core::ops::Add<Output = T>
        + core::ops::Sub<Output = T>
        + core::ops::Mul<f32, Output = T>,
{
    let Some(&(first_at, first)) = keys.first() else {
        return neutral;
    };
    if at <= first_at {
        return first;
    }
    for pair in keys.windows(2) {
        let ((a0, v0), (a1, v1)) = (pair[0], pair[1]);
        if at <= a1 {
            let u = if a1 > a0 { (at - a0) / (a1 - a0) } else { 1.0 };
            return v0 + (v1 - v0) * u;
        }
    }
    keys[keys.len() - 1].1
}

/// One placed cross-section of a skin.
#[derive(Clone, Copy)]
struct Ring {
    origin: Vec3,
    right: Vec3,
    up: Vec3,
    forward: Vec3,
    scale: Vec2,
    v: f32,
    /// Multiplied into the profile's colours.
    tint: [f32; 4],
    /// Mitre: a unit direction in the cross-section's plane (as right,
    /// up) and how much longer than one the section is along it.
    stretch: (Vec2, f32),
}

/// `frame` turned, by the smallest rotation that does it, to head along
/// the unit `heading`. A frame already heading more than a right angle
/// away is left as it is: that is a reversal, not a corner to lean into.
fn turned_onto(frame: &Frame, heading: Vec3) -> Frame {
    let c = frame.tangent.dot(heading);
    if !(c > 0.0) {
        return *frame;
    }
    // Rodrigues' rotation about `tangent × heading`, which carries the
    // tangent onto `heading`, applied to the normal.
    let k = frame.tangent.cross(heading);
    let normal = frame.normal + k.cross(frame.normal) + k.cross(k.cross(frame.normal)) / (1.0 + c);
    Frame::new(frame.position, heading, unit_or(normal, frame.normal))
}

/// The mitre for a cross-section that stands where the path turns from
/// heading `before` to heading `after` (unit vectors), in the frame
/// whose axes are given — a frame laid in the plane that halves the
/// turn, heading along `unit(before + after)`. There a section has to
/// be longer across the turn by one over the cosine of half the turn's
/// angle for the pieces either side to keep their full width; `limit`
/// caps that factor.
fn mitre(before: Vec3, after: Vec3, frame: &Frame, limit: f32) -> (Vec2, f32) {
    let axis = before.cross(after);
    let across = frame.tangent.cross(axis);
    let Some(across) = across.try_normalize() else {
        return (Vec2::ZERO, 0.0);
    };
    let lean = f32::midpoint(
        before.dot(frame.tangent).abs(),
        after.dot(frame.tangent).abs(),
    );
    let factor = clamp(1.0 / lean, 1.0, limit.max(1.0));
    (
        Vec2::new(across.dot(frame.binormal), across.dot(frame.normal)),
        factor - 1.0,
    )
}

/// Linear interpolation over `(fraction, colour)` keys; white without
/// any.
fn tint_at(keys: &[(f32, [f32; 4])], at: f32) -> [f32; 4] {
    let Some(&(first_at, first)) = keys.first() else {
        return WHITE;
    };
    if at <= first_at {
        return first;
    }
    for pair in keys.windows(2) {
        let ((a0, c0), (a1, c1)) = (pair[0], pair[1]);
        if at <= a1 {
            let u = if a1 > a0 { (at - a0) / (a1 - a0) } else { 1.0 };
            return [
                c0[0] + (c1[0] - c0[0]) * u,
                c0[1] + (c1[1] - c0[1]) * u,
                c0[2] + (c1[2] - c0[2]) * u,
                c0[3] + (c1[3] - c0[3]) * u,
            ];
        }
    }
    keys[keys.len() - 1].1
}

fn tinted(color: [f32; 4], tint: [f32; 4]) -> [f32; 4] {
    [
        color[0] * tint[0],
        color[1] * tint[1],
        color[2] * tint[2],
        color[3] * tint[3],
    ]
}

/// Working memory for [`sweep_into`]. Keep one beside each mesh that is
/// swept again and again; it holds nothing a caller needs to read.
#[derive(Clone, Debug, Default)]
pub struct SweepScratch {
    /// Direction of increasing `u` at each profile vertex.
    along: Vec<Vec2>,
    /// The profile's closed outlines, as found this time.
    outline: Vec<u32>,
    runs: Vec<(u32, u32)>,
    /// The outlines the cached cap triangles were made for, with the
    /// positions they had.
    cap_outline: Vec<u32>,
    cap_runs: Vec<(u32, u32)>,
    cap_points: Vec<Vec2>,
    /// Cap triangles, as indices into each outline, and each outline's
    /// `(first, count)` among them.
    cap_indices: Vec<u32>,
    cap_index_runs: Vec<(u32, u32)>,
}

/// Empties every stream of a mesh, keeping the memory.
fn clear_mesh(mesh: &mut MeshData) {
    mesh.positions.clear();
    mesh.normals.clear();
    mesh.tangents.clear();
    mesh.uv0.clear();
    mesh.uv1.clear();
    mesh.colors.clear();
    mesh.joints.clear();
    mesh.weights.clear();
    mesh.indices.clear();
    mesh.submeshes.clear();
}

/// The direction of increasing `u` at each vertex of a profile.
fn fill_along(along: &mut Vec<Vec2>, p: &Profile) {
    along.clear();
    along.resize(p.vertices.len(), Vec2::ZERO);
    for segment in &p.segments {
        let (a, b) = (
            p.vertices[segment[0] as usize],
            p.vertices[segment[1] as usize],
        );
        let step = (b.position - a.position) * if b.u >= a.u { 1.0 } else { -1.0 };
        along[segment[0] as usize] += step;
        along[segment[1] as usize] += step;
    }
}

/// The corners of cap triangle `tri` in the order it is emitted: turned
/// to face forward on a front cap.
fn cap_order(tri: [u32; 3], front: bool) -> [u32; 3] {
    if front { [tri[0], tri[2], tri[1]] } else { tri }
}

/// Closes one end of a skin over one outline. `triangles` index into
/// `outline`; `start` is the mesh index of the ring's first vertex, whose
/// placed positions the cap takes, so it closes on the walls exactly
/// wherever they ended (points held at a pinch included). `held` says
/// some of them were held, so the cap may not lie square to the ring:
/// its normal is then taken from its own triangles.
#[allow(clippy::too_many_arguments)]
fn end_cap(
    b: &mut Builder,
    ring: &Ring,
    start: u32,
    held: bool,
    p: &Profile,
    outline: &[u32],
    triangles: &[u32],
    front: bool,
    colored: bool,
) {
    let place = |k: u32| {
        let q = p.vertices[k as usize].position;
        Vec2::new(q.x * ring.scale.x, q.y * ring.scale.y)
    };
    let at = |positions: &[[f32; 3]], k: u32| v3(positions[(start + k) as usize]);
    let (mut low, mut high) = (Vec2::splat(f32::MAX), Vec2::splat(f32::MIN));
    for &k in outline {
        low = low.min(place(k));
        high = high.max(place(k));
    }
    let size = Vec2::new((high.x - low.x).max(1e-6), (high.y - low.y).max(1e-6));
    let base = b.mesh.positions.len() as u32;
    let square = if front { ring.forward } else { -ring.forward };
    let normal = if held {
        let mut sum = Vec3::ZERO;
        for tri in triangles.as_chunks::<3>().0 {
            let [x, y, z] =
                cap_order(*tri, front).map(|i| at(&b.mesh.positions, outline[i as usize]));
            sum += triangle_cross(x, y, z);
        }
        unit_or(sum, square)
    } else {
        square
    };
    let tangent = if front { -ring.right } else { ring.right };
    for &k in outline {
        let q = place(k);
        let across = (q.x - low.x) / size.x;
        let u = if front { 1.0 - across } else { across };
        let position = at(&b.mesh.positions, k);
        b.vertex(position, normal, tangent, [u, (high.y - q.y) / size.y]);
        if colored {
            b.mesh
                .colors
                .push(tinted(p.vertices[k as usize].color, ring.tint));
        }
    }
    for tri in triangles.as_chunks::<3>().0 {
        let [x, y, z] = cap_order(*tri, front).map(|i| base + i);
        // A cap collapsed to a point or a line (a taper to nothing)
        // leaves out its triangles without area, as the walls do.
        let [px, py, pz] = [x, y, z].map(|i| b.mesh.positions[i as usize]);
        if px != py && py != pz && px != pz {
            b.triangle(x, y, z);
        }
    }
}

/// Places `profile(i)` on `ring(i)` for each of `ring_count` rings and
/// joins neighbouring rings with quads; caps the ends of closed outlines
/// on request. `shared` says every ring uses the same profile. `hold`
/// pinches the inside of bends too tight for the profile (a sweep along
/// a path, which only ever travels forward); a loft, whose sections may
/// step back on purpose, is skinned as placed. `seam` says the last ring
/// stands where the first does (a closed loop) and must stay there.
#[allow(clippy::too_many_arguments)]
fn skin<'a>(
    out: &mut MeshData,
    scratch: &mut SweepScratch,
    profile: impl Fn(usize) -> &'a Profile,
    shared: bool,
    ring_count: usize,
    ring: impl Fn(usize) -> Ring,
    caps: (bool, bool),
    u_scale: f32,
    force_color: bool,
    (hold, seam): (bool, bool),
) {
    clear_mesh(out);
    if ring_count == 0 || !profile(0).is_valid() {
        return;
    }
    let mut b = Builder {
        mesh: core::mem::take(out),
    };
    let first = profile(0);
    let per_ring = first.vertices.len() as u32;
    let colored = force_color
        || if shared {
            first.has_color()
        } else {
            (0..ring_count).any(|i| profile(i).has_color())
        };
    let (mut behind, mut onward_before) = (Vec3::ZERO, Vec3::ZERO);
    // Whether a point of the last ring placed so far was held.
    let mut held_last = false;
    for i in 0..ring_count {
        let p = profile(i);
        let ring = ring(i);
        if i == 0 || !shared {
            fill_along(&mut scratch.along, p);
        }
        // The way from the last cross-section to this one, and from the
        // one before that to the last.
        let onward = behind + ring.forward;
        behind = ring.forward;
        let previous_onward = core::mem::replace(&mut onward_before, onward);
        let inverse = Vec2::new(
            if ring.scale.x.abs() > 1e-6 {
                1.0 / ring.scale.x
            } else {
                1.0
            },
            if ring.scale.y.abs() > 1e-6 {
                1.0 / ring.scale.y
            } else {
                1.0
            },
        );
        for (k, vertex) in p.vertices.iter().enumerate().take(per_ring as usize) {
            let q = Vec2::new(
                vertex.position.x * ring.scale.x,
                vertex.position.y * ring.scale.y,
            );
            let q = q + ring.stretch.0 * (q.dot(ring.stretch.0) * ring.stretch.1);
            let mut position = ring.origin + ring.right * q.x + ring.up * q.y;
            // On the inside of a bend tighter than the profile is wide,
            // or where a mitred corner reaches back past a cross-section
            // just before it, a point would travel backwards. Then the
            // same point of the cross-section before steps back to meet
            // it, if that does not take it behind the one before that (a
            // short piece swallowed by a corner keeps the corner exact);
            // otherwise this point is held where the last one stood (a
            // bend tighter than the profile pinches). Either way the
            // surface closes up there instead of folding over itself.
            // The first cross-section never moves, nor does the last of a
            // closed loop, which has to meet the first.
            if hold && i > 0 {
                let before = i * per_ring as usize + k - per_ring as usize;
                let last = v3(b.mesh.positions[before]);
                if (position - last).dot(onward) < 0.0 {
                    let pull = i >= 2
                        && (position - v3(b.mesh.positions[before - per_ring as usize]))
                            .dot(previous_onward)
                            >= 0.0;
                    if pull {
                        b.mesh.positions[before] = [position.x, position.y, position.z];
                    } else if !(seam && i + 1 == ring_count) {
                        position = last;
                        held_last |= i + 1 == ring_count;
                    }
                }
            }
            let normal = unit_or(
                ring.right * (vertex.normal.x * inverse.x)
                    + ring.up * (vertex.normal.y * inverse.y),
                ring.up,
            );
            let along = scratch.along[k];
            let tangent =
                ring.right * (along.x * ring.scale.x) + ring.up * (along.y * ring.scale.y);
            let at = b.vertex(position, normal, tangent, [vertex.u * u_scale, ring.v]);
            // `v` grows along the direction of travel, so the image's up
            // is backward along the path.
            let t = b.mesh.tangents[at as usize];
            let sign = normal.cross(Vec3::new(t[0], t[1], t[2])).dot(-ring.forward);
            b.mesh.tangents[at as usize][3] = if sign < 0.0 { -1.0 } else { 1.0 };
            if colored {
                b.mesh.colors.push(tinted(vertex.color, ring.tint));
            }
        }
    }
    for j in 0..ring_count as u32 - 1 {
        for segment in &first.segments {
            let (va, vb) = (
                first.vertices[segment[0] as usize],
                first.vertices[segment[1] as usize],
            );
            let (a0, b0) = (j * per_ring + segment[0], j * per_ring + segment[1]);
            let (a1, b1) = (a0 + per_ring, b0 + per_ring);
            let faces_left = (va.normal + vb.normal).dot(left_of(vb.position - va.position)) >= 0.0;
            // Where points coincide (a taper to nothing, a pinched bend)
            // a triangle has no area and is left out.
            let mut emit = |x: u32, y: u32, z: u32| {
                let [px, py, pz] = [x, y, z].map(|i| b.mesh.positions[i as usize]);
                if px != py && py != pz && px != pz {
                    b.triangle(x, y, z);
                }
            };
            if faces_left {
                emit(a0, b0, b1);
                emit(a0, b1, a1);
            } else {
                emit(a0, b1, b0);
                emit(a0, a1, b1);
            }
        }
    }
    if first.closed && (caps.0 || caps.1) {
        first.outlines_into(&mut scratch.outline, &mut scratch.runs);
        let last = ring_count - 1;
        if shared {
            // The same outline is capped at both ends, frame after frame:
            // triangulate it once and keep the triangles until it changes.
            let unchanged = scratch.outline == scratch.cap_outline
                && scratch.runs == scratch.cap_runs
                && scratch
                    .outline
                    .iter()
                    .zip(&scratch.cap_points)
                    .all(|(&k, &q)| first.vertices[k as usize].position == q);
            if !unchanged {
                scratch.cap_outline.clone_from(&scratch.outline);
                scratch.cap_runs.clone_from(&scratch.runs);
                scratch.cap_points.clear();
                scratch.cap_points.extend(
                    scratch
                        .outline
                        .iter()
                        .map(|&k| first.vertices[k as usize].position),
                );
                scratch.cap_indices.clear();
                scratch.cap_index_runs.clear();
                for &(start, count) in &scratch.runs {
                    let points = &scratch.cap_points[start as usize..(start + count) as usize];
                    let cap = triangulate(points, &[]);
                    scratch
                        .cap_index_runs
                        .push((scratch.cap_indices.len() as u32, cap.indices.len() as u32));
                    scratch.cap_indices.extend_from_slice(&cap.indices);
                }
            }
            for (which, &(start, count)) in scratch.runs.iter().enumerate() {
                let outline = &scratch.outline[start as usize..(start + count) as usize];
                let (first_index, index_count) = scratch.cap_index_runs[which];
                let triangles = &scratch.cap_indices
                    [first_index as usize..(first_index + index_count) as usize];
                if caps.0 {
                    end_cap(
                        &mut b,
                        &ring(0),
                        0,
                        false,
                        first,
                        outline,
                        triangles,
                        false,
                        colored,
                    );
                }
                if caps.1 {
                    end_cap(
                        &mut b,
                        &ring(last),
                        last as u32 * per_ring,
                        held_last,
                        first,
                        outline,
                        triangles,
                        true,
                        colored,
                    );
                }
            }
        } else {
            // Each end has its own shape: triangulate each as it stands.
            for &(start, count) in &scratch.runs {
                let outline = &scratch.outline[start as usize..(start + count) as usize];
                for (at, front, wanted) in [(0, false, caps.0), (last, true, caps.1)] {
                    if !wanted {
                        continue;
                    }
                    let p = profile(at);
                    let points: Vec<Vec2> = outline
                        .iter()
                        .map(|&k| p.vertices[k as usize].position)
                        .collect();
                    let cap = triangulate(&points, &[]);
                    end_cap(
                        &mut b,
                        &ring(at),
                        at as u32 * per_ring,
                        front && held_last,
                        p,
                        outline,
                        &cap.indices,
                        front,
                        colored,
                    );
                }
            }
        }
    }
    *out = b.finish();
}

/// Sweeps `profile` along `path`: one cross-section at every sample of
/// the path (or every [`SweepOptions::spacing`] metres), joined by quads.
///
/// The profile's `x` lies along each frame's right and its `y` along the
/// frame's up, so banking and loops authored on the path carry straight
/// through. `u` comes from the profile and `v` from the distance
/// travelled. Where the frame rolls between two cross-sections the quads
/// joining them are not flat, and a wide profile shows that as a faint
/// ridge along each quad's diagonal; closer cross-sections
/// ([`SweepOptions::spacing`], or a finer path) shrink it in proportion.
/// Normals are the profile's own, which is exact for a constant
/// cross-section; after a strong taper recompute them with
/// [`crate::ops::compute_normals_crease`]. Scales are expected to be
/// positive.
///
/// Sweeping a closed path joins the last cross-section to the first
/// (with a texture seam there) and ignores the caps.
#[must_use]
pub fn sweep(profile: &Profile, path: &Path, options: &SweepOptions) -> MeshData {
    let mut mesh = MeshData::default();
    sweep_into(
        &mut mesh,
        &mut SweepScratch::default(),
        profile,
        path,
        options,
    );
    mesh
}

/// [`sweep`] into a mesh that already exists, for geometry that is
/// rebuilt every frame — a rope, a cable, a growing beam.
///
/// `out` is emptied and refilled in place and `scratch` holds the
/// working memory, so once both have grown to the size the sweep needs,
/// sweeping again allocates nothing (unless the profile's capped outline
/// changes shape, which re-triangulates the caps once). Pair it with
/// [`Path::set_points`] to move the path without allocating either.
pub fn sweep_into(
    out: &mut MeshData,
    scratch: &mut SweepScratch,
    profile: &Profile,
    path: &Path,
    options: &SweepOptions,
) {
    clear_mesh(out);
    // How many cross-sections the vertex budget leaves room for.
    let room = MAX_VERTICES / profile.vertices.len().max(1);
    if path.point_count() < 2 || profile.vertices.is_empty() || room < 2 {
        return;
    }
    let length = path.length();
    let whole = options.range.is_none();
    let (from, to) = options.range.map_or((0.0, length), |(a, b)| {
        let (a, b) = (clamp(a, 0.0, length), clamp(b, 0.0, length));
        (a.min(b), a.max(b))
    });
    let span = to - from;
    if !(span > 0.0) {
        return;
    }
    let (frames, distances) = (path.frames(), path.distances());
    let closed_loop = whole && path.is_closed();
    // Where the cross-sections go: evenly spaced, on every sample of the
    // path, or on the samples inside a range plus its two ends.
    let inside_from = distances.partition_point(|&d| d <= from);
    let inside = distances
        .partition_point(|&d| d < to)
        .saturating_sub(inside_from);
    let own = if whole { frames.len() } else { inside + 2 };
    let spaced = if options.spacing > 0.0 {
        // The cast saturates; the budget then bounds it.
        ((span / options.spacing).round() as usize).clamp(1, room - 1)
    } else if own > room {
        // More samples than the budget allows: thin them evenly.
        room - 1
    } else {
        0
    };
    let ring_count = if spaced > 0 { spaced + 1 } else { own };
    let station = |i: usize| -> (f32, Frame) {
        if spaced > 0 {
            if i == spaced {
                // Sampling a closed path at its full length wraps to the
                // start; its stored last frame sits there, facing the
                // same way.
                let end = if closed_loop {
                    frames[frames.len() - 1]
                } else {
                    path.sample(to)
                };
                (to, end)
            } else {
                let d = from + span * i as f32 / spaced as f32;
                (d, path.sample(d))
            }
        } else if whole {
            (distances[i], frames[i])
        } else if i == 0 {
            (from, path.sample(from))
        } else if i > inside {
            (to, path.sample(to))
        } else {
            (distances[inside_from + i - 1], frames[inside_from + i - 1])
        }
    };
    let (u_scale, per_metre) = (
        finite_or(options.uv_u_scale, 1.0),
        finite_or(options.uv_per_metre, 0.0),
    );
    let last = ring_count - 1;
    let ring = |i: usize| -> Ring {
        let (d, frame) = station(i);
        let fraction = (d - from) / span;
        // Keys that are not finite numbers count for nothing.
        let frame = frame.rolled(finite_or(key_at(&options.twist, fraction, 0.0), 0.0));
        let scale = key_at(&options.scale, fraction, Vec2::splat(1.0));
        let tint = tint_at(&options.tint, fraction).map(|c| finite_or(c, 1.0));
        // Mitre against the cross-sections either side (round the seam
        // of a closed loop too); the two ends of an open sweep stand
        // square.
        let neighbours = if closed_loop {
            Some((
                if i == 0 { last - 1 } else { i - 1 },
                if i == last { 1 } else { i + 1 },
            ))
        } else if i > 0 && i < last {
            Some((i - 1, i + 1))
        } else {
            None
        };
        let (frame, stretch) = match neighbours {
            Some((before, after)) if options.mitre_limit > 1.0 => {
                let (a, c) = (station(before).1.position, station(after).1.position);
                match (
                    (frame.position - a).try_normalize(),
                    (c - frame.position).try_normalize(),
                ) {
                    (Some(coming), Some(going)) => {
                        // The section is laid in the plane that halves
                        // the turn between the straight pieces either
                        // side, whatever their lengths (a path's own
                        // tangent at a corner of uneven legs leans toward
                        // the longer one), so that both pieces meet it
                        // squarely and the mitre below is exact.
                        let frame = (coming + going)
                            .try_normalize()
                            .map_or(frame, |halfway| turned_onto(&frame, halfway));
                        (frame, mitre(coming, going, &frame, options.mitre_limit))
                    }
                    _ => (frame, (Vec2::ZERO, 0.0)),
                }
            }
            _ => (frame, (Vec2::ZERO, 0.0)),
        };
        Ring {
            origin: frame.position,
            right: frame.binormal,
            up: frame.normal,
            forward: frame.tangent,
            scale: Vec2::new(finite_or(scale.x, 1.0), finite_or(scale.y, 1.0)),
            v: if per_metre == 0.0 {
                finite_or(fraction, 0.0)
            } else {
                d * per_metre
            },
            tint,
            stretch,
        }
    };
    skin(
        out,
        scratch,
        |_| profile,
        true,
        ring_count,
        ring,
        (
            options.cap_start && !closed_loop,
            options.cap_end && !closed_loop,
        ),
        u_scale,
        !options.tint.is_empty(),
        (true, closed_loop),
    );
}

/// Sweeps `profile` along `path` in dashes: pieces `dash` metres long
/// separated by `gap` metres, starting at the beginning of the swept
/// range. Lane markings, stitching, perforations. Each dash is swept
/// (and capped, and textured) as [`sweep`] would sweep that stretch on
/// its own.
#[must_use]
pub fn sweep_dashed(
    profile: &Profile,
    path: &Path,
    options: &SweepOptions,
    dash: f32,
    gap: f32,
) -> MeshData {
    let length = path.length();
    let (from, to) = options.range.map_or((0.0, length), |(a, b)| {
        let (a, b) = (clamp(a, 0.0, length), clamp(b, 0.0, length));
        (a.min(b), a.max(b))
    });
    let mut mesh = MeshData::default();
    if !(dash > 0.0 && gap >= 0.0 && dash.is_finite() && gap.is_finite()) {
        return mesh;
    }
    let period = dash + gap;
    // No more dashes than the vertex budget could hold at two
    // cross-sections each.
    let most = MAX_VERTICES / (2 * profile.vertices.len().max(1));
    let count = (((to - from) / period).ceil() as usize).min(most);
    for i in 0..count {
        let start = from + period * i as f32;
        let end = (start + dash).min(to);
        if !(end - start > 1e-6) {
            break;
        }
        let piece = sweep(
            profile,
            path,
            &SweepOptions {
                range: Some((start, end)),
                ..options.clone()
            },
        );
        if mesh.vertex_count() + piece.vertex_count() > MAX_VERTICES {
            break;
        }
        crate::ops::merge(&mut mesh, &piece, &Mat4::IDENTITY);
    }
    mesh
}

/// Bends a mesh along a path: a straight fence panel, pipe section or
/// guard rail modelled along its own `+Z` axis comes back following the
/// path's curves, banking and loops.
///
/// A vertex at local `(x, y, z)` is carried to the path's frame at the
/// distance `offset` plus `z`, and placed `x` to the frame's left and
/// `y` above it (the rider's axes: `+Z` forward, `+Y` up, `-X` right).
/// Normals and tangents turn with the frame. Vertices that fall beyond
/// the ends of an open path continue straight on from its last frame.
/// The mesh needs enough vertices along `z` to bend: a part with none
/// between its ends stays straight between them.
#[must_use]
pub fn bend(mesh: &MeshData, path: &Path, offset: f32) -> MeshData {
    bend_scaled(mesh, path, offset, 1.0, 0.0)
}

/// [`bend`] with the mesh's `z` measured from `origin` and multiplied by
/// `stretch` first.
fn bend_scaled(mesh: &MeshData, path: &Path, offset: f32, stretch: f32, origin: f32) -> MeshData {
    let mut out = mesh.clone();
    if path.point_count() == 0 {
        return out;
    }
    let length = path.length();
    for v in 0..mesh.positions.len() {
        let p = mesh.positions[v];
        let d = offset + (p[2] - origin) * stretch;
        let mut frame = path.sample(d);
        if !path.is_closed() {
            // Past an end, carry straight on.
            let over = if d < 0.0 { d } else { (d - length).max(0.0) };
            frame.position += frame.tangent * over;
        }
        let placed = frame.transform_point(Vec3::new(p[0], p[1], 0.0));
        out.positions[v] = [placed.x, placed.y, placed.z];
        if let (Some(n), Some(slot)) = (mesh.normals.get(v), out.normals.get_mut(v)) {
            let turned = unit_or(
                frame.transform_vector(Vec3::new(n[0], n[1], n[2])),
                frame.normal,
            );
            *slot = [turned.x, turned.y, turned.z];
        }
        if let (Some(t), Some(slot)) = (mesh.tangents.get(v), out.tangents.get_mut(v)) {
            let turned = unit_or(
                frame.transform_vector(Vec3::new(t[0], t[1], t[2])),
                frame.tangent,
            );
            *slot = [turned.x, turned.y, turned.z, t[3]];
        }
    }
    out
}

/// Lays copies of a mesh end to end along a path between the distances
/// `from` and `to`, each bent to follow it: a fence from one panel, a
/// railing from one section, a train of pipe segments.
///
/// One copy is as long as the mesh's extent along its own `+Z`. As many
/// whole copies as best fill the stretch are used (at least one), each
/// stretched or squeezed by the same small amount so that they fill it
/// exactly, ends meeting. A mesh with no extent along `z`, or a stretch
/// with no length, gives an empty mesh.
#[must_use]
pub fn bend_repeated(mesh: &MeshData, path: &Path, from: f32, to: f32) -> MeshData {
    let mut out = MeshData::default();
    let Some((low, high)) = mesh.bounds() else {
        return out;
    };
    let length = path.length();
    let (from, to) = (clamp(from, 0.0, length), clamp(to, 0.0, length));
    let (piece, run) = (high[2] - low[2], to - from);
    if !(piece > 0.0 && run > 0.0 && piece.is_finite()) {
        return out;
    }
    // As many copies as fit the stretch, within the vertex budget.
    let most = (MAX_VERTICES / mesh.vertex_count().max(1)).clamp(1, 1 << 16) as u32;
    let copies = ((run / piece).round() as u32).clamp(1, most);
    let each = run / copies as f32;
    for k in 0..copies {
        let copy = bend_scaled(mesh, path, from + each * k as f32, each / piece, low[2]);
        crate::ops::merge(&mut out, &copy, &Mat4::IDENTITY);
    }
    out
}

/// Skins a surface through a series of cross-sections, each placed by a
/// matrix: the profile's right is the matrix's local `-X`, its up local
/// `+Y`, and the loft runs toward local `+Z` (the placement
/// [`Frame::to_mat4`] gives). Every profile must have the same vertex
/// and segment layout as the first; extra or missing vertices leave the
/// loft empty. `v` runs with the distance between section origins.
/// Sections are joined exactly as placed: one may step back behind the
/// one before it (a rolled lip, a mushroom's cap), and nothing is held or
/// pinched as [`sweep`] does on the inside of a tight bend.
#[must_use]
pub fn loft(sections: &[(Profile, Mat4)], cap_start: bool, cap_end: bool) -> MeshData {
    let Some((first, _)) = sections.first() else {
        return MeshData::default();
    };
    if sections.len() < 2
        || sections.len().saturating_mul(first.vertices.len()) > MAX_VERTICES
        || sections
            .iter()
            .any(|(p, _)| p.vertices.len() != first.vertices.len() || p.segments != first.segments)
    {
        return MeshData::default();
    }
    let origins: Vec<Vec3> = sections
        .iter()
        .map(|(_, m)| m.transform_point(Vec3::ZERO))
        .collect();
    let total: f32 = origins
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).length())
        .sum();
    let mut run = 0.0;
    let rings: Vec<Ring> = sections
        .iter()
        .enumerate()
        .map(|(i, (_, m))| {
            if i > 0 {
                run += (origins[i] - origins[i - 1]).length();
            }
            Ring {
                origin: origins[i],
                right: -m.transform_vector(Vec3::X),
                up: m.transform_vector(Vec3::Y),
                forward: unit_or(m.transform_vector(Vec3::Z), Vec3::Z),
                scale: Vec2::splat(1.0),
                v: if total > 0.0 {
                    run / total
                } else {
                    i as f32 / (sections.len() - 1) as f32
                },
                tint: WHITE,
                stretch: (Vec2::ZERO, 0.0),
            }
        })
        .collect();
    let mut mesh = MeshData::default();
    skin(
        &mut mesh,
        &mut SweepScratch::default(),
        |i| &sections[i].0,
        false,
        rings.len(),
        |i| rings[i],
        (cap_start, cap_end),
        1.0,
        false,
        (false, false),
    );
    mesh
}

/// A flat polygon with holes, lying on the ground and facing `+Y`: a
/// floor, a lake, a paved area.
///
/// `outline` and `holes` are `(x, z)` points (`Vec2::y` is world `z`),
/// wound either way. Texture coordinates are `(x, z)` in metres.
#[must_use]
pub fn polygon(outline: &[Vec2], holes: &[Vec<Vec2>]) -> MeshData {
    let mut b = Builder::new();
    if outline.len() < 3 {
        return b.finish();
    }
    // As in `extrude`: counter-clockwise in (x, -z) is counter-clockwise
    // seen from above.
    let flip = |ring: &[Vec2]| -> Vec<Vec2> { ring.iter().map(|p| Vec2::new(p.x, -p.y)).collect() };
    let inner: Vec<Vec<Vec2>> = holes
        .iter()
        .filter(|h| h.len() >= 3)
        .map(|h| flip(h))
        .collect();
    let flat = triangulate(&flip(outline), &inner);
    for q in &flat.points {
        b.vertex(Vec3::new(q.x, 0.0, -q.y), Vec3::Y, Vec3::X, [q.x, -q.y]);
    }
    b.mesh.indices = flat.indices;
    b.finish()
}

/// Extrudes a polygon with holes straight up into a closed solid.
///
/// `outline` and `holes` are `(x, z)` points on the ground plane
/// (`Vec2::y` is world `z`), wound either way; the solid stands from
/// `y = 0` to `y = height`. Walls have a hard edge at every corner (run
/// [`crate::ops::compute_normals_crease`] to round a many-sided shape).
/// Texture coordinates are in metres: along the outline and down from
/// the top on walls, `(x, z)` on the caps.
#[must_use]
pub fn extrude(outline: &[Vec2], holes: &[Vec<Vec2>], height: f32) -> MeshData {
    let mut b = Builder::new();
    if outline.len() < 3 {
        return b.finish();
    }
    // Work in (x, -z), where counter-clockwise is counter-clockwise seen
    // from above.
    let flip = |ring: &[Vec2]| -> Vec<Vec2> { ring.iter().map(|p| Vec2::new(p.x, -p.y)).collect() };
    let outer = flip(outline);
    let inner: Vec<Vec<Vec2>> = holes
        .iter()
        .filter(|h| h.len() >= 3)
        .map(|h| flip(h))
        .collect();
    let (bottom, top) = (height.min(0.0), height.max(0.0));
    let cap = triangulate(&outer, &inner);
    for upper in [true, false] {
        let base = b.mesh.positions.len() as u32;
        let y = if upper { top } else { bottom };
        let normal = if upper { Vec3::Y } else { -Vec3::Y };
        for q in &cap.points {
            let uv = if upper { [q.x, -q.y] } else { [q.x, q.y] };
            b.vertex(Vec3::new(q.x, y, -q.y), normal, Vec3::X, uv);
        }
        for tri in cap.indices.as_chunks::<3>().0 {
            if upper {
                b.triangle(base + tri[0], base + tri[1], base + tri[2]);
            } else {
                b.triangle(base + tri[0], base + tri[2], base + tri[1]);
            }
        }
    }
    // Walls: with the solid on the left of the direction of travel, the
    // open air is on the right, so the outline runs counter-clockwise and
    // holes clockwise.
    let mut wall = |ring: &[Vec2], counter_clockwise: bool| {
        let n = ring.len();
        let reversed = (signed_area(ring) >= 0.0) != counter_clockwise;
        let at = |i: usize| ring[if reversed { n - 1 - (i % n) } else { i % n }];
        let mut run = 0.0;
        for i in 0..n {
            let (a, c) = (at(i), at(i + 1));
            let length = (c - a).length();
            if length <= 0.0 {
                continue;
            }
            let (pa, pc) = (Vec3::new(a.x, 0.0, -a.y), Vec3::new(c.x, 0.0, -c.y));
            let normal = (pc - pa).cross(Vec3::Y);
            let tangent = pc - pa;
            let v0 = b.vertex(pa + Vec3::Y * top, normal, tangent, [run, 0.0]);
            let v1 = b.vertex(pc + Vec3::Y * top, normal, tangent, [run + length, 0.0]);
            let v2 = b.vertex(
                pc + Vec3::Y * bottom,
                normal,
                tangent,
                [run + length, top - bottom],
            );
            let v3 = b.vertex(pa + Vec3::Y * bottom, normal, tangent, [run, top - bottom]);
            b.triangle(v0, v3, v2);
            b.triangle(v0, v2, v1);
            run += length;
        }
    };
    wall(&outer, true);
    for hole in &inner {
        wall(hole, false);
    }
    b.finish()
}

/// Revolves a profile of `(radius, y)` points about the `+Y` axis
/// through `angle` radians (a full turn closes the surface), smooth
/// along the profile.
///
/// Points ordered from top to bottom make a surface facing away from
/// the axis; bottom to top faces toward it. A point with zero radius
/// becomes a pole. `u` runs around the axis and `v` along the profile.
///
/// A profile that returns to its first point (or all but does, as a
/// sampled circle will) is a ring: its two ends are one place and shade
/// as one. Through part of a turn, the two cut faces are closed with
/// flat caps wherever the profile encloses an area — a ring, or a line
/// from the axis back to the axis — so the result is a closed solid;
/// other profiles are left open. Such a profile run clockwise in
/// `(radius, y)` (top to bottom on its outer side) makes a solid facing
/// outward; run the other way, the surface faces in, and so do the caps:
/// the same solid turned inside out, closed either way.
///
/// Any numbers may be passed: points that are not finite and points
/// that repeat the one before are skipped, a negative radius counts as
/// zero, an angle that is zero or not finite means a full turn, and
/// `segments` is limited so the mesh stays within
/// [`crate::MAX_VERTICES`] (a profile of more than a million points
/// gives an empty mesh).
#[must_use]
pub fn lathe(profile: &[Vec2], segments: u32, angle: f32) -> MeshData {
    let mut b = Builder::new();
    // Usable points only, without repeats; nothing lies left of the axis.
    let mut points: Vec<Vec2> = Vec::with_capacity(profile.len());
    for p in profile {
        let p = Vec2::new(p.x.max(0.0), p.y);
        if p.x <= REACH && p.y.abs() <= REACH && points.last() != Some(&p) {
            points.push(p);
        }
    }
    let n = points.len();
    if !(2..=MAX_VERTICES / 4).contains(&n) {
        return b.finish();
    }
    // A profile that comes back to its first point is a ring: its ends
    // are one place and shade as one. One that all but comes back (the
    // last sample of a circle, a rounding error off the first) is closed
    // up.
    let (mut low, mut high) = (points[0], points[0]);
    for &p in &points {
        low = low.min(p);
        high = high.max(p);
    }
    let extent = (high - low).length();
    let ring = n >= 4 && (points[n - 1] - points[0]).length() <= 1e-5 * extent;
    if ring {
        points[n - 1] = points[0];
    }
    let lengths: Vec<f32> = points
        .windows(2)
        .map(|pair| (pair[1] - pair[0]).length())
        .collect();
    let total: f32 = lengths.iter().sum();
    let edge_normal = |i: usize| {
        let d = points[i + 1] - points[i];
        Vec2::new(-d.y, d.x)
            .try_normalize()
            .unwrap_or(Vec2::new(1.0, 0.0))
    };
    let mut run = 0.0;
    let rows: Vec<Row> = (0..n)
        .map(|i| {
            let mut normal = Vec2::ZERO;
            if i > 0 {
                normal += edge_normal(i - 1);
                run += lengths[i - 1];
            } else if ring {
                normal += edge_normal(n - 2);
            }
            if i + 1 < n {
                normal += edge_normal(i);
            } else if ring {
                normal += edge_normal(0);
            }
            Row {
                radius: points[i].x,
                y: points[i].y,
                normal: normal.try_normalize().unwrap_or(Vec2::new(1.0, 0.0)),
                v: if total > 0.0 { run / total } else { 0.0 },
            }
        })
        .collect();
    let angle = if angle.is_finite() && angle != 0.0 {
        clamp(angle, -TAU, TAU)
    } else {
        TAU
    };
    let sweep = angle.abs();
    let segments = segments.clamp(3, MAX_COUNT.min((MAX_VERTICES / n) as u32 - 1));
    revolve(&mut b, &rows, segments, sweep, false);
    // Part of a turn leaves the cut faces open. Where the profile
    // encloses an area — a ring, or a line from the axis back to the
    // axis — they are closed with flat caps.
    let on_axis = points[0].x == 0.0 && points[n - 1].x == 0.0;
    if (sweep - TAU).abs() >= 1e-5 && (ring || on_axis) {
        let outline = if ring { &points[..n - 1] } else { &points[..] };
        let face = triangulate(outline, &[]);
        // The surface faces out of the area the profile encloses when the
        // profile runs clockwise in (radius, y) — a ring wound that way,
        // or a line from the axis down and back. Wound the other way it
        // faces in (a solid turned inside out, as a full turn of it is),
        // and the caps must face in with it to close it.
        let inward = signed_area(outline) > 0.0;
        for end in [false, true] {
            // The same angles the surface's first and last columns use.
            let phi = if end { sweep } else { 0.0 };
            let (sin, cos) = phi.sin_cos();
            let around = Vec3::new(cos, 0.0, -sin);
            let out = Vec3::new(sin, 0.0, cos);
            // Whether this cap faces the way the turn goes.
            let ahead = end != inward;
            let base = b.mesh.positions.len() as u32;
            for q in &face.points {
                let (normal, tangent, u) = if ahead {
                    (around, -out, -q.x)
                } else {
                    (-around, out, q.x)
                };
                b.vertex(
                    Vec3::new(q.x * sin, q.y, q.x * cos),
                    normal,
                    tangent,
                    [u, -q.y],
                );
            }
            for tri in face.indices.as_chunks::<3>().0 {
                if ahead {
                    b.triangle(base + tri[0], base + tri[2], base + tri[1]);
                } else {
                    b.triangle(base + tri[0], base + tri[1], base + tri[2]);
                }
            }
        }
    }
    let mut mesh = b.finish();
    if angle < 0.0 {
        // A negative sweep is the mirror image in the XY plane.
        crate::ops::transform(&mut mesh, &Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)));
    }
    mesh
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::{is_watertight, signed_volume};
    use crate::path::PathBuilder;
    use crate::util::{corners, triangle_cross, v3};

    fn no_degenerates_and_normals_agree(mesh: &MeshData, min_agreement: f32) {
        assert_eq!(mesh.validate(), Ok(()));
        for t in 0..mesh.triangle_count() {
            let [a, b, c] = corners(&mesh.positions, &mesh.indices, t);
            let face = triangle_cross(a, b, c);
            assert!(face.length() > 1e-9, "triangle {t} is degenerate");
            let face = unit_or(face, Vec3::Y);
            for k in 0..3 {
                let n = v3(mesh.normals[mesh.indices[t * 3 + k] as usize]);
                assert!(
                    n.dot(face) > min_agreement,
                    "triangle {t}: {n:?} vs {face:?}"
                );
            }
        }
    }

    #[test]
    fn a_swept_tube_has_the_expected_counts_and_no_degenerate_triangles() {
        let path = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .step(0.5)
            .straight(4.0)
            .turn(6.0, 1.0)
            .crest(10.0, 2.0)
            .build();
        let sides = 12;
        let tube = sweep(
            &Profile::circle(0.5, sides),
            &path,
            &SweepOptions {
                cap_start: true,
                cap_end: true,
                uv_per_metre: 1.0,
                ..SweepOptions::default()
            },
        );
        let rings = path.point_count() as u32;
        // A smooth closed profile has one extra vertex for the seam, and
        // each cap has its own copy of the outline.
        assert_eq!(tube.vertex_count() as u32, rings * (sides + 1) + 2 * sides);
        assert_eq!(
            tube.triangle_count() as u32,
            (rings - 1) * sides * 2 + 2 * (sides - 2)
        );
        no_degenerates_and_normals_agree(&tube, 0.8);
        assert!(is_watertight(&tube));
        // Volume of a pipe: cross-section area times length (the polygon
        // inscribed in the circle, and bends that barely change it).
        let area = 0.5 * sides as f32 * 0.25 * (TAU / sides as f32).sin();
        let volume = signed_volume(&tube);
        assert!(
            (volume - area * path.length()).abs() < 0.03 * volume,
            "{volume}"
        );
        // `v` runs with distance.
        let last = tube.uv0[(rings * (sides + 1) - 1) as usize][1];
        assert!((last - path.length()).abs() < 1e-3);
    }

    #[test]
    fn a_road_ribbon_faces_up_and_follows_banking() {
        let path = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .step(1.0)
            .straight(10.0)
            .bank(0.3)
            .turn(20.0, 1.0)
            .build();
        let kerb = [1.0, 0.1, 0.1, 1.0];
        let deck = Profile::ribbon(8.0);
        let rail = Profile::polyline(&[
            Vec2::new(4.0, 0.0),
            Vec2::new(4.0, 0.5),
            Vec2::new(4.5, 0.5),
        ])
        .with_color(kerb);
        let road = sweep(
            &deck.clone().combined(&rail),
            &path,
            &SweepOptions::default(),
        );
        no_degenerates_and_normals_agree(&road, 0.9);
        assert_eq!(road.colors.len(), road.vertex_count());
        assert!(road.colors.contains(&kerb));
        // The deck's first vertices: left edge at +X (left of heading +Z).
        assert!((v3(road.positions[0]) - Vec3::new(4.0, 0.0, 0.0)).length() < 1e-5);
        assert!(v3(road.normals[0]).dot(Vec3::Y) > 0.999);
        // At the end of the banked turn the deck leans by the bank.
        let end = path.sample(path.length());
        assert!((end.normal.dot(Vec3::Y) - 0.3_f32.cos()).abs() < 1e-3);
        let per_ring = 2 + 4;
        let deck_end = v3(road.normals[road.vertex_count() - per_ring]);
        assert!((deck_end - end.normal).length() < 1e-4);
        // A solid deck with a solid kerb on it: both pieces are capped,
        // so the two together are closed.
        let slab = Profile::rectangle(8.0, 0.3).translated(Vec2::new(0.0, -0.15));
        let block = Profile::rectangle(0.4, 0.4).translated(Vec2::new(4.2, 0.0));
        let capped = SweepOptions {
            cap_start: true,
            cap_end: true,
            ..SweepOptions::default()
        };
        let flat = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .step(1.0)
            .straight(10.0)
            .turn(20.0, 1.0)
            .build();
        let solid = sweep(&slab.combined(&block), &flat, &capped);
        assert!(is_watertight(&solid));
        // Area times the distance each piece's centroid travels: the
        // block rides 4.2 m outside a radius-twenty bend.
        let expected = 8.0 * 0.3 * 30.0 + 0.16 * (10.0 + 24.2);
        let volume = signed_volume(&solid);
        assert!(
            (volume - expected).abs() < 0.01 * expected,
            "{volume} vs {expected}"
        );
        // An open strip alone is never capped, whatever is asked.
        assert_eq!(
            sweep(&deck, &path, &capped).triangle_count(),
            2 * (path.point_count() - 1)
        );
        // Sweeping a range covers just that stretch.
        let dashes = sweep(
            &Profile::ribbon(0.2),
            &path,
            &SweepOptions {
                range: Some((2.0, 5.0)),
                ..SweepOptions::default()
            },
        );
        let (low, high) = dashes.bounds().unwrap();
        assert!((low[2] - 2.0).abs() < 1e-4 && (high[2] - 5.0).abs() < 1e-4);
        // Texture `v` follows distance along the path, so two pieces of
        // one road meet with the same `v` at their shared edge.
        let piece = |from: f32, to: f32| {
            let options = SweepOptions {
                range: Some((from, to)),
                uv_per_metre: 0.5,
                ..SweepOptions::default()
            };
            sweep(&Profile::ribbon(2.0), &path, &options)
        };
        let (first, second) = (piece(0.0, 14.0), piece(14.0, 30.0));
        assert_eq!(first.uv0[first.uv0.len() - 1][1], 7.0);
        assert_eq!(second.uv0[0][1], 7.0);
        assert_eq!(
            first.positions[first.positions.len() - 2],
            second.positions[0]
        );
        // A tint fades the strip out along its length.
        let fading = SweepOptions {
            tint: vec![(0.0, [1.0, 1.0, 1.0, 1.0]), (1.0, [1.0, 1.0, 1.0, 0.0])],
            ..SweepOptions::default()
        };
        let trail = sweep(
            &Profile::ribbon(1.0).with_color([0.5, 1.0, 1.0, 1.0]),
            &path,
            &fading,
        );
        assert_eq!(trail.colors[0], [0.5, 1.0, 1.0, 1.0]);
        assert_eq!(trail.colors[trail.colors.len() - 1], [0.5, 1.0, 1.0, 0.0]);
        let middle = trail.colors[trail.colors.len() / 2][3];
        assert!(middle > 0.2 && middle < 0.8);
        // Three-metre dashes with two-metre gaps along the ten-metre
        // straight: two of them, two triangles each.
        let options = SweepOptions {
            range: Some((0.0, 10.0)),
            ..SweepOptions::default()
        };
        let lane = sweep_dashed(&Profile::ribbon(0.2), &path, &options, 3.0, 2.0);
        assert_eq!(lane.validate(), Ok(()));
        assert_eq!(lane.triangle_count(), 4);
        let (low, high) = lane.bounds().unwrap();
        assert!(low[2].abs() < 1e-4 && (high[2] - 8.0).abs() < 1e-4);
    }

    #[test]
    fn sweeping_into_a_kept_mesh_matches_a_fresh_sweep_and_reuses_its_memory() {
        let options = SweepOptions {
            cap_start: true,
            cap_end: true,
            uv_per_metre: 1.0,
            ..SweepOptions::default()
        };
        let profile = Profile::circle(0.1, 8);
        let mut rope = Path::from_points(&[Vec3::ZERO, Vec3::X], Vec3::Y, false);
        let mut mesh = MeshData::default();
        let mut scratch = SweepScratch::default();
        let mut points = vec![Vec3::ZERO; 24];
        let mut capacity = (0, 0);
        for frame in 0..4 {
            // A hanging rope that swings a little each frame.
            for (k, p) in points.iter_mut().enumerate() {
                let x = k as f32 * 0.25;
                *p = Vec3::new(
                    x,
                    -0.4 * (x * 0.55).sin() - 0.02 * frame as f32 * x,
                    0.1 * frame as f32 * (x * 0.5).sin(),
                );
            }
            rope.set_points(&points, Vec3::Y);
            sweep_into(&mut mesh, &mut scratch, &profile, &rope, &options);
            let fresh = sweep(
                &profile,
                &Path::from_points(&points, Vec3::Y, false),
                &options,
            );
            // The two routes round differently in the last bits, no more.
            assert_eq!(mesh.indices, fresh.indices, "frame {frame}");
            assert_eq!(mesh.uv0.len(), fresh.uv0.len());
            assert_eq!(mesh.tangents.len(), fresh.tangents.len());
            for (a, b) in mesh.positions.iter().zip(&fresh.positions) {
                assert!(
                    (v3(*a) - v3(*b)).length() < 1e-5,
                    "frame {frame}: {a:?} vs {b:?}"
                );
            }
            for (a, b) in mesh.normals.iter().zip(&fresh.normals) {
                assert!(v3(*a).dot(v3(*b)) > 0.9999);
            }
            assert!(is_watertight(&mesh));
            if frame == 1 {
                capacity = (mesh.positions.capacity(), mesh.indices.capacity());
            } else if frame > 1 {
                assert_eq!(
                    (mesh.positions.capacity(), mesh.indices.capacity()),
                    capacity
                );
            }
        }
        // A sweep that no longer has anything to draw leaves no stale mesh.
        sweep_into(
            &mut mesh,
            &mut scratch,
            &profile,
            &Path::from_points(&[], Vec3::Y, false),
            &options,
        );
        assert!(mesh.is_empty() && mesh.normals.is_empty());
    }

    #[test]
    fn a_mesh_bent_along_a_path_follows_it() {
        use crate::primitives;
        // A fence panel: two metres long along +Z, a metre tall, thin,
        // with enough cuts along its length to bend.
        let mut panel = primitives::cuboid_subdivided(Vec3::new(0.1, 1.0, 2.0), [1, 1, 8]);
        crate::ops::transform(
            &mut panel,
            &Mat4::from_translation(Vec3::new(0.0, 0.5, 1.0)),
        );
        // Along a straight path it is only moved.
        let straight = PathBuilder::new(Vec3::new(5.0, 0.0, 0.0), Vec3::Z, Vec3::Y)
            .straight(10.0)
            .build();
        let moved = bend(&panel, &straight, 3.0);
        for (a, b) in panel.positions.iter().zip(&moved.positions) {
            assert!((v3(*a) + Vec3::new(5.0, 0.0, 3.0) - v3(*b)).length() < 1e-5);
        }
        assert_eq!(moved.normals, panel.normals);
        // Round a quarter circle of radius ten, eight panels fill the arc
        // (15.7 m) end to end, facing outward.
        let quarter = PathBuilder::new(Vec3::ZERO, Vec3::Z, Vec3::Y)
            .step(0.1)
            .turn(10.0, core::f32::consts::FRAC_PI_2)
            .build();
        let fence = bend_repeated(&panel, &quarter, 0.0, quarter.length());
        assert_eq!(fence.vertex_count(), 8 * panel.vertex_count());
        assert_eq!(fence.validate(), Ok(()));
        // Each panel is still a closed solid (together they are not one
        // surface: neighbours touch face to face).
        assert!(is_watertight(&bend(&panel, &quarter, 4.0)));
        let expected = 0.1 * 1.0 * quarter.length();
        assert!((signed_volume(&fence) - expected).abs() < 0.01 * expected);
        // Every vertex sits on the arc's band: ten metres (give or take
        // the panel's half thickness) from the turn's centre.
        let centre = Vec3::new(10.0, 0.0, 0.0);
        for p in &fence.positions {
            let radius = (Vec3::new(p[0], 0.0, p[2]) - centre).length();
            assert!((radius - 10.0).abs() < 0.06, "{radius}");
            assert!(p[1] > -1e-4 && p[1] < 1.0001);
        }
        // The far end stands at the end of the path, facing along it.
        let (low, high) = fence.bounds().unwrap();
        assert!(
            (high[0] - 10.0).abs() < 0.01 && low[2] > -0.06,
            "{low:?} {high:?}"
        );
        assert_eq!(
            bend_repeated(&primitives::quad(Vec2::new(1.0, 1.0)), &quarter, 0.0, 5.0)
                .vertex_count(),
            0
        );
    }

    #[test]
    fn extrusions_with_holes_are_closed_solids() {
        let outline = [
            Vec2::new(0.0, 0.0),
            Vec2::new(4.0, 0.0),
            Vec2::new(4.0, 3.0),
            Vec2::new(0.0, 3.0),
        ];
        let hole = vec![
            Vec2::new(1.0, 1.0),
            Vec2::new(2.0, 1.0),
            Vec2::new(2.0, 2.0),
            Vec2::new(1.0, 2.0),
        ];
        let solid = extrude(&outline, std::slice::from_ref(&hole), 2.0);
        no_degenerates_and_normals_agree(&solid, 0.999);
        assert!(is_watertight(&solid));
        assert!((signed_volume(&solid) - (12.0 - 1.0) * 2.0).abs() < 1e-3);
        // Winding of the input does not matter.
        let reversed: Vec<Vec2> = outline.iter().rev().copied().collect();
        let again = extrude(&reversed, &[hole], 2.0);
        assert!((signed_volume(&again) - 22.0).abs() < 1e-3);
        let (low, high) = solid.bounds().unwrap();
        assert_eq!((low, high), ([0.0, 0.0, 0.0], [4.0, 2.0, 3.0]));
        // The same outline laid flat: its area, facing up.
        let hole = vec![
            Vec2::new(1.0, 1.0),
            Vec2::new(2.0, 1.0),
            Vec2::new(2.0, 2.0),
            Vec2::new(1.0, 2.0),
        ];
        let floor = polygon(&outline, &[hole]);
        no_degenerates_and_normals_agree(&floor, 0.999);
        assert!((crate::ops::surface_area(&floor) - 11.0).abs() < 1e-4);
        assert_eq!(floor.uv0[2], [4.0, 3.0]);
    }

    #[test]
    fn a_lathe_and_a_loft_make_the_solids_they_describe() {
        // A cone frustum with both ends closed by poles.
        let profile = [
            Vec2::new(0.0, 2.0),
            Vec2::new(1.0, 2.0),
            Vec2::new(2.0, 0.0),
            Vec2::new(0.0, 0.0),
        ];
        let solid = lathe(&profile, 48, TAU);
        assert_eq!(solid.validate(), Ok(()));
        assert!(is_watertight(&solid));
        let exact = core::f32::consts::PI * 2.0 / 3.0 * (1.0 + 2.0 + 4.0);
        assert!((signed_volume(&solid) - exact).abs() < 0.01 * exact);

        // A square lofted to a smaller square higher up: a frustum.
        let square = Profile::rectangle(2.0, 2.0);
        let small = Profile::rectangle(1.0, 1.0);
        let up = |y: f32| Frame::new(Vec3::new(0.0, y, 0.0), Vec3::Y, Vec3::Z).to_mat4();
        let frustum = loft(&[(square, up(0.0)), (small, up(3.0))], true, true);
        assert!(is_watertight(&frustum));
        let exact = 3.0 / 3.0 * (4.0 + 1.0 + 2.0);
        assert!(
            (signed_volume(&frustum) - exact).abs() < 1e-3,
            "{}",
            signed_volume(&frustum)
        );
    }
}
