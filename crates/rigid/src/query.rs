//! Scene queries: ray casts, shape casts, overlaps and closest points.

use crate::body::BodyKind;
use crate::collider::Collider;
use crate::contact::Manifold;
use crate::gjk::Proxy;
use crate::handle::{BodyHandle, ColliderHandle};
use crate::math::{div, normalize};
use crate::narrow::{self, NarrowScratch};
use crate::raycast::{contains_point, ray_shape};
use crate::shape::Shape;
use crate::world::World;
use renew_fixed::{Fixed, Transform3, Vec3};

/// Working memory for the shape queries ([`World::cast_shape_with`],
/// [`World::shape_contacts_with`], [`World::overlap_shape_with`],
/// [`World::closest_point_with`] and their `_where` forms). A caller that queries every tick
/// keeps one and passes it in, and the queries allocate nothing once it has grown to the
/// sizes they need. It holds no state between calls: any scratch gives the same results.
#[derive(Clone, Debug, Default)]
pub struct QueryScratch {
    narrow: NarrowScratch,
    manifolds: Vec<Manifold>,
}

/// Accepts every collider: the predicate of the queries without one.
fn accept_all(_: BodyHandle, _: ColliderHandle) -> bool {
    true
}

/// Which colliders a query can see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueryFilter {
    /// A collider is visible if its layer shares a bit with this mask.
    pub mask: u32,
    /// Colliders of this body are skipped.
    pub ignore_body: Option<BodyHandle>,
    /// Whether sensors are visible.
    pub include_sensors: bool,
    /// Whether colliders of static bodies are visible.
    pub include_static: bool,
    /// Whether colliders of kinematic and dynamic bodies are visible.
    pub include_dynamic: bool,
}

impl Default for QueryFilter {
    /// Everything except sensors.
    fn default() -> Self {
        Self {
            mask: u32::MAX,
            ignore_body: None,
            include_sensors: false,
            include_static: true,
            include_dynamic: true,
        }
    }
}

/// Where a ray met a collider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RayHit {
    /// Body of the collider that was hit.
    pub body: BodyHandle,
    /// The collider that was hit.
    pub collider: ColliderHandle,
    /// World position of the hit.
    pub point: Vec3,
    /// Unit surface normal at the hit, facing the ray origin.
    pub normal: Vec3,
    /// Distance along the ray as a fraction of the query's maximum distance, 0 to 1.
    pub fraction: Fixed,
}

/// Where a swept shape first met a collider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShapeHit {
    /// Body of the collider that was hit.
    pub body: BodyHandle,
    /// The collider that was hit.
    pub collider: ColliderHandle,
    /// World position of the contact at the moment of impact.
    pub point: Vec3,
    /// Unit normal on the hit surface, facing against the motion.
    pub normal: Vec3,
    /// How far along the displacement the shape got, 0 to 1.
    pub fraction: Fixed,
}

/// The nearest point of the nearest collider to a query point.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PointHit {
    /// Body of the nearest collider.
    pub body: BodyHandle,
    /// The nearest collider.
    pub collider: ColliderHandle,
    /// The closest point on its surface, world space.
    pub point: Vec3,
    /// Unit direction from that point toward the query point.
    pub normal: Vec3,
    /// Distance from the query point; zero when the point is inside the collider.
    pub distance: Fixed,
}

/// One contact between a query shape and a collider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShapeContact {
    /// Body of the touched collider.
    pub body: BodyHandle,
    /// The touched collider.
    pub collider: ColliderHandle,
    /// World position of the contact.
    pub point: Vec3,
    /// Unit direction that moves the query shape out of the collider.
    pub normal: Vec3,
    /// Overlap along the normal in metres; negative for a gap within the query margin.
    pub depth: Fixed,
}

/// How close a swept shape is brought to what it hits, metres.
pub(crate) const SWEEP_SKIN: Fixed = Fixed::from_ratio(1, 1000);

/// The largest coordinate, in metres, a query may be placed at, and the longest a ray,
/// sweep or search distance may be. Queries placed further out find nothing; longer
/// distances are shortened to this.
const QUERY_REACH: Fixed = Fixed::from_int(1 << 30);

/// The largest margin `shape_contacts` honours, metres.
const QUERY_MARGIN: Fixed = Fixed::from_int(1 << 12);

