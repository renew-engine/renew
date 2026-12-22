//! What a character stands on, what it touched, and what happened during a move.

use core::fmt;
use renew_fixed::{Digest, Fixed, Vec3};
use renew_rigid::{BodyHandle, ColliderHandle, RigidError};

/// How a character is supported.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum GroundState {
    /// On walkable ground.
    Grounded,
    /// Resting against ground too steep to stand on (or hanging too far past an edge); it
    /// slides off under gravity.
    Sliding,
    /// Nothing underneath.
    Airborne,
}

/// The ground under a character.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Ground {
    /// How the character is supported.
    pub state: GroundState,
    /// The body underneath ([`BodyHandle::INVALID`] when airborne).
    pub body: BodyHandle,
    /// The collider underneath ([`ColliderHandle::INVALID`] when airborne).
    pub collider: ColliderHandle,
    /// The support point, world space.
    pub point: Vec3,
    /// Unit normal of the supporting surface. For an edge the character stands on, the
    /// normal of the face whose edge it is; for an edge it slides off, a steep normal
    /// pointing away from the edge. The up direction when airborne.
    pub normal: Vec3,
    /// Velocity of the ground at the support point, m/s (zero for static ground).
    pub velocity: Vec3,
    /// Gap between the shape and the ground, metres.
    pub distance: Fixed,
    /// Whether the support is an edge rather than a face.
    pub on_edge: bool,
}

impl Ground {
    /// No ground, with `up` as the reported normal.
    #[must_use]
    pub fn airborne(up: Vec3) -> Self {
        Self {
            state: GroundState::Airborne,
            body: BodyHandle::INVALID,
            collider: ColliderHandle::INVALID,
            point: Vec3::ZERO,
            normal: up,
            velocity: Vec3::ZERO,
            distance: Fixed::ZERO,
            on_edge: false,
        }
    }

    /// Whether there is ground under the character (grounded or sliding).
    #[must_use]
    pub fn is_supported(&self) -> bool {
        self.state != GroundState::Airborne
    }

    pub(crate) fn write_digest(&self, d: &mut Digest) {
        d.write_u8(match self.state {
            GroundState::Grounded => 0,
            GroundState::Sliding => 1,
            GroundState::Airborne => 2,
        });
        d.write_u32(self.body.index());
        d.write_u32(self.body.generation());
        d.write_u32(self.collider.index());
        d.write_u32(self.collider.generation());
        d.write_vec3(self.point);
        d.write_vec3(self.normal);
        d.write_vec3(self.velocity);
        d.write_fixed(self.distance);
        d.write_bool(self.on_edge);
    }
}

/// What kind of surface a hit was, judged by its normal against the up direction.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HitKind {
    /// Walkable ground.
    Ground,
    /// Facing up, but too steep to stand on.
    Slope,
    /// A wall (facing sideways, or overhanging less than a walkable slope).
    Wall,
    /// Facing down at least as much as a walkable slope faces up.
    Ceiling,
}

/// A surface the character ran into during a move.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CharacterHit {
    /// The body that was hit.
    pub body: BodyHandle,
    /// The collider that was hit.
    pub collider: ColliderHandle,
    /// Contact point, world space.
    pub point: Vec3,
    /// Unit surface normal, facing the character.
    pub normal: Vec3,
    /// What kind of surface it is.
    pub kind: HitKind,
    /// How fast the character was closing on it along the normal, m/s (relative to the
    /// body's own motion).
    pub speed: Fixed,
    /// Impulse the character applied to the body by pushing it, N s (zero unless dynamic).
    pub impulse: Vec3,
}

/// What happened during one [`crate::Character::move_and_slide`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MoveReport {
    /// Total change of position, metres, everything included.
    pub displacement: Vec3,
    /// Part of the displacement that came from riding moving ground.
    pub carried: Vec3,
    /// Part of the displacement that pushed the character out of overlaps.
    pub pushed_out: Vec3,
    /// Velocity the character gained from bodies striking it, m/s.
    pub knocked: Vec3,
    /// The character landed on walkable ground this move.
    pub landed: bool,
    /// Speed into the ground at landing, m/s (zero unless `landed`).
    pub impact_speed: Fixed,
    /// The character left the ground this move (jumped or walked off).
    pub left_ground: bool,
    /// Height climbed by stepping up, metres.
    pub stepped_up: Fixed,
    /// Distance pulled down onto the ground by snapping, metres.
    pub snapped_down: Fixed,
    /// The character is pressed between surfaces it cannot be pushed clear of.
    pub squeezed: bool,
}

/// Why a character call was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CharacterError {
    /// The shape is not valid ([`crate::CharacterShape::is_valid`]), or too small for the
    /// proxy inset.
    InvalidShape,
    /// The new shape does not fit where it would be.
    Blocked,
    /// The rigid world refused a call.
    Rigid(RigidError),
}

impl fmt::Display for CharacterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidShape => f.write_str("character shape is not valid"),
            Self::Blocked => f.write_str("the new shape does not fit"),
            Self::Rigid(e) => write!(f, "rigid world refused the call: {e}"),
        }
    }
}

impl std::error::Error for CharacterError {}

impl From<RigidError> for CharacterError {
    fn from(e: RigidError) -> Self {
        Self::Rigid(e)
    }
}
