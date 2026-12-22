//! What the constraint solvers (contacts and joints) see of the bodies and
//! of the step.
//!
//! Each step gathers the awake bodies into a dense array of [`SolverBody`].
//! Slot 0 of that array is a permanent static body with no velocity and
//! zero inverse mass: every static body, and every body not in the solver
//! this step, maps to it. Constraints only ever touch two slots.

use renew_fixed::{Angle, Fine, Fixed, Vec2};

use crate::math::{Rot, Softness, V2};

/// The slot every immovable body maps to.
pub(crate) const STATIC_SLOT: usize = 0;

/// The per-substep state of one body in the solver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct SolverBody {
    /// Linear velocity of the centre of mass, m/s.
    pub v: V2,
    /// Angular velocity, rad/s, counter-clockwise.
    pub w: Fine,
    /// How far the centre of mass has moved since the step began.
    pub dp: V2,
    /// How far the body has turned since the step began, in radians.
    pub da: Fine,
    /// The rotation by `da`.
    pub dq: Rot,
    /// Inverse mass, 1/kg (zero for static and kinematic bodies).
    pub inv_mass: Fine,
    /// Inverse rotational inertia about the centre, 1/(kg·m²).
    pub inv_inertia: Fine,
}

impl SolverBody {
    /// The immovable body in slot 0.
    pub const STATIC: Self = Self {
        v: V2::ZERO,
        w: Fine::ZERO,
        dp: V2::ZERO,
        da: Fine::ZERO,
        dq: Rot::IDENTITY,
        inv_mass: Fine::ZERO,
        inv_inertia: Fine::ZERO,
    };
}

/// A body's pose and mass at the start of the step, for preparing
/// constraints.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BodyFrame {
    /// Slot in the solver body array ([`STATIC_SLOT`] if immovable this step).
    pub slot: usize,
    /// World centre of mass.
    pub center: V2,
    /// World rotation of the body.
    pub rot: Rot,
    /// The body's angle.
    pub angle: Angle,
    /// Body origin in world space.
    pub origin: Vec2,
    /// Centre of mass in the body's local frame.
    pub local_center: Vec2,
    /// Inverse mass.
    pub inv_mass: Fine,
    /// Inverse rotational inertia.
    pub inv_inertia: Fine,
}

impl BodyFrame {
    /// A local point (relative to the body origin) as an offset from the
    /// centre of mass, in world orientation.
    #[inline]
    pub fn anchor(&self, local_point: Vec2) -> V2 {
        self.rot
            .rotate(V2::from_vec2(local_point) - V2::from_vec2(self.local_center))
    }
}

/// Step-wide constants for the constraint solvers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StepContext {
    /// The full step, seconds.
    pub dt: Fixed,
    /// One over the full step.
    pub inv_dt: Fixed,
    /// The substep, seconds.
    pub h: Fixed,
    /// One over the substep.
    pub inv_h: Fixed,
    /// Softness of rigid joint rows (the bias toward closing joint gaps).
    pub joint_softness: Softness,
    /// Softness of contacts between two movable bodies.
    pub contact_softness: Softness,
    /// Softness of contacts against an immovable body.
    pub static_softness: Softness,
    /// Largest speed at which overlap is pushed apart, m/s.
    pub max_bias_velocity: Fine,
    /// Whether accumulated impulses carry over from the last step.
    pub warm_starting: bool,
}
