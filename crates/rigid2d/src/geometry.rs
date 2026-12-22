//! The shape primitives, in their local frame: circles, capsules, convex
//! polygons (optionally rounded), segments and the smooth one-sided segments
//! chains are built from.

use renew_fixed::{Aabb2, Angle, Fixed, Rot2, Transform2, Vec2};

use crate::math::Xf;

/// Most vertices a convex polygon may have.
pub const MAX_POLYGON_VERTICES: usize = 8;

/// A circle, by centre (in the shape's frame) and radius.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Circle {
    /// The centre, in the body's local frame.
    pub center: Vec2,
    /// The radius in metres; positive.
    pub radius: Fixed,
}

impl Circle {
    /// A circle of `radius` centred on the body origin.
    #[must_use]
    pub const fn new(radius: Fixed) -> Self {
        Self {
            center: Vec2::ZERO,
            radius,
        }
    }

    /// The same circle centred at `center`.
    #[must_use]
    pub const fn at(self, center: Vec2) -> Self {
        Self {
            center,
            radius: self.radius,
        }
    }
}

/// A capsule: the points within `radius` of the segment from `center1` to
/// `center2`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Capsule {
    /// One end of the core segment, in the body's local frame.
    pub center1: Vec2,
    /// The other end of the core segment.
    pub center2: Vec2,
    /// The radius in metres; positive.
    pub radius: Fixed,
}

impl Capsule {
    /// A capsule from two segment ends and a radius.
    #[must_use]
    pub const fn new(center1: Vec2, center2: Vec2, radius: Fixed) -> Self {
        Self {
            center1,
            center2,
            radius,
        }
    }

    /// An upright capsule centred on the body origin: total height
    /// `2 * (half_height + radius)`.
    #[must_use]
    pub const fn vertical(half_height: Fixed, radius: Fixed) -> Self {
        Self {
            center1: Vec2::new(Fixed::ZERO, Fixed::from_bits(-half_height.to_bits())),
            center2: Vec2::new(Fixed::ZERO, half_height),
            radius,
        }
    }

    /// A lying capsule centred on the body origin.
    #[must_use]
    pub const fn horizontal(half_length: Fixed, radius: Fixed) -> Self {
        Self {
            center1: Vec2::new(Fixed::from_bits(-half_length.to_bits()), Fixed::ZERO),
            center2: Vec2::new(half_length, Fixed::ZERO),
            radius,
        }
    }
}

/// A line segment with no thickness. Collides with circles, capsules and
/// polygons (not with other segments); usually static geometry.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Segment {
    /// The first end, in the body's local frame.
    pub point1: Vec2,
    /// The second end.
    pub point2: Vec2,
}

impl Segment {
    /// A segment between two points.
    #[must_use]
    pub const fn new(point1: Vec2, point2: Vec2) -> Self {
        Self { point1, point2 }
    }
}

/// One link of a chain: a one-sided segment that knows its neighbours (the
/// ghost vertices), so shapes slide across the joins without catching on
/// them. The solid side is to the right of `point1 → point2` and the
/// outward normal is the left perpendicular `(−dy, dx)`: a terrain line
/// listed left to right is solid below and walkable above, a loop listed
/// clockwise is a solid island and one listed counter-clockwise a hollow
/// container. Shapes reaching a segment from the solid side pass through.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ChainSegment {
    /// The vertex before `segment.point1` along the chain.
    pub ghost1: Vec2,
    /// The segment itself.
    pub segment: Segment,
    /// The vertex after `segment.point2` along the chain.
    pub ghost2: Vec2,
    /// Index of the owning chain's slot, or `u32::MAX` for a stand-alone link.
    pub chain: u32,
}

/// A convex polygon of at most [`MAX_POLYGON_VERTICES`] vertices,
/// counter-clockwise, optionally rounded by a radius. Boxes are polygons.
///
/// Built by [`Polygon::from_points`] (convex hull), [`Polygon::new_box`] and
/// friends; the fields are kept consistent by construction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Polygon {
    pub(crate) vertices: [Vec2; MAX_POLYGON_VERTICES],
    pub(crate) normals: [Vec2; MAX_POLYGON_VERTICES],
    pub(crate) centroid: Vec2,
    pub(crate) radius: Fixed,
    pub(crate) count: u8,
}

