//! Colliders: a shape attached to a body, with its surface and filtering.

use crate::handle::BodyHandle;
use crate::shape::Shape;
use crate::{Aabb, Filter};
use renew_fixed::{Fixed, Transform3, Vec3};

/// How two materials' coefficients become one for a contact.
///
/// When the two materials name different rules, the later one in this list wins.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Combine {
    /// The mean of the two.
    #[default]
    Average,
    /// The smaller.
    Min,
    /// The product.
    Multiply,
    /// The larger.
    Max,
}

impl Combine {
    /// Combines `a` and `b` under the stronger of the two rules.
    #[must_use]
    pub fn apply(self, other: Self, a: Fixed, b: Fixed) -> Fixed {
        match self.max(other) {
            Self::Average => (a + b) * Fixed::HALF,
            Self::Min => a.min(b),
            Self::Multiply => a * b,
            Self::Max => a.max(b),
        }
    }
}

/// Surface properties of a collider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Material {
    /// Coulomb friction coefficient.
    pub friction: Fixed,
    /// Bounciness: 0 keeps none of the approach speed, 1 keeps all of it.
    pub restitution: Fixed,
    /// How friction combines with the other surface's.
    pub friction_combine: Combine,
    /// How restitution combines with the other surface's.
    pub restitution_combine: Combine,
    /// Resistance to rolling, as a lever arm in metres (torque limit = arm × normal force). Zero is off.
    pub rolling_resistance: Fixed,
    /// Resistance to spinning about the contact normal, as a lever arm in metres. Zero is off.
    pub spinning_resistance: Fixed,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            friction: Fixed::HALF,
            restitution: Fixed::ZERO,
            friction_combine: Combine::Average,
            restitution_combine: Combine::Average,
            rolling_resistance: Fixed::ZERO,
            spinning_resistance: Fixed::ZERO,
        }
    }
}

/// Everything needed to attach a collider to a body.
#[derive(Clone, Debug)]
pub struct ColliderDesc {
    /// The geometry.
    pub shape: Shape,
    /// Pose of the shape in the body's frame.
    pub local: Transform3,
    /// Density in kg/m³; used when `mass` is `None`. The collider's mass is its volume times
    /// this, kept to 2⁻³² kg, so a grain of a few milligrams keeps its true mass. A density
    /// that is zero or negative gives the collider no mass.
    pub density: Fixed,
    /// Mass of this collider in kg, overriding the density. Zero or negative gives it no mass.
    ///
    /// A dynamic body none of whose colliders gives mass (no colliders, sensors only, or only
    /// zero-mass ones) is treated as a 1 kg point with the inertia of a small ball.
    pub mass: Option<Fixed>,
    /// Surface properties.
    pub material: Material,
    /// Collision layer and mask.
    pub filter: Filter,
    /// A sensor reports overlaps as trigger events and produces no contact forces or mass.
    pub sensor: bool,
    /// Opaque value for the caller.
    pub user_data: u64,
    /// Colliders sharing a non-zero group never collide with each other (see [`crate::World::new_collision_group`]).
    pub group: u32,
}

impl ColliderDesc {
    /// A collider of the given shape with default material, density 1000 kg/m³ and no filtering.
    #[must_use]
    pub fn new(shape: Shape) -> Self {
        Self {
            shape,
            local: Transform3::IDENTITY,
            density: Fixed::from_int(1000),
            mass: None,
            material: Material::default(),
            filter: Filter::ALL,
            sensor: false,
            user_data: 0,
            group: 0,
        }
    }

    /// Puts the collider in a no-collision group; zero is no group.
    #[must_use]
    pub fn with_group(mut self, group: u32) -> Self {
        self.group = group;
        self
    }

    /// A ball.
    #[must_use]
    pub fn sphere(radius: Fixed) -> Self {
        Self::new(Shape::Sphere { radius })
    }

    /// A capsule along local Y; `half_height` is half the inner segment.
    #[must_use]
    pub fn capsule(half_height: Fixed, radius: Fixed) -> Self {
        Self::new(Shape::Capsule {
            half_height,
            radius,
        })
    }

    /// A box.
    #[must_use]
    pub fn cuboid(half_extents: Vec3) -> Self {
        Self::new(Shape::Box { half_extents })
    }

