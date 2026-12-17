//! A ray and its intersection tests — picking, line of sight, cursor
//! unprojection.

use core::borrow::Borrow;

use crate::{Aabb3, Capsule, Mat4, Obb, Plane, Rect, Sphere, Vec2, Vec3};

/// A half-line: every point `origin + direction * t` for `t >= 0`.
///
/// `direction` is unit, so the `t` an intersection test returns is a
/// distance in world units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ray {
    /// Where the ray starts.
    pub origin: Vec3,
    /// Which way it goes; unit length.
    pub direction: Vec3,
}

impl Ray {
    /// A ray from `origin` along `direction`, which is normalized here.
    ///
    /// A zero (or non-finite) direction yields a ray with a zero
    /// direction: it reaches no point but its origin, so it hits a
    /// solid shape (sphere, box, oriented box, capsule) only when the
    /// shape contains the origin, at `t = 0`, and never hits a plane or
    /// a triangle.
    #[must_use]
    pub fn new(origin: Vec3, direction: Vec3) -> Self {
        Self {
            origin,
            direction: direction.normalize(),
        }
    }

    /// The ray from `from` toward `to`. Its `t` reaches `to` at
    /// `from.distance(to)`.
    #[must_use]
    pub fn between(from: Vec3, to: Vec3) -> Self {
        Self::new(from, to - from)
    }

    /// The ray through a point of the screen, given the **inverse** of
    /// the view-projection matrix and the point in normalized device
    /// coordinates (`x` and `y` in `[-1, 1]`, `+y` down, as the
    /// rasteriser sees them).
    ///
    /// The ray starts on the near plane (reversed depth: NDC `z = 1`)
    /// and points away from the eye. `None` when the matrix does not
    /// unproject the point to somewhere finite.
    ///
    /// The direction is taken toward the far end of the line of sight
    /// (the far plane, or the point at infinity of an infinite
    /// projection) in homogeneous coordinates, never from two points a
    /// near-plane distance apart, so it stays accurate when the camera
    /// is far from the world origin. The origin is a world-space point
    /// and carries the usual `f32` spacing at that distance (about
    /// `|eye| * 6e-8`); for picking kilometres from the origin prefer
    /// [`from_camera_ndc`](Self::from_camera_ndc), which also keeps the
    /// matrices apart.
    #[must_use]
    pub fn from_ndc(inverse_view_projection: &Mat4, ndc_x: f32, ndc_y: f32) -> Option<Self> {
        let near = inverse_view_projection.project_point(Vec3::new(ndc_x, ndc_y, 1.0));
        if !near.is_finite() {
            return None;
        }
        let direction = far_direction(inverse_view_projection, ndc_x, ndc_y, near)?;
        Some(Self {
            origin: near,
            direction,
        })
    }

    /// [`from_ndc`](Self::from_ndc) for a camera given as its two
    /// matrices apart: the **inverse projection** alone and the
    /// camera's own rigid `camera_to_world` transform (the inverse of
    /// its view matrix — `Transform::to_mat4` of a camera transform, or
    /// `view.affine_inverse()`).
    ///
    /// The ray is built in view space, where every number is the size of
    /// the lens rather than the size of the world, and carried out by
    /// one rigid transform; its direction is then accurate to a few
    /// `f32` ulps wherever the camera stands. `None` when the projection
    /// does not unproject the point to somewhere finite.
    #[must_use]
    pub fn from_camera_ndc(
        inverse_projection: &Mat4,
        camera_to_world: &Mat4,
        ndc_x: f32,
        ndc_y: f32,
    ) -> Option<Self> {
        let local = Self::from_ndc(inverse_projection, ndc_x, ndc_y)?;
        let origin = camera_to_world.transform_point(local.origin);
        let direction = camera_to_world
            .transform_vector(local.direction)
            .try_normalize()?;
        origin.is_finite().then_some(Self { origin, direction })
    }

    /// [`from_viewport`](Self::from_viewport) for a camera given as its
    /// inverse projection and its rigid `camera_to_world` transform; see
    /// [`from_camera_ndc`](Self::from_camera_ndc). `None` for an empty
    /// viewport.
    #[must_use]
    pub fn from_camera_viewport(
        inverse_projection: &Mat4,
        camera_to_world: &Mat4,
        point: Vec2,
        viewport: Rect,
    ) -> Option<Self> {
        if viewport.is_empty() {
            return None;
        }
        let uv = viewport.normalize_point(point);
        Self::from_camera_ndc(
            inverse_projection,
            camera_to_world,
            uv.x * 2.0 - 1.0,
            uv.y * 2.0 - 1.0,
        )
    }