fn in_reach(p: Vec3) -> bool {
    p.x.abs() <= QUERY_REACH && p.y.abs() <= QUERY_REACH && p.z.abs() <= QUERY_REACH
}

/// A distance argument made safe: negative becomes zero, anything above the reach the reach.
fn sane_distance(d: Fixed) -> Fixed {
    d.max(Fixed::ZERO).min(QUERY_REACH)
}

/// A pose made safe: a rotation that is not unit length is normalised (the identity if it
/// has no length at all); a unit one is passed through untouched.
fn sane_pose(pose: Transform3) -> Transform3 {
    if pose.rotation.is_normalized(Fixed::from_ratio(1, 256)) {
        pose
    } else {
        Transform3::new(pose.translation, pose.rotation.normalize())
    }
}

/// A ray direction made safe: a unit vector is passed through untouched, any other
/// non-zero vector is normalised, and the zero vector has no direction.
fn ray_direction(dir: Vec3) -> Option<Vec3> {
    let (unit, len) = normalize(dir)?;
    let off = (len - Fixed::ONE).abs();
    Some(if off <= Fixed::from_ratio(1, 256) {
        dir
    } else {
        unit
    })
}

/// Sweeps the convex `shape` from `start` by `travel` against `target` at `target_pose`.
/// Returns the fraction of the motion at first touch, the world contact point and the
/// unit surface normal facing the moving shape.
pub(crate) fn sweep_shapes(
    shape: &Shape,
    start: &Transform3,
    travel: Vec3,
    target: &Shape,
    target_pose: &Transform3,
    skip_if_touching: bool,
    s: &mut NarrowScratch,
) -> Option<(Fixed, Vec3, Vec3)> {
    if !shape.is_convex() {
        return None;
    }
    let (buf_a, buf_b) = s.buffers();
    match target {
        Shape::Plane => {
            let n = target_pose.rotation.rotate(Vec3::Y);
            let proxy = Proxy::new(shape, start, buf_a)?;
            let lowest = proxy.support(-n);
            // The surface is the core grown by its rounding radius.
            let height = (lowest - target_pose.translation).dot(n) - proxy.radius;
            let closing = -travel.dot(n);
            if height <= SWEEP_SKIN {
                return (!skip_if_touching).then_some((Fixed::ZERO, lowest - n * proxy.radius, n));
            }
            if closing <= Fixed::ZERO {
                return None;
            }
            let t = div(height - SWEEP_SKIN * Fixed::HALF, closing);
            (t <= Fixed::ONE).then(|| (t, lowest - n * proxy.radius + travel * t, n))
        }
        Shape::Mesh(_) | Shape::HeightField(_) => {
            // Work in the triangles' frame.
            let relative = target_pose.inverse() * *start;
            let local_travel = target_pose.rotation.inverse_rotate(travel);
            let bounds = narrow::swept_aabb(shape, &relative, local_travel)
                .expanded(SWEEP_SKIN * Fixed::from_int(8));
            let mut best: Option<(Fixed, Vec3, Vec3, u32)> = None;
            let mut slot = Some(buf_a);
            let mut visit = |tri: &crate::mesh::Triangle| {
                // Front faces only, and only when moving into them.
                if local_travel.dot(tri.normal) >= Fixed::ZERO {
                    return;
                }
                let Some(buf) = slot.take() else { return };
                let tri_proxy = Proxy::triangle(tri);
                let hit = advance_in_frame(
                    shape,
                    &relative,
                    local_travel,
                    &tri_proxy,
                    skip_if_touching,
                    buf,
                );
                slot = Some(hit.1);
                if let Some((t, point, n)) = hit.0 {
                    let better =
                        best.is_none_or(|(bt, _, _, bi)| t < bt || (t == bt && tri.index < bi));
                    if better {
                        best = Some((t, point, n, tri.index));
                    }
                }
            };
            match target {
                Shape::Mesh(mesh) => mesh.triangles_in(&bounds, &mut visit),
                Shape::HeightField(field) => field.triangles_in(&bounds, &mut visit),
                _ => {}
            }
            best.map(|(t, point, n, _)| {
                (t, target_pose.apply(point), target_pose.rotation.rotate(n))
            })
        }
        _ => {
            let b = Proxy::new(target, target_pose, buf_b)?;
            advance_in_frame(shape, start, travel, &b, skip_if_touching, buf_a).0
        }
    }
}

