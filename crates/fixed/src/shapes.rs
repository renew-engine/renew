//! Rays, planes and axis-aligned boxes.

use crate::raw::{div_ceil, div_floor, dot, fixed, ratio_q16, raw, sub, unit3, vec};
use crate::{Fixed, Mat3, Transform3, Vec3};

/// A ray: an origin and a direction.
///
/// The direction does not have to be unit length. A parameter `t` is always
/// in units of the direction — with a unit direction it is a distance, and
/// with `direction = end − start` the segment is `t` in `[0, 1]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Ray3 {
    /// Where the ray starts.
    pub origin: Vec3,
    /// Which way it goes, and how far one unit of `t` is.
    pub direction: Vec3,
}

impl Ray3 {
    /// From an origin and a direction.
    #[must_use]
    #[inline]
    pub const fn new(origin: Vec3, direction: Vec3) -> Self {
        Self { origin, direction }
    }

    /// The ray from `start` towards `end`, parameterised so that `t = 1` is
    /// `end`.
    #[must_use]
    #[inline]
    pub fn between(start: Vec3, end: Vec3) -> Self {
        Self::new(start, end - start)
    }

    /// The point at parameter `t`.
    #[must_use]
    #[inline]
    pub fn at(self, t: Fixed) -> Vec3 {
        self.origin + self.direction * t
    }
}

/// A plane: the points `p` with `normal · p == d`.
///
/// The normal is unit length; `d` is then the plane's signed distance from
/// the origin along it. The side the normal points to is the front.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Plane3 {
    /// The unit normal.
    pub normal: Vec3,
    /// The offset along the normal.
    pub d: Fixed,
}

impl Plane3 {
    /// From a unit normal and an offset.
    #[must_use]
    #[inline]
    pub const fn new(unit_normal: Vec3, d: Fixed) -> Self {
        Self {
            normal: unit_normal,
            d,
        }
    }

    /// The plane through `point` facing along `unit_normal`.
    #[must_use]
    pub fn from_point_normal(point: Vec3, unit_normal: Vec3) -> Self {
        Self::new(unit_normal, unit_normal.dot_wide(point).saturating_narrow())
    }

    /// The plane through three points, facing the side from which they
    /// appear counter-clockwise. `None` when they are collinear.
    #[must_use]
    pub fn from_points(a: Vec3, b: Vec3, c: Vec3) -> Option<Self> {
        let normal = unit_normal(a, b, c)?;
        Some(Self::from_point_normal(a, normal))
    }

    /// How far `p` is in front of the plane (negative behind). The products
    /// are summed at full width and rounded once.
    #[must_use]
    #[inline]
    pub fn signed_distance(self, p: Vec3) -> Fixed {
        (self.normal.dot_wide(p) - crate::Wide::from_fixed(self.d)).saturating_narrow()
    }

    /// `p` moved onto the plane along the normal.
    #[must_use]
    #[inline]
    pub fn project(self, p: Vec3) -> Vec3 {
        p - self.normal * self.signed_distance(p)
    }

    /// The same plane facing the other way.
    #[must_use]
    #[inline]
    pub fn flipped(self) -> Self {
        Self::new(-self.normal, -self.d)
    }

    /// Where a ray crosses the plane: its parameter `t ≥ 0`, or `None` when
    /// the ray is parallel to the plane or points away from it. A ray that
    /// starts on the plane hits at zero.
    #[must_use]
    pub fn ray_cast(self, ray: &Ray3) -> Option<Fixed> {
        let normal = raw(self.normal);
        // A normal is a unit vector; one that is not is bounded so the dot
        // products below stay inside the word whatever it holds.
        let normal = normal.map(|component| component.clamp(-(1 << 40), 1 << 40));
        let approach = dot(normal, raw(ray.direction));
        if approach == 0 {
            return None;
        }
        // (d − n·o) / (n·dir), both at Q32.
        let height = (i128::from(self.d.to_bits()) << 16) - dot(normal, raw(ray.origin));
        if height != 0 && ((height < 0) != (approach < 0)) {
            return None;
        }
        Some(fixed(ratio_q16(height, approach)))
    }
}

/// An axis-aligned box, by its two extreme corners.
///
/// # Contract
///
/// - **Closed**: the faces belong to the box, so boxes that only touch
///   intersect, and a point on a face is contained.
/// - **A box with `min > max` on any axis is empty.** [`Aabb3::EMPTY`] is the
///   canonical one and the identity for [`Aabb3::union`]; an empty box
///   contains nothing and intersects nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Aabb3 {
    /// The corner with the smallest coordinates.
    pub min: Vec3,
    /// The corner with the largest coordinates.
    pub max: Vec3,
}