    /// The ray through a point of a viewport — a mouse position, a
    /// touch — given the **inverse** view-projection matrix, the point
    /// in the viewport's coordinates (pixels, Y down) and the viewport
    /// rectangle. See [`from_ndc`](Self::from_ndc). `None` for an empty
    /// viewport.
    #[must_use]
    pub fn from_viewport(
        inverse_view_projection: &Mat4,
        point: Vec2,
        viewport: Rect,
    ) -> Option<Self> {
        if viewport.is_empty() {
            return None;
        }
        let uv = viewport.normalize_point(point);
        Self::from_ndc(inverse_view_projection, uv.x * 2.0 - 1.0, uv.y * 2.0 - 1.0)
    }

    /// The point at distance `t` along the ray.
    #[must_use]
    pub fn at(self, t: f32) -> Vec3 {
        self.origin + self.direction * t
    }

    /// The point of the ray nearest to `point`.
    #[must_use]
    pub fn closest_point(self, point: Vec3) -> Vec3 {
        self.at((point - self.origin).dot(self.direction).max(0.0))
    }

    /// This ray carried by an affine `matrix` (direction re-normalized,
    /// so distances are in the destination space).
    #[must_use]
    pub fn transformed(self, matrix: &Mat4) -> Self {
        Self::new(
            matrix.transform_point(self.origin),
            matrix.transform_vector(self.direction),
        )
    }

    /// Distance to a plane, or `None` when the ray is parallel to it or
    /// points away. Either face is hit. The plane's normal need not be
    /// unit. Non-finite input (a NaN origin or plane) is a miss.
    #[must_use]
    pub fn intersect_plane(self, plane: impl Borrow<Plane>) -> Option<f32> {
        let plane = plane.borrow();
        let approach = plane.normal.dot(self.direction);
        // No threshold on `approach`: its scale is the normal's length.
        // A ray exactly parallel divides by zero, and that — like any
        // NaN — fails the finite test below.
        let t = -plane.signed_distance(self.origin) / approach;
        (t >= 0.0 && t.is_finite()).then_some(t)
    }

    /// Distance to the nearest point where the ray enters a sphere, or
    /// zero when it starts inside. `None` on a miss, and for a sphere or
    /// ray that is not finite.
    #[must_use]
    pub fn intersect_sphere(self, sphere: impl Borrow<Sphere>) -> Option<f32> {
        let sphere = sphere.borrow();
        let to_center = sphere.center - self.origin;
        let along = to_center.dot(self.direction);
        // The squared distance from the centre to the line, taken from
        // the perpendicular offset itself. The textbook difference
        // `|to_center|^2 - along^2` cancels two numbers of size
        // distance^2 and keeps nothing of a radius-sized answer once the
        // sphere is about a thousand radii away.
        let closest_squared = (to_center - self.direction * along).length_squared();
        let radius_squared = sphere.radius * sphere.radius;
        // Written so that NaN anywhere is a miss.
        let within = closest_squared <= radius_squared;
        if !within {
            return None;
        }
        let half_chord = (radius_squared - closest_squared).sqrt();
        let exit = along + half_chord;
        let ahead = exit >= 0.0;
        if !ahead {
            return None;
        }
        Some((along - half_chord).max(0.0))
    }

    /// Distance to the point where the ray enters a box, or zero when
    /// it starts inside. `None` on a miss. A ray running exactly along a
    /// face counts as a hit.
    #[must_use]
    pub fn intersect_aabb(self, aabb: impl Borrow<Aabb3>) -> Option<f32> {
        self.aabb_interval(aabb.borrow()).map(|(enter, _)| enter)
    }

    /// The distances at which the ray enters and leaves a box (the
    /// entry clamped to zero for a ray starting inside), or `None` on a
    /// miss. A ray or box with a NaN coordinate misses; infinite box
    /// bounds are fine.
    #[must_use]
    pub fn aabb_interval(self, aabb: &Aabb3) -> Option<(f32, f32)> {
        let origin = self.origin.to_array();
        let direction = self.direction.to_array();
        let low = aabb.min().to_array();
        let high = aabb.max().to_array();
        let mut enter = 0.0_f32;
        let mut exit = f32::INFINITY;
        for axis in 0..3 {
            if direction[axis] == 0.0 {
                // Parallel to this slab: inside it for the whole ray or
                // never. Tested directly, because 0 * inf is NaN, and
                // written so that a NaN coordinate is outside.
                if !(low[axis] <= origin[axis] && origin[axis] <= high[axis]) {
                    return None;
                }
            } else {
                let inverse = 1.0 / direction[axis];
                let a = (low[axis] - origin[axis]) * inverse;
                let b = (high[axis] - origin[axis]) * inverse;
                // `min` and `max` would silently drop a NaN slab.
                if a.is_nan() || b.is_nan() {
                    return None;
                }
                enter = enter.max(a.min(b));
                exit = exit.min(a.max(b));
                if enter > exit {
                    return None;
                }
            }
        }
        Some((enter, exit))
    }

    /// Distance to where the ray enters a capsule, or zero when it
    /// starts inside. `None` on a miss.
    #[must_use]
    pub fn intersect_capsule(self, capsule: impl Borrow<Capsule>) -> Option<f32> {
        capsule.borrow().intersect_ray(self)
    }

