//! An oriented bounding box.

use crate::{Aabb3, Capsule, Mat3, Mat4, Quat, Ray, Sphere, Transform, Vec3};

/// A box with its own orientation: a centre, half extents along its
/// local axes, and the rotation taking local axes to world axes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Obb {
    /// The centre of the box.
    pub center: Vec3,
    /// Half the box's size along each of its own axes; not negative.
    pub half_extents: Vec3,
    /// Local-to-world orientation; unit.
    pub rotation: Quat,
}

impl Obb {
    /// A box from its centre, half extents and orientation.
    #[must_use]
    pub const fn new(center: Vec3, half_extents: Vec3, rotation: Quat) -> Self {
        Self {
            center,
            half_extents,
            rotation,
        }
    }

    /// An axis-aligned box as an oriented one.
    #[must_use]
    pub fn from_aabb(aabb: Aabb3) -> Self {
        Self {
            center: aabb.center(),
            half_extents: aabb.half_extents(),
            rotation: Quat::IDENTITY,
        }
    }

    /// A local-space box placed by a transform: the box a mesh's local
    /// bounds become on a scene node. The transform's scale applies to
    /// the extents (by magnitude).
    #[must_use]
    pub fn from_aabb_transform(aabb: Aabb3, transform: &Transform) -> Self {
        Self {
            center: transform.transform_point(aabb.center()),
            half_extents: (aabb.half_extents() * transform.scale).abs(),
            rotation: transform.rotation,
        }
    }

    /// The box's three unit axes in world space.
    #[must_use]
    pub fn axes(self) -> [Vec3; 3] {
        Mat3::from_quat(self.rotation).cols
    }

    /// The matrix taking the unit cube `[-1, 1]^3` onto this box —
    /// what a debug-draw of the box multiplies a cube mesh by.
    #[must_use]
    pub fn to_mat4(self) -> Mat4 {
        Mat4::from_trs(self.center, self.rotation, self.half_extents)
    }

    /// A world-space point in the box's own frame (centre at the
    /// origin, axes aligned).
    #[must_use]
    pub fn to_local(self, point: Vec3) -> Vec3 {
        self.rotation.conjugate().rotate(point - self.center)
    }

    /// The eight corners, in the order of [`Aabb3::corners`] applied to
    /// the local box.
    #[must_use]
    pub fn corners(self) -> [Vec3; 8] {
        let [x, y, z] = self.axes();
        let (x, y, z) = (
            x * self.half_extents.x,
            y * self.half_extents.y,
            z * self.half_extents.z,
        );
        let c = self.center;
        [
            c - x - y - z,
            c + x - y - z,
            c - x + y - z,
            c + x + y - z,
            c - x - y + z,
            c + x - y + z,
            c - x + y + z,
            c + x + y + z,
        ]
    }

    /// The tightest axis-aligned box around this one.
    #[must_use]
    pub fn aabb(self) -> Aabb3 {
        let [x, y, z] = self.axes();
        let reach = x.abs() * self.half_extents.x
            + y.abs() * self.half_extents.y
            + z.abs() * self.half_extents.z;
        Aabb3::from_center_half_extents(self.center, reach)
    }

    /// Whether `point` is inside or on the box.
    #[must_use]
    pub fn contains_point(self, point: Vec3) -> bool {
        let local = self.to_local(point).abs();
        local.x <= self.half_extents.x
            && local.y <= self.half_extents.y
            && local.z <= self.half_extents.z
    }

    /// The point of the box nearest to `point` (`point` itself when it
    /// is inside).
    #[must_use]
    pub fn closest_point(self, point: Vec3) -> Vec3 {
        let local = self.to_local(point);
        let clamped = local.max(-self.half_extents).min(self.half_extents);
        self.center + self.rotation.rotate(clamped)
    }

    /// Whether the box overlaps a sphere (touching counts).
    #[must_use]
    pub fn intersects_sphere(self, sphere: Sphere) -> bool {
        self.closest_point(sphere.center)
            .distance_squared(sphere.center)
            <= sphere.radius * sphere.radius
    }

