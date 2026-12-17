//! Persistent contact state: pairs, manifolds, points, and the events they raise.

use crate::handle::{BodyHandle, ColliderHandle};
use renew_fixed::{Fixed, Vec3};

/// One point of a contact manifold.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContactPoint {
    /// World position, midway between the two surfaces, as of the last narrowphase.
    pub point: Vec3,
    /// Gap along the normal in metres; negative when the shapes overlap.
    pub separation: Fixed,
    /// Normal impulse applied in the last substep, N·s (kept for warm starting).
    pub normal_impulse: Fixed,
    /// Identifies which features of the two shapes made this point, for matching between steps.
    pub feature: u32,
    /// The point relative to body A's centre of mass, in A's axes.
    pub(crate) local_a: Vec3,
}

/// Up to four contact points sharing one normal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Manifold {
    /// Unit normal pointing from collider A toward collider B, world space.
    pub normal: Vec3,
    /// The points; only the first `count` are meaningful.
    pub points: [ContactPoint; 4],
    /// Number of points in use.
    pub count: u8,
    /// Against a mesh or height field: the lowest index of the triangles this manifold covers
    /// (triangles pushing the same way share one manifold). Zero otherwise.
    pub sub: u32,
    /// Accumulated friction impulses along the two tangents, N·s.
    pub(crate) tangent_impulse: [Fixed; 2],
    /// Accumulated torsional friction impulse about the normal.
    pub(crate) twist_impulse: Fixed,
    /// Accumulated rolling-resistance impulses.
    pub(crate) roll_impulse: [Fixed; 2],
}

impl Manifold {
    /// The points in use.
    #[must_use]
    pub fn points(&self) -> &[ContactPoint] {
        &self.points[..self.count as usize]
    }

    /// Adds a point if there is room.
    pub(crate) fn push(&mut self, point: ContactPoint) {
        if (self.count as usize) < self.points.len() {
            self.points[self.count as usize] = point;
            self.count += 1;
        }
    }
}

/// Two colliders whose bounds overlap, with their contact manifolds.
///
/// The manifolds may hold speculative points: points whose `separation` is still positive,
/// created ahead of touching so a fast body is stopped at the surface instead of beyond it.
#[derive(Clone, Debug)]
pub struct ContactPair {
    /// The collider with the lower index.
    pub collider_a: ColliderHandle,
    /// The collider with the higher index.
    pub collider_b: ColliderHandle,
    /// Body of `collider_a`.
    pub body_a: BodyHandle,
    /// Body of `collider_b`.
    pub body_b: BodyHandle,
    /// One manifold for convex pairs; one per distinct contact normal against meshes and height fields.
    pub(crate) manifolds: Vec<Manifold>,
    /// Whether the pair has anything for the solver: contact points, including speculative
    /// ones still a gap away (solid pairs), or an overlap (sensor pairs).
    pub(crate) touching: bool,
    /// Whether the surfaces actually meet: a point within the contact tolerance, or a normal
    /// impulse applied in the last step (solid pairs); an overlap (sensor pairs). Events and
    /// [`ContactPair::is_touching`] follow this, not `touching`.
    pub(crate) contact: bool,
    /// Whether the pair ties its bodies into one island: in contact, or closing fast enough
    /// to be in contact by the end of the step.
    pub(crate) engaged: bool,
    /// Whether either collider is a sensor (overlap only, no response).
    pub(crate) sensor: bool,
    /// Combined friction coefficient.
    pub(crate) friction: Fixed,
    /// Combined restitution.
    pub(crate) restitution: Fixed,
    /// Combined rolling resistance arm, metres.
    pub(crate) rolling: Fixed,
    /// Combined spinning resistance arm, metres.
    pub(crate) spinning: Fixed,
    /// Sum of normal impulses over the last step, N·s.
    pub(crate) step_impulse: Fixed,
    /// Fastest closing speed of any contact point before the last step's solve, m/s.
    pub(crate) step_approach: Fixed,
    /// Whether the pair started touching in the last step.
    pub(crate) began: bool,
    /// Whether the narrowphase refreshed the pair in the last step (false while both bodies rest).
    pub(crate) fresh: bool,
}

impl ContactPair {
    /// The pair's manifolds.
    #[must_use]
    pub fn manifolds(&self) -> &[Manifold] {
        &self.manifolds
    }

    /// Whether the colliders are in contact (or overlapping, for a sensor pair).
    ///
    /// Solid colliders are in contact when a contact point's gap is within the contact
    /// tolerance (`WorldConfig::linear_slop`, or half the inner radius of the thinner shape
    /// where that is less; twice that once touching, so a resting pair does not flicker)
    /// or the solver pushed them apart in the last step. A pair that is
    /// merely near — it has speculative points in [`ContactPair::manifolds`] but a real gap —
    /// is not touching and raises no events.
    #[must_use]
    pub fn is_touching(&self) -> bool {
        self.contact
    }

    /// Whether this is a sensor overlap rather than a solid contact.
    #[must_use]
    pub fn is_sensor(&self) -> bool {
        self.sensor
    }

    /// Total normal impulse applied over the last step, N·s.
    #[must_use]
    pub fn impulse(&self) -> Fixed {
        self.step_impulse
    }

    /// Fastest closing speed of the surfaces before the last step resolved the contact, m/s.
    #[must_use]
    pub fn approach_speed(&self) -> Fixed {
        self.step_approach
    }

    /// `(a index, b index)`: the order pairs are stored and reported in.
    pub(crate) fn key(&self) -> (u32, u32) {
        (self.collider_a.index(), self.collider_b.index())
    }
}

/// Where a contact is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ContactPhase {
    /// The colliders started touching this step.
    Begin,
    /// The colliders were touching before and still are.
    Persist,
    /// The colliders stopped touching this step.
    End,
}

/// A contact between two solid colliders, reported once per pair per step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContactEvent {
    /// Begin, persist or end.
    pub phase: ContactPhase,
    /// The collider with the lower index.
    pub collider_a: ColliderHandle,
    /// The collider with the higher index.
    pub collider_b: ColliderHandle,
    /// Body of `collider_a`.
    pub body_a: BodyHandle,
    /// Body of `collider_b`.
    pub body_b: BodyHandle,
    /// World position of the deepest contact point (zero for `End`).
    pub point: Vec3,
    /// Unit normal from A toward B at that point (zero for `End`).
    pub normal: Vec3,
    /// Total normal impulse applied over the step, N·s.
    pub impulse: Fixed,
    /// How fast the two surfaces were closing along the normal before the step resolved
    /// the contact, m/s (zero for `End`). The usual measure of how hard an impact was.
    pub approach_speed: Fixed,
}

/// A collider entering or leaving a sensor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TriggerEvent {
    /// True on entry, false on exit.
    pub entered: bool,
    /// The sensor collider.
    pub sensor: ColliderHandle,
    /// The collider that entered or left it.
    pub other: ColliderHandle,
    /// Body of the sensor.
    pub sensor_body: BodyHandle,
    /// Body of the other collider.
    pub other_body: BodyHandle,
}
