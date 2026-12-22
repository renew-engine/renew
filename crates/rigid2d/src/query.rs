//! Spatial queries against a world: rays, shape casts and overlaps.
//!
//! Queries read the world and never change it. Candidates come from the
//! broadphase trees (and the sensor list when asked for), the exact test is
//! the same geometry kernel the simulation uses, and every result is ordered
//! by fraction and then by ascending shape index, so the answer is the same
//! on every machine whatever order the trees visit their leaves in.

use renew_fixed::{Aabb2, Fixed, Transform2, Vec2};

use crate::cast::{CastOutput, ShapeCastInput, shape_cast};
use crate::distance::{DistanceInput, SimplexCache, shape_distance};
use crate::geometry::{Geometry, ShapeProxy};
use crate::handle::{BodyHandle, ShapeHandle};
use crate::math::Xf;
use crate::raycast::RayCastInput;
use crate::shape::Shape;
use crate::world::World;

/// Which shapes a query considers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct QueryFilter {
    /// Layers to consider: a shape is considered when
    /// `shape.layer & mask != 0`. The shape's own mask plays no part.
    pub mask: u32,
    /// A body whose shapes are skipped, usually the caller's own.
    pub ignore_body: Option<BodyHandle>,
    /// Whether sensors are considered. Default false.
    pub include_sensors: bool,
}

impl QueryFilter {
    /// Every layer, no body ignored, sensors left out.
    pub const ALL: Self = Self {
        mask: u32::MAX,
        ignore_body: None,
        include_sensors: false,
    };

    /// A filter considering the layers in `mask`.
    #[must_use]
    pub const fn new(mask: u32) -> Self {
        Self {
            mask,
            ignore_body: None,
            include_sensors: false,
        }
    }

    /// The same filter considering the layers in `mask`.
    #[must_use]
    pub const fn with_mask(mut self, mask: u32) -> Self {
        self.mask = mask;
        self
    }

    /// The same filter skipping the shapes of `body`.
    #[must_use]
    pub const fn ignoring(mut self, body: BodyHandle) -> Self {
        self.ignore_body = Some(body);
        self
    }

    /// The same filter with sensors considered or not.
    #[must_use]
    pub const fn with_sensors(mut self, on: bool) -> Self {
        self.include_sensors = on;
        self
    }

    /// Whether the filter lets `shape` through.
    pub(crate) fn accepts(&self, shape: &Shape) -> bool {
        shape.filter.layer & self.mask != 0
            && self.ignore_body != Some(shape.body)
            && (self.include_sensors || !shape.sensor)
    }
}

impl Default for QueryFilter {
    fn default() -> Self {
        Self::ALL
    }
}

/// Where a ray met a shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RayHit {
    /// The shape hit.
    pub shape: ShapeHandle,
    /// Its body.
    pub body: BodyHandle,
    /// The hit point, world frame.
    pub point: Vec2,
    /// The unit surface normal at the hit, facing the ray.
    pub normal: Vec2,
    /// The fraction of the ray's translation travelled to the hit, in
    /// `[0, 1]`.
    pub fraction: Fixed,
}

/// Where a swept shape met another.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShapeHit {
    /// The shape hit.
    pub shape: ShapeHandle,
    /// Its body.
    pub body: BodyHandle,
    /// The contact point at impact, world frame.
    pub point: Vec2,
    /// The unit normal on the hit surface, pointing back against the
    /// motion (toward the swept shape).
    pub normal: Vec2,
    /// The fraction of the translation travelled before impact, in
    /// `[0, 1]`; zero when the sweep started touching.
    pub fraction: Fixed,
}

/// The highest reach of a proxy placed at `xf` along the unit direction
/// `dir`, its radius included.
pub(crate) fn reach_along(proxy: &ShapeProxy, xf: &Xf, dir: Vec2) -> Fixed {
    let mut best = Fixed::MIN;
    for p in proxy.points() {
        best = best.max(xf.apply(*p).dot(dir));
    }
    best + proxy.radius
}