impl Polygon {
    /// An axis-aligned box centred on the body origin, by half widths.
    #[must_use]
    pub fn new_box(half_width: Fixed, half_height: Fixed) -> Self {
        Self::new_offset_box(half_width, half_height, Vec2::ZERO, Angle::ZERO)
    }

    /// A box of half widths `(half_width, half_height)` centred at `center`
    /// and turned by `angle`, in the body's frame.
    #[must_use]
    pub fn new_offset_box(
        half_width: Fixed,
        half_height: Fixed,
        center: Vec2,
        angle: Angle,
    ) -> Self {
        let hx = half_width.abs();
        let hy = half_height.abs();
        let q = Rot2::from_angle(angle);
        let local = [
            Vec2::new(-hx, -hy),
            Vec2::new(hx, -hy),
            Vec2::new(hx, hy),
            Vec2::new(-hx, hy),
        ];
        let local_normals = [-Vec2::Y, Vec2::X, Vec2::Y, -Vec2::X];
        let mut vertices = [Vec2::ZERO; MAX_POLYGON_VERTICES];
        let mut normals = [Vec2::ZERO; MAX_POLYGON_VERTICES];
        for i in 0..4 {
            vertices[i] = q.rotate(local[i]) + center;
            normals[i] = q.rotate(local_normals[i]);
        }
        Self {
            vertices,
            normals,
            centroid: center,
            radius: Fixed::ZERO,
            count: 4,
        }
    }

    /// A box with rounded corners: the core box of half widths
    /// `(half_width, half_height)` grown by `radius` all round.
    #[must_use]
    pub fn new_rounded_box(half_width: Fixed, half_height: Fixed, radius: Fixed) -> Self {
        let mut polygon = Self::new_box(half_width, half_height);
        polygon.radius = radius.max(Fixed::ZERO);
        polygon
    }

    /// A polygon from vertices already convex and counter-clockwise, with at
    /// least two and at most [`MAX_POLYGON_VERTICES`] distinct points. Two
    /// points make a rounded line (a capsule when the radius is positive).
    /// Normals and the centroid are computed here.
    pub(crate) fn from_convex_ccw(points: &[Vec2], radius: Fixed) -> Self {
        let count = points.len().clamp(1, MAX_POLYGON_VERTICES);
        let mut vertices = [Vec2::ZERO; MAX_POLYGON_VERTICES];
        let mut normals = [Vec2::ZERO; MAX_POLYGON_VERTICES];
        vertices[..count].copy_from_slice(&points[..count]);
        for i in 0..count {
            let next = if i + 1 < count { i + 1 } else { 0 };
            let edge = vertices[next] - vertices[i];
            normals[i] = Vec2::new(edge.y, -edge.x).normalize().unwrap_or(Vec2::X);
        }
        Self {
            vertices,
            normals,
            centroid: polygon_centroid(&vertices[..count]),
            radius: radius.max(Fixed::ZERO),
            count: count as u8,
        }
    }

    /// The polygon turned by `angle` and moved by `offset`.
    #[must_use]
    pub fn transformed(&self, offset: Vec2, angle: Angle) -> Self {
        let xf = Xf::new(offset, angle);
        let mut out = *self;
        for i in 0..self.count as usize {
            out.vertices[i] = xf.apply(self.vertices[i]);
            out.normals[i] = xf.rotate(self.normals[i]);
        }
        out.centroid = xf.apply(self.centroid);
        out
    }

    /// The vertices, counter-clockwise.
    #[must_use]
    pub fn vertices(&self) -> &[Vec2] {
        &self.vertices[..self.count as usize]
    }

    /// The outward unit normal of each edge; edge `i` runs from vertex `i` to
    /// vertex `i + 1`.
    #[must_use]
    pub fn normals(&self) -> &[Vec2] {
        &self.normals[..self.count as usize]
    }

    /// The centroid of the core polygon.
    #[must_use]
    pub fn centroid(&self) -> Vec2 {
        self.centroid
    }

    /// The rounding radius (zero for a sharp polygon).
    #[must_use]
    pub fn radius(&self) -> Fixed {
        self.radius
    }