/// Conservative advancement of `shape` from `start` along `travel` against proxy `b`,
/// returning the vertex buffer along with the result so the caller can reuse it.
fn advance_in_frame<'a>(
    shape: &Shape,
    start: &Transform3,
    travel: Vec3,
    b: &Proxy<'_>,
    skip_if_touching: bool,
    buf: &'a mut Vec<Vec3>,
) -> (Option<(Fixed, Vec3, Vec3)>, &'a mut Vec<Vec3>) {
    let mut t = Fixed::ZERO;
    let mut last: Option<(Vec3, Vec3)> = None;
    for iteration in 0..40 {
        let pose = Transform3::new(start.translation + travel * t, start.rotation);
        let (found, centre) = {
            let Some(proxy) = Proxy::new(shape, &pose, buf) else {
                return (None, buf);
            };
            (narrow::proxy_distance(&proxy, b), proxy.center)
        };
        match found {
            None => {
                if iteration == 0 {
                    if skip_if_touching {
                        return (None, buf);
                    }
                    let n = normalize(-travel).map_or(Vec3::Y, |(u, _)| u);
                    return (Some((Fixed::ZERO, centre, n)), buf);
                }
                return (last.map(|(point, n)| (t, point, n)), buf);
            }
            Some((distance, n, _, on_b)) => {
                if iteration == 0 && skip_if_touching && distance <= SWEEP_SKIN * Fixed::from_int(4)
                {
                    return (None, buf);
                }
                if distance <= SWEEP_SKIN {
                    return (Some((t, on_b, -n)), buf);
                }
                let closing = travel.dot(n);
                if closing <= Fixed::ZERO {
                    return (None, buf);
                }
                t += div(distance - SWEEP_SKIN * Fixed::HALF, closing);
                if t > Fixed::ONE {
                    return (None, buf);
                }
                last = Some((on_b, -n));
            }
        }
    }
    (last.map(|(point, n)| (t, point, n)), buf)
}

impl World {
    fn visible(&self, collider: &Collider, filter: &QueryFilter) -> bool {
        if (collider.sensor && !filter.include_sensors)
            || !collider.filter.visible_to_query(filter.mask)
            || filter.ignore_body == Some(collider.body)
        {
            return false;
        }
        let is_static = self
            .bodies
            .at(collider.body.index())
            .is_none_or(|b| b.kind == BodyKind::Static);
        if is_static {
            filter.include_static
        } else {
            filter.include_dynamic
        }
    }

    /// The closest thing a ray hits within `max_distance`, if any.
    ///
    /// `unit_dir` should be unit length. A ray that starts inside a solid collider hits it at
    /// fraction zero. Ties go to the lower collider index.
    ///
    /// Any argument values are accepted: a direction that is not unit length is normalised
    /// and a zero direction hits nothing; a negative `max_distance` counts as zero and one
    /// above 2^30 metres as 2^30 (the hit's `fraction` is of that shortened distance); an
    /// origin further than 2^30 metres from the world origin on any axis hits nothing.
    #[must_use]
    pub fn cast_ray(
        &self,
        origin: Vec3,
        unit_dir: Vec3,
        max_distance: Fixed,
        filter: &QueryFilter,
    ) -> Option<RayHit> {
        self.cast_ray_where(origin, unit_dir, max_distance, filter, &mut accept_all)
    }

    /// [`World::cast_ray`] that also skips every collider for which `accept` (given the
    /// collider's body and handle) returns false. `accept` is asked only about colliders the
    /// filter lets through.
    #[must_use]
    pub fn cast_ray_where(
        &self,
        origin: Vec3,
        unit_dir: Vec3,
        max_distance: Fixed,
        filter: &QueryFilter,
        accept: &mut dyn FnMut(BodyHandle, ColliderHandle) -> bool,
    ) -> Option<RayHit> {
        let unit_dir = ray_direction(unit_dir).filter(|_| in_reach(origin))?;
        let max_distance = sane_distance(max_distance);
        let mut best: Option<(Fixed, Vec3, u32)> = None;
        self.colliders_along_ray(origin, unit_dir, max_distance, |index, collider, limit| {
            if !self.visible(collider, filter)
                || !accept(collider.body, self.collider_handle(index))
            {
                return limit;
            }
            match ray_shape(&collider.shape, &collider.pose, origin, unit_dir, limit) {
                Some((t, n))
                    if best.is_none_or(|(bt, _, bi)| t < bt || (t == bt && index < bi)) =>
                {
                    best = Some((t, n, index));
                    t
                }
                _ => limit,
            }
        });
        best.map(|(t, normal, index)| {
            self.ray_hit(origin, unit_dir, max_distance, t, normal, index)
        })
    }