/// For a one-way platform, its up direction (the body's +Y) and the height
/// of its top surface along that direction; `None` for other shapes.
pub(crate) fn platform_top(shape: &Shape, xf: &Xf) -> Option<(Vec2, Fixed)> {
    if !shape.one_way {
        return None;
    }
    let up = xf.rotate(Vec2::Y);
    Some((up, reach_along(&shape.geometry.proxy(), xf, up)))
}

/// Whether a chain segment lets a contact through at world point `p`: only
/// from its open side, the left of `point1 → point2`. True for every other
/// kind of shape.
pub(crate) fn open_side(shape: &Shape, xf: &Xf, p: Vec2) -> bool {
    match &shape.geometry {
        Geometry::ChainSegment(s) => {
            let a = xf.apply(s.segment.point1);
            let b = xf.apply(s.segment.point2);
            (b - a).cross_wide(p - a) >= renew_fixed::Wide::ZERO
        }
        _ => true,
    }
}

/// The mean of a proxy's points placed at `xf`.
pub(crate) fn proxy_center(proxy: &ShapeProxy, xf: &Xf) -> Vec2 {
    let points = proxy.points();
    let mut sum = Vec2::ZERO;
    for p in points {
        sum += xf.apply(*p);
    }
    let n = Fixed::from_int(points.len().max(1) as i32);
    Vec2::new(sum.x.div_or_zero(n), sum.y.div_or_zero(n))
}

/// Whether `candidate` (fraction, shape index) comes before `best`.
fn earlier(candidate: (Fixed, u32), best: Option<(Fixed, u32)>) -> bool {
    best.is_none_or(|b| candidate < b)
}

impl World {
    /// A shape and its body's pose, when the filter accepts it.
    fn query_shape(&self, index: u32, filter: &QueryFilter) -> Option<(&Shape, Xf)> {
        let shape = self.shapes.at(index)?;
        if !filter.accepts(shape) {
            return None;
        }
        let body = self.bodies.at(shape.body.index())?;
        Some((shape, body.xf()))
    }

    /// Visits every shape the filter accepts whose bounds may overlap
    /// `aabb`, with its index and pose: the static, kinematic and dynamic
    /// trees in turn, then the sensors when the filter asks for them. The
    /// visitor returns `false` to stop.
    pub(crate) fn visit_shapes(
        &self,
        aabb: &Aabb2,
        filter: &QueryFilter,
        mut visit: impl FnMut(u32, &Shape, &Xf) -> bool,
    ) {
        let mut going = true;
        for tree in &self.trees {
            tree.query(aabb, Some(filter.mask), |_, index| {
                if let Some((shape, xf)) = self.query_shape(index, filter) {
                    going = visit(index, shape, &xf);
                }
                going
            });
            if !going {
                return;
            }
        }
        if filter.include_sensors {
            for &index in &self.sensors {
                let Some((shape, xf)) = self.query_shape(index, filter) else {
                    continue;
                };
                if shape.aabb.intersects(*aabb) && !visit(index, shape, &xf) {
                    return;
                }
            }
        }
    }

    /// The ray against one shape, within `max_fraction`.
    fn ray_shape(
        &self,
        index: u32,
        shape: &Shape,
        xf: &Xf,
        origin: Vec2,
        translation: Vec2,
        max_fraction: Fixed,
    ) -> Option<RayHit> {
        if let Some((up, top)) = platform_top(shape, xf) {
            let slop = self.config.linear_slop;
            if translation.dot(up) >= Fixed::ZERO || origin.dot(up) < top - slop {
                return None;
            }
        }
        let input = RayCastInput {
            origin: xf.inv_apply(origin),
            translation: xf.inv_rotate(translation),
            max_fraction,
        };
        let (fraction, point, normal) = shape.geometry.ray_cast_local(&input)?;
        Some(RayHit {
            shape: self.shape_handle(index),
            body: shape.body,
            point: xf.apply(point),
            normal: xf.rotate(normal),
            fraction,
        })
    }

