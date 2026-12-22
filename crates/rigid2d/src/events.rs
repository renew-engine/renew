//! What a step reports, and the hooks a caller can run inside it.

use renew_fixed::{Fixed, Vec2};

use crate::handle::{BodyHandle, JointHandle, ShapeHandle};
use crate::manifold::ManifoldPoint;

/// Two shapes started touching.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContactBeginEvent {
    /// The contact's first shape (the normal points away from it).
    pub shape_a: ShapeHandle,
    /// The contact's second shape.
    pub shape_b: ShapeHandle,
    /// Body of `shape_a`.
    pub body_a: BodyHandle,
    /// Body of `shape_b`.
    pub body_b: BodyHandle,
    /// The first contact point, world.
    pub point: Vec2,
    /// Unit normal from A toward B.
    pub normal: Vec2,
}

/// Two shapes stopped touching (or one of them was removed).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContactEndEvent {
    /// The contact's first shape.
    pub shape_a: ShapeHandle,
    /// The contact's second shape.
    pub shape_b: ShapeHandle,
    /// Body of `shape_a`.
    pub body_a: BodyHandle,
    /// Body of `shape_b`.
    pub body_b: BodyHandle,
}

/// Two shapes struck each other faster than the world's hit threshold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ContactHitEvent {
    /// The contact's first shape.
    pub shape_a: ShapeHandle,
    /// The contact's second shape.
    pub shape_b: ShapeHandle,
    /// Body of `shape_a`.
    pub body_a: BodyHandle,
    /// Body of `shape_b`.
    pub body_b: BodyHandle,
    /// Where, world.
    pub point: Vec2,
    /// Unit normal from A toward B.
    pub normal: Vec2,
    /// Closing speed along the normal before the solve, m/s.
    pub approach_speed: Fixed,
}

/// A shape entered or left a sensor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SensorEvent {
    /// The sensor shape.
    pub sensor: ShapeHandle,
    /// The shape that entered or left.
    pub visitor: ShapeHandle,
    /// Body of the sensor.
    pub sensor_body: BodyHandle,
    /// Body of the visitor.
    pub visitor_body: BodyHandle,
}

/// A joint was overloaded and removed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct JointBreakEvent {
    /// The joint (no longer live).
    pub joint: JointHandle,
    /// Its first body.
    pub body_a: BodyHandle,
    /// Its second body.
    pub body_b: BodyHandle,
    /// The constraint force when it broke, N.
    pub force: Fixed,
    /// The constraint torque when it broke, N·m.
    pub torque: Fixed,
}

/// A touching contact about to be solved, as the pre-solve hook sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreSolveContact {
    /// The contact's first shape.
    pub shape_a: ShapeHandle,
    /// The contact's second shape.
    pub shape_b: ShapeHandle,
    /// Body of `shape_a`.
    pub body_a: BodyHandle,
    /// Body of `shape_b`.
    pub body_b: BodyHandle,
    /// Unit normal from A toward B.
    pub normal: Vec2,
    /// The contact points; the first `point_count` are meaningful.
    pub points: [ManifoldPoint; 2],
    /// Number of points.
    pub point_count: usize,
    /// Velocity of body A's centre of mass.
    pub velocity_a: Vec2,
    /// Velocity of body B's centre of mass.
    pub velocity_b: Vec2,
}

/// Callbacks run inside [`crate::World::step_with_hooks`]. Both are called
/// in a deterministic order (ascending contact or pair order), so a hook
/// that is itself deterministic keeps the world deterministic.
pub trait ContactHooks {
    /// Whether two shapes that pass their filters may form a contact. Called
    /// once when their bounds first overlap. Default: yes.
    fn should_collide(&mut self, shape_a: ShapeHandle, shape_b: ShapeHandle) -> bool {
        let _ = (shape_a, shape_b);
        true
    }

    /// Called for each touching contact whose shapes asked for it
    /// ([`crate::ShapeDesc::pre_solve`]); `false` disables the contact for
    /// this step (no response, and it counts as not touching). Default: keep.
    fn pre_solve(&mut self, contact: &PreSolveContact) -> bool {
        let _ = contact;
        true
    }
}

/// Hooks that do nothing.
pub(crate) struct NoHooks;

impl ContactHooks for NoHooks {}

/// The world's per-step event lists.
#[derive(Clone, Debug, Default)]
pub(crate) struct Events {
    pub begin: Vec<ContactBeginEvent>,
    pub end: Vec<ContactEndEvent>,
    pub hit: Vec<ContactHitEvent>,
    pub sensor_begin: Vec<SensorEvent>,
    pub sensor_end: Vec<SensorEvent>,
    pub joint_break: Vec<JointBreakEvent>,
    /// Ends caused by removals between steps, reported with the next step.
    pub pending_end: Vec<ContactEndEvent>,
    pub pending_sensor_end: Vec<SensorEvent>,
}

impl Events {
    pub fn clear(&mut self) {
        self.begin.clear();
        self.end.clear();
        self.hit.clear();
        self.sensor_begin.clear();
        self.sensor_end.clear();
        self.joint_break.clear();
        self.end.append(&mut self.pending_end);
        self.sensor_end.append(&mut self.pending_sensor_end);
    }

    /// Puts every list in ascending pair order.
    pub fn sort(&mut self) {
        let key = |a: ShapeHandle, b: ShapeHandle| {
            let (x, y) = (a.index().min(b.index()), a.index().max(b.index()));
            (x, y)
        };
        self.begin
            .sort_unstable_by_key(|e| key(e.shape_a, e.shape_b));
        self.end.sort_unstable_by_key(|e| key(e.shape_a, e.shape_b));
        self.hit.sort_unstable_by_key(|e| key(e.shape_a, e.shape_b));
        self.sensor_begin
            .sort_unstable_by_key(|e| (e.sensor.index(), e.visitor.index()));
        self.sensor_end
            .sort_unstable_by_key(|e| (e.sensor.index(), e.visitor.index()));
        self.joint_break.sort_unstable_by_key(|e| e.joint.index());
    }
}