    fn ray_hit(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_distance: Fixed,
        t: Fixed,
        normal: Vec3,
        index: u32,
    ) -> RayHit {
        RayHit {
            body: self
                .colliders
                .at(index)
                .map_or(BodyHandle::INVALID, |c| c.body),
            collider: self.collider_handle(index),
            point: origin + dir * t,
            normal,
            fraction: div(t, max_distance).min(Fixed::ONE),
        }
    }

    /// Everything a ray hits within `max_distance`, nearest first (ties by collider index),
    /// written into `out` (cleared first). Each collider is reported once, at its entry point.
    /// Arguments are made safe as in [`World::cast_ray`].
    pub fn cast_ray_all(
        &self,
        origin: Vec3,
        unit_dir: Vec3,
        max_distance: Fixed,
        filter: &QueryFilter,
        out: &mut Vec<RayHit>,
    ) {
        self.cast_ray_all_where(origin, unit_dir, max_distance, filter, &mut accept_all, out);
    }

    /// [`World::cast_ray_all`] that also skips every collider for which `accept` (given the
    /// collider's body and handle) returns false. `accept` is asked only about colliders the
    /// filter lets through.
    pub fn cast_ray_all_where(
        &self,
        origin: Vec3,
        unit_dir: Vec3,
        max_distance: Fixed,
        filter: &QueryFilter,
        accept: &mut dyn FnMut(BodyHandle, ColliderHandle) -> bool,
        out: &mut Vec<RayHit>,
    ) {
        out.clear();
        let Some(unit_dir) = ray_direction(unit_dir).filter(|_| in_reach(origin)) else {
            return;
        };
        let max_distance = sane_distance(max_distance);
        self.colliders_along_ray(origin, unit_dir, max_distance, |index, collider, limit| {
            if self.visible(collider, filter) && accept(collider.body, self.collider_handle(index))
            {
                if let Some((t, n)) = ray_shape(
                    &collider.shape,
                    &collider.pose,
                    origin,
                    unit_dir,
                    max_distance,
                ) {
                    out.push(self.ray_hit(origin, unit_dir, max_distance, t, n, index));
                }
            }
            limit
        });
        out.sort_by_key(|h| (h.fraction, h.collider.index()));
    }

    /// Sweeps a convex `shape` from `start` along `displacement` and reports the first thing
    /// it touches. A shape that starts out overlapping something reports fraction zero.
    ///
    /// Any argument values are accepted: a shape that is not convex or not valid
    /// ([`Shape::is_valid`]) and a start further than 2^30 metres from the world origin hit
    /// nothing; each component of `displacement` is limited to 2^30 metres either way; a
    /// rotation that is not unit length is normalised.
    #[must_use]
    pub fn cast_shape(
        &self,
        shape: &Shape,
        start: Transform3,
        displacement: Vec3,
        filter: &QueryFilter,
    ) -> Option<ShapeHit> {
        self.cast_shape_where(
            shape,
            start,
            displacement,
            filter,
            &mut accept_all,
            &mut QueryScratch::default(),
        )
    }

    /// [`World::cast_shape`] with caller-owned working memory: the same result, and no
    /// allocation once `scratch` is warm.
    #[must_use]
    pub fn cast_shape_with(
        &self,
        shape: &Shape,
        start: Transform3,
        displacement: Vec3,
        filter: &QueryFilter,
        scratch: &mut QueryScratch,
    ) -> Option<ShapeHit> {
        self.cast_shape_where(shape, start, displacement, filter, &mut accept_all, scratch)
    }