    /// Visits every shape the ray from `origin` along `translation` may
    /// cross, the trees first and then the sensors when asked for. The
    /// visitor returns the new maximum fraction.
    fn visit_ray(
        &self,
        origin: Vec2,
        translation: Vec2,
        filter: &QueryFilter,
        mut visit: impl FnMut(u32, &Shape, &Xf, Fixed) -> Fixed,
    ) {
        let mut max_fraction = Fixed::ONE;
        for tree in &self.trees {
            tree.ray_cast(
                origin,
                translation,
                max_fraction,
                filter.mask,
                |_, index, max_t| {
                    let Some((shape, xf)) = self.query_shape(index, filter) else {
                        return max_t;
                    };
                    max_fraction = visit(index, shape, &xf, max_t).min(max_t);
                    max_fraction
                },
            );
        }
        if filter.include_sensors {
            for &index in &self.sensors {
                if let Some((shape, xf)) = self.query_shape(index, filter) {
                    max_fraction = visit(index, shape, &xf, max_fraction).min(max_fraction);
                }
            }
        }
    }

    /// The first shape the ray from `origin` along `translation` hits: the
    /// smallest fraction, ties going to the lower shape index.
    ///
    /// A ray that starts inside a solid shape does not hit it. Chain
    /// segments are hit only from their open side; one-way platforms only by
    /// a ray travelling against the platform's up direction (its body's +Y)
    /// that starts above its top surface.
    #[must_use]
    pub fn cast_ray(
        &self,
        origin: Vec2,
        translation: Vec2,
        filter: &QueryFilter,
    ) -> Option<RayHit> {
        let mut best: Option<RayHit> = None;
        self.visit_ray(origin, translation, filter, |index, shape, xf, max_t| {
            if let Some(hit) = self.ray_shape(index, shape, xf, origin, translation, max_t) {
                let key = best.map(|b| (b.fraction, b.shape.index()));
                if earlier((hit.fraction, index), key) {
                    best = Some(hit);
                }
            }
            // Keep visiting shapes that may tie with the best so far.
            best.map_or(max_t, |b| (b.fraction + Fixed::EPSILON).min(max_t))
        });
        best
    }

    /// Every shape the ray hits, into `out` (cleared first): one hit per
    /// shape, ordered by fraction and then by ascending shape index. The
    /// same rules as [`World::cast_ray`] apply.
    pub fn cast_ray_all(
        &self,
        origin: Vec2,
        translation: Vec2,
        filter: &QueryFilter,
        out: &mut Vec<RayHit>,
    ) {
        out.clear();
        self.visit_ray(origin, translation, filter, |index, shape, xf, max_t| {
            if let Some(hit) = self.ray_shape(index, shape, xf, origin, translation, max_t) {
                out.push(hit);
            }
            max_t
        });
        out.sort_unstable_by_key(|h| (h.fraction, h.shape.index()));
    }

    /// Sweeps a proxy against one shape. `one_way_bottom` is the lowest
    /// reach of the swept shape along the platform's up direction at the
    /// start, used to decide whether a one-way platform is solid; `None`
    /// decides it from the proxy and the motion.
    pub(crate) fn sweep_shape(
        &self,
        shape: &Shape,
        xf_a: &Xf,
        proxy_b: &ShapeProxy,
        xf_b: &Xf,
        translation: Vec2,
        can_encroach: bool,
        one_way_bottom: Option<&dyn Fn(Vec2) -> Fixed>,
    ) -> Option<CastOutput> {
        if let Some((up, top)) = platform_top(shape, xf_a) {
            let slop = self.config.linear_slop;
            let solid = match one_way_bottom {
                Some(bottom) => bottom(up) >= top - slop,
                None => {
                    translation.dot(up) < Fixed::ZERO
                        && -reach_along(proxy_b, xf_b, -up) >= top - slop
                }
            };
            if !solid {
                return None;
            }
        }
        if !open_side(shape, xf_a, proxy_center(proxy_b, xf_b)) {
            return None;
        }
        let out = shape_cast(&ShapeCastInput {
            proxy_a: shape.geometry.proxy(),
            proxy_b: *proxy_b,
            xf_a: *xf_a,
            xf_b: *xf_b,
            translation_b: translation,
            max_fraction: Fixed::ONE,
            can_encroach,
        });
        if !out.hit {
            return None;
        }
        if let Geometry::ChainSegment(s) = &shape.geometry {
            // A chain segment pushes only toward its open side.
            let e = xf_a.rotate(s.segment.point2 - s.segment.point1);
            if Vec2::new(-e.y, e.x).dot(out.normal) < Fixed::ZERO {
                return None;
            }
        }
        Some(out)
    }

