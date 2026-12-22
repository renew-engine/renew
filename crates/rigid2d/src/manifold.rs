//! The narrowphase: contact manifolds between pairs of shapes.
//!
//! Every routine works in the frame of shape A and returns a manifold of at
//! most two points in world space, with the normal pointing from A to B and
//! a feature id per point that names the pair of features (vertices, edges)
//! that produced it, so the solver can carry impulses from one step to the
//! next. Points are reported up to the speculative distance apart, which is
//! what lets the solver stop a closing pair before it overlaps.

use renew_fixed::{Fine, Fixed, Vec2};

use crate::distance::{DistanceInput, SimplexCache, segment_distance, shape_distance};
use crate::geometry::{
    Capsule, ChainSegment, Circle, Geometry, MAX_POLYGON_VERTICES, Polygon, Segment, ShapeProxy,
};
use crate::math::Xf;

/// One point of a contact manifold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ManifoldPoint {
    /// World point midway between the two surfaces.
    pub point: Vec2,
    /// The point relative to body A's centre of mass, world orientation.
    pub anchor_a: Vec2,
    /// The point relative to body B's centre of mass, world orientation.
    pub anchor_b: Vec2,
    /// Gap between the surfaces along the normal; negative when overlapping.
    pub separation: Fixed,
    /// Which features produced the point; stable while they keep touching.
    pub id: u16,
    /// Whether the point matched one from the previous step.
    pub persisted: bool,
    pub(crate) normal_impulse: Fine,
    pub(crate) tangent_impulse: Fine,
    pub(crate) total_normal_impulse: Fine,
    pub(crate) normal_velocity: Fine,
}

impl ManifoldPoint {
    /// Normal impulse of the last substep, N·s (multiply by substeps per
    /// second for a force).
    #[must_use]
    pub fn normal_impulse(&self) -> Fixed {
        self.normal_impulse.to_fixed()
    }

    /// Friction impulse of the last substep, N·s.
    #[must_use]
    pub fn tangent_impulse(&self) -> Fixed {
        self.tangent_impulse.to_fixed()
    }

    /// Normal impulse applied over the whole last step, N·s.
    #[must_use]
    pub fn total_normal_impulse(&self) -> Fixed {
        self.total_normal_impulse.to_fixed()
    }

    /// Closing speed along the normal before the solve, m/s (positive when
    /// approaching).
    #[must_use]
    pub fn approach_speed(&self) -> Fixed {
        (-self.normal_velocity).to_fixed()
    }
}

/// The contact between two shapes: a normal and up to two points.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Manifold {
    /// Unit normal in world space, from shape A toward shape B.
    pub normal: Vec2,
    /// The points; only the first `count` are meaningful.
    pub points: [ManifoldPoint; 2],
    /// Number of points.
    pub count: usize,
    pub(crate) rolling_impulse: Fine,
}

impl Manifold {
    /// The points in use.
    #[must_use]
    pub fn points(&self) -> &[ManifoldPoint] {
        &self.points[..self.count]
    }
}

/// Distances the narrowphase works to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Tolerance {
    pub linear_slop: Fixed,
    pub speculative: Fixed,
}

fn make_id(a: usize, b: usize) -> u16 {
    (((a & 0xFF) as u16) << 8) | ((b & 0xFF) as u16)
}

/// A manifold in A's frame before it is placed in the world.
#[derive(Clone, Copy, Debug, Default)]
struct Local {
    normal: Vec2,
    points: [(Vec2, Fixed, u16); 2],
    count: usize,
}

impl Local {
    fn push(&mut self, point: Vec2, separation: Fixed, id: u16) {
        if self.count < 2 {
            self.points[self.count] = (point, separation, id);
            self.count += 1;
        }
    }

    /// Places the manifold in the world. Anchors are relative to the body
    /// origins here; the contact update moves them to the centres of mass.
    fn finish(&self, xf_a: &Xf, xf_b: &Xf) -> Manifold {
        let mut m = Manifold {
            normal: xf_a.rotate(self.normal),
            ..Manifold::default()
        };
        for i in 0..self.count {
            let (p, separation, id) = self.points[i];
            let anchor_a = xf_a.rotate(p);
            let point = anchor_a + xf_a.p;
            m.points[i] = ManifoldPoint {
                point,
                anchor_a,
                anchor_b: point - xf_b.p,
                separation,
                id,
                ..ManifoldPoint::default()
            };
        }
        m.count = self.count;
        m
    }
}

/// Unit vector and length, with a fallback direction for zero.
fn dir_len(v: Vec2, fallback: Vec2) -> (Vec2, Fixed) {
    match v.normalize() {
        Some(n) => (n, v.length()),
        None => (fallback, Fixed::ZERO),
    }
}

fn left_perp(v: Vec2) -> Vec2 {
    Vec2::new(-v.y, v.x)
}

fn right_perp(v: Vec2) -> Vec2 {
    Vec2::new(v.y, -v.x)
}

/// `a + (b - a) * t`, unclamped.
fn lerp(a: Vec2, b: Vec2, t: Fixed) -> Vec2 {
    a + (b - a) * t
}

/// Whether two geometry kinds collide, and if so whether the pair must be
/// swapped so the first is the primary shape of the routine.
pub(crate) fn pair_order(a: &Geometry, b: &Geometry) -> Option<bool> {
    let ka = a.kind_index();
    let kb = b.kind_index();
    let thin = |k: u8| k == 2 || k == 4;
    if thin(ka) && thin(kb) {
        return None;
    }
    Some(ka < kb)
}