    /// [`World::cast_shape_with`] that also skips every collider for which `accept` (given
    /// the collider's body and handle) returns false, for exclusions a [`QueryFilter`]
    /// cannot express, such as several bodies at once. `accept` is asked only about colliders
    /// the filter lets through.
    #[must_use]
    pub fn cast_shape_where(
        &self,
        shape: &Shape,
        start: Transform3,
        displacement: Vec3,
        filter: &QueryFilter,
        accept: &mut dyn FnMut(BodyHandle, ColliderHandle) -> bool,
        scratch: &mut QueryScratch,
    ) -> Option<ShapeHit> {
        if !shape.is_convex() || !shape.is_valid() || !in_reach(start.translation) {
            return None;
        }
        let start = sane_pose(start);
        let limit = |c: Fixed| c.max(-QUERY_REACH).min(QUERY_REACH);
        let displacement = Vec3::new(
            limit(displacement.x),
            limit(displacement.y),
            limit(displacement.z),
        );
        let bounds = narrow::swept_aabb(shape, &start, displacement)
            .expanded(SWEEP_SKIN * Fixed::from_int(8));
        let mut best: Option<(Fixed, Vec3, Vec3, u32)> = None;
        self.colliders_in_aabb(&bounds, |index, collider| {
            if !self.visible(collider, filter)
                || !accept(collider.body, self.collider_handle(index))
            {
                return;
            }
            let hit = sweep_shapes(
                shape,
                &start,
                displacement,
                &collider.shape,
                &collider.pose,
                false,
                &mut scratch.narrow,
            );
            if let Some((t, point, n)) = hit {
                if best.is_none_or(|(bt, _, _, bi)| t < bt || (t == bt && index < bi)) {
                    best = Some((t, point, n, index));
                }
            }
        });
        best.map(|(fraction, point, normal, index)| ShapeHit {
            body: self
                .colliders
                .at(index)
                .map_or(BodyHandle::INVALID, |c| c.body),
            collider: self.collider_handle(index),
            point,
            normal,
            fraction,
        })
    }

    /// Every collider that `shape` placed at `pose` overlaps, in ascending index order,
    /// written into `out` (cleared first). A shape that is not valid ([`Shape::is_valid`])
    /// or is placed further than 2^30 metres from the world origin overlaps nothing; a
    /// rotation that is not unit length is normalised.
    pub fn overlap_shape(
        &self,
        shape: &Shape,
        pose: Transform3,
        filter: &QueryFilter,
        out: &mut Vec<ColliderHandle>,
    ) {
        self.overlap_shape_with(shape, pose, filter, &mut QueryScratch::default(), out);
    }

    /// [`World::overlap_shape`] with caller-owned working memory: the same result, and no
    /// allocation once `scratch` and `out` are warm.
    pub fn overlap_shape_with(
        &self,
        shape: &Shape,
        pose: Transform3,
        filter: &QueryFilter,
        scratch: &mut QueryScratch,
        out: &mut Vec<ColliderHandle>,
    ) {
        self.overlap_shape_where(shape, pose, filter, &mut accept_all, scratch, out);
    }

    /// [`World::overlap_shape_with`] that also skips every collider for which `accept`
    /// (given the collider's body and handle) returns false. `accept` is asked only about
    /// colliders the filter lets through.
    pub fn overlap_shape_where(
        &self,
        shape: &Shape,
        pose: Transform3,
        filter: &QueryFilter,
        accept: &mut dyn FnMut(BodyHandle, ColliderHandle) -> bool,
        scratch: &mut QueryScratch,
        out: &mut Vec<ColliderHandle>,
    ) {
        out.clear();
        if !shape.is_valid() || !in_reach(pose.translation) {
            return;
        }
        let pose = sane_pose(pose);
        let QueryScratch { narrow, manifolds } = scratch;
        self.colliders_in_aabb(&shape.aabb(&pose), |index, collider| {
            if !self.visible(collider, filter)
                || !accept(collider.body, self.collider_handle(index))
            {
                return;
            }
            manifolds.clear();
            narrow::collide(
                shape,
                &pose,
                &collider.shape,
                &collider.pose,
                Fixed::ZERO,
                true,
                narrow,
                manifolds,
            );
            if manifolds
                .iter()
                .any(|m| m.points().iter().any(|p| p.separation <= Fixed::ZERO))
            {
                out.push(self.collider_handle(index));
            }
        });
        out.sort_unstable();
        out.dedup();
    }