    /// A cylinder along local Y.
    #[must_use]
    pub fn cylinder(half_height: Fixed, radius: Fixed) -> Self {
        Self::new(Shape::Cylinder {
            half_height,
            radius,
        })
    }

    /// The half-space below the collider's local XZ plane.
    #[must_use]
    pub fn plane() -> Self {
        Self::new(Shape::Plane)
    }

    /// Sets the pose in the body's frame.
    #[must_use]
    pub fn at(mut self, local: Transform3) -> Self {
        self.local = local;
        self
    }

    /// Sets the density (kg/m³).
    #[must_use]
    pub fn with_density(mut self, density: Fixed) -> Self {
        self.density = density;
        self
    }

    /// Sets the collider's mass (kg), overriding density.
    #[must_use]
    pub fn with_mass(mut self, mass: Fixed) -> Self {
        self.mass = Some(mass);
        self
    }

    /// Sets the surface properties.
    #[must_use]
    pub fn with_material(mut self, material: Material) -> Self {
        self.material = material;
        self
    }

    /// Sets the friction coefficient.
    #[must_use]
    pub fn with_friction(mut self, friction: Fixed) -> Self {
        self.material.friction = friction;
        self
    }

    /// Sets the restitution.
    #[must_use]
    pub fn with_restitution(mut self, restitution: Fixed) -> Self {
        self.material.restitution = restitution;
        self
    }

    /// Sets the layer and mask.
    #[must_use]
    pub fn with_filter(mut self, filter: Filter) -> Self {
        self.filter = filter;
        self
    }

    /// Makes the collider a sensor (trigger).
    #[must_use]
    pub fn as_sensor(mut self) -> Self {
        self.sensor = true;
        self
    }

    /// Sets the caller's opaque value.
    #[must_use]
    pub fn with_user_data(mut self, data: u64) -> Self {
        self.user_data = data;
        self
    }
}

/// A collider. Read it through [`crate::World::collider`].
#[derive(Clone, Debug)]
pub struct Collider {
    pub(crate) body: BodyHandle,
    pub(crate) shape: Shape,
    pub(crate) local: Transform3,
    pub(crate) density: Fixed,
    pub(crate) mass: Option<Fixed>,
    pub(crate) material: Material,
    pub(crate) filter: Filter,
    pub(crate) sensor: bool,
    pub(crate) user_data: u64,
    pub(crate) group: u32,
    /// World pose, refreshed whenever the body moves.
    pub(crate) pose: Transform3,
    /// Tight world bounds at `pose`.
    pub(crate) aabb: Aabb,
    /// Bounds used by the broadphase in the last step: `aabb` grown by the speculative margin
    /// and, on a body that is moving, swept along the body's travel over the step (linear
    /// velocity times the step, plus a bound for its rotation), the travel being capped at
    /// `WorldConfig::max_speculative_travel`. Rebuilt every step for colliders on kinematic
    /// and dynamic bodies; not used for colliders on static bodies.
    pub(crate) fat: Aabb,
}

impl Collider {
    /// The body this collider is attached to.
    #[must_use]
    pub fn body(&self) -> BodyHandle {
        self.body
    }

    /// The geometry.
    #[must_use]
    pub fn shape(&self) -> &Shape {
        &self.shape
    }

    /// Pose in the body's frame.
    #[must_use]
    pub fn local(&self) -> Transform3 {
        self.local
    }

    /// World pose as of the last step or teleport.
    #[must_use]
    pub fn world_pose(&self) -> Transform3 {
        self.pose
    }

    /// World bounds as of the last step or teleport.
    #[must_use]
    pub fn aabb(&self) -> Aabb {
        self.aabb
    }

    /// Surface properties.
    #[must_use]
    pub fn material(&self) -> Material {
        self.material
    }

    /// Layer and mask.
    #[must_use]
    pub fn filter(&self) -> Filter {
        self.filter
    }

    /// Whether this is a sensor.
    #[must_use]
    pub fn is_sensor(&self) -> bool {
        self.sensor
    }

    /// The caller's opaque value.
    #[must_use]
    pub fn user_data(&self) -> u64 {
        self.user_data
    }

    /// Density in kg/m³.
    #[must_use]
    pub fn density(&self) -> Fixed {
        self.density
    }

    /// The no-collision group; zero is none.
    #[must_use]
    pub fn group(&self) -> u32 {
        self.group
    }
}