    /// Distance along `ray` to where it enters the box, zero when it
    /// starts inside, `None` on a miss.
    #[must_use]
    pub fn intersect_ray(self, ray: Ray) -> Option<f32> {
        // A rotation preserves distance, so the hit distance in the
        // box's frame is the hit distance in the world.
        let inverse = self.rotation.conjugate();
        let local = Ray {
            origin: inverse.rotate(ray.origin - self.center),
            direction: inverse.rotate(ray.direction),
        };
        local.intersect_aabb(Aabb3::from_center_half_extents(
            Vec3::ZERO,
            self.half_extents,
        ))
    }

    /// The squared distance between the box and the segment `a..b`;
    /// zero when they touch or cross.
    ///
    /// Exact. In the box's own frame the squared distance from a point
    /// moving along the segment is a quadratic on each stretch between
    /// the places where the point crosses one of the box's six face
    /// planes; each stretch is minimized in closed form and the smallest
    /// answer kept.
    #[must_use]
    pub fn distance_squared_to_segment(self, a: Vec3, b: Vec3) -> f32 {
        let start = self.to_local(a).to_array();
        let end = self.to_local(b).to_array();
        let half = self.half_extents.to_array();
        let delta = [end[0] - start[0], end[1] - start[1], end[2] - start[2]];

        // The segment's ends and every face-plane crossing between them.
        let mut cuts = [0.0_f32; 8];
        cuts[1] = 1.0;
        let mut count = 2;
        for axis in 0..3 {
            if delta[axis] != 0.0 {
                for face in [-half[axis], half[axis]] {
                    let t = (face - start[axis]) / delta[axis];
                    if t > 0.0 && t < 1.0 {
                        cuts[count] = t;
                        count += 1;
                    }
                }
            }
        }
        let cuts = &mut cuts[..count];
        cuts.sort_unstable_by(f32::total_cmp);

        let mut best = f32::INFINITY;
        for stretch in cuts.windows(2) {
            let (from, to) = (stretch[0], stretch[1]);
            let middle = f32::midpoint(from, to);
            // On this stretch each axis is beyond one face, beyond the
            // other, or between them: its excess is `offset + rate * t`.
            let mut offset = [0.0_f32; 3];
            let mut rate = [0.0_f32; 3];
            for axis in 0..3 {
                let at_middle = start[axis] + delta[axis] * middle;
                if at_middle > half[axis] {
                    offset[axis] = start[axis] - half[axis];
                    rate[axis] = delta[axis];
                } else if at_middle < -half[axis] {
                    offset[axis] = start[axis] + half[axis];
                    rate[axis] = delta[axis];
                }
            }
            let slope = rate[0] * rate[0] + rate[1] * rate[1] + rate[2] * rate[2];
            let t = if slope > 0.0 {
                let lowest =
                    -(offset[0] * rate[0] + offset[1] * rate[1] + offset[2] * rate[2]) / slope;
                lowest.max(from).min(to)
            } else {
                from
            };
            let excess = [
                offset[0] + rate[0] * t,
                offset[1] + rate[1] * t,
                offset[2] + rate[2] * t,
            ];
            best = best.min(excess[0] * excess[0] + excess[1] * excess[1] + excess[2] * excess[2]);
        }
        best
    }

    /// Whether the box overlaps a capsule (touching counts).
    #[must_use]
    pub fn intersects_capsule(self, capsule: Capsule) -> bool {
        self.distance_squared_to_segment(capsule.a, capsule.b) <= capsule.radius * capsule.radius
    }

    /// Whether the box overlaps an axis-aligned box (touching counts).
    #[must_use]
    pub fn intersects_aabb(self, aabb: Aabb3) -> bool {
        self.intersects_obb(Self::from_aabb(aabb))
    }