/// The manifold between two shapes in primary order (see [`pair_order`]).
pub(crate) fn collide(
    a: &Geometry,
    xf_a: &Xf,
    b: &Geometry,
    xf_b: &Xf,
    tol: &Tolerance,
    cache: &mut SimplexCache,
) -> Manifold {
    let local = match (a, b) {
        (Geometry::Circle(ca), Geometry::Circle(cb)) => circles(ca, xf_a, cb, xf_b, tol),
        (Geometry::Capsule(ca), Geometry::Circle(cb)) => capsule_circle(ca, xf_a, cb, xf_b, tol),
        (Geometry::Capsule(ca), Geometry::Capsule(cb)) => capsules(ca, xf_a, cb, xf_b, tol),
        (Geometry::Segment(sa), Geometry::Circle(cb)) => {
            capsule_circle(&segment_capsule(sa), xf_a, cb, xf_b, tol)
        }
        (Geometry::Segment(sa), Geometry::Capsule(cb)) => {
            capsules(&segment_capsule(sa), xf_a, cb, xf_b, tol)
        }
        (Geometry::Polygon(pa), Geometry::Circle(cb)) => polygon_circle(pa, xf_a, cb, xf_b, tol),
        (Geometry::Polygon(pa), Geometry::Capsule(cb)) => {
            polygons(pa, xf_a, &capsule_polygon(cb), xf_b, tol)
        }
        (Geometry::Polygon(pa), Geometry::Segment(sb)) => {
            polygons(pa, xf_a, &capsule_polygon(&segment_capsule(sb)), xf_b, tol)
        }
        (Geometry::Polygon(pa), Geometry::Polygon(pb)) => polygons(pa, xf_a, pb, xf_b, tol),
        (Geometry::ChainSegment(sa), Geometry::Circle(cb)) => chain_circle(sa, xf_a, cb, xf_b, tol),
        (Geometry::ChainSegment(sa), Geometry::Capsule(cb)) => {
            chain_polygon(sa, xf_a, &capsule_polygon(cb), xf_b, tol, cache)
        }
        (Geometry::ChainSegment(sa), Geometry::Polygon(pb)) => {
            chain_polygon(sa, xf_a, pb, xf_b, tol, cache)
        }
        _ => Local::default(),
    };
    local.finish(xf_a, xf_b)
}

fn segment_capsule(s: &Segment) -> Capsule {
    Capsule::new(s.point1, s.point2, Fixed::ZERO)
}

/// A capsule as a two-vertex rounded polygon.
pub(crate) fn capsule_polygon(c: &Capsule) -> Polygon {
    Polygon::from_convex_ccw(&[c.center1, c.center2], c.radius)
}

fn circles(ca: &Circle, xf_a: &Xf, cb: &Circle, xf_b: &Xf, tol: &Tolerance) -> Local {
    let xf = xf_a.inv_mul(xf_b);
    let pa = ca.center;
    let pb = xf.apply(cb.center);
    let (normal, distance) = dir_len(pb - pa, Vec2::Y);
    let separation = distance - ca.radius - cb.radius;
    let mut out = Local::default();
    if separation > tol.speculative {
        return out;
    }
    let c1 = pa + normal * ca.radius;
    let c2 = pb - normal * cb.radius;
    out.normal = normal;
    out.push(lerp(c1, c2, Fixed::HALF), separation, 0);
    out
}

fn capsule_circle(ca: &Capsule, xf_a: &Xf, cb: &Circle, xf_b: &Xf, tol: &Tolerance) -> Local {
    let xf = xf_a.inv_mul(xf_b);
    let pb = xf.apply(cb.center);
    let p1 = ca.center1;
    let p2 = ca.center2;
    let e = p2 - p1;
    let s1 = (pb - p1).dot(e);
    let s2 = (p2 - pb).dot(e);
    let pa = if s1 <= Fixed::ZERO {
        p1
    } else if s2 <= Fixed::ZERO {
        p2
    } else {
        p1 + e * s1.div_or_zero(e.dot(e))
    };
    let fallback = right_perp(e).normalize().unwrap_or(Vec2::Y);
    let (normal, distance) = dir_len(pb - pa, fallback);
    let separation = distance - ca.radius - cb.radius;
    let mut out = Local::default();
    if separation > tol.speculative {
        return out;
    }
    let c1 = pa + normal * ca.radius;
    let c2 = pb - normal * cb.radius;
    out.normal = normal;
    out.push(lerp(c1, c2, Fixed::HALF), separation, 0);
    out
}

fn polygon_circle(pa: &Polygon, xf_a: &Xf, cb: &Circle, xf_b: &Xf, tol: &Tolerance) -> Local {
    let xf = xf_a.inv_mul(xf_b);
    let c = xf.apply(cb.center);
    let ra = pa.radius;
    let rb = cb.radius;
    let radius = ra + rb;
    let n = pa.count as usize;
    let mut normal_index = 0;
    let mut separation = Fixed::MIN;
    for i in 0..n {
        let s = pa.normals[i].dot(c - pa.vertices[i]);
        if s > separation {
            separation = s;
            normal_index = i;
        }
    }
    let mut out = Local::default();
    if separation - radius > tol.speculative {
        return out;
    }
    let v1 = pa.vertices[normal_index];
    let v2 = pa.vertices[if normal_index + 1 < n {
        normal_index + 1
    } else {
        0
    }];
    let u1 = (c - v1).dot(v2 - v1);
    let u2 = (c - v2).dot(v1 - v2);
    let vertex = if u1 < Fixed::ZERO && separation > Fixed::ZERO {
        Some(v1)
    } else if u2 < Fixed::ZERO && separation > Fixed::ZERO {
        Some(v2)
    } else {
        None
    };
    let (normal, ca, cbp) = if let Some(v) = vertex {
        let (normal, distance) = dir_len(c - v, pa.normals[normal_index]);
        if distance - radius > tol.speculative {
            return out;
        }
        (normal, v + normal * ra, c - normal * rb)
    } else {
        let normal = pa.normals[normal_index];
        let face = (c - v1).dot(normal);
        (normal, c + normal * (ra - face), c - normal * rb)
    };
    out.normal = normal;
    out.push(lerp(ca, cbp, Fixed::HALF), (cbp - ca).dot(normal), 0);
    out
}