    /// The first shape that `geometry`, placed at `pose` and moved along
    /// `translation`, runs into: the smallest fraction, ties going to the
    /// lower shape index.
    ///
    /// The sweep stops where the two shapes' cores are
    /// `max(radius sum − linear slop, linear slop)` apart: sharp polygons a
    /// slop short of touching, shapes with a radius (circles, capsules,
    /// rounded polygons) a slop inside the surface they hit. A sweep that
    /// starts touching or overlapping a shape reports it at fraction zero;
    /// with a zero translation its normal is the zero vector. Chain segments block
    /// only from their open side; one-way platforms only a sweep moving
    /// against the platform's up direction that starts with its lowest point
    /// above the platform's top surface.
    #[must_use]
    pub fn cast_shape(
        &self,
        geometry: &Geometry,
        pose: Transform2,
        translation: Vec2,
        filter: &QueryFilter,
    ) -> Option<ShapeHit> {
        let xf_b = Xf::from_transform(pose);
        let proxy_b = geometry.proxy();
        let swept = geometry.aabb_xf(&xf_b).swept(translation);
        let mut best: Option<ShapeHit> = None;
        self.visit_shapes(&swept, filter, |index, shape, xf_a| {
            if let Some(out) =
                self.sweep_shape(shape, xf_a, &proxy_b, &xf_b, translation, false, None)
            {
                let key = best.map(|b| (b.fraction, b.shape.index()));
                if earlier((out.fraction, index), key) {
                    best = Some(ShapeHit {
                        shape: self.shape_handle(index),
                        body: shape.body,
                        point: out.point,
                        normal: out.normal,
                        fraction: out.fraction,
                    });
                }
            }
            true
        });
        best
    }

    /// The shapes whose world bounds overlap `aabb` (touching counts), into
    /// `out` (cleared first) in ascending shape index. Bounds only: use
    /// [`World::overlap_shape`] for an exact test.
    pub fn overlap_aabb(&self, aabb: Aabb2, filter: &QueryFilter, out: &mut Vec<ShapeHandle>) {
        out.clear();
        self.visit_shapes(&aabb, filter, |index, shape, _| {
            if shape.aabb.intersects(aabb) {
                out.push(self.shape_handle(index));
            }
            true
        });
        out.sort_unstable();
    }

    /// The shapes that `geometry` placed at `pose` overlaps or touches,
    /// exactly, into `out` (cleared first) in ascending shape index. Chain
    /// segments and one-way platforms count from either side.
    pub fn overlap_shape(
        &self,
        geometry: &Geometry,
        pose: Transform2,
        filter: &QueryFilter,
        out: &mut Vec<ShapeHandle>,
    ) {
        out.clear();
        let xf_b = Xf::from_transform(pose);
        let proxy_b = geometry.proxy();
        let bounds = geometry.aabb_xf(&xf_b);
        self.visit_shapes(&bounds, filter, |index, shape, xf_a| {
            let d = shape_distance(
                &DistanceInput {
                    proxy_a: shape.geometry.proxy(),
                    proxy_b,
                    xf_a: *xf_a,
                    xf_b,
                    use_radii: true,
                },
                &mut SimplexCache::default(),
            );
            if d.distance <= Fixed::ZERO {
                out.push(self.shape_handle(index));
            }
            true
        });
        out.sort_unstable();
    }