    /// Every solid collider that contains the world point, in ascending index order,
    /// written into `out` (cleared first). Meshes and height fields have no inside. A point
    /// further than 2^30 metres from the world origin is in nothing.
    pub fn overlap_point(&self, point: Vec3, filter: &QueryFilter, out: &mut Vec<ColliderHandle>) {
        out.clear();
        if !in_reach(point) {
            return;
        }
        let bounds = crate::Aabb::point(point);
        self.colliders_in_aabb(&bounds, |index, collider| {
            if self.visible(collider, filter)
                && contains_point(&collider.shape, &collider.pose, point)
            {
                out.push(self.collider_handle(index));
            }
        });
        out.sort_unstable();
        out.dedup();
    }

    /// The nearest collider surface to a point, within `max_distance`. A point inside a
    /// solid collider reports that collider at distance zero.
    ///
    /// A negative `max_distance` counts as zero and one above 2^30 metres as 2^30; a point
    /// further than 2^30 metres from the world origin finds nothing.
    #[must_use]
    pub fn closest_point(
        &self,
        point: Vec3,
        max_distance: Fixed,
        filter: &QueryFilter,
    ) -> Option<PointHit> {
        self.closest_point_with(point, max_distance, filter, &mut QueryScratch::default())
    }

    /// [`World::closest_point`] with caller-owned working memory: the same result, and no
    /// allocation once `scratch` is warm.
    #[must_use]
    pub fn closest_point_with(
        &self,
        point: Vec3,
        max_distance: Fixed,
        filter: &QueryFilter,
        scratch: &mut QueryScratch,
    ) -> Option<PointHit> {
        self.closest_point_where(point, max_distance, filter, &mut accept_all, scratch)
    }

    /// [`World::closest_point_with`] that also skips every collider for which `accept`
    /// (given the collider's body and handle) returns false. `accept` is asked only about
    /// colliders the filter lets through.
    #[must_use]
    pub fn closest_point_where(
        &self,
        point: Vec3,
        max_distance: Fixed,
        filter: &QueryFilter,
        accept: &mut dyn FnMut(BodyHandle, ColliderHandle) -> bool,
        scratch: &mut QueryScratch,
    ) -> Option<PointHit> {
        if !in_reach(point) {
            return None;
        }
        let max_distance = sane_distance(max_distance);
        let scratch = &mut scratch.narrow;
        let probe = Shape::Sphere {
            radius: Fixed::ZERO,
        };
        let at = Transform3::from_translation(point);
        let bounds = crate::Aabb::point(point).expanded(max_distance);
        let mut best: Option<(Fixed, Vec3, Vec3, u32)> = None;
        self.colliders_in_aabb(&bounds, |index, collider| {
            if !self.visible(collider, filter)
                || !accept(collider.body, self.collider_handle(index))
            {
                return;
            }
            let found = if contains_point(&collider.shape, &collider.pose, point) {
                Some((Fixed::ZERO, point, Vec3::Y))
            } else {
                match &collider.shape {
                    Shape::Plane => {
                        let n = collider.pose.rotation.rotate(Vec3::Y);
                        let height = (point - collider.pose.translation).dot(n);
                        Some((height, point - n * height, n))
                    }
                    Shape::Mesh(_) | Shape::HeightField(_) => {
                        let local = collider.pose.inverse_apply(point);
                        let local_at = Transform3::from_translation(local);
                        let reach = crate::Aabb::point(local).expanded(max_distance);
                        let mut nearest: Option<(Fixed, Vec3, Vec3)> = None;
                        let (buf, _) = scratch.buffers();
                        let mut visit = |tri: &crate::mesh::Triangle| {
                            let Some(a) = Proxy::new(&probe, &local_at, buf) else {
                                return;
                            };
                            let b = Proxy::triangle(tri);
                            // No separation means the point lies on the triangle: a surface
                            // at distance zero, facing the way the triangle does.
                            let (d, on_b, n) = narrow::proxy_distance(&a, &b)
                                .map_or((Fixed::ZERO, local, tri.normal), |(d, n, _, on_b)| {
                                    (d, on_b, -n)
                                });
                            if nearest.is_none_or(|(bd, _, _)| d < bd) {
                                nearest = Some((d, on_b, n));
                            }
                        };
                        match &collider.shape {
                            Shape::Mesh(mesh) => mesh.triangles_in(&reach, &mut visit),
                            Shape::HeightField(field) => field.triangles_in(&reach, &mut visit),
                            _ => {}
                        }
                        nearest.map(|(d, p, n)| {
                            (d, collider.pose.apply(p), collider.pose.rotation.rotate(n))
                        })
                    }
                    other => narrow::distance(&probe, &at, other, &collider.pose, scratch)
                        .map(|(d, n, _, on_b)| (d, on_b, -n)),
                }
            };
            if let Some((d, p, n)) = found {
                if d <= max_distance
                    && best.is_none_or(|(bd, _, _, bi)| d < bd || (d == bd && index < bi))
                {
                    best = Some((d, p, n, index));
                }
            }
        });
        best.map(|(distance, surface, normal, index)| PointHit {
            body: self
                .colliders
                .at(index)
                .map_or(BodyHandle::INVALID, |c| c.body),
            collider: self.collider_handle(index),
            point: surface,
            normal,
            distance,
        })
    }