fn capsules(ca: &Capsule, xf_a: &Xf, cb: &Capsule, xf_b: &Xf, tol: &Tolerance) -> Local {
    let xf = xf_a.inv_mul(xf_b);
    let p1 = ca.center1;
    let q1 = ca.center2;
    let p2 = xf.apply(cb.center1);
    let q2 = xf.apply(cb.center2);
    let ra = ca.radius;
    let rb = cb.radius;
    let radius = ra + rb;
    let sd = segment_distance(p1, q1, p2, q2);
    let max_distance = radius + tol.speculative;
    let mut out = Local::default();
    if sd.distance_squared > max_distance * max_distance {
        return out;
    }
    let distance = (sd.closest2 - sd.closest1).length();
    let d1 = q1 - p1;
    let d2 = q2 - p2;
    let eps = Fixed::from_bits(4);
    if let (Some((u1, length1)), Some((u2, length2))) =
        (d1.normalize_and_length(), d2.normalize_and_length())
    {
        let fp2 = (p2 - p1).dot(u1);
        let fq2 = (q2 - p1).dot(u1);
        let outside_a =
            (fp2 <= Fixed::ZERO && fq2 <= Fixed::ZERO) || (fp2 >= length1 && fq2 >= length1);
        let fp1 = (p1 - p2).dot(u2);
        let fq1 = (q1 - p2).dot(u2);
        let outside_b =
            (fp1 <= Fixed::ZERO && fq1 <= Fixed::ZERO) || (fp1 >= length2 && fq1 >= length2);
        if !outside_a && !outside_b {
            let side = |origin: Vec2, normal: Vec2, a: Vec2, b: Vec2| -> (Vec2, Fixed) {
                let s1 = (a - origin).dot(normal);
                let s2 = (b - origin).dot(normal);
                let pos = s1.min(s2);
                let neg = (-s1).min(-s2);
                if pos > neg {
                    (normal, pos)
                } else {
                    (-normal, neg)
                }
            };
            let (normal_a, separation_a) = side(p1, left_perp(u1), p2, q2);
            let (normal_b, separation_b) = side(p2, left_perp(u2), p1, q1);
            // Clip the other segment to the reference segment's extent along
            // its direction (from `lo` = 0 to `hi` = length).
            let clip = |mut cp: Vec2, mut cq: Vec2, fp: Fixed, fq: Fixed, length: Fixed| {
                let p0 = cp;
                let q0 = cq;
                if fp < Fixed::ZERO && fq - fp > eps {
                    cp = lerp(p0, q0, (-fp).div_or_zero(fq - fp));
                } else if fq < Fixed::ZERO && fp - fq > eps {
                    cq = lerp(q0, p0, (-fq).div_or_zero(fp - fq));
                }
                if fp > length && fp - fq > eps {
                    cp = lerp(p0, q0, (fp - length).div_or_zero(fp - fq));
                } else if fq > length && fq - fp > eps {
                    cq = lerp(q0, p0, (fq - length).div_or_zero(fq - fp));
                }
                (cp, cq)
            };
            let slack = distance + tol.linear_slop;
            if separation_a + tol.linear_slop / Fixed::from_int(10) >= separation_b {
                let (cp, cq) = clip(p2, q2, fp2, fq2, length1);
                let sp = (cp - p1).dot(normal_a);
                let sq = (cq - p1).dot(normal_a);
                if sp <= slack || sq <= slack {
                    out.normal = normal_a;
                    let a = cp + normal_a * ((ra - rb - sp) * Fixed::HALF);
                    let b = cq + normal_a * ((ra - rb - sq) * Fixed::HALF);
                    push_if_close(&mut out, a, sp - radius, make_id(0, 0), tol);
                    push_if_close(&mut out, b, sq - radius, make_id(0, 1), tol);
                }
            } else {
                let (cp, cq) = clip(p1, q1, fp1, fq1, length2);
                let sp = (cp - p2).dot(normal_b);
                let sq = (cq - p2).dot(normal_b);
                if sp <= slack || sq <= slack {
                    out.normal = -normal_b;
                    let a = cp + normal_b * ((rb - ra - sp) * Fixed::HALF);
                    let b = cq + normal_b * ((rb - ra - sq) * Fixed::HALF);
                    push_if_close(&mut out, a, sp - radius, make_id(1, 0), tol);
                    push_if_close(&mut out, b, sq - radius, make_id(1, 1), tol);
                }
            }
        }
    }
    if out.count == 0 {
        let fallback = left_perp(d1).normalize().unwrap_or(Vec2::Y);
        let (normal, _) = dir_len(sd.closest2 - sd.closest1, fallback);
        let c1 = sd.closest1 + normal * ra;
        let c2 = sd.closest2 - normal * rb;
        let i1 = usize::from(sd.fraction1 != Fixed::ZERO);
        let i2 = usize::from(sd.fraction2 != Fixed::ZERO);
        out.normal = normal;
        out.push(
            lerp(c1, c2, Fixed::HALF),
            distance - radius,
            make_id(i1, i2),
        );
    }
    out
}

fn push_if_close(out: &mut Local, point: Vec2, separation: Fixed, id: u16, tol: &Tolerance) {
    if separation <= tol.speculative {
        out.push(point, separation, id);
    }
}

/// A polygon's vertices and normals in another frame.
#[derive(Clone, Copy)]
struct Poly {
    v: [Vec2; MAX_POLYGON_VERTICES],
    n: [Vec2; MAX_POLYGON_VERTICES],
    count: usize,
    radius: Fixed,
}

impl Poly {
    fn of(p: &Polygon) -> Self {
        Self {
            v: p.vertices,
            n: p.normals,
            count: p.count as usize,
            radius: p.radius,
        }
    }

    fn moved(p: &Polygon, xf: &Xf) -> Self {
        let mut out = Self::of(p);
        for i in 0..out.count {
            out.v[i] = xf.apply(p.vertices[i]);
            out.n[i] = xf.rotate(p.normals[i]);
        }
        out
    }

    fn next(&self, i: usize) -> usize {
        if i + 1 < self.count { i + 1 } else { 0 }
    }
}