    /// Distance to where the ray enters an oriented box, or zero when
    /// it starts inside. `None` on a miss.
    #[must_use]
    pub fn intersect_obb(self, obb: impl Borrow<Obb>) -> Option<f32> {
        obb.borrow().intersect_ray(self)
    }

    /// Distance to a triangle, hitting either face, or `None` on a
    /// miss.
    #[must_use]
    #[inline]
    pub fn intersect_triangle(self, a: Vec3, b: Vec3, c: Vec3) -> Option<f32> {
        self.intersect_triangle_barycentric(a, b, c)
            .map(|(t, _, _)| t)
    }

    /// Distance to a triangle together with the barycentric weights
    /// `(u, v)` of the hit — the point is
    /// `a * (1 - u - v) + b * u + c * v` — hitting either face. `None`
    /// on a miss, a degenerate (zero-area) triangle, a zero direction or
    /// non-finite input.
    ///
    /// **Watertight**: a ray through a shared edge or vertex of a closed
    /// mesh hits at least one of the triangles around it, whatever their
    /// winding. The triangle is moved into a frame where the ray is the
    /// +z axis (a permutation and a shear), and the three edge functions
    /// are evaluated there from the vertices alone, so two triangles
    /// sharing an edge compute that edge's function with exactly
    /// opposite signs; an edge function that rounds to zero is
    /// recomputed in double precision (Woop, Benthin and Wald,
    /// "Watertight Ray/Triangle Intersection"). The face that was hit is
    /// the counter-clockwise one when
    /// `direction.dot((b - a).cross(c - a))` is negative.
    ///
    /// The guarantee covers every ray that crosses the shared edge; a
    /// triangle seen edge-on to within `f32` rounding (its plane holding
    /// the ray) can still be missed, as in the published algorithm.
    ///
    /// Each call repeats the per-ray set-up; to test one ray against
    /// many triangles (a mesh pick, a tree's leaves), prepare it once
    /// with [`TriangleRay::new`], which gives the same answers.
    #[must_use]
    #[inline]
    pub fn intersect_triangle_barycentric(
        self,
        a: Vec3,
        b: Vec3,
        c: Vec3,
    ) -> Option<(f32, f32, f32)> {
        TriangleRay::new(self).intersect_barycentric(a, b, c)
    }
}

/// A ray prepared for testing against many triangles: the per-ray part
/// of [`Ray::intersect_triangle_barycentric`] — which axis the
/// direction is longest along, and the shear that turns the ray into
/// that axis — done once, so the per-triangle work is a handful of
/// multiplications and subtractions. Same answers, same watertightness.
///
/// A ray with a zero or non-finite direction prepares into one that
/// hits no triangle.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TriangleRay {
    origin: Vec3,
    /// The axis the direction is longest along (0, 1 or 2): the ray
    /// frame's z. The frame's x and y are the next two, cyclically.
    axis: u8,
    /// The direction's components in frame order `(x, y, z)`; NaN for a
    /// ray that can hit nothing.
    along: Vec3,
}

impl TriangleRay {
    /// Prepare `ray` for triangle tests.
    #[must_use]
    #[inline]
    pub fn new(ray: Ray) -> Self {
        let d = ray.direction.to_array();
        let magnitude = d.map(f32::abs);
        let axis = if magnitude[0] >= magnitude[1] && magnitude[0] >= magnitude[2] {
            0
        } else if magnitude[1] >= magnitude[2] {
            1
        } else {
            2
        };
        let along = if magnitude[axis] > 0.0 && magnitude[axis].is_finite() {
            Vec3::new(d[(axis + 1) % 3], d[(axis + 2) % 3], d[axis])
        } else {
            // NaN poisons every edge function: no triangle is hit.
            Vec3::splat(f32::NAN)
        };
        Self {
            origin: ray.origin,
            #[expect(clippy::cast_possible_truncation, reason = "the axis is 0, 1 or 2")]
            axis: axis as u8,
            along,
        }
    }

    /// Distance along the ray to a triangle, hitting either face, or
    /// `None` on a miss — [`Ray::intersect_triangle`].
    #[must_use]
    #[inline]
    pub fn intersect(&self, a: Vec3, b: Vec3, c: Vec3) -> Option<f32> {
        self.intersect_barycentric(a, b, c).map(|(t, _, _)| t)
    }

    /// Distance and barycentric weights `(t, u, v)` of the hit — the
    /// point is `a * (1 - u - v) + b * u + c * v` — or `None` —
    /// [`Ray::intersect_triangle_barycentric`].
    #[must_use]
    #[inline]
    pub fn intersect_barycentric(&self, a: Vec3, b: Vec3, c: Vec3) -> Option<(f32, f32, f32)> {
        // One branch per call, predictable in a loop over one ray's
        // triangles; inside, the permutation is a constant, so the
        // vertices stay in registers.
        match self.axis {
            0 => self.watertight::<0>(a, b, c),
            1 => self.watertight::<1>(a, b, c),
            _ => self.watertight::<2>(a, b, c),
        }
    }

