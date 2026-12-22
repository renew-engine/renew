//! The collision shapes a character can have.

use renew_fixed::{Fixed, Vec3};
use renew_rigid::Shape;

/// The collision shape of a character. It stands upright along the character's up
/// direction with its bottom at the character's feet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CharacterShape {
    /// A capsule along the up direction.
    Capsule {
        /// Radius in metres.
        radius: Fixed,
        /// Height from the feet to the top in metres, at least twice the radius.
        height: Fixed,
    },
    /// A sphere.
    Sphere {
        /// Radius in metres.
        radius: Fixed,
    },
    /// A box in the character's own frame (X sideways, Y up, Z forward). It turns with the
    /// character's facing.
    Box {
        /// Half the size along each local axis, metres.
        half_extents: Vec3,
    },
}

/// Which point of the character stays where it is when its shape changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShapeAnchor {
    /// The feet stay put: crouching on the ground lowers the head.
    Feet,
    /// The top stays put: crouching in the air lifts the feet.
    Top,
    /// The middle stays put.
    Center,
}

/// The largest size, in metres, a character shape may have along any axis.
const MAX_SIZE: Fixed = Fixed::from_int(1024);

/// The smallest radius or half extent, in metres, a character shape may have.
const MIN_SIZE: Fixed = Fixed::from_milli(10);

impl CharacterShape {
    /// A capsule of `radius` and total `height` (feet to top), metres.
    #[must_use]
    pub const fn capsule(radius: Fixed, height: Fixed) -> Self {
        Self::Capsule { radius, height }
    }

    /// A sphere of `radius` metres.
    #[must_use]
    pub const fn sphere(radius: Fixed) -> Self {
        Self::Sphere { radius }
    }

    /// A box with the given half extents (X sideways, Y up, Z forward), metres.
    #[must_use]
    pub const fn cuboid(half_extents: Vec3) -> Self {
        Self::Box { half_extents }
    }

    /// Height from the feet to the top, metres.
    #[must_use]
    pub fn height(self) -> Fixed {
        match self {
            Self::Capsule { height, .. } => height,
            Self::Sphere { radius } => radius * Fixed::TWO,
            Self::Box { half_extents } => half_extents.y * Fixed::TWO,
        }
    }

    /// Distance from the feet up to the middle of the shape, metres.
    #[must_use]
    pub fn half_height(self) -> Fixed {
        match self {
            Self::Capsule { height, .. } => height * Fixed::HALF,
            Self::Sphere { radius } => radius,
            Self::Box { half_extents } => half_extents.y,
        }
    }

    /// The smallest distance from the middle of the shape to its surface, metres.
    #[must_use]
    pub fn inner_radius(self) -> Fixed {
        match self {
            Self::Capsule { radius, .. } | Self::Sphere { radius } => radius,
            Self::Box { half_extents } => half_extents.min_component(),
        }
    }

    /// Whether the shape looks the same at every facing (capsules and spheres).
    #[must_use]
    pub fn is_round(self) -> bool {
        !matches!(self, Self::Box { .. })
    }

    /// Whether every size is between 1 cm and 1024 m and a capsule is at least as tall as it
    /// is wide.
    #[must_use]
    pub fn is_valid(self) -> bool {
        let ok = |v: Fixed| v >= MIN_SIZE && v <= MAX_SIZE;
        match self {
            Self::Capsule { radius, height } => {
                ok(radius) && height <= MAX_SIZE && height >= radius * Fixed::TWO
            }
            Self::Sphere { radius } => ok(radius),
            Self::Box { half_extents } => {
                ok(half_extents.x) && ok(half_extents.y) && ok(half_extents.z)
            }
        }
    }

    /// The rigid-body shape, centred on the middle of the character shape.
    #[must_use]
    pub fn to_rigid(self) -> Shape {
        match self {
            Self::Capsule { radius, height } => Shape::Capsule {
                half_height: (height * Fixed::HALF - radius).max(Fixed::ZERO),
                radius,
            },
            Self::Sphere { radius } => Shape::Sphere { radius },
            Self::Box { half_extents } => Shape::Box { half_extents },
        }
    }

    /// The same shape with every face moved inward by `inset` metres, or `None` when that
    /// leaves a shape that is not valid.
    #[must_use]
    pub fn inset(self, inset: Fixed) -> Option<Self> {
        let shrunk = match self {
            Self::Capsule { radius, height } => Self::Capsule {
                radius: radius - inset,
                height: height - inset * Fixed::TWO,
            },
            Self::Sphere { radius } => Self::Sphere {
                radius: radius - inset,
            },
            Self::Box { half_extents } => Self::Box {
                half_extents: half_extents - Vec3::splat(inset),
            },
        };
        shrunk.is_valid().then_some(shrunk)
    }

    /// Where the feet go when this shape is replaced by `next` holding `anchor` in place,
    /// given the current feet position and up direction.
    #[must_use]
    pub fn anchored_feet(self, next: Self, anchor: ShapeAnchor, feet: Vec3, up: Vec3) -> Vec3 {
        let shift = match anchor {
            ShapeAnchor::Feet => Fixed::ZERO,
            ShapeAnchor::Top => self.height() - next.height(),
            ShapeAnchor::Center => self.half_height() - next.half_height(),
        };
        feet + up * shift
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn near(a: Fixed, b: Fixed) -> bool {
        (a - b).abs() <= Fixed::from_bits(2)
    }

    #[test]
    fn capsule_maps_to_rigid_segment() {
        let c = CharacterShape::capsule(Fixed::from_milli(300), Fixed::from_milli(1800));
        assert!(c.is_valid());
        assert!(near(c.half_height(), Fixed::from_milli(900)));
        match c.to_rigid() {
            Shape::Capsule {
                half_height,
                radius,
            } => {
                assert!(near(half_height, Fixed::from_milli(600)));
                assert_eq!(radius, Fixed::from_milli(300));
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn invalid_shapes_are_refused() {
        assert!(!CharacterShape::capsule(Fixed::ONE, Fixed::ONE).is_valid());
        assert!(!CharacterShape::sphere(Fixed::ZERO).is_valid());
        assert!(CharacterShape::capsule(Fixed::HALF, Fixed::ONE).is_valid());
        let b = CharacterShape::cuboid(Vec3::splat(Fixed::from_milli(15)));
        assert!(b.is_valid());
        assert!(b.inset(Fixed::from_milli(10)).is_none());
    }

    #[test]
    fn anchors_place_the_feet() {
        let stand = CharacterShape::capsule(Fixed::from_milli(300), Fixed::from_milli(1800));
        let crouch = CharacterShape::capsule(Fixed::from_milli(300), Fixed::from_milli(1000));
        let feet = Vec3::from_ints(1, 2, 3);
        assert_eq!(
            stand.anchored_feet(crouch, ShapeAnchor::Feet, feet, Vec3::Y),
            feet
        );
        let top = stand.anchored_feet(crouch, ShapeAnchor::Top, feet, Vec3::Y);
        assert!(near(top.y, Fixed::from_milli(2800)));
        let middle = stand.anchored_feet(crouch, ShapeAnchor::Center, feet, Vec3::Y);
        assert!(near(middle.y, Fixed::from_milli(2400)));
    }
}