    /// The number of vertices.
    #[must_use]
    pub fn count(&self) -> usize {
        self.count as usize
    }
}

/// The area centroid of a convex counter-clockwise polygon; the mean of the
/// points for fewer than three.
pub(crate) fn polygon_centroid(points: &[Vec2]) -> Vec2 {
    let n = points.len();
    if n == 0 {
        return Vec2::ZERO;
    }
    if n < 3 {
        let mut sum = Vec2::ZERO;
        for p in points {
            sum += *p;
        }
        return sum / Fixed::from_int(n as i32);
    }
    let origin = points[0];
    // Twice the area and six times the first moment, at full width.
    let mut area2: i128 = 0;
    let mut mx: i128 = 0;
    let mut my: i128 = 0;
    for i in 1..n - 1 {
        let e1 = points[i] - origin;
        let e2 = points[i + 1] - origin;
        let a = e1.x.wide_mul(e2.y).to_bits() - e1.y.wide_mul(e2.x).to_bits();
        area2 += a;
        mx += a * i128::from((e1.x + e2.x).to_bits());
        my += a * i128::from((e1.y + e2.y).to_bits());
    }
    if area2 == 0 {
        return origin;
    }
    // centroid = origin + moment / (3 * area2)
    let div = |m: i128| -> Fixed {
        let den = 3 * area2;
        let q = if (m < 0) == (den < 0) {
            (m.abs() + den.abs() / 2) / den.abs()
        } else {
            -((m.abs() + den.abs() / 2) / den.abs())
        };
        Fixed::from_bits(crate::math::sat64(q))
    };
    origin + Vec2::new(div(mx), div(my))
}

/// The geometry of a shape, in the body's local frame.
#[allow(
    clippy::large_enum_variant,
    reason = "shapes are stored inline, by value, for the narrowphase to read without a pointer chase"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Geometry {
    /// A circle.
    Circle(Circle),
    /// A capsule.
    Capsule(Capsule),
    /// A thin segment.
    Segment(Segment),
    /// A convex polygon (box, hull), optionally rounded.
    Polygon(Polygon),
    /// A smooth one-sided chain link; created through chains.
    ChainSegment(ChainSegment),
}

impl Geometry {
    /// The bounding box of the geometry placed at `pose`.
    #[must_use]
    pub fn aabb(&self, pose: Transform2) -> Aabb2 {
        self.aabb_xf(&Xf::from_transform(pose))
    }

    pub(crate) fn aabb_xf(&self, xf: &Xf) -> Aabb2 {
        match self {
            Self::Circle(c) => {
                let p = xf.apply(c.center);
                Aabb2::from_circle(p, c.radius)
            }
            Self::Capsule(c) => {
                let a = xf.apply(c.center1);
                let b = xf.apply(c.center2);
                Aabb2::new(a.component_min(b), a.component_max(b)).expand(c.radius)
            }
            Self::Segment(s) => {
                let a = xf.apply(s.point1);
                let b = xf.apply(s.point2);
                Aabb2::new(a.component_min(b), a.component_max(b))
            }
            Self::ChainSegment(s) => {
                let a = xf.apply(s.segment.point1);
                let b = xf.apply(s.segment.point2);
                Aabb2::new(a.component_min(b), a.component_max(b))
            }
            Self::Polygon(p) => {
                let mut lo = xf.apply(p.vertices[0]);
                let mut hi = lo;
                for v in &p.vertices[1..p.count as usize] {
                    let w = xf.apply(*v);
                    lo = lo.component_min(w);
                    hi = hi.component_max(w);
                }
                Aabb2::new(lo, hi).expand(p.radius)
            }
        }
    }

    /// The convex core and radius used by distance and cast queries.
    pub(crate) fn proxy(&self) -> ShapeProxy {
        match self {
            Self::Circle(c) => ShapeProxy::new(&[c.center], c.radius),
            Self::Capsule(c) => ShapeProxy::new(&[c.center1, c.center2], c.radius),
            Self::Segment(s) => ShapeProxy::new(&[s.point1, s.point2], Fixed::ZERO),
            Self::ChainSegment(s) => {
                ShapeProxy::new(&[s.segment.point1, s.segment.point2], Fixed::ZERO)
            }
            Self::Polygon(p) => ShapeProxy::new(p.vertices(), p.radius),
        }
    }