impl Aabb3 {
    /// The box that contains nothing: the starting value for accumulating a
    /// bound with [`Aabb3::union`].
    pub const EMPTY: Self = Self {
        min: Vec3::splat(Fixed::MAX),
        max: Vec3::splat(Fixed::MIN),
    };

    /// From the two extreme corners.
    #[must_use]
    #[inline]
    pub const fn new(min: Vec3, max: Vec3) -> Self {
        Self { min, max }
    }

    /// From a centre and half the size along each axis.
    #[must_use]
    pub fn from_center_half_extents(center: Vec3, half: Vec3) -> Self {
        Self::new(center - half, center + half)
    }

    /// The smallest box around a set of points; empty for no points.
    #[must_use]
    pub fn from_points(points: &[Vec3]) -> Self {
        points
            .iter()
            .fold(Self::EMPTY, |bound, point| bound.union_point(*point))
    }

    /// Whether the box contains nothing.
    #[must_use]
    #[inline]
    pub fn is_empty(self) -> bool {
        self.min.x > self.max.x || self.min.y > self.max.y || self.min.z > self.max.z
    }

    /// The middle of the box, each coordinate rounded down.
    #[must_use]
    #[inline]
    pub fn center(self) -> Vec3 {
        let (min, max) = (raw(self.min), raw(self.max));
        vec([0, 1, 2].map(|i| (min[i] + max[i]) >> 1))
    }

    /// Half the size along each axis, rounded up, so `center ± half_extents`
    /// always covers the box. Zero for an empty box.
    #[must_use]
    #[inline]
    pub fn half_extents(self) -> Vec3 {
        let (min, max) = (raw(self.min), raw(self.max));
        vec([0, 1, 2].map(|i| ((max[i] - min[i]).max(0) + 1) >> 1))
    }

    /// The size along each axis. Zero for an empty box.
    #[must_use]
    #[inline]
    pub fn size(self) -> Vec3 {
        vec(sub(raw(self.max), raw(self.min)).map(|extent| extent.max(0)))
    }

