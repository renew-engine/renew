//! Shape descriptors, materials, collision filters, and the stored shape.

use renew_fixed::{Aabb2, Fixed, Vec2};

use crate::geometry::{Capsule, Circle, Geometry, Polygon, Segment};
use crate::handle::{BodyHandle, ChainHandle};

/// How two shapes' coefficients are combined into one for their contact.
/// When the two shapes ask for different rules, the later variant in this
/// list wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Combine {
    /// `sqrt(a · b)`.
    GeometricMean,
    /// `(a + b) / 2`.
    Average,
    /// The smaller.
    Min,
    /// `a · b`.
    Multiply,
    /// The larger.
    Max,
}

impl Combine {
    /// Combines two coefficients by the higher-priority rule of the two.
    #[must_use]
    pub fn mix(a: Fixed, rule_a: Self, b: Fixed, rule_b: Self) -> Fixed {
        match rule_a.max(rule_b) {
            Self::GeometricMean => (a.max(Fixed::ZERO) * b.max(Fixed::ZERO)).sqrt_or_zero(),
            Self::Average => (a + b) * Fixed::HALF,
            Self::Min => a.min(b),
            Self::Multiply => a * b,
            Self::Max => a.max(b),
        }
    }
}

/// Surface properties of a shape.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Material {
    /// Coulomb friction coefficient, usually in `[0, 1]`. Default 0.6.
    pub friction: Fixed,
    /// Bounciness in `[0, 1]`: the fraction of the approach speed returned.
    /// Default 0.
    pub restitution: Fixed,
    /// Rolling resistance, dimensionless: the opposing torque is this times
    /// the rolling radius times the normal force. Default 0.
    pub rolling_resistance: Fixed,
    /// Surface speed along the contact tangent, m/s, for conveyor belts.
    /// Default 0.
    pub tangent_speed: Fixed,
    /// How friction combines with the other shape's. Default
    /// [`Combine::GeometricMean`].
    pub friction_combine: Combine,
    /// How restitution combines with the other shape's. Default
    /// [`Combine::Max`].
    pub restitution_combine: Combine,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            friction: Fixed::from_ratio(6, 10),
            restitution: Fixed::ZERO,
            rolling_resistance: Fixed::ZERO,
            tangent_speed: Fixed::ZERO,
            friction_combine: Combine::GeometricMean,
            restitution_combine: Combine::Max,
        }
    }
}

/// Which shapes may touch which.
///
/// Two shapes in the same non-zero `group` always collide when the group is
/// positive and never when it is negative. Otherwise they collide exactly
/// when `a.layer & b.mask != 0` and `b.layer & a.mask != 0`. Queries match a
/// shape when `shape.layer & query.mask != 0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Filter {
    /// The layers this shape is on (bit set).
    pub layer: u32,
    /// The layers this shape collides with (bit set).
    pub mask: u32,
    /// Group override; zero for none.
    pub group: i32,
}

impl Filter {
    /// On layer 1, colliding with everything.
    pub const DEFAULT: Self = Self {
        layer: 1,
        mask: u32::MAX,
        group: 0,
    };

    /// A filter on `layer` colliding with `mask`.
    #[must_use]
    pub const fn new(layer: u32, mask: u32) -> Self {
        Self {
            layer,
            mask,
            group: 0,
        }
    }

    /// The same filter in `group`.
    #[must_use]
    pub const fn with_group(self, group: i32) -> Self {
        Self {
            layer: self.layer,
            mask: self.mask,
            group,
        }
    }

    /// Positive groups can admit pairs even when both masks are empty.
    /// Only the final pair test can reject a candidate in that case.
    pub(crate) fn candidate_mask(self) -> Option<u32> {
        (self.group <= 0).then_some(self.mask)
    }

    /// Whether shapes with these two filters may collide.
    #[must_use]
    pub const fn should_collide(self, other: Self) -> bool {
        if self.group == other.group && self.group != 0 {
            return self.group > 0;
        }
        (self.layer & other.mask) != 0 && (other.layer & self.mask) != 0
    }
}