/// The edge of `p1` along whose normal `p2` is farthest out, and that
/// distance.
fn max_separation(p1: &Poly, p2: &Poly) -> (usize, Fixed) {
    let mut best = 0;
    let mut best_sep = Fixed::MIN;
    for i in 0..p1.count {
        let n = p1.n[i];
        let v = p1.v[i];
        let mut s = Fixed::MAX;
        for j in 0..p2.count {
            s = s.min(n.dot(p2.v[j] - v));
        }
        if s > best_sep {
            best_sep = s;
            best = i;
        }
    }
    (best, best_sep)
}

fn polygons(pa: &Polygon, xf_a: &Xf, pb: &Polygon, xf_b: &Xf, tol: &Tolerance) -> Local {
    let xf = xf_a.inv_mul(xf_b);
    let a = Poly::of(pa);
    let b = Poly::moved(pb, &xf);
    let (edge_a, separation_a) = max_separation(&a, &b);
    let (edge_b, separation_b) = max_separation(&b, &a);
    let radius = a.radius + b.radius;
    let mut out = Local::default();
    if separation_a > tol.speculative + radius || separation_b > tol.speculative + radius {
        return out;
    }
    let flip = separation_b > separation_a + tol.linear_slop / Fixed::from_int(10);
    let separation = separation_a.max(separation_b);
    if separation > tol.linear_slop / Fixed::from_int(10) {
        // Separated: the closest features may be two vertices, which the
        // clipper below would mistake for faces.
        let i11 = edge_a;
        let i12 = a.next(i11);
        let i21 = edge_b;
        let i22 = b.next(i21);
        let v11 = a.v[i11];
        let v12 = a.v[i12];
        let v21 = b.v[i21];
        let v22 = b.v[i22];
        let sd = segment_distance(v11, v12, v21, v22);
        let at_end = |f: Fixed| f == Fixed::ZERO || f == Fixed::ONE;
        if at_end(sd.fraction1) && at_end(sd.fraction2) {
            let (ia, va) = if sd.fraction1 == Fixed::ZERO {
                (i11, v11)
            } else {
                (i12, v12)
            };
            let (ib, vb) = if sd.fraction2 == Fixed::ZERO {
                (i21, v21)
            } else {
                (i22, v22)
            };
            let distance = (vb - va).length();
            if distance > tol.speculative + radius {
                return out;
            }
            let (normal, _) = dir_len(vb - va, a.n[i11]);
            let c1 = va + normal * a.radius;
            let c2 = vb - normal * b.radius;
            out.normal = normal;
            out.push(
                lerp(c1, c2, Fixed::HALF),
                distance - radius,
                make_id(ia, ib),
            );
            return out;
        }
    }
    clip_polygons(&a, &b, edge_a, edge_b, flip, tol)
}

/// Clips the incident edge against the reference edge's side planes.
fn clip_polygons(
    a: &Poly,
    b: &Poly,
    edge_a: usize,
    edge_b: usize,
    flip: bool,
    tol: &Tolerance,
) -> Local {
    let (p1, p2, i11, i21) = if flip {
        (b, a, edge_b, edge_a)
    } else {
        (a, b, edge_a, edge_b)
    };
    let i12 = p1.next(i11);
    // The incident edge: the edge of p2 most anti-parallel to the
    // reference normal.
    let normal = p1.n[i11];
    let mut i21 = i21;
    {
        let mut min_dot = Fixed::MAX;
        for j in 0..p2.count {
            let d = normal.dot(p2.n[j]);
            if d < min_dot {
                min_dot = d;
                i21 = j;
            }
        }
    }
    let i22 = p2.next(i21);
    let v11 = p1.v[i11];
    let v12 = p1.v[i12];
    let v21 = p2.v[i21];
    let v22 = p2.v[i22];
    let tangent = left_perp(normal);
    let lower1 = Fixed::ZERO;
    let upper1 = (v12 - v11).dot(tangent);
    // The incident edge runs against the tangent (both polygons wind CCW).
    let upper2 = (v21 - v11).dot(tangent);
    let lower2 = (v22 - v11).dot(tangent);
    let mut out = Local::default();
    if upper2 < lower1 || upper1 < lower2 {
        return out;
    }
    let span = upper2 - lower2;
    let eps = Fixed::from_bits(4);
    let v_lower = if lower2 < lower1 && span > eps {
        lerp(v22, v21, (lower1 - lower2).div_or_zero(span))
    } else {
        v22
    };
    let v_upper = if upper2 > upper1 && span > eps {
        lerp(v22, v21, (upper1 - lower2).div_or_zero(span))
    } else {
        v21
    };
    let separation_lower = (v_lower - v11).dot(normal);
    let separation_upper = (v_upper - v11).dot(normal);
    let r1 = p1.radius;
    let r2 = p2.radius;
    let lower = v_lower + normal * ((r1 - r2 - separation_lower) * Fixed::HALF);
    let upper = v_upper + normal * ((r1 - r2 - separation_upper) * Fixed::HALF);
    let radius = r1 + r2;
    if flip {
        out.normal = -normal;
        push_if_close(
            &mut out,
            upper,
            separation_upper - radius,
            make_id(i21, i12),
            tol,
        );
        push_if_close(
            &mut out,
            lower,
            separation_lower - radius,
            make_id(i22, i11),
            tol,
        );
    } else {
        out.normal = normal;
        push_if_close(
            &mut out,
            lower,
            separation_lower - radius,
            make_id(i11, i22),
            tol,
        );
        push_if_close(
            &mut out,
            upper,
            separation_upper - radius,
            make_id(i12, i21),
            tol,
        );
    }
    out
}

/// A chain link seen in the orientation the smooth rules are written in:
/// travelling from `p1` to `p2`, the open side (and the normal) is to the
/// right. A [`ChainSegment`] is solid to the right of its own direction, so
/// it is read backwards.
struct Smooth {
    p1: Vec2,
    p2: Vec2,
    edge1: Vec2,
    normal0: Vec2,
    normal1: Vec2,
    normal2: Vec2,
    convex1: bool,
    convex2: bool,
}