    #[inline]
    fn watertight<const Z: usize>(&self, a: Vec3, b: Vec3, c: Vec3) -> Option<(f32, f32, f32)> {
        let (x_axis, y_axis) = ((Z + 1) % 3, (Z + 2) % 3);
        let Vec3 {
            x: dx,
            y: dy,
            z: dz,
        } = self.along;
        // A vertex relative to the origin, sheared so the ray runs along
        // +z: `(x, y)` is where it sits across the ray, `z` how far along.
        // The shear `x - (dx / dz) z` is taken times `dz`, which scales
        // every edge function by `dz^2 > 0` and leaves their signs alone,
        // so no division stands between the ray and the first test.
        let frame = |p: Vec3| {
            let p = (p - self.origin).to_array();
            (dz * p[x_axis] - dx * p[Z], dz * p[y_axis] - dy * p[Z], p[Z])
        };
        let (ax, ay, az) = frame(a);
        let (bx, by, bz) = frame(b);
        let (cx, cy, cz) = frame(c);
        // Twice the signed areas of the triangles the ray's footprint
        // makes with each edge: the barycentric weights of the vertex
        // opposite that edge, unnormalized.
        let mut weight_a = cx * by - cy * bx;
        let mut weight_b = ax * cy - ay * cx;
        let mut weight_c = bx * ay - by * ax;
        if weight_a == 0.0 || weight_b == 0.0 || weight_c == 0.0 {
            // A product of two f32 values is exact in f64, so the sign of
            // the difference is exact too: "on the edge" is decided
            // without rounding.
            #[expect(
                clippy::cast_possible_truncation,
                reason = "the f64 difference is narrowed only after its sign is exact"
            )]
            let exact = |p: f32, q: f32, r: f32, s: f32| {
                (f64::from(p) * f64::from(q) - f64::from(r) * f64::from(s)) as f32
            };
            weight_a = exact(cx, by, cy, bx);
            weight_b = exact(ax, cy, ay, cx);
            weight_c = exact(bx, ay, by, ax);
        }
        let negative = weight_a < 0.0 || weight_b < 0.0 || weight_c < 0.0;
        let positive = weight_a > 0.0 || weight_b > 0.0 || weight_c > 0.0;
        if negative && positive {
            return None;
        }
        let determinant = weight_a + weight_b + weight_c;
        if determinant == 0.0 || !determinant.is_finite() {
            return None;
        }
        // The z of the hit, interpolated with the normalized weights (so
        // no product overflows for a large triangle), is the distance
        // along the ray in units of `dz`.
        let (u, v) = (weight_b / determinant, weight_c / determinant);
        let t = ((weight_a / determinant) * az + u * bz + v * cz) / dz;
        if !(t >= 0.0 && t.is_finite()) {
            return None;
        }
        Some((t, u, v))
    }
}

/// The unit direction from `near` (the unprojected near-plane point) to
/// the far end of the line of sight through `(ndc_x, ndc_y)`.
///
/// The far end is taken in homogeneous form, `h = M * (x, y, 0, 1)`, and
/// the direction as `h.xyz - near * h.w`: that is the far point minus
/// `near` scaled by `h.w`, and it stays exact when `h.w` is zero (the
/// point at infinity of an infinite projection). The sign of `h.w`
/// depends on how the matrix is scaled, so it is settled against a
/// second, rougher point on the same line.
fn far_direction(inverse: &Mat4, ndc_x: f32, ndc_y: f32, near: Vec3) -> Option<Vec3> {
    let far = inverse.transform(crate::Vec4::new(ndc_x, ndc_y, 0.0, 1.0));
    let direction = (far.truncate() - near * far.w).try_normalize()?;
    let rough = inverse.project_point(Vec3::new(ndc_x, ndc_y, 0.5)) - near;
    let along = rough.dot(direction);
    if along > 0.0 {
        Some(direction)
    } else if along < 0.0 {
        Some(-direction)
    } else {
        None
    }
}

#[cfg(test)]
#[expect(
    clippy::needless_borrows_for_generic_args,
    reason = "shapes are accepted by value or by reference, and both call forms are exercised"
)]
mod tests {
    use super::*;