    /// The contacts between `shape` placed at `pose` and every visible collider within
    /// `margin`, written into `out` (cleared first) in ascending collider order. Each
    /// contact's normal pushes the query shape out; a character controller sums
    /// `normal * depth` over the positive depths to depenetrate.
    ///
    /// `margin` is limited to `0 ..= 4096` metres. A shape that is not valid
    /// ([`Shape::is_valid`]) or is placed further than 2^30 metres from the world origin
    /// touches nothing; a rotation that is not unit length is normalised.
    pub fn shape_contacts(
        &self,
        shape: &Shape,
        pose: Transform3,
        margin: Fixed,
        filter: &QueryFilter,
        out: &mut Vec<ShapeContact>,
    ) {
        self.shape_contacts_where(
            shape,
            pose,
            margin,
            filter,
            &mut accept_all,
            &mut QueryScratch::default(),
            out,
        );
    }

    /// [`World::shape_contacts`] with caller-owned working memory: the same result, and no
    /// allocation once `scratch` and `out` are warm.
    pub fn shape_contacts_with(
        &self,
        shape: &Shape,
        pose: Transform3,
        margin: Fixed,
        filter: &QueryFilter,
        scratch: &mut QueryScratch,
        out: &mut Vec<ShapeContact>,
    ) {
        self.shape_contacts_where(shape, pose, margin, filter, &mut accept_all, scratch, out);
    }

    /// [`World::shape_contacts_with`] that also skips every collider for which `accept`
    /// (given the collider's body and handle) returns false. `accept` is asked only about
    /// colliders the filter lets through.
    pub fn shape_contacts_where(
        &self,
        shape: &Shape,
        pose: Transform3,
        margin: Fixed,
        filter: &QueryFilter,
        accept: &mut dyn FnMut(BodyHandle, ColliderHandle) -> bool,
        scratch: &mut QueryScratch,
        out: &mut Vec<ShapeContact>,
    ) {
        out.clear();
        if !shape.is_valid() || !in_reach(pose.translation) {
            return;
        }
        let pose = sane_pose(pose);
        let margin = margin.max(Fixed::ZERO).min(QUERY_MARGIN);
        let QueryScratch { narrow, manifolds } = scratch;
        self.colliders_in_aabb(&shape.aabb(&pose).expanded(margin), |index, collider| {
            if !self.visible(collider, filter)
                || !accept(collider.body, self.collider_handle(index))
            {
                return;
            }
            manifolds.clear();
            narrow::collide(
                shape,
                &pose,
                &collider.shape,
                &collider.pose,
                margin,
                true,
                narrow,
                manifolds,
            );
            for m in manifolds.iter() {
                for p in m.points() {
                    out.push(ShapeContact {
                        body: collider.body,
                        collider: self.collider_handle(index),
                        point: p.point,
                        normal: -m.normal,
                        depth: -p.separation,
                    });
                }
            }
        });
        out.sort_by_key(|c| c.collider.index());
    }
}