impl Smooth {
    fn of(s: &ChainSegment) -> Self {
        let p1 = s.segment.point2;
        let p2 = s.segment.point1;
        let ghost1 = s.ghost2;
        let ghost2 = s.ghost1;
        let edge1 = (p2 - p1).normalize().unwrap_or(Vec2::X);
        let edge0 = (p1 - ghost1).normalize().unwrap_or(edge1);
        let edge2 = (ghost2 - p2).normalize().unwrap_or(edge1);
        let convex_tol = Fixed::from_ratio(1, 100);
        Self {
            p1,
            p2,
            edge1,
            normal0: right_perp(edge0),
            normal1: right_perp(edge1),
            normal2: right_perp(edge2),
            convex1: edge0.cross(edge1) >= convex_tol,
            convex2: edge1.cross(edge2) >= convex_tol,
        }
    }
}

#[derive(PartialEq, Eq)]
enum NormalClass {
    /// Another link owns this direction.
    Skip,
    /// The direction is in this link's cone.
    Admit,
    /// Use the link's own normal instead.
    Snap,
}

fn classify(s: &Smooth, normal: Vec2) -> NormalClass {
    let sin_tol = Fixed::from_ratio(1, 100);
    if normal.dot(s.edge1) <= Fixed::ZERO {
        if s.convex1 {
            if normal.cross(s.normal0) > sin_tol {
                NormalClass::Skip
            } else {
                NormalClass::Admit
            }
        } else {
            NormalClass::Snap
        }
    } else if s.convex2 {
        if s.normal2.cross(normal) > sin_tol {
            NormalClass::Skip
        } else {
            NormalClass::Admit
        }
    } else {
        NormalClass::Snap
    }
}

fn chain_circle(sa: &ChainSegment, xf_a: &Xf, cb: &Circle, xf_b: &Xf, tol: &Tolerance) -> Local {
    let xf = xf_a.inv_mul(xf_b);
    let pb = xf.apply(cb.center);
    let p1 = sa.segment.point2;
    let p2 = sa.segment.point1;
    let prev = sa.ghost2;
    let next = sa.ghost1;
    let e = p2 - p1;
    let mut out = Local::default();
    // One-sided.
    if right_perp(e).dot(pb - p1) < Fixed::ZERO {
        return out;
    }
    let u = e.dot(p2 - pb);
    let v = e.dot(pb - p1);
    let pa = if v <= Fixed::ZERO {
        // In the Voronoi region of the previous link?
        if (p1 - prev).dot(p1 - pb) > Fixed::ZERO {
            return out;
        }
        p1
    } else if u <= Fixed::ZERO {
        if (next - p2).dot(pb - p2) > Fixed::ZERO {
            return out;
        }
        p2
    } else {
        p1 + e * v.div_or_zero(e.dot(e))
    };
    let fallback = right_perp(e).normalize().unwrap_or(Vec2::Y);
    let (normal, distance) = dir_len(pb - pa, fallback);
    let separation = distance - cb.radius;
    if separation > tol.speculative {
        return out;
    }
    let c2 = pb - normal * cb.radius;
    out.normal = normal;
    out.push(lerp(pa, c2, Fixed::HALF), separation, 0);
    out
}

/// Two-point clip of incident segment `b1 → b2` against reference segment
/// `a1 → a2` with normal `normal`.
fn clip_segments(
    a1: Vec2,
    a2: Vec2,
    b1: Vec2,
    b2: Vec2,
    normal: Vec2,
    ra: Fixed,
    rb: Fixed,
    id1: u16,
    id2: u16,
    tol: &Tolerance,
) -> Local {
    let mut out = Local::default();
    let tangent = left_perp(normal);
    let lower1 = Fixed::ZERO;
    let upper1 = (a2 - a1).dot(tangent);
    let upper2 = (b1 - a1).dot(tangent);
    let lower2 = (b2 - a1).dot(tangent);
    if upper2 < lower1 || upper1 < lower2 {
        return out;
    }
    let span = upper2 - lower2;
    let eps = Fixed::from_bits(4);
    let v_lower = if lower2 < lower1 && span > eps {
        lerp(b2, b1, (lower1 - lower2).div_or_zero(span))
    } else {
        b2
    };
    let v_upper = if upper2 > upper1 && span > eps {
        lerp(b2, b1, (upper1 - lower2).div_or_zero(span))
    } else {
        b1
    };
    let separation_lower = (v_lower - a1).dot(normal);
    let separation_upper = (v_upper - a1).dot(normal);
    let lower = v_lower + normal * ((ra - rb - separation_lower) * Fixed::HALF);
    let upper = v_upper + normal * ((ra - rb - separation_upper) * Fixed::HALF);
    let radius = ra + rb;
    out.normal = normal;
    push_if_close(&mut out, lower, separation_lower - radius, id1, tol);
    push_if_close(&mut out, upper, separation_upper - radius, id2, tol);
    out
}