    #[test]
    fn rays_hit_what_is_in_front_and_miss_what_is_not() {
        let ray = Ray::new(Vec3::new(0.0, 0.0, -5.0), Vec3::new(0.0, 0.0, 3.0));
        assert_eq!(ray.direction, Vec3::Z);
        assert_eq!(ray.at(2.0), Vec3::new(0.0, 0.0, -3.0));

        let wall = Plane::from_point_normal(Vec3::new(0.0, 0.0, 1.0), -Vec3::Z);
        assert!((ray.intersect_plane(wall).expect("faces the ray") - 6.0).abs() < 1e-6);
        assert!(ray.intersect_plane(&Plane::XZ).is_none(), "parallel");
        assert!(
            Ray::new(Vec3::ZERO, -Vec3::Z)
                .intersect_plane(wall)
                .is_none(),
            "behind the origin"
        );

        let ball = Sphere::new(Vec3::ZERO, 1.0);
        assert!((ray.intersect_sphere(ball).expect("dead centre") - 4.0).abs() < 1e-5);
        assert!(
            ray.intersect_sphere(Sphere::new(Vec3::new(3.0, 0.0, 0.0), 1.0))
                .is_none()
        );
        let inside = Ray::new(Vec3::ZERO, Vec3::X).intersect_sphere(&ball);
        assert!(inside.expect("starts inside").abs() < 1e-6);
        assert!(
            Ray::new(Vec3::new(0.0, 0.0, 5.0), Vec3::Z)
                .intersect_sphere(ball)
                .is_none()
        );

        let unit_box = Aabb3::new(Vec3::splat(-1.0), Vec3::splat(1.0));
        assert!((ray.intersect_aabb(unit_box).expect("head on") - 4.0).abs() < 1e-6);
        assert_eq!(ray.aabb_interval(&unit_box), Some((4.0, 6.0)));
        let offset = Ray::new(Vec3::new(3.0, 0.0, -5.0), Vec3::Z);
        assert!(offset.intersect_aabb(&unit_box).is_none());
        let diagonal = Ray::new(Vec3::splat(-4.0), Vec3::ONE);
        let t = diagonal
            .intersect_aabb(unit_box)
            .expect("through the corner");
        assert!((t - 27.0_f32.sqrt()).abs() < 1e-4);
    }

    /// Picking: a world point projected to the screen and the ray cast
    /// back through that pixel must pass through the point, for finite
    /// and infinite projections alike.
    #[test]
    fn a_ray_through_a_pixel_passes_through_what_is_drawn_there() {
        let eye = Vec3::new(3.0, 4.0, 5.0);
        let view = Mat4::look_at(eye, Vec3::new(-1.0, 0.5, 2.0), Vec3::Y);
        let viewport = Rect::from_xywh(100.0, 50.0, 1280.0, 720.0);
        let target = Vec3::new(-0.5, 1.5, 1.0);
        for projection in [
            Mat4::perspective(1.1, 1280.0 / 720.0, 0.1, 100.0),
            Mat4::perspective_infinite(1.1, 1280.0 / 720.0, 0.1),
        ] {
            let view_projection = projection * view;
            let inverse = view_projection.inverse().expect("invertible");
            let pixel = view_projection
                .project_to_viewport(target, viewport)
                .expect("in front of the eye");
            assert!(viewport.contains(pixel.truncate()), "{pixel:?}");
            assert!(pixel.z > 0.0 && pixel.z < 1.0);
            let ray = Ray::from_viewport(&inverse, pixel.truncate(), viewport).expect("valid");
            assert!(ray.closest_point(target).distance(target) < 1e-2);
            assert!((ray.direction - (target - eye).normalize()).length() < 1e-3);
            // The ray starts on the near plane, 0.1 in front of the eye.
            let forward = (Vec3::new(-1.0, 0.5, 2.0) - eye).normalize();
            assert!(((ray.origin - eye).dot(forward) - 0.1).abs() < 1e-3);
            // The centre of the viewport looks straight ahead.
            let centre = Ray::from_viewport(&inverse, viewport.center(), viewport).expect("valid");
            assert!((centre.direction - forward).length() < 1e-3);
            // Behind the eye there is no pixel.
            assert!(
                view_projection
                    .project_to_viewport(eye - forward, viewport)
                    .is_none()
            );
        }
        // World up is up on screen: a smaller pixel y.
        let view_projection = Mat4::perspective(1.1, 16.0 / 9.0, 0.1, 100.0) * view;
        let low = view_projection
            .project_to_viewport(target, viewport)
            .expect("visible");
        let high = view_projection
            .project_to_viewport(target + Vec3::Y, viewport)
            .expect("visible");
        assert!(high.y < low.y);
    }

    /// The distance from `center` to the ray's line, in `f64` on the
    /// ray's own `f32` numbers: the reference a hit test must agree with.
    fn line_distance(ray: Ray, center: Vec3) -> f64 {
        let to = [
            f64::from(center.x - ray.origin.x),
            f64::from(center.y - ray.origin.y),
            f64::from(center.z - ray.origin.z),
        ];
        let d = [
            f64::from(ray.direction.x),
            f64::from(ray.direction.y),
            f64::from(ray.direction.z),
        ];
        let dd = d[0] * d[0] + d[1] * d[1] + d[2] * d[2];
        let along = (to[0] * d[0] + to[1] * d[1] + to[2] * d[2]) / dd;
        let perp = [
            to[0] - d[0] * along,
            to[1] - d[1] * along,
            to[2] - d[2] * along,
        ];
        (perp[0] * perp[0] + perp[1] * perp[1] + perp[2] * perp[2]).sqrt()
    }