    /// Whether two oriented boxes overlap (touching counts).
    ///
    /// The separating-axis test over the fifteen candidate axes: three
    /// face normals of each box and the nine cross products of their
    /// edges. Exact for boxes; a small tolerance keeps nearly parallel
    /// edges from producing a false separation.
    #[must_use]
    pub fn intersects_obb(self, other: Self) -> bool {
        let a = self.axes();
        let b = other.axes();
        let ea = self.half_extents.to_array();
        let eb = other.half_extents.to_array();
        // `other` expressed in this box's frame.
        let mut r = [[0.0_f32; 3]; 3];
        let mut abs_r = [[0.0_f32; 3]; 3];
        for i in 0..3 {
            for j in 0..3 {
                r[i][j] = a[i].dot(b[j]);
                abs_r[i][j] = r[i][j].abs() + 1e-6;
            }
        }
        let offset = other.center - self.center;
        let t = [offset.dot(a[0]), offset.dot(a[1]), offset.dot(a[2])];

        // This box's face normals.
        for i in 0..3 {
            let reach = ea[i] + eb[0] * abs_r[i][0] + eb[1] * abs_r[i][1] + eb[2] * abs_r[i][2];
            if t[i].abs() > reach {
                return false;
            }
        }
        // The other box's face normals.
        for j in 0..3 {
            let reach = ea[0] * abs_r[0][j] + ea[1] * abs_r[1][j] + ea[2] * abs_r[2][j] + eb[j];
            let distance = t[0] * r[0][j] + t[1] * r[1][j] + t[2] * r[2][j];
            if distance.abs() > reach {
                return false;
            }
        }
        // Edge against edge: the axis a[i] x b[j].
        for i in 0..3 {
            let (i1, i2) = ((i + 1) % 3, (i + 2) % 3);
            for j in 0..3 {
                let (j1, j2) = ((j + 1) % 3, (j + 2) % 3);
                let reach = ea[i1] * abs_r[i2][j]
                    + ea[i2] * abs_r[i1][j]
                    + eb[j1] * abs_r[i][j2]
                    + eb[j2] * abs_r[i][j1];
                let distance = t[i2] * r[i1][j] - t[i1] * r[i2][j];
                if distance.abs() > reach {
                    return false;
                }
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tilted() -> Obb {
        Obb::new(
            Vec3::new(1.0, 2.0, 3.0),
            Vec3::new(2.0, 1.0, 0.5),
            Quat::from_rotation_z(core::f32::consts::FRAC_PI_4),
        )
    }

    #[test]
    fn points_and_rays_are_tested_in_the_boxes_own_frame() {
        let b = tilted();
        let along = Vec3::new(1.0, 1.0, 0.0).normalize();
        assert!(b.contains_point(b.center + along * 1.9));
        assert!(!b.contains_point(b.center + along * 2.1));
        assert!(
            !b.contains_point(b.center + Vec3::X * 1.9),
            "the long axis is diagonal"
        );
        let outside = b.center + along * 5.0;
        assert!((b.closest_point(outside) - (b.center + along * 2.0)).length() < 1e-5);
        let ray = Ray::new(outside, -along);
        assert!((b.intersect_ray(ray).expect("down the long axis") - 3.0).abs() < 1e-5);
        assert!(b.intersect_ray(Ray::new(outside, along)).is_none());
        assert!(b.intersects_sphere(Sphere::new(outside, 3.1)));
        assert!(!b.intersects_sphere(Sphere::new(outside, 2.9)));
        for corner in b.corners() {
            // On the boundary, to within rounding.
            assert!(b.aabb().expanded(1e-5).contains(corner));
            assert!((b.to_local(corner).abs() - b.half_extents).length() < 1e-5);
        }
        let unit = Vec3::new(1.0, -1.0, 1.0);
        assert!((b.to_mat4().transform_point(unit) - b.corners()[5]).length() < 1e-5);
    }

    #[test]
    fn segments_and_capsules_are_measured_against_the_nearest_feature() {
        let b = Obb::from_aabb(Aabb3::new(Vec3::splat(-1.0), Vec3::splat(1.0)));
        let d = |a: Vec3, c: Vec3| b.distance_squared_to_segment(a, c);
        // Through the box, beside a face, past an edge, past a corner.
        assert!(d(Vec3::new(-5.0, 0.2, 0.3), Vec3::new(5.0, 0.2, 0.3)).abs() < 1e-6);
        assert!((d(Vec3::new(-5.0, 3.0, 0.0), Vec3::new(5.0, 3.0, 0.0)) - 4.0).abs() < 1e-5);
        assert!((d(Vec3::new(3.0, 3.0, -5.0), Vec3::new(3.0, 3.0, 5.0)) - 8.0).abs() < 1e-5);
        assert!((d(Vec3::new(3.0, 3.0, 3.0), Vec3::new(9.0, 3.0, 3.0)) - 12.0).abs() < 1e-5);
        // A diagonal passing a corner: nearest at the middle of the segment.
        let across = d(Vec3::new(3.0, 0.0, 0.0), Vec3::new(0.0, 3.0, 0.0));
        assert!((across - 0.5).abs() < 1e-5, "{across}");
        // A point, inside and out.
        assert!(d(Vec3::splat(0.5), Vec3::splat(0.5)).abs() < 1e-6);
        assert!((d(Vec3::new(4.0, 0.0, 0.0), Vec3::new(4.0, 0.0, 0.0)) - 9.0).abs() < 1e-5);

        let tilted = tilted();
        let along = Vec3::new(1.0, 1.0, 0.0).normalize();
        let beside = Capsule::new(
            tilted.center + along * 3.0 + Vec3::Z * 4.0,
            tilted.center + along * 3.0 - Vec3::Z * 4.0,
            0.9,
        );
        assert!(
            !tilted.intersects_capsule(beside),
            "one unit past the long end"
        );
        assert!(tilted.intersects_capsule(Capsule {
            radius: 1.1,
            ..beside
        }));
        assert!(beside.intersects_aabb(tilted.aabb().expanded(0.5)));
    }

    #[test]
    fn overlap_needs_every_axis_to_overlap() {
        let b = tilted();
        assert!(b.intersects_obb(b));
        // Along world X the tilted box reaches about 2.12; a box whose
        // corner pokes into that span but which the diagonal face
        // separates must not be reported.
        let near_corner = Obb::from_aabb(Aabb3::from_center_half_extents(
            Vec3::new(1.0 + 2.6, 2.0 - 1.4, 3.0),
            Vec3::splat(0.5),
        ));
        assert!(
            b.aabb().intersects(near_corner.aabb()),
            "the boxes' bounds do overlap"
        );
        assert!(!b.intersects_obb(near_corner), "but the boxes do not");
        assert!(!near_corner.intersects_obb(b));
        let touching = Obb::from_aabb(Aabb3::from_center_half_extents(
            Vec3::new(1.0 + 1.5, 2.0 + 1.5, 3.0),
            Vec3::splat(0.5),
        ));
        assert!(b.intersects_obb(touching) && b.intersects_aabb(touching.aabb()));
        // Crossed edges: two thin rods, one above the other.
        let rod = Obb::new(Vec3::ZERO, Vec3::new(5.0, 0.1, 0.1), Quat::IDENTITY);
        let crossed = Obb::new(
            Vec3::new(0.0, 0.15, 0.0),
            Vec3::new(5.0, 0.1, 0.1),
            Quat::from_rotation_y(1.0),
        );
        assert!(rod.intersects_obb(crossed));
        assert!(!rod.intersects_obb(Obb {
            center: Vec3::new(0.0, 0.25, 0.0),
            ..crossed
        }));
        let placed = Obb::from_aabb_transform(
            Aabb3::new(Vec3::ZERO, Vec3::splat(2.0)),
            &Transform::from_trs(Vec3::X, Quat::IDENTITY, Vec3::new(1.0, -2.0, 3.0)),
        );
        assert_eq!(placed.center, Vec3::new(2.0, -2.0, 3.0));
        assert_eq!(placed.half_extents, Vec3::new(1.0, 2.0, 3.0));
    }
}