    /// The smallest box containing both.
    #[must_use]
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self::new(
            self.min.component_min(other.min),
            self.max.component_max(other.max),
        )
    }

    /// The smallest box containing this one and a point.
    #[must_use]
    #[inline]
    pub const fn union_point(self, p: Vec3) -> Self {
        Self::new(self.min.component_min(p), self.max.component_max(p))
    }

    /// The box common to both, or `None` when they do not meet.
    #[must_use]
    #[inline]
    pub fn intersection(self, other: Self) -> Option<Self> {
        let common = Self::new(
            self.min.component_max(other.min),
            self.max.component_min(other.max),
        );
        if common.is_empty() {
            None
        } else {
            Some(common)
        }
    }

    /// Whether `p` is inside or on the surface.
    #[must_use]
    #[inline]
    pub fn contains(self, p: Vec3) -> bool {
        p.x >= self.min.x
            && p.x <= self.max.x
            && p.y >= self.min.y
            && p.y <= self.max.y
            && p.z >= self.min.z
            && p.z <= self.max.z
    }

    /// Whether all of `other` is inside this box. An empty `other` is inside
    /// anything that is not itself empty.
    #[must_use]
    #[inline]
    pub fn contains_aabb(self, other: Self) -> bool {
        if self.is_empty() {
            return false;
        }
        other.is_empty() || (self.contains(other.min) && self.contains(other.max))
    }

    /// Whether the two boxes share at least a point. Touching counts.
    #[must_use]
    #[inline]
    pub fn intersects(self, other: Self) -> bool {
        self.min.x <= other.max.x
            && self.max.x >= other.min.x
            && self.min.y <= other.max.y
            && self.max.y >= other.min.y
            && self.min.z <= other.max.z
            && self.max.z >= other.min.z
            && !self.is_empty()
            && !other.is_empty()
    }

    /// Grown by `margin` on every side (shrunk, for a negative margin).
    #[must_use]
    #[inline]
    pub fn expand(self, margin: Fixed) -> Self {
        let margin = Vec3::splat(margin);
        Self::new(self.min - margin, self.max + margin)
    }

    /// Moved by `delta`. An empty box stays empty (and is returned as it
    /// is, so moving it cannot saturate).
    #[must_use]
    #[inline]
    pub fn translate(self, delta: Vec3) -> Self {
        if self.is_empty() {
            return self;
        }
        Self::new(self.min + delta, self.max + delta)
    }

    /// The box swept along `delta`: the bound of the box at both ends of the
    /// move. An empty box stays empty.
    #[must_use]
    #[inline]
    pub fn swept(self, delta: Vec3) -> Self {
        self.union(self.translate(delta))
    }

    /// The point of the box nearest to `p` (which is `p`, when inside).
    #[must_use]
    #[inline]
    pub const fn closest_point(self, p: Vec3) -> Vec3 {
        p.component_max(self.min).component_min(self.max)
    }

    /// The squared distance from `p` to the box; zero inside. Saturating.
    #[must_use]
    #[inline]
    pub fn distance_squared(self, p: Vec3) -> Fixed {
        (p - self.closest_point(p))
            .length_squared_wide()
            .saturating_narrow()
    }

    /// The bound of a sphere.
    #[must_use]
    pub fn from_sphere(center: Vec3, radius: Fixed) -> Self {
        Self::from_center_half_extents(center, Vec3::splat(radius.max(Fixed::ZERO)))
    }

    /// The bound of a capsule: every point within `radius` of segment
    /// `a`–`b`.
    #[must_use]
    pub fn from_capsule(a: Vec3, b: Vec3, radius: Fixed) -> Self {
        Self::new(a.component_min(b), a.component_max(b)).expand(radius.max(Fixed::ZERO))
    }

    /// The eight corners. Bit 0 of the index picks `max.x` over `min.x`,
    /// bit 1 the same for y, bit 2 for z.
    #[must_use]
    pub fn corners(self) -> [Vec3; 8] {
        core::array::from_fn(|index| {
            let pick = |bit: usize, low: Fixed, high: Fixed| {
                if index & bit == 0 { low } else { high }
            };
            Vec3::new(
                pick(1, self.min.x, self.max.x),
                pick(2, self.min.y, self.max.y),
                pick(4, self.min.z, self.max.z),
            )
        })
    }

    /// The corner furthest along `direction`: the box's support point.
    /// An axis the direction has no component along takes its `min`.
    #[must_use]
    #[inline]
    pub fn support(self, direction: Vec3) -> Vec3 {
        let pick = |along: Fixed, low: Fixed, high: Fixed| {
            if along > Fixed::ZERO { high } else { low }
        };
        Vec3::new(
            pick(direction.x, self.min.x, self.max.x),
            pick(direction.y, self.min.y, self.max.y),
            pick(direction.z, self.min.z, self.max.z),
        )
    }

    /// The axis the box is longest along: 0 for x, 1 for y, 2 for z; the
    /// lowest of equals. Where a bounding hierarchy splits.
    #[must_use]
    pub fn longest_axis(self) -> usize {
        let size = self.size();
        if size.x >= size.y && size.x >= size.z {
            0
        } else if size.y >= size.z {
            1
        } else {
            2
        }
    }

    /// Whether a solid sphere and the box share at least a point. Touching
    /// counts. The comparison is exact.
    #[must_use]
    #[inline]
    pub fn intersects_sphere(self, center: Vec3, radius: Fixed) -> bool {
        if self.is_empty() || radius < Fixed::ZERO {
            return false;
        }
        (center - self.closest_point(center)).length_squared_wide() <= radius.wide_mul(radius)
    }

    /// Which side of a plane the box is on: `1` wholly in front, `-1` wholly
    /// behind, `0` when the plane passes through it (or it is empty).
    #[must_use]
    pub fn side_of_plane(self, plane: &Plane3) -> i32 {
        if self.is_empty() {
            return 0;
        }
        let nearest = plane.signed_distance(self.support(-plane.normal));
        let furthest = plane.signed_distance(self.support(plane.normal));
        if nearest > Fixed::ZERO {
            1
        } else if furthest < Fixed::ZERO {
            -1
        } else {
            0
        }
    }

    /// The total area of the six faces: the cost a bounding-volume hierarchy
    /// weighs splits by. Zero for an empty box; saturating.
    #[must_use]
    pub fn surface_area(self) -> Fixed {
        let size = self.size();
        let half = size.x.wide_mul(size.y) + size.y.wide_mul(size.z) + size.z.wide_mul(size.x);
        (half + half).saturating_narrow()
    }

    /// The enclosed volume. Zero for an empty box; saturating.
    #[must_use]
    pub fn volume(self) -> Fixed {
        let size = self.size();
        size.x * size.y * size.z
    }

    /// The parameter interval over which a ray is inside the box, clipped to
    /// `[0, max_t]`: `(entry, exit)`, or `None` for a miss.
    ///
    /// **Conservative**: the entry is rounded down and the exit up, so a box
    /// the exact ray touches is never reported as missed — the property a
    /// bounding-volume traversal depends on. A ray that only grazes may be
    /// reported as hitting by one raw unit of `t`.
    #[must_use]
    pub fn ray_cast_range(self, ray: &Ray3, max_t: Fixed) -> Option<(Fixed, Fixed)> {
        if self.is_empty() || max_t < Fixed::ZERO {
            return None;
        }
        let (origin, direction) = (raw(ray.origin), raw(ray.direction));
        let (min, max) = (raw(self.min), raw(self.max));
        let mut entry: i128 = 0;
        let mut exit = i128::from(max_t.to_bits());
        for axis in 0..3 {
            let (start, step) = (origin[axis], direction[axis]);
            if step == 0 {
                if start < min[axis] || start > max[axis] {
                    return None;
                }
                continue;
            }
            let (low, high) = ((min[axis] - start) << 16, (max[axis] - start) << 16);
            let (near, far) = if step > 0 { (low, high) } else { (high, low) };
            entry = entry.max(div_floor(near, step));
            exit = exit.min(div_ceil(far, step));
            if entry > exit {
                return None;
            }
        }
        Some((fixed(entry), fixed(exit)))
    }

    /// Where a ray first touches the box: its parameter in `[0, max_t]`, zero
    /// when the origin is inside. `None` for a miss. Conservative, like
    /// [`Aabb3::ray_cast_range`].
    #[must_use]
    pub fn ray_cast(self, ray: &Ray3, max_t: Fixed) -> Option<Fixed> {
        self.ray_cast_range(ray, max_t).map(|(entry, _)| entry)
    }

    /// The axis-aligned bound of this box after a rigid transform.
    ///
    /// **Never smaller than the exact bound**: the rotation's rounding is
    /// taken outward, at a cost of slack that grows with the box — about
    /// three raw units per unit of half-extent (some 860 000 raw units on a
    /// box 2¹⁸ units across). An empty box stays empty.
    #[must_use]
    pub fn transformed(self, transform: &Transform3) -> Self {
        if self.is_empty() {
            return self;
        }
        let unit = Vec3::splat(Fixed::EPSILON);
        // |R| with every element rounded up, so |R|·h cannot fall short.
        let rotation = transform.rotation.to_mat3().abs();
        let rotation = Mat3::from_cols(
            rotation.cols[0] + unit,
            rotation.cols[1] + unit,
            rotation.cols[2] + unit,
        );
        // One unit for the centre's rounding going in, two for the rotated
        // centre and the product coming out.
        let half = rotation * (self.half_extents() + unit) + unit + unit;
        let center = transform.apply(self.center());
        Self::new(center - half, center + half)
    }
}