impl Default for Filter {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Everything needed to create a shape on a body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShapeDesc {
    /// The geometry, in the body's local frame.
    pub geometry: Geometry,
    /// Density in kg/m². Default 1. Sensors add no mass.
    pub density: Fixed,
    /// Surface properties.
    pub material: Material,
    /// Collision filter.
    pub filter: Filter,
    /// A sensor detects overlaps (sensor events) and never pushes anything.
    pub sensor: bool,
    /// A one-way platform: solid only against shapes that arrive from the
    /// body's local +Y side, moving down onto it; shapes coming from below or
    /// the sides pass through.
    pub one_way: bool,
    /// Report contact begin and end events for this shape. Default true.
    pub contact_events: bool,
    /// Report hit events (impacts above the world's hit threshold). Default
    /// false.
    pub hit_events: bool,
    /// Call [`crate::ContactHooks::pre_solve`] for this shape's contacts.
    /// Default false.
    pub pre_solve: bool,
    /// Whether this sensor (or this shape, seen by sensors) takes part in
    /// sensor events. Default true.
    pub sensor_events: bool,
    /// Free for the caller.
    pub user_data: u64,
}

impl ShapeDesc {
    /// A shape with default density, material and filter.
    #[must_use]
    pub fn new(geometry: Geometry) -> Self {
        Self {
            geometry,
            density: Fixed::ONE,
            material: Material::default(),
            filter: Filter::DEFAULT,
            sensor: false,
            one_way: false,
            contact_events: true,
            hit_events: false,
            pre_solve: false,
            sensor_events: true,
            user_data: 0,
        }
    }

    /// A circle of `radius` at the body origin.
    #[must_use]
    pub fn circle(radius: Fixed) -> Self {
        Self::new(Geometry::Circle(Circle::new(radius)))
    }

    /// A capsule between two local points.
    #[must_use]
    pub fn capsule(center1: Vec2, center2: Vec2, radius: Fixed) -> Self {
        Self::new(Geometry::Capsule(Capsule::new(center1, center2, radius)))
    }

    /// An axis-aligned box of half widths `(half_width, half_height)` at the
    /// body origin.
    #[must_use]
    pub fn rect(half_width: Fixed, half_height: Fixed) -> Self {
        Self::new(Geometry::Polygon(Polygon::new_box(half_width, half_height)))
    }

    /// A convex polygon.
    #[must_use]
    pub fn polygon(polygon: Polygon) -> Self {
        Self::new(Geometry::Polygon(polygon))
    }

    /// A thin two-sided segment between two local points.
    #[must_use]
    pub fn segment(point1: Vec2, point2: Vec2) -> Self {
        Self::new(Geometry::Segment(Segment::new(point1, point2)))
    }

    /// With a density in kg/m².
    #[must_use]
    pub fn with_density(mut self, density: Fixed) -> Self {
        self.density = density;
        self
    }

    /// With a friction coefficient.
    #[must_use]
    pub fn with_friction(mut self, friction: Fixed) -> Self {
        self.material.friction = friction;
        self
    }

    /// With a restitution coefficient.
    #[must_use]
    pub fn with_restitution(mut self, restitution: Fixed) -> Self {
        self.material.restitution = restitution;
        self
    }

    /// With a whole material.
    #[must_use]
    pub fn with_material(mut self, material: Material) -> Self {
        self.material = material;
        self
    }

    /// With a collision filter.
    #[must_use]
    pub fn with_filter(mut self, filter: Filter) -> Self {
        self.filter = filter;
        self
    }

    /// As a sensor.
    #[must_use]
    pub fn as_sensor(mut self) -> Self {
        self.sensor = true;
        self
    }

    /// As a one-way platform.
    #[must_use]
    pub fn as_one_way(mut self) -> Self {
        self.one_way = true;
        self
    }

    /// With hit events on or off.
    #[must_use]
    pub fn with_hit_events(mut self, on: bool) -> Self {
        self.hit_events = on;
        self
    }

    /// With the pre-solve hook on or off.
    #[must_use]
    pub fn with_pre_solve(mut self, on: bool) -> Self {
        self.pre_solve = on;
        self
    }

    /// With caller data.
    #[must_use]
    pub fn with_user_data(mut self, data: u64) -> Self {
        self.user_data = data;
        self
    }
}

/// Which broadphase tree a shape's proxy lives in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TreeKind {
    Static = 0,
    Kinematic = 1,
    Dynamic = 2,
}

/// A shape attached to a body. Read through [`crate::World::shape`].
#[derive(Clone, Debug)]
pub struct Shape {
    pub(crate) body: BodyHandle,
    pub(crate) geometry: Geometry,
    pub(crate) density: Fixed,
    pub(crate) material: Material,
    pub(crate) filter: Filter,
    pub(crate) sensor: bool,
    pub(crate) one_way: bool,
    pub(crate) contact_events: bool,
    pub(crate) hit_events: bool,
    pub(crate) pre_solve: bool,
    pub(crate) sensor_events: bool,
    pub(crate) user_data: u64,
    pub(crate) chain: Option<ChainHandle>,
    /// Tight world bounds at the last update.
    pub(crate) aabb: Aabb2,
    /// Fattened bounds stored in the tree.
    pub(crate) fat_aabb: Aabb2,
    pub(crate) proxy: i32,
    pub(crate) tree: TreeKind,
    /// Shapes currently overlapping this sensor, ascending shape index.
    pub(crate) sensor_overlaps: Vec<u32>,
}

