//! Wheeled vehicles over the rigid-body world: suspension, tyre forces, drivetrain, steering
//! and brakes.
//!
//! A vehicle is a dynamic chassis body in a [`renew_rigid::World`] plus wheels that find the
//! ground by ray or shape casts. Each tick, before the world steps, the vehicle solves a small
//! system of rows over the chassis velocity, any moving body a wheel stands on, the wheel
//! spins and the engine:
//!
//! - a soft row per grounded wheel for the suspension (spring, preload, bump and rebound
//!   damping, progressive bump stop, anti-roll bar), integrated implicitly, plus a hard row
//!   when the suspension bottoms out;
//! - a longitudinal and a lateral friction row per grounded wheel, each held within what the
//!   tyre can give at its present slip times the normal load found in the same solve;
//! - the clutch, differentials (open, locked, limited slip) and centre coupling as rows
//!   between the engine and wheel spins; brakes, handbrake and rolling resistance as rows
//!   that hold a wheel's spin.
//!
//! The impulses become forces at the contact points, applied through the world's public API,
//! so the world integrates them with everything else. Because every row's impulse is bounded
//! and can at most stop the motion it opposes, the scheme is stable at a car's tick rates and
//! at standstill, where explicit tyre forces oscillate.
//!
//! The parts are separate and usable alone: [`tyre`], [`suspension`], [`steering`],
//! [`drivetrain`] and [`assist`] hold the descriptions and small states, with no reference to
//! the solver.
//!
//! Units: metres, seconds, kilograms, newtons, radians; engine speeds in rpm. A body's local
//! +Z is forward, +Y up and −X right. Steering input +1 turns right.

#![deny(clippy::print_stdout, clippy::print_stderr)]
#![deny(clippy::float_arithmetic)]

pub mod assist;
mod desc;
pub mod drivetrain;
mod solver;
pub mod steering;
mod surface;
pub mod suspension;
mod telemetry;
pub mod tyre;
mod vehicle;
mod world;

pub use assist::{Abs, AbsDesc, AeroDesc, TractionControl, TractionControlDesc};
pub use desc::{
    AxleDesc, ChassisDesc, ContactMode, MAX_SOLVER_ITERATIONS, MIN_CHASSIS_INERTIA,
    MIN_SPIN_INERTIA, VehicleDesc, WheelDesc,
};
pub use drivetrain::{
    ClutchDesc, DifferentialKind, Engine, EngineDesc, Gearbox, GearboxDesc, LimitedSlip,
    PendingShift, ShiftMode,
};
pub use steering::{Steering, SteeringDesc, ackermann_angle};
pub use surface::{Surface, SurfaceId};
pub use suspension::SuspensionDesc;
pub use telemetry::{Telemetry, WheelTelemetry};
pub use tyre::{MagicFormula, TyreDesc, TyreFriction, TyrePeaks, TyreState};
pub use vehicle::{DriverInput, ShiftRequest, Vehicle};
pub use world::{VehicleHandle, VehicleWorld};

use renew_rigid::RigidError;

/// Why a vehicle could not be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VehicleError {
    /// The description has no wheels.
    NoWheels,
    /// A wheel (index given) has a non-positive radius, an inertia below `MIN_SPIN_INERTIA`, an empty or inverted
    /// suspension travel, a zero direction or a zero relaxation length.
    InvalidWheel(usize),
    /// An axle (index given) names a missing wheel, shares a wheel with another axle or has a
    /// negative share or torque. The index equal to the axle count means the drive shares do
    /// not add up to one; an index of 16 means more than 16 axles.
    InvalidAxle(usize),
    /// The torque curve is empty or not in ascending rpm, the inertia is below
    /// `MIN_SPIN_INERTIA`, the limiter is not above idle, or the stall speed is not between
    /// zero and idle.
    InvalidEngine,
    /// No forward gears, or a ratio that is not positive.
    InvalidGearbox,
    /// The clutch torque or engagement time is negative.
    InvalidClutch,
    /// The chassis has no mass, a principal moment below `MIN_CHASSIS_INERTIA`, or neither
    /// colliders nor inertia.
    InvalidChassis,
    /// `solver_iterations` is outside `1..=MAX_SOLVER_ITERATIONS`.
    InvalidSolver,
    /// The chassis body is not a live dynamic body.
    StaleBody,
    /// The rigid-body world refused a collider.
    Rigid(RigidError),
}

impl core::fmt::Display for VehicleError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NoWheels => write!(f, "the vehicle has no wheels"),
            Self::InvalidWheel(i) => write!(f, "wheel {i} is invalid"),
            Self::InvalidAxle(i) => write!(f, "axle {i} is invalid"),
            Self::InvalidEngine => write!(f, "the engine description is invalid"),
            Self::InvalidGearbox => write!(f, "the gearbox description is invalid"),
            Self::InvalidClutch => write!(f, "the clutch description is invalid"),
            Self::InvalidChassis => write!(f, "the chassis description is invalid"),
            Self::InvalidSolver => write!(f, "the solver iteration count is out of range"),
            Self::StaleBody => write!(f, "the chassis is not a live dynamic body"),
            Self::Rigid(e) => write!(f, "the rigid-body world refused a collider: {e:?}"),
        }
    }
}

impl std::error::Error for VehicleError {}