    /// A sphere thousands of radii away is hit exactly when the ray
    /// passes within its radius — the case a difference of squares gets
    /// wrong most of the time.
    #[test]
    fn far_spheres_are_hit_exactly_when_the_ray_passes_within_the_radius() {
        let mut rng = crate::JitterRng::new(7);
        let mut wrong = 0;
        for distance in [300.0_f32, 1000.0, 3000.0, 10_000.0, 100_000.0] {
            for fraction in [0.5_f32, 0.9, 0.99, 1.01, 1.1, 1.5] {
                for _ in 0..200 {
                    let toward = rng.on_unit_sphere();
                    let (side, _) = toward.any_orthonormal_pair();
                    let center = toward * distance;
                    let ray = Ray::new(Vec3::ZERO, center + side * fraction);
                    let expected = line_distance(ray, center) <= 1.0;
                    let hit = ray.intersect_sphere(Sphere::new(center, 1.0)).is_some();
                    wrong += usize::from(hit != expected);
                }
            }
        }
        assert_eq!(wrong, 0, "wrong answers out of 6000");
    }

    /// The capsule's wall, seen side-on from a thousand radii and more.
    #[test]
    fn far_capsules_are_hit_exactly_when_the_ray_passes_within_the_radius() {
        let mut rng = crate::JitterRng::new(11);
        let mut wrong = 0;
        for distance in [100.0_f32, 1000.0, 3000.0, 30_000.0] {
            for offset in [0.25_f32, 0.45, 0.55, 0.75] {
                for _ in 0..200 {
                    let toward = rng.on_unit_sphere();
                    let (axis, side) = toward.any_orthonormal_pair();
                    let center = toward * distance;
                    let capsule = Capsule::new(center - axis * 2.0, center + axis * 2.0, 0.5);
                    let ray = Ray::new(Vec3::ZERO, center + side * offset);
                    let hit = ray.intersect_capsule(capsule).is_some();
                    wrong += usize::from(hit != (offset < 0.5));
                }
            }
        }
        assert_eq!(wrong, 0, "wrong answers out of 3200");
    }

    /// A ray from a camera kilometres from the origin must still pass
    /// through what is drawn at its pixel: 1e-4 rad is a tenth of a
    /// pixel at this lens. The direction used to be off by 1.2e-2 rad.
    #[test]
    fn picking_rays_stay_accurate_far_from_the_origin() {
        let eye = Vec3::new(5000.0, 100.0, -3000.0);
        let look = Vec3::new(5060.0, 90.0, -3080.0);
        let view = Mat4::look_at(eye, look, Vec3::Y);
        let camera_to_world = view.affine_inverse().expect("rigid");
        let viewport = Rect::from_xywh(0.0, 0.0, 1920.0, 1080.0);
        for projection in [
            Mat4::perspective(1.0, 1920.0 / 1080.0, 0.05, 1000.0),
            Mat4::perspective_infinite(1.0, 1920.0 / 1080.0, 0.05),
        ] {
            let inverse_view_projection = (projection * view).inverse().expect("invertible");
            let inverse_projection = projection.inverse().expect("invertible");
            let (mut worst_combined, mut worst_camera) = (0.0_f32, 0.0_f32);
            for i in 0..9_u8 {
                for j in 0..9_u8 {
                    // Targets about 100 units out, across the view.
                    let offset =
                        Vec3::new(f32::from(i) * 8.0 - 32.0, f32::from(j) * 5.0 - 20.0, 0.0);
                    let target = eye + (look - eye).normalize() * 100.0 + offset;
                    let toward = target - eye;
                    let pixel = projection
                        .project_to_viewport(view.transform_vector(toward), viewport)
                        .expect("in front");
                    let combined =
                        Ray::from_viewport(&inverse_view_projection, pixel.truncate(), viewport)
                            .expect("valid");
                    let camera = Ray::from_camera_viewport(
                        &inverse_projection,
                        &camera_to_world,
                        pixel.truncate(),
                        viewport,
                    )
                    .expect("valid");
                    let truth = toward.normalize();
                    worst_combined = worst_combined.max(combined.direction.angle_between(truth));
                    worst_camera = worst_camera.max(camera.direction.angle_between(truth));
                }
            }
            assert!(
                worst_combined < 1e-4,
                "combined matrix: {worst_combined} rad"
            );
            assert!(worst_camera < 2e-5, "matrices apart: {worst_camera} rad");
        }
    }