impl Aabb3 {
    /// The axis-aligned bound of this box after an affine transform — one
    /// with scale or shear, where [`Aabb3::transformed`] takes a rigid one.
    /// Never smaller than the exact bound; an empty box stays empty.
    #[must_use]
    pub fn transformed_affine(self, transform: &crate::Affine3) -> Self {
        if self.is_empty() {
            return self;
        }
        let unit = Vec3::splat(Fixed::EPSILON);
        // |L|·h bounds the image of the half extents; the products are
        // rounded to nearest, so one unit per term is taken outward, plus
        // one for the centre's rounding going in and one coming out.
        let half = transform.linear.abs() * (self.half_extents() + unit) + unit + unit + unit;
        let center = transform.apply(self.center());
        Self::new(center - half, center + half)
    }
}

/// The unit normal of the plane through three points, facing the side from
/// which they appear counter-clockwise; `None` when they are collinear.
pub(crate) fn unit_normal(a: Vec3, b: Vec3, c: Vec3) -> Option<Vec3> {
    let (ab, ac) = (sub(raw(b), raw(a)), sub(raw(c), raw(a)));
    // 62-bit edges keep each product under 2^124.
    let shift = crate::raw::excess(&[ab, ac], 62);
    unit3(crate::raw::cross(
        crate::raw::shr(ab, shift),
        crate::raw::shr(ac, shift),
    ))
}