    /// The radius a rolling contact turns about: the circle or capsule
    /// radius, the polygon rounding, zero for segments.
    pub(crate) fn rolling_radius(&self) -> Fixed {
        match self {
            Self::Circle(c) => c.radius,
            Self::Capsule(c) => c.radius,
            Self::Polygon(p) => p.radius,
            Self::Segment(_) | Self::ChainSegment(_) => Fixed::ZERO,
        }
    }

    /// The radius of the thinnest part of the shape, for continuous
    /// collision: how far it may move in a step before it could tunnel.
    pub(crate) fn extent_radius(&self) -> Fixed {
        match self {
            Self::Circle(c) => c.radius,
            Self::Capsule(c) => c.radius,
            Self::Segment(_) | Self::ChainSegment(_) => Fixed::ZERO,
            Self::Polygon(p) => {
                let mut min_extent = Fixed::MAX;
                for i in 0..p.count as usize {
                    let planar = p.normals[i].dot(p.vertices[i] - p.centroid);
                    min_extent = min_extent.min(planar);
                }
                min_extent.max(Fixed::ZERO) + p.radius
            }
        }
    }

    /// A stable small integer per kind, for ordering pair dispatch and
    /// digests.
    pub(crate) fn kind_index(&self) -> u8 {
        match self {
            Self::Circle(_) => 0,
            Self::Capsule(_) => 1,
            Self::Segment(_) => 2,
            Self::Polygon(_) => 3,
            Self::ChainSegment(_) => 4,
        }
    }

    /// Folds the geometry into a digest.
    pub(crate) fn digest(&self, d: &mut renew_fixed::Digest) {
        d.write_u8(self.kind_index());
        match self {
            Self::Circle(c) => {
                d.write_vec2(c.center);
                d.write_fixed(c.radius);
            }
            Self::Capsule(c) => {
                d.write_vec2(c.center1);
                d.write_vec2(c.center2);
                d.write_fixed(c.radius);
            }
            Self::Segment(s) => {
                d.write_vec2(s.point1);
                d.write_vec2(s.point2);
            }
            Self::ChainSegment(s) => {
                d.write_vec2(s.ghost1);
                d.write_vec2(s.segment.point1);
                d.write_vec2(s.segment.point2);
                d.write_vec2(s.ghost2);
                d.write_u32(s.chain);
            }
            Self::Polygon(p) => {
                d.write_u8(p.count);
                for v in p.vertices() {
                    d.write_vec2(*v);
                }
                d.write_fixed(p.radius);
            }
        }
    }
}

/// A convex point set with a radius: the form every distance, cast and
/// time-of-impact routine works on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShapeProxy {
    pub points: [Vec2; MAX_POLYGON_VERTICES],
    pub count: usize,
    pub radius: Fixed,
}

impl ShapeProxy {
    /// From up to [`MAX_POLYGON_VERTICES`] points (extra points are ignored).
    pub fn new(points: &[Vec2], radius: Fixed) -> Self {
        let count = points.len().min(MAX_POLYGON_VERTICES);
        let mut out = [Vec2::ZERO; MAX_POLYGON_VERTICES];
        out[..count].copy_from_slice(&points[..count]);
        Self {
            points: out,
            count,
            radius,
        }
    }

    /// The points in use.
    pub fn points(&self) -> &[Vec2] {
        &self.points[..self.count]
    }
}

/// Mass, centre of mass and rotational inertia of a body or a shape.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MassData {
    /// Mass in kilograms.
    pub mass: Fixed,
    /// Centre of mass in the body's local frame.
    pub center: Vec2,
    /// Rotational inertia about the centre of mass, kg·m².
    pub rotational_inertia: Fixed,
}

#[test]
fn empty_or_collinear_centroids_have_a_defined_origin() {
    assert_eq!(polygon_centroid(&[]), Vec2::ZERO);
    assert_eq!(polygon_centroid(&[Vec2::X, Vec2::ZERO, -Vec2::X]), Vec2::X);
}