    /// Two triangles sharing an edge, a ray through a point of that
    /// edge: at least one must be hit. This input missed both.
    #[test]
    fn a_ray_through_a_shared_edge_hits_one_of_its_triangles() {
        let p0 = Vec3::new(0.198_496_64, 0.222_475_54, 0.707_105_04);
        let p1 = Vec3::new(-0.412_804_34, 0.870_159_03, -0.091_665_305);
        let p2 = Vec3::new(0.632_581_6, 0.735_201_36, -0.099_131_09);
        let p3 = Vec3::new(-0.811_381, 0.392_446_13, 0.790_429_2);
        let ray = Ray {
            origin: Vec3::new(-0.669_781_8, -0.566_079_6, -0.982_930_6),
            direction: Vec3::new(0.230_864_97, 0.746_600_1, 0.623_930_75),
        };
        let (first, second) = (
            ray.intersect_triangle(p0, p1, p2),
            ray.intersect_triangle(p1, p0, p3),
        );
        assert!(first.is_some() || second.is_some());

        // Random pairs that do not fold over as seen from the ray.
        let mut rng = crate::JitterRng::new(3);
        let mut missed = 0;
        for _ in 0..20_000 {
            let origin = rng.in_unit_sphere() * 3.0 - Vec3::Z * 4.0;
            let (a, b) = (rng.in_unit_sphere(), rng.in_unit_sphere());
            let normal = (a - origin).cross(b - origin);
            let (mut c, mut d) = (rng.in_unit_sphere(), rng.in_unit_sphere());
            if (c - origin).dot(normal) < 0.0 {
                core::mem::swap(&mut c, &mut d);
            }
            if (c - origin).dot(normal) <= 0.0 || (d - origin).dot(normal) >= 0.0 {
                continue;
            }
            let ray = Ray::between(origin, a.lerp(b, rng.range(0.05, 0.95)));
            missed += u32::from(
                ray.intersect_triangle(a, b, c).is_none()
                    && ray.intersect_triangle(b, a, d).is_none(),
            );
            // The prepared form answers exactly what the one-shot does.
            let prepared = TriangleRay::new(ray);
            assert_eq!(
                prepared.intersect_barycentric(a, b, c),
                ray.intersect_triangle_barycentric(a, b, c)
            );
            assert_eq!(prepared.intersect(b, a, d), ray.intersect_triangle(b, a, d));
        }
        assert_eq!(missed, 0);
    }

    /// Hit distance and weights agree with an independent `f64`
    /// Moller-Trumbore, for unit and non-unit directions; tiny and huge
    /// triangles still hit; degenerate rays hit nothing.
    #[test]
    fn triangle_hits_match_a_double_precision_reference() {
        let mut rng = crate::JitterRng::new(11);
        let wide = |v: Vec3| [f64::from(v.x), f64::from(v.y), f64::from(v.z)];
        let sub = |a: [f64; 3], b: [f64; 3]| [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let cross = |a: [f64; 3], b: [f64; 3]| {
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ]
        };
        let mut compared = 0;
        for _ in 0..5000 {
            let (a, b, c) = (
                rng.in_unit_sphere(),
                rng.in_unit_sphere(),
                rng.in_unit_sphere(),
            );
            let origin = rng.on_unit_sphere() * 4.0;
            let ray = Ray {
                origin,
                direction: (rng.in_unit_sphere() * 0.5 - origin) * rng.range(0.1, 3.0),
            };
            let (o, d) = (wide(ray.origin), wide(ray.direction));
            let (ab, ac) = (sub(wide(b), wide(a)), sub(wide(c), wide(a)));
            let p = cross(d, ac);
            let det = dot(ab, p);
            let fa = sub(o, wide(a));
            let q = cross(fa, ab);
            let (u, v, t) = (dot(fa, p) / det, dot(d, q) / det, dot(ac, q) / det);
            let margin = u.min(v).min(1.0 - u - v);
            let hit = ray.intersect_triangle_barycentric(a, b, c);
            if margin.abs() < 1e-4 || t.abs() < 1e-4 {
                continue; // too close to an edge or the origin to call
            }
            compared += 1;
            match hit {
                Some((ht, hu, hv)) => {
                    assert!(margin > 0.0 && t > 0.0, "false hit");
                    assert!((f64::from(ht) - t).abs() < 1e-5 * t.max(1.0), "{ht} {t}");
                    assert!((f64::from(hu) - u).abs() < 1e-5 && (f64::from(hv) - v).abs() < 1e-5);
                }
                None => assert!(margin < 0.0 || t < 0.0, "false miss"),
            }
        }
        assert!(compared > 4000, "{compared}");
        for scale in [1e-18_f32, 1e-6, 1e6, 1e18] {
            let ray = Ray::new(Vec3::new(0.2, 0.2, -1.0) * scale, Vec3::Z);
            let hit = ray.intersect_triangle(Vec3::ZERO, Vec3::X * scale, Vec3::Y * scale);
            assert!(
                hit.is_some_and(|t| (t / scale - 1.0).abs() < 1e-5),
                "{scale}: {hit:?}"
            );
        }
        for direction in [
            Vec3::ZERO,
            Vec3::splat(f32::NAN),
            Vec3::new(0.0, 0.0, f32::INFINITY),
        ] {
            let ray = Ray {
                origin: Vec3::new(0.2, 0.2, -1.0),
                direction,
            };
            assert_eq!(
                TriangleRay::new(ray).intersect(Vec3::ZERO, Vec3::X, Vec3::Y),
                None
            );
        }
    }