    /// The shapes containing `point` (boundary included), into `out`
    /// (cleared first) in ascending shape index. Segments and chain
    /// segments contain no points.
    pub fn overlap_point(&self, point: Vec2, filter: &QueryFilter, out: &mut Vec<ShapeHandle>) {
        out.clear();
        let bounds = Aabb2::new(point, point);
        self.visit_shapes(&bounds, filter, |index, shape, xf| {
            if shape.geometry.contains_point(xf.to_transform(), point) {
                out.push(self.shape_handle(index));
            }
            true
        });
        out.sort_unstable();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::BodyDesc;
    use crate::geometry::Circle;
    use crate::shape::{ChainDesc, Filter, ShapeDesc};
    use crate::world::WorldConfig;
    use renew_fixed::Angle;

    fn v(x: i32, y: i32) -> Vec2 {
        Vec2::from_ints(x, y)
    }

    /// A floor box at y in [-1, 0], a crate at (3, 1), a ball on layer 2 at
    /// (-3, 1), and a sensor at (0, 5).
    fn scene() -> (World, [ShapeHandle; 4], BodyHandle) {
        let mut world = World::new(WorldConfig::default());
        let ground = world.create_body(&BodyDesc::fixed().at(v(0, -1)));
        let floor = world
            .create_shape(
                ground,
                &ShapeDesc::rect(Fixed::from_int(10), Fixed::HALF).with_user_data(1),
            )
            .unwrap();
        // The floor's centre is at y = -1 with half height 0.5; move it so the
        // top is at y = 0.
        world.set_transform(ground, Vec2::new(Fixed::ZERO, -Fixed::HALF), Angle::ZERO);
        let crate_body = world.create_body(&BodyDesc::dynamic().at(v(3, 1)));
        let crate_shape = world
            .create_shape(crate_body, &ShapeDesc::rect(Fixed::HALF, Fixed::HALF))
            .unwrap();
        let ball_body = world.create_body(&BodyDesc::dynamic().at(v(-3, 1)));
        let ball = world
            .create_shape(
                ball_body,
                &ShapeDesc::circle(Fixed::HALF).with_filter(Filter::new(2, u32::MAX)),
            )
            .unwrap();
        let sensor_body = world.create_body(&BodyDesc::fixed().at(v(0, 5)));
        let sensor = world
            .create_shape(sensor_body, &ShapeDesc::circle(Fixed::ONE).as_sensor())
            .unwrap();
        (world, [floor, crate_shape, ball, sensor], crate_body)
    }

    #[test]
    fn ray_finds_the_nearest_shape_and_respects_filters() {
        let (world, [floor, crate_shape, ball, _], crate_body) = scene();
        let hit = world
            .cast_ray(v(0, 1), v(10, 0), &QueryFilter::ALL)
            .unwrap();
        assert_eq!(hit.shape, crate_shape);
        assert_eq!(hit.fraction, Fixed::from_ratio(1, 4));
        assert_eq!(hit.point, Vec2::new(Fixed::from_ratio(5, 2), Fixed::ONE));
        assert_eq!(hit.normal, -Vec2::X);
        // Ignoring the crate's body, the ray runs on into nothing.
        assert!(
            world
                .cast_ray(v(0, 1), v(10, 0), &QueryFilter::ALL.ignoring(crate_body))
                .is_none()
        );
        // Down onto the floor.
        let down = world
            .cast_ray(v(0, 3), v(0, -6), &QueryFilter::ALL)
            .unwrap();
        assert_eq!(down.shape, floor);
        assert_eq!(down.fraction, Fixed::HALF);
        // The ball is on layer 2.
        let left = v(-10, 0);
        assert_eq!(
            world
                .cast_ray(v(0, 1), left, &QueryFilter::ALL)
                .unwrap()
                .shape,
            ball
        );
        assert!(
            world
                .cast_ray(v(0, 1), left, &QueryFilter::new(1))
                .is_none()
        );
        // All hits along a line through both, in order.
        let mut all = Vec::new();
        world.cast_ray_all(v(-10, 1), v(20, 0), &QueryFilter::ALL, &mut all);
        let order: Vec<ShapeHandle> = all.iter().map(|h| h.shape).collect();
        assert_eq!(order, vec![ball, crate_shape]);
    }

    #[test]
    fn sensors_only_when_asked() {
        let (world, [_, _, _, sensor], _) = scene();
        assert!(
            world
                .cast_ray(v(0, 10), v(0, -4), &QueryFilter::ALL)
                .is_none()
        );
        let hit = world
            .cast_ray(v(0, 10), v(0, -4), &QueryFilter::ALL.with_sensors(true))
            .unwrap();
        assert_eq!(hit.shape, sensor);
        let mut out = Vec::new();
        world.overlap_point(v(0, 5), &QueryFilter::ALL, &mut out);
        assert_eq!(out, []);
        world.overlap_point(v(0, 5), &QueryFilter::ALL.with_sensors(true), &mut out);
        assert_eq!(out, vec![sensor]);
    }

    #[test]
    fn shape_cast_stops_short_of_the_crate() {
        let (world, [_, crate_shape, _, _], _) = scene();
        let ball = Geometry::Circle(Circle::new(Fixed::HALF));
        let pose = Transform2::from_translation(v(0, 1));
        let hit = world
            .cast_shape(&ball, pose, v(4, 0), &QueryFilter::ALL)
            .unwrap();
        assert_eq!(hit.shape, crate_shape);
        // The ball's centre stops 0.5 short of the face at x = 2.5, plus the
        // slop a rounded cast may overlap by: 2.005 of 4.
        let expected = Fixed::from_milli(2000 + 5) / Fixed::from_int(4);
        assert!((hit.fraction - expected).abs() < Fixed::from_milli(1));
        assert!((hit.normal.x + Fixed::ONE).abs() < Fixed::from_bits(4));
        // Resting on the floor and moving sideways, the floor does not stop it
        // but the crate does.
        let low = Transform2::from_translation(Vec2::new(Fixed::ZERO, Fixed::from_milli(501)));
        let slide = world.cast_shape(
            &ball,
            low,
            v(4, 0),
            &QueryFilter::ALL.ignoring(BodyHandle::INVALID),
        );
        assert_eq!(slide.map(|h| h.shape), Some(crate_shape));
    }

    #[test]
    fn overlaps_by_bounds_exact_shape_and_point() {
        let (world, [floor, crate_shape, ball, _], _) = scene();
        let mut out = Vec::new();
        world.overlap_aabb(Aabb2::new(v(2, 0), v(4, 2)), &QueryFilter::ALL, &mut out);
        assert_eq!(out, vec![floor, crate_shape]);
        // A small circle in the gap between the crate's corner and the floor's
        // bounds overlaps nothing exactly.
        let probe = Geometry::Circle(Circle::new(Fixed::from_milli(200)));
        let gap = Transform2::from_translation(Vec2::new(Fixed::from_milli(1500), Fixed::ONE));
        world.overlap_shape(&probe, gap, &QueryFilter::ALL, &mut out);
        assert_eq!(out, []);
        let into = Transform2::from_translation(Vec2::new(Fixed::from_milli(2400), Fixed::ONE));
        world.overlap_shape(&probe, into, &QueryFilter::ALL, &mut out);
        assert_eq!(out, vec![crate_shape]);
        world.overlap_point(v(-3, 1), &QueryFilter::ALL, &mut out);
        assert_eq!(out, vec![ball]);
        world.overlap_point(v(-3, 1), &QueryFilter::new(1), &mut out);
        assert_eq!(out, []);
    }

    #[test]
    fn one_way_platforms_and_chains_block_from_one_side() {
        let mut world = World::new(WorldConfig::default());
        let body = world.create_body(&BodyDesc::fixed().at(v(0, 2)));
        let platform = world
            .create_shape(
                body,
                &ShapeDesc::rect(Fixed::TWO, Fixed::from_milli(100)).as_one_way(),
            )
            .unwrap();
        // From above, moving down: hit. From below, moving up: through.
        let down = world
            .cast_ray(v(0, 4), v(0, -4), &QueryFilter::ALL)
            .unwrap();
        assert_eq!(down.shape, platform);
        assert!(
            world
                .cast_ray(v(0, 0), v(0, 4), &QueryFilter::ALL)
                .is_none()
        );
        let ball = Geometry::Circle(Circle::new(Fixed::HALF));
        assert!(
            world
                .cast_shape(
                    &ball,
                    Transform2::from_translation(v(0, 0)),
                    v(0, 4),
                    &QueryFilter::ALL
                )
                .is_none()
        );
        let from_above = world.cast_shape(
            &ball,
            Transform2::from_translation(v(0, 4)),
            v(0, -4),
            &QueryFilter::ALL,
        );
        assert_eq!(from_above.map(|h| h.shape), Some(platform));

        // A terrain line left to right: solid below, open above.
        let mut world = World::new(WorldConfig::default());
        let ground = world.create_body(&BodyDesc::fixed());
        let chain = world
            .create_chain(ground, &ChainDesc::open(vec![v(-5, 0), v(0, 0), v(5, 0)]))
            .unwrap();
        let links = world.chain_shapes(chain).to_vec();
        let from_above = world.cast_shape(
            &ball,
            Transform2::from_translation(v(1, 2)),
            v(0, -4),
            &QueryFilter::ALL,
        );
        assert_eq!(from_above.map(|h| h.shape), Some(links[1]));
        assert!(
            world
                .cast_shape(
                    &ball,
                    Transform2::from_translation(v(1, -2)),
                    v(0, 4),
                    &QueryFilter::ALL
                )
                .is_none()
        );
        assert!(
            world
                .cast_ray(v(1, -2), v(0, 4), &QueryFilter::ALL)
                .is_none()
        );
    }

    #[test]
    fn visits_can_stop_at_solids_or_sensors() {
        let (world, [floor, _, _, sensor], _) = scene();
        for (bounds, expected) in [
            (Aabb2::new(v(-10, -2), v(10, 6)), floor),
            (Aabb2::new(v(-1, 4), v(1, 6)), sensor),
        ] {
            let mut visits = Vec::new();
            world.visit_shapes(
                &bounds,
                &QueryFilter::ALL.with_sensors(true),
                |idx, _, _| {
                    visits.push(world.shape_handle(idx));
                    false
                },
            );
            assert_eq!(visits, [expected]);
        }
    }

    #[test]
    fn zero_fraction_cast_from_chain_line_is_directional() {
        let mut world = World::default();
        let ground = world.create_body(&BodyDesc::fixed());
        world
            .create_chain(ground, &ChainDesc::open(vec![v(-5, 0), v(5, 0)]))
            .unwrap();
        let ball = Geometry::Circle(Circle::new(Fixed::HALF));
        let cast = |dir| {
            world.cast_shape(
                &ball,
                Transform2::from_translation(Vec2::ZERO),
                dir,
                &QueryFilter::ALL,
            )
        };
        assert_eq!(cast(-Vec2::Y).map(|h| h.fraction), Some(Fixed::ZERO));
        assert!(cast(Vec2::Y).is_none());
    }

    #[test]
    fn exact_queries_reject_fat_bounds_and_choose_the_first_equal_hit() {
        let mut world = World::default();
        let body = world.create_body(&BodyDesc::fixed());
        let shape = ShapeDesc::circle(Fixed::ONE);
        let first = world.create_shape(body, &shape).unwrap();
        let second_body = world.create_body(&BodyDesc::dynamic());
        let next = world.create_shape(second_body, &shape).unwrap();
        let sensor = world.create_body(&BodyDesc::fixed());
        world.create_shape(sensor, &shape.as_sensor()).unwrap();
        let filter = QueryFilter::ALL.with_sensors(true).ignoring(sensor);
        let mut shapes = Vec::new();
        world.overlap_point(Vec2::ZERO, &QueryFilter::ALL.ignoring(body), &mut shapes);
        assert_eq!(shapes, [next]);
        let corner = Vec2::new(Fixed::from_milli(950), Fixed::from_milli(950));
        world.overlap_point(corner, &filter, &mut shapes);
        assert_eq!(shapes, []);
        let probe = Geometry::Circle(Circle::new(Fixed::from_milli(50)));
        world.overlap_shape(
            &probe,
            Transform2::from_translation(corner),
            &filter,
            &mut shapes,
        );
        assert_eq!(shapes, []);
        let outside = Vec2::X * Fixed::from_milli(1010);
        world.overlap_aabb(Aabb2::new(outside, outside), &filter, &mut shapes);
        assert_eq!(shapes, []);
        let start = v(-2, 0);
        let delta = v(4, 0);
        let hit = world.cast_shape(&probe, Transform2::from_translation(start), delta, &filter);
        assert_eq!(hit.map(|h| h.shape), Some(first));
        assert_eq!(
            world.cast_ray(start, delta, &filter).map(|h| h.shape),
            Some(first)
        );
        let mut rays = Vec::new();
        world.cast_ray_all(start, delta, &filter, &mut rays);
        assert_eq!(
            rays.iter().map(|h| h.shape).collect::<Vec<_>>(),
            [first, next]
        );
        world.cast_ray_all(corner, delta, &filter, &mut rays);
        assert_eq!(rays, []);
    }
}
