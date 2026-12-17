//! A capsule: every point within a radius of a segment.

use crate::closest::{closest_point_on_segment, closest_points_on_segments};
use crate::{Aabb3, Obb, Ray, Sphere, Vec3};

/// The set of points within `radius` of the segment `a..b` — a
/// cylinder with hemispherical ends. The usual bound for a character,
/// a limb or a swept sphere.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Capsule {
    /// One end of the core segment (the centre of one end cap).
    pub a: Vec3,
    /// The other end of the core segment.
    pub b: Vec3,
    /// The radius; not negative.
    pub radius: f32,
}

impl Capsule {
    /// A capsule around the segment `a..b`.
    #[must_use]
    pub const fn new(a: Vec3, b: Vec3, radius: f32) -> Self {
        Self { a, b, radius }
    }

    /// An upright (Y-axis) capsule standing on `base`, `height` tall
    /// from the bottom of one cap to the top of the other. A height
    /// under twice the radius gives a sphere.
    #[must_use]
    pub fn upright(base: Vec3, height: f32, radius: f32) -> Self {
        let core = (height - 2.0 * radius).max(0.0);
        let a = base + Vec3::Y * radius;
        Self {
            a,
            b: a + Vec3::Y * core,
            radius,
        }
    }

    /// The midpoint of the core segment.
    #[must_use]
    pub fn center(self) -> Vec3 {
        self.a.lerp(self.b, 0.5)
    }

    /// The full length along the axis, caps included.
    #[must_use]
    pub fn height(self) -> f32 {
        self.a.distance(self.b) + 2.0 * self.radius
    }

    /// The distance from `point` to the surface: negative inside.
    #[must_use]
    pub fn signed_distance(self, point: Vec3) -> f32 {
        closest_point_on_segment(point, self.a, self.b).distance(point) - self.radius
    }

    /// Whether `point` is inside or on the capsule.
    #[must_use]
    pub fn contains_point(self, point: Vec3) -> bool {
        closest_point_on_segment(point, self.a, self.b).distance_squared(point)
            <= self.radius * self.radius
    }

    /// The point on or in the capsule nearest to `point` (`point`
    /// itself when it is inside).
    #[must_use]
    pub fn closest_point(self, point: Vec3) -> Vec3 {
        let core = closest_point_on_segment(point, self.a, self.b);
        core + (point - core).clamp_length_max(self.radius)
    }

    /// Whether this capsule overlaps a sphere (touching counts).
    #[must_use]
    pub fn intersects_sphere(self, sphere: Sphere) -> bool {
        let reach = self.radius + sphere.radius;
        closest_point_on_segment(sphere.center, self.a, self.b).distance_squared(sphere.center)
            <= reach * reach
    }

    /// Whether two capsules overlap (touching counts).
    #[must_use]
    pub fn intersects_capsule(self, other: Self) -> bool {
        let (p, q) = closest_points_on_segments(self.a, self.b, other.a, other.b);
        let reach = self.radius + other.radius;
        p.distance_squared(q) <= reach * reach
    }

    /// Whether this capsule overlaps an oriented box (touching counts).
    #[must_use]
    pub fn intersects_obb(self, obb: Obb) -> bool {
        obb.intersects_capsule(self)
    }

    /// Whether this capsule overlaps an axis-aligned box (touching
    /// counts).
    #[must_use]
    pub fn intersects_aabb(self, aabb: Aabb3) -> bool {
        Obb::from_aabb(aabb).intersects_capsule(self)
    }

    /// Distance along `ray` to where it enters the capsule, zero when
    /// it starts inside, `None` on a miss (and for non-finite input).
    /// Accurate at any distance: the caps and the wall are both solved
    /// from perpendicular offsets rather than differences of squares.
    #[must_use]
    pub fn intersect_ray(self, ray: Ray) -> Option<f32> {
        if self.contains_point(ray.origin) {
            return Some(0.0);
        }
        // The capsule is the union of two spheres and the cylinder wall
        // between them; from outside, the first of the three the ray
        // meets is where it enters.
        let caps = [
            ray.intersect_sphere(Sphere::new(self.a, self.radius)),
            ray.intersect_sphere(Sphere::new(self.b, self.radius)),
            self.intersect_wall(ray),
        ];
        caps.into_iter().flatten().reduce(f32::min)
    }