    /// Rays aimed at the vertices of a terrain grid, straight down and
    /// slanted, never fall through between the triangles around them.
    #[test]
    fn rays_through_terrain_vertices_never_fall_through() {
        const N: usize = 16;
        let mut rng = crate::JitterRng::new(5);
        for base in [
            Vec3::ZERO,
            Vec3::new(1000.0, 20.0, -1000.0),
            Vec3::new(-37.3, 0.0, 512.9),
        ] {
            let mut heights = [[0.0_f32; N]; N];
            for row in &mut heights {
                for h in row {
                    *h = rng.range(-0.3, 0.3);
                }
            }
            // Grid indices are below 16: exact as floats.
            let grid = |k: usize| f32::from(u8::try_from(k).unwrap_or(u8::MAX));
            let at =
                |i: usize, j: usize| base + Vec3::new(grid(i) * 0.1, heights[i][j], grid(j) * 0.1);
            for i in 1..N - 1 {
                for j in 1..N - 1 {
                    for slant in [
                        Vec3::ZERO,
                        Vec3::new(0.3, 0.0, -0.2),
                        Vec3::new(-0.5, 0.0, 0.4),
                    ] {
                        let target = at(i, j);
                        let ray = Ray::between(target + Vec3::Y * 5.0 + slant, target);
                        let mut hit = false;
                        for ci in i - 1..=i {
                            for cj in j - 1..=j {
                                let (p, q, r, s) = (
                                    at(ci, cj),
                                    at(ci + 1, cj),
                                    at(ci, cj + 1),
                                    at(ci + 1, cj + 1),
                                );
                                hit |= ray.intersect_triangle(p, q, s).is_some()
                                    || ray.intersect_triangle(p, s, r).is_some();
                            }
                        }
                        assert!(hit, "fell through at {target:?}");
                    }
                }
            }
        }
    }

    #[test]
    fn rays_with_nan_hit_nothing() {
        let nan = Ray {
            origin: Vec3::new(f32::NAN, 0.0, 0.0),
            direction: Vec3::Z,
        };
        let unit_box = Aabb3::new(Vec3::splat(-1.0), Vec3::splat(1.0));
        assert_eq!(nan.intersect_aabb(unit_box), None);
        assert_eq!(nan.intersect_sphere(Sphere::new(Vec3::ZERO, 1.0)), None);
        assert_eq!(nan.intersect_plane(Plane::XZ), None);
        assert_eq!(nan.intersect_triangle(Vec3::X, Vec3::Y, Vec3::Z), None);
        assert_eq!(
            nan.intersect_capsule(Capsule::new(Vec3::ZERO, Vec3::Y, 1.0)),
            None
        );
        let ray = Ray::new(Vec3::new(0.0, 0.0, -5.0), Vec3::Z);
        assert_eq!(
            ray.intersect_sphere(Sphere::new(Vec3::ZERO, f32::NAN)),
            None
        );
        let infinite = Aabb3::new(Vec3::splat(f32::NEG_INFINITY), Vec3::splat(f32::INFINITY));
        assert_eq!(ray.intersect_aabb(infinite), Some(0.0));
        // A zero direction reaches only its origin.
        let still = Ray::new(Vec3::ZERO, Vec3::ZERO);
        assert_eq!(
            still.intersect_sphere(Sphere::new(Vec3::ZERO, 1.0)),
            Some(0.0)
        );
        assert_eq!(still.intersect_triangle(-Vec3::X, Vec3::X, Vec3::Y), None);
        assert_eq!(still.intersect_plane(Plane::XZ), None);
        // A plane whose normal is far from unit still meets the ray.
        let scaled = Plane::new(Vec3::Z * 1e-5, -1e-5);
        assert!((ray.intersect_plane(scaled).expect("crosses") - 6.0).abs() < 1e-5);
    }

    #[test]
    fn triangles_are_hit_inside_their_edges_on_either_face() {
        let (a, b, c) = (
            Vec3::new(-1.0, -1.0, 0.0),
            Vec3::new(1.0, -1.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
        );
        let front = Ray::new(Vec3::new(0.0, 0.0, 4.0), -Vec3::Z);
        let (t, u, v) = front
            .intersect_triangle_barycentric(a, b, c)
            .expect("through the middle");
        assert!((t - 4.0).abs() < 1e-6);
        let hit = a * (1.0 - u - v) + b * u + c * v;
        assert!((hit - front.at(t)).length() < 1e-5);
        let back = Ray::new(Vec3::new(0.0, 0.0, -4.0), Vec3::Z);
        assert!(back.intersect_triangle(a, b, c).is_some(), "either face");
        let outside = Ray::new(Vec3::new(0.9, 0.9, 4.0), -Vec3::Z);
        assert!(outside.intersect_triangle(a, b, c).is_none());
        assert!(front.intersect_triangle(a, a, a).is_none(), "degenerate");
    }
}