impl Shape {
    /// The body this shape is attached to.
    #[must_use]
    pub fn body(&self) -> BodyHandle {
        self.body
    }

    /// The geometry, in the body's local frame.
    #[must_use]
    pub fn geometry(&self) -> &Geometry {
        &self.geometry
    }

    /// Density, kg/m².
    #[must_use]
    pub fn density(&self) -> Fixed {
        self.density
    }

    /// Surface properties.
    #[must_use]
    pub fn material(&self) -> Material {
        self.material
    }

    /// Collision filter.
    #[must_use]
    pub fn filter(&self) -> Filter {
        self.filter
    }

    /// Whether this shape is a sensor.
    #[must_use]
    pub fn is_sensor(&self) -> bool {
        self.sensor
    }

    /// Whether this shape is a one-way platform.
    #[must_use]
    pub fn is_one_way(&self) -> bool {
        self.one_way
    }

    /// Caller data.
    #[must_use]
    pub fn user_data(&self) -> u64 {
        self.user_data
    }

    /// The chain this shape is a link of, if any.
    #[must_use]
    pub fn chain(&self) -> Option<ChainHandle> {
        self.chain
    }

    /// World bounds at the end of the last step (or creation).
    #[must_use]
    pub fn aabb(&self) -> Aabb2 {
        self.aabb
    }

    pub(crate) fn digest(&self, d: &mut renew_fixed::Digest) {
        d.write_u32(self.body.index());
        d.write_u32(self.body.generation());
        self.geometry.digest(d);
        d.write_fixed(self.density);
        let m = self.material;
        d.write_fixed(m.friction);
        d.write_fixed(m.restitution);
        d.write_fixed(m.rolling_resistance);
        d.write_fixed(m.tangent_speed);
        d.write_u8(m.friction_combine as u8);
        d.write_u8(m.restitution_combine as u8);
        d.write_u32(self.filter.layer);
        d.write_u32(self.filter.mask);
        d.write_i32(self.filter.group);
        d.write_bool(self.sensor);
        d.write_bool(self.one_way);
        d.write_bool(self.contact_events);
        d.write_bool(self.hit_events);
        d.write_bool(self.pre_solve);
        d.write_bool(self.sensor_events);
        d.write_u64(self.user_data);
        d.write_vec2(self.fat_aabb.min);
        d.write_vec2(self.fat_aabb.max);
        d.write_u8(self.tree as u8);
        d.write_len(self.sensor_overlaps.len());
        for s in &self.sensor_overlaps {
            d.write_u32(*s);
        }
    }
}

/// A run of smooth one-sided segments: terrain and level outlines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChainDesc {
    /// The vertices in the body's local frame. The solid side is to the
    /// right of the direction of travel (see [`crate::ChainSegment`]). An open
    /// chain needs at least two points; its first and last segments get
    /// ghost vertices extending them straight on. A loop needs at least
    /// three and closes back to the first point.
    pub points: Vec<Vec2>,
    /// Whether the last point connects back to the first.
    pub looped: bool,
    /// Surface properties of every segment.
    pub material: Material,
    /// Collision filter of every segment.
    pub filter: Filter,
    /// Report contact events for the segments. Default false.
    pub contact_events: bool,
    /// Free for the caller (copied to every segment).
    pub user_data: u64,
}

impl ChainDesc {
    /// An open chain through `points`.
    #[must_use]
    pub fn open(points: Vec<Vec2>) -> Self {
        Self {
            points,
            looped: false,
            material: Material::default(),
            filter: Filter::DEFAULT,
            contact_events: false,
            user_data: 0,
        }
    }

    /// A closed loop through `points`.
    #[must_use]
    pub fn looped(points: Vec<Vec2>) -> Self {
        Self {
            looped: true,
            ..Self::open(points)
        }
    }

    /// With a material.
    #[must_use]
    pub fn with_material(mut self, material: Material) -> Self {
        self.material = material;
        self
    }

    /// With a filter.
    #[must_use]
    pub fn with_filter(mut self, filter: Filter) -> Self {
        self.filter = filter;
        self
    }
}