    /// The ray's first crossing of the cylinder wall between the two
    /// cap centres, if any.
    fn intersect_wall(self, ray: Ray) -> Option<f32> {
        // No axis: only the caps can be hit.
        let axis = (self.b - self.a).try_normalize()?;
        let length = (self.b - self.a).dot(axis);
        let from_a = ray.origin - self.a;
        // Seen down the axis the wall is a circle of radius r. Project
        // the start and the heading onto that cross-section first and
        // solve there: the expanded quadratic subtracts squares of the
        // capsule's distance and loses a radius-sized answer to rounding
        // once the capsule is a thousand radii away.
        let start = from_a - axis * from_a.dot(axis);
        let heading = ray.direction - axis * ray.direction.dot(axis);
        let speed_squared = heading.length_squared();
        let across = speed_squared > 1e-12;
        if !across {
            // Parallel to the axis: only the caps can be hit.
            return None;
        }
        // Closest approach to the axis, then back by half the chord.
        let closest_t = -start.dot(heading) / speed_squared;
        let closest_squared = (start + heading * closest_t).length_squared();
        let radius_squared = self.radius * self.radius;
        let within = closest_squared <= radius_squared;
        if !within {
            return None;
        }
        let t = closest_t - ((radius_squared - closest_squared) / speed_squared).sqrt();
        let along = from_a.dot(axis) + t * ray.direction.dot(axis);
        (t >= 0.0 && along >= 0.0 && along <= length).then_some(t)
    }

    /// The tightest axis-aligned box around the capsule.
    #[must_use]
    pub fn aabb(self) -> Aabb3 {
        let reach = Vec3::splat(self.radius);
        Aabb3::from_corners(self.a.min(self.b) - reach, self.a.max(self.b) + reach)
    }

    /// The smallest sphere around the capsule.
    #[must_use]
    pub fn bounding_sphere(self) -> Sphere {
        Sphere::new(self.center(), self.a.distance(self.b) * 0.5 + self.radius)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn containment_and_overlap_follow_the_core_segment() {
        let pill = Capsule::upright(Vec3::ZERO, 4.0, 1.0);
        assert_eq!(pill.a, Vec3::new(0.0, 1.0, 0.0));
        assert_eq!(pill.b, Vec3::new(0.0, 3.0, 0.0));
        assert!((pill.height() - 4.0).abs() < 1e-6);
        assert!(pill.contains_point(Vec3::new(0.9, 2.0, 0.0)));
        assert!(
            pill.contains_point(Vec3::new(0.0, 0.05, 0.0)),
            "inside the bottom cap"
        );
        assert!(
            !pill.contains_point(Vec3::new(0.9, 0.1, 0.0)),
            "outside the cap's curve"
        );
        assert!((pill.signed_distance(Vec3::new(3.0, 2.0, 0.0)) - 2.0).abs() < 1e-6);
        assert_eq!(
            pill.closest_point(Vec3::new(3.0, 2.0, 0.0)),
            Vec3::new(1.0, 2.0, 0.0)
        );
        assert!(pill.intersects_sphere(Sphere::new(Vec3::new(2.5, 2.0, 0.0), 1.6)));
        assert!(!pill.intersects_sphere(Sphere::new(Vec3::new(2.5, 2.0, 0.0), 1.4)));
        let lying = Capsule::new(Vec3::new(-5.0, 2.0, 1.5), Vec3::new(5.0, 2.0, 1.5), 0.6);
        assert!(pill.intersects_capsule(lying));
        assert!(!pill.intersects_capsule(Capsule {
            radius: 0.4,
            ..lying
        }));
        assert_eq!(
            pill.aabb(),
            Aabb3::new(Vec3::new(-1.0, 0.0, -1.0), Vec3::new(1.0, 4.0, 1.0))
        );
    }

    #[test]
    fn rays_enter_through_the_wall_or_a_cap() {
        let pill = Capsule::upright(Vec3::ZERO, 4.0, 1.0);
        let side = Ray::new(Vec3::new(-5.0, 2.0, 0.0), Vec3::X);
        assert!((pill.intersect_ray(side).expect("hits the wall") - 4.0).abs() < 1e-5);
        let top = Ray::new(Vec3::new(0.0, 9.0, 0.0), -Vec3::Y);
        assert!((pill.intersect_ray(top).expect("hits the top cap") - 5.0).abs() < 1e-5);
        let cap_side = Ray::new(Vec3::new(-5.0, 0.5, 0.0), Vec3::X);
        let t = pill.intersect_ray(cap_side).expect("grazes the bottom cap");
        assert!((pill.signed_distance(cap_side.at(t))).abs() < 1e-4);
        assert!(
            pill.intersect_ray(Ray::new(Vec3::new(-5.0, 4.5, 0.0), Vec3::X))
                .is_none()
        );
        assert!(
            pill.intersect_ray(Ray::new(Vec3::new(-5.0, 2.0, 0.0), -Vec3::X))
                .is_none()
        );
        let inside = pill.intersect_ray(Ray::new(Vec3::new(0.0, 2.0, 0.0), Vec3::X));
        assert_eq!(inside, Some(0.0));
    }
}