fn chain_polygon(
    sa: &ChainSegment,
    xf_a: &Xf,
    pb: &Polygon,
    xf_b: &Xf,
    tol: &Tolerance,
    cache: &mut SimplexCache,
) -> Local {
    let xf = xf_a.inv_mul(xf_b);
    let centroid = xf.apply(pb.centroid);
    let radius_b = pb.radius;
    let s = Smooth::of(sa);
    let (p1, p2, normal1) = (s.p1, s.p2, s.normal1);
    let mut out = Local::default();

    let behind1 = normal1.dot(centroid - p1) < Fixed::ZERO;
    let behind0 = !s.convex1 || s.normal0.dot(centroid - p1) < Fixed::ZERO;
    let behind2 = !s.convex2 || s.normal2.dot(centroid - p2) < Fixed::ZERO;
    if behind1 && behind0 && behind2 {
        return out;
    }

    let b = Poly::moved(pb, &xf);
    let count = b.count;
    let distance = shape_distance(
        &DistanceInput {
            proxy_a: ShapeProxy::new(&[p1, p2], Fixed::ZERO),
            proxy_b: ShapeProxy::new(&b.v[..count], Fixed::ZERO),
            xf_a: Xf::IDENTITY,
            xf_b: Xf::IDENTITY,
            use_radii: false,
        },
        cache,
    );
    if distance.distance > radius_b + tol.speculative {
        return out;
    }
    let n0 = if s.convex1 { s.normal0 } else { normal1 };
    let n2 = if s.convex2 { s.normal2 } else { normal1 };
    let mut incident_index: Option<usize> = None;
    let mut incident_normal: Option<usize> = None;

    if !behind1 && distance.distance > tol.linear_slop / Fixed::from_int(10) {
        if cache.count == 1 {
            // Vertex against vertex.
            let pa = distance.point_a;
            let pbp = distance.point_b;
            let (normal, _) = dir_len(pbp - pa, normal1);
            match classify(&s, normal) {
                NormalClass::Skip => return out,
                NormalClass::Admit => {
                    let ia = usize::from(cache.index_a[0]);
                    let ib = usize::from(cache.index_b[0]);
                    out.normal = normal;
                    let c2 = pbp - normal * radius_b;
                    out.push(
                        lerp(pa, c2, Fixed::HALF),
                        distance.distance - radius_b,
                        make_id(ia, ib),
                    );
                    return out;
                }
                NormalClass::Snap => incident_index = Some(usize::from(cache.index_b[0])),
            }
        } else {
            let ia1 = cache.index_a[0];
            let ia2 = cache.index_a[1];
            let ib1 = usize::from(cache.index_b[0]);
            let ib2 = usize::from(cache.index_b[1]);
            if ia1 == ia2 {
                // A vertex of the link against an edge of the polygon.
                let toward = distance.point_a - distance.point_b;
                let ib = if toward.dot(b.n[ib1]) > toward.dot(b.n[ib2]) {
                    ib1
                } else {
                    ib2
                };
                let normal_b = b.n[ib];
                match classify(&s, -normal_b) {
                    NormalClass::Skip => return out,
                    NormalClass::Admit => {
                        let jb1 = ib;
                        let jb2 = b.next(ib);
                        let b1 = b.v[jb1];
                        let b2 = b.v[jb2];
                        let d1 = normal_b.dot(p1 - b1);
                        let d2 = normal_b.dot(p2 - b1);
                        if d1 < d2 {
                            if n0.dot(normal_b) < normal1.dot(normal_b) {
                                return out;
                            }
                        } else if n2.dot(normal_b) < normal1.dot(normal_b) {
                            return out;
                        }
                        let mut m = clip_segments(
                            b1,
                            b2,
                            p1,
                            p2,
                            normal_b,
                            radius_b,
                            Fixed::ZERO,
                            make_id(jb1, 1),
                            make_id(jb2, 0),
                            tol,
                        );
                        m.normal = -normal_b;
                        return m;
                    }
                    NormalClass::Snap => incident_normal = Some(ib),
                }
            } else {
                let d1 = normal1.dot(b.v[ib1] - p1);
                let d2 = normal1.dot(b.v[ib2] - p1);
                incident_index = Some(if d1 < d2 { ib1 } else { ib2 });
            }
        }
    } else {
        // Separating axes: the link normal (and its convex neighbours').
        let mut edge_separation = Fixed::MAX;
        for i in 0..count {
            let sep = normal1.dot(b.v[i] - p1);
            if sep < edge_separation {
                edge_separation = sep;
                incident_index = Some(i);
            }
        }
        if s.convex1 {
            let mut s0 = Fixed::MAX;
            for i in 0..count {
                s0 = s0.min(s.normal0.dot(b.v[i] - p1));
            }
            if s0 > edge_separation {
                edge_separation = s0;
                incident_index = None;
            }
        }
        if s.convex2 {
            let mut s2 = Fixed::MAX;
            for i in 0..count {
                s2 = s2.min(s.normal2.dot(b.v[i] - p2));
            }
            if s2 > edge_separation {
                edge_separation = s2;
                incident_index = None;
            }
        }
        // The polygon's normals that this link may own.
        let mut polygon_separation = Fixed::MIN;
        let mut reference: Option<usize> = None;
        for i in 0..count {
            let n = b.n[i];
            if classify(&s, -n) != NormalClass::Admit {
                continue;
            }
            let p = b.v[i];
            let sep = n.dot(p2 - p).min(n.dot(p1 - p));
            if sep > polygon_separation {
                polygon_separation = sep;
                reference = Some(i);
            }
        }
        if let Some(ia1) = reference {
            if polygon_separation > edge_separation {
                let ia2 = b.next(ia1);
                let a1 = b.v[ia1];
                let a2 = b.v[ia2];
                let n = b.n[ia1];
                let d1 = n.dot(p1 - a1);
                let d2 = n.dot(p2 - a1);
                if d1 < d2 {
                    if n0.dot(n) < normal1.dot(n) {
                        return out;
                    }
                } else if n2.dot(n) < normal1.dot(n) {
                    return out;
                }
                let mut m = clip_segments(
                    a1,
                    a2,
                    p1,
                    p2,
                    n,
                    radius_b,
                    Fixed::ZERO,
                    make_id(ia1, 1),
                    make_id(ia2, 0),
                    tol,
                );
                m.normal = -n;
                return m;
            }
        }
        if incident_index.is_none() {
            // A neighbouring link is the separating axis.
            return out;
        }
    }

    // The link's own normal is the axis: clip the polygon edge adjacent to
    // the deepest vertex that most opposes it.
    let (ib1, ib2) = if let Some(i) = incident_normal {
        (i, b.next(i))
    } else if let Some(i2) = incident_index {
        let i1 = if i2 > 0 { i2 - 1 } else { count - 1 };
        if normal1.dot(b.n[i1]) < normal1.dot(b.n[i2]) {
            (i1, i2)
        } else {
            (i2, b.next(i2))
        }
    } else {
        return out;
    };
    clip_segments(
        p1,
        p2,
        b.v[ib1],
        b.v[ib2],
        normal1,
        Fixed::ZERO,
        radius_b,
        make_id(0, ib2),
        make_id(1, ib1),
        tol,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use renew_fixed::Angle;

    fn tol() -> Tolerance {
        Tolerance {
            linear_slop: Fixed::from_ratio(5, 1000),
            speculative: Fixed::from_ratio(2, 100),
        }
    }

    fn boxes(dy: Fixed, angle: Angle) -> Manifold {
        let a = Geometry::Polygon(Polygon::new_box(Fixed::from_int(5), Fixed::HALF));
        let b = Geometry::Polygon(Polygon::new_box(Fixed::HALF, Fixed::HALF));
        let xa = Xf::new(Vec2::ZERO, Angle::ZERO);
        let xb = Xf::new(Vec2::new(Fixed::ZERO, dy), angle);
        collide(&a, &xa, &b, &xb, &tol(), &mut SimplexCache::default())
    }

    #[test]
    fn resting_box_has_two_points_with_stable_ids() {
        let m = boxes(Fixed::from_ratio(99, 100), Angle::ZERO);
        assert_eq!(m.count, 2);
        assert_eq!(m.normal, Vec2::Y);
        for p in m.points() {
            assert_eq!(p.separation, -Fixed::from_ratio(1, 100));
        }
        let again = boxes(Fixed::from_ratio(995, 1000), Angle::ZERO);
        assert_eq!(again.points[0].id, m.points[0].id);
        assert_ne!(m.points[0].id, m.points[1].id);
    }

    #[test]
    fn separated_beyond_speculation_is_empty() {
        assert_eq!(boxes(Fixed::from_ratio(105, 100), Angle::ZERO).count, 0);
        assert_eq!(boxes(Fixed::from_ratio(101, 100), Angle::ZERO).count, 2);
    }

    #[test]
    fn circle_on_box_face() {
        let a = Geometry::Polygon(Polygon::new_box(Fixed::ONE, Fixed::ONE));
        let b = Geometry::Circle(Circle::new(Fixed::HALF));
        let xa = Xf::IDENTITY;
        let xb = Xf::new(
            Vec2::new(Fixed::from_ratio(1, 4), Fixed::from_ratio(3, 2)),
            Angle::ZERO,
        );
        let m = collide(&a, &xa, &b, &xb, &tol(), &mut SimplexCache::default());
        assert_eq!(m.count, 1);
        assert_eq!(m.normal, Vec2::Y);
        assert_eq!(m.points[0].separation, Fixed::ZERO);
    }

    #[test]
    fn parallel_capsules_give_two_points() {
        let a = Geometry::Capsule(Capsule::horizontal(Fixed::ONE, Fixed::from_ratio(1, 4)));
        let b = Geometry::Capsule(Capsule::horizontal(Fixed::ONE, Fixed::from_ratio(1, 4)));
        let xb = Xf::new(
            Vec2::new(Fixed::HALF, Fixed::from_ratio(49, 100)),
            Angle::ZERO,
        );
        let m = collide(
            &a,
            &Xf::IDENTITY,
            &b,
            &xb,
            &tol(),
            &mut SimplexCache::default(),
        );
        assert_eq!(m.count, 2);
        assert_eq!(m.normal, Vec2::Y);
    }

    #[test]
    fn chain_is_one_sided() {
        // A terrain link left to right: solid below, open above.
        let seg = ChainSegment {
            ghost1: Vec2::from_ints(-2, 0),
            segment: Segment::new(Vec2::from_ints(-1, 0), Vec2::from_ints(1, 0)),
            ghost2: Vec2::from_ints(2, 0),
            chain: u32::MAX,
        };
        let a = Geometry::ChainSegment(seg);
        let ball = Geometry::Circle(Circle::new(Fixed::HALF));
        let above = Xf::new(
            Vec2::new(Fixed::ZERO, Fixed::from_ratio(49, 100)),
            Angle::ZERO,
        );
        let m = collide(
            &a,
            &Xf::IDENTITY,
            &ball,
            &above,
            &tol(),
            &mut SimplexCache::default(),
        );
        assert_eq!(m.count, 1);
        assert_eq!(m.normal, Vec2::Y);
        let below = Xf::new(
            Vec2::new(Fixed::ZERO, -Fixed::from_ratio(49, 100)),
            Angle::ZERO,
        );
        let m = collide(
            &a,
            &Xf::IDENTITY,
            &ball,
            &below,
            &tol(),
            &mut SimplexCache::default(),
        );
        assert_eq!(m.count, 0);
        let bx = Geometry::Polygon(Polygon::new_box(Fixed::HALF, Fixed::HALF));
        let m = collide(
            &a,
            &Xf::IDENTITY,
            &bx,
            &above,
            &tol(),
            &mut SimplexCache::default(),
        );
        assert_eq!(m.count, 2);
        assert_eq!(m.normal, Vec2::Y);
    }

    #[test]
    fn thin_edges_and_capsule_ends_have_the_right_depth() {
        let wall = Geometry::Segment(Segment::new(-Vec2::X, Vec2::X));
        let ball = Geometry::Circle(Circle::new(Fixed::HALF));
        let cap = Geometry::Capsule(Capsule::horizontal(Fixed::ONE, Fixed::HALF));
        assert_eq!(pair_order(&wall, &wall), None);
        let placed = |a: &Geometry, b: &Geometry, p: Vec2| {
            collide(
                a,
                &Xf::IDENTITY,
                b,
                &Xf::new(p, Angle::ZERO),
                &tol(),
                &mut SimplexCache::default(),
            )
        };
        assert_eq!(placed(&wall, &wall, Vec2::ZERO).count, 0);
        for sign in [-1, 1] {
            for (a, b, offset) in [
                (&wall, &ball, 3),
                (&cap, &ball, 4),
                (&wall, &cap, 5),
                (&cap, &cap, 6),
            ] {
                let p = Vec2::new(Fixed::from_ratio(sign * offset, 2), Fixed::ZERO);
                let touch = placed(a, b, p);
                assert_eq!(touch.count, 1);
                assert_eq!(touch.normal, Vec2::from_ints(sign, 0));
                assert_eq!(touch.points[0].separation, Fixed::ZERO);
                assert_eq!(placed(a, b, p + p).count, 0);
            }
        }
        let short = Geometry::Capsule(Capsule::horizontal(Fixed::HALF, Fixed::HALF));
        for a in [&short, &cap] {
            for b in [&short, &cap] {
                for x in -3..=3 {
                    let p = Vec2::new(Fixed::from_ratio(x, 4), Fixed::ONE);
                    let m = placed(a, b, p);
                    assert_eq!(m.normal, Vec2::Y);
                    assert!(m.points().iter().all(|pt| pt.separation == Fixed::ZERO));
                }
            }
        }
    }
    #[test]
    fn terrain_corners_accept_only_local_unit_normals() {
        // Sweep both endpoints of a link at crests, troughs and straight joins.
        // A contact may be handed to the next link but must never face underground.
        let radius = Fixed::from_ratio(1, 4);
        let shapes = [
            Geometry::Capsule(Capsule::horizontal(Fixed::HALF, radius)),
            Geometry::Polygon(Polygon::new_rounded_box(Fixed::HALF, radius, radius)),
            Geometry::Polygon(Polygon::new_box(Fixed::HALF, radius)),
            Geometry::Circle(Circle::new(radius)),
        ];
        let base = Segment::new(-Vec2::X, Vec2::X);
        for slope in [-1, 0, 1] {
            let link = Geometry::ChainSegment(ChainSegment {
                ghost1: Vec2::from_ints(-2, slope),
                segment: base,
                ghost2: Vec2::from_ints(2, slope),
                chain: 0,
            });
            for shape in &shapes {
                let mut hits = 0;
                for turn in 0..8u32 {
                    let angle = Angle::from_bits(turn << 28);
                    for y in -3..=8 {
                        for x in -14..=14 {
                            let p = Vec2::new(Fixed::from_ratio(x, 8), Fixed::from_ratio(y, 8));
                            let pose = Xf::new(p, angle);
                            let m = collide(
                                &link,
                                &Xf::IDENTITY,
                                shape,
                                &pose,
                                &tol(),
                                &mut SimplexCache::default(),
                            );
                            if m.count > 0 {
                                hits += 1;
                                assert!(m.normal.y >= Fixed::ZERO, "{slope} {shape:?} {p:?} {m:?}");
                                assert!((m.normal.length() - Fixed::ONE).abs() < tol().linear_slop);
                                assert!(m.points().iter().all(
                                    |pt| pt.separation <= tol().speculative + tol().linear_slop
                                ));
                            }
                        }
                    }
                }
                assert!(hits > 0);
            }
        }
    }
    #[test]
    fn boxes_slide_past_corners_without_far_contacts() {
        let a = Geometry::Polygon(Polygon::new_rounded_box(
            Fixed::HALF,
            Fixed::HALF,
            Fixed::HALF,
        ));
        let b = Geometry::Polygon(Polygon::new_box(Fixed::HALF, Fixed::HALF));
        for turn in 0..8u32 {
            for x in -8..=8 {
                for y in -8..=8 {
                    let pos = Vec2::new(Fixed::from_ratio(x, 4), Fixed::from_ratio(y, 4));
                    let pose = Xf::new(pos, Angle::from_bits(turn << 28));
                    let m = collide(
                        &a,
                        &Xf::IDENTITY,
                        &b,
                        &pose,
                        &tol(),
                        &mut SimplexCache::default(),
                    );
                    if pos.length() < Fixed::ONE {
                        assert!(m.count > 0);
                    }
                    if pos.length() > Fixed::from_int(2) {
                        assert_eq!(m.count, 0);
                    }
                }
            }
        }
    }

    #[test]
    fn capsule_contacts_are_stable_across_end_order() {
        let circle = Geometry::Circle(Circle::new(Fixed::HALF));
        let square = Geometry::Polygon(Polygon::new_box(Fixed::ONE, Fixed::ONE));
        let far = Xf::new(Vec2::from_ints(2, 2), Angle::ZERO);
        assert_eq!(
            collide(
                &circle,
                &Xf::IDENTITY,
                &circle,
                &far,
                &tol(),
                &mut SimplexCache::default()
            )
            .count,
            0
        );
        for x in [-1, 1] {
            for y in [-1, 1] {
                let diagonal = Vec2::from_ints(x, y) * Fixed::from_ratio(5, 4);
                let m = collide(
                    &square,
                    &Xf::IDENTITY,
                    &circle,
                    &Xf::new(diagonal, Angle::ZERO),
                    &tol(),
                    &mut SimplexCache::default(),
                );
                assert_eq!(m.count, 1);
                assert!(m.normal.dot(diagonal) > Fixed::ONE);
            }
        }
        let a = Geometry::Capsule(Capsule::horizontal(Fixed::HALF, Fixed::HALF));
        for sign in [-1, 1] {
            let v = Vec2::from_ints(sign, 0);
            let b = Geometry::Capsule(Capsule::new(-v, v, Fixed::HALF));
            for i in -3..=3 {
                for k in -3..=3 {
                    let pose = Xf::new(
                        Vec2::new(Fixed::from_ratio(i, 4), Fixed::from_ratio(3, 4)),
                        Angle::from_radians(Fixed::from_ratio(k, 6)),
                    );
                    let m = collide(
                        &a,
                        &Xf::IDENTITY,
                        &b,
                        &pose,
                        &tol(),
                        &mut SimplexCache::default(),
                    );
                    assert!(m.count > 0);
                    assert!(m.normal.y > Fixed::ZERO);
                }
            }
        }
    }

    #[test]
    fn clipping_rejects_incident_edges_beyond_the_end_of_a_reference_face() {
        let box_shape = Polygon::new_box(Fixed::ONE, Fixed::ONE);
        let a = Poly::of(&box_shape);
        let b = Poly::moved(&box_shape, &Xf::new(Vec2::from_ints(4, 4), Angle::ZERO));
        assert_eq!(clip_polygons(&a, &b, 0, 0, false, &tol()).count, 0);
    }
}
