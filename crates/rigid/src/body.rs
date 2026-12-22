//! Rigid bodies: what moves, how heavy it is, and how it is described at creation.

use crate::handle::ColliderHandle;
use crate::math::{Hi, HiMat3, sat};
use renew_fixed::{Fine, FineMat3, FineVec3, Fixed, Mat3, Quat, Transform3, Vec3};

/// Farthest a body origin may sit from the world origin on any axis, metres (2²⁴, about
/// 16,800 km). Positions given to the world are clamped to it.
pub(crate) const POSITION_LIMIT: Fixed = Fixed::from_int(1 << 24);
/// Largest velocity component the world accepts, m/s or rad/s (2²⁰). The speed caps of
/// `WorldConfig` apply on top during a step.
pub(crate) const VELOCITY_LIMIT: Fixed = Fixed::from_int(1 << 20);

/// `v` with every component brought into `[-limit, limit]`.
pub(crate) fn clamp_components(v: Vec3, limit: Fixed) -> Vec3 {
    let c = |x: Fixed| x.max(-limit).min(limit);
    Vec3::new(c(v.x), c(v.y), c(v.z))
}

fn fine_mat(m: &HiMat3) -> FineMat3 {
    let col = |c: usize| {
        FineVec3::new(
            Fine::from_bits(m.m[0][c]),
            Fine::from_bits(m.m[1][c]),
            Fine::from_bits(m.m[2][c]),
        )
    };
    FineMat3::from_cols(col(0), col(1), col(2))
}

/// How a body takes part in the simulation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BodyKind {
    /// Never moves; infinite mass.
    Static,
    /// Moved by its velocity or a target pose; pushes dynamic bodies and is never pushed.
    Kinematic,
    /// Moved by forces, contacts and joints.
    Dynamic,
}

/// A set of world axes a body may not translate along or rotate about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct AxisLocks(pub u8);

impl AxisLocks {
    /// Nothing locked.
    pub const NONE: Self = Self(0);
    /// No translation along world X.
    pub const LIN_X: Self = Self(1);
    /// No translation along world Y.
    pub const LIN_Y: Self = Self(2);
    /// No translation along world Z.
    pub const LIN_Z: Self = Self(4);
    /// No rotation about world X.
    pub const ANG_X: Self = Self(8);
    /// No rotation about world Y.
    pub const ANG_Y: Self = Self(16);
    /// No rotation about world Z.
    pub const ANG_Z: Self = Self(32);
    /// No translation at all.
    pub const ALL_LINEAR: Self = Self(7);
    /// No rotation at all.
    pub const ALL_ANGULAR: Self = Self(56);

    /// Both sets together.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Whether every lock in `other` is set here.
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

/// Mass, centre of mass and inertia of a body, in the body's local frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MassProperties {
    /// Mass in kilograms.
    pub mass: Fixed,
    /// Centre of mass relative to the body origin.
    pub local_center: Vec3,
    /// Inertia tensor about the centre of mass, along the body axes, in kg·m².
    pub inertia: Mat3,
}

/// Everything needed to create a body.
///
/// Any values are accepted. At creation the position is clamped to ±2²⁴ m per axis and the
/// velocities to ±2²⁰ per component, negative damping becomes zero, the rotation is
/// normalised, and a static body's velocities are dropped.
#[derive(Clone, Copy, Debug)]
pub struct BodyDesc {
    /// Static, kinematic or dynamic.
    pub kind: BodyKind,
    /// World position of the body origin.
    pub position: Vec3,
    /// World orientation.
    pub rotation: Quat,
    /// Initial velocity of the centre of mass, m/s.
    pub linear_velocity: Vec3,
    /// Initial angular velocity, world rad/s.
    pub angular_velocity: Vec3,
    /// Linear drag, 1/s.
    pub linear_damping: Fixed,
    /// Angular drag, 1/s.
    pub angular_damping: Fixed,
    /// Multiplier on world gravity for this body.
    pub gravity_scale: Fixed,
    /// World axes the body is locked on.
    pub locks: AxisLocks,
    /// Whether the body may fall asleep when it comes to rest.
    pub can_sleep: bool,
    /// Whether the body starts asleep.
    pub start_asleep: bool,
    /// Whether fast motion is swept so the body cannot pass through thin geometry.
    pub ccd: bool,
    /// Opaque value for the caller.
    pub user_data: u64,
}

impl BodyDesc {
    fn with_kind(kind: BodyKind) -> Self {
        Self {
            kind,
            position: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            linear_damping: Fixed::ZERO,
            angular_damping: Fixed::from_ratio(1, 20),
            gravity_scale: Fixed::ONE,
            locks: AxisLocks::NONE,
            can_sleep: true,
            start_asleep: false,
            ccd: false,
            user_data: 0,
        }
    }

    /// A body moved by forces and contacts.
    #[must_use]
    pub fn dynamic() -> Self {
        Self::with_kind(BodyKind::Dynamic)
    }

    /// A body moved only by its velocity or target pose.
    #[must_use]
    pub fn kinematic() -> Self {
        Self::with_kind(BodyKind::Kinematic)
    }

    /// A body that never moves.
    #[must_use]
    pub fn fixed() -> Self {
        Self::with_kind(BodyKind::Static)
    }

    /// Sets the world position.
    #[must_use]
    pub fn at(mut self, position: Vec3) -> Self {
        self.position = position;
        self
    }

    /// Sets the world orientation.
    #[must_use]
    pub fn rotated(mut self, rotation: Quat) -> Self {
        self.rotation = rotation;
        self
    }

    /// Sets the initial velocities (m/s and world rad/s).
    #[must_use]
    pub fn with_velocity(mut self, linear: Vec3, angular: Vec3) -> Self {
        self.linear_velocity = linear;
        self.angular_velocity = angular;
        self
    }

    /// Turns swept (continuous) collision on or off.
    #[must_use]
    pub fn with_ccd(mut self, on: bool) -> Self {
        self.ccd = on;
        self
    }

    /// Sets the locked axes.
    #[must_use]
    pub fn with_locks(mut self, locks: AxisLocks) -> Self {
        self.locks = locks;
        self
    }

    /// Sets the caller's opaque value.
    #[must_use]
    pub fn with_user_data(mut self, data: u64) -> Self {
        self.user_data = data;
        self
    }

    /// Sets linear and angular drag (1/s).
    #[must_use]
    pub fn with_damping(mut self, linear: Fixed, angular: Fixed) -> Self {
        self.linear_damping = linear;
        self.angular_damping = angular;
        self
    }

    /// Sets the gravity multiplier.
    #[must_use]
    pub fn with_gravity_scale(mut self, scale: Fixed) -> Self {
        self.gravity_scale = scale;
        self
    }

    /// Sets whether the body may fall asleep.
    #[must_use]
    pub fn with_sleep(mut self, can_sleep: bool) -> Self {
        self.can_sleep = can_sleep;
        self
    }
}

/// A rigid body. Read it through [`crate::World::body`]; change it through the world's setters.
#[derive(Clone, Debug)]
pub struct Body {
    pub(crate) kind: BodyKind,
    pub(crate) position: Vec3,
    pub(crate) rotation: Quat,
    /// The orientation at 62 fractional bits (x, y, z, w), which the solver integrates so
    /// that rotation slower than one step of `rotation` per tick is not lost. `rotation`
    /// is always this value rounded. Change both through [`Body::set_rotation`].
    pub(crate) rotation_fine: [i64; 4],
    pub(crate) local_com: Vec3,
    pub(crate) com: Vec3,
    pub(crate) lin_vel: Vec3,
    pub(crate) ang_vel: Vec3,
    /// The velocities the body moved with over the last step (see
    /// [`Body::step_velocity_at_point`]); reported only, never read by the simulation.
    pub(crate) step_lin_vel: Vec3,
    pub(crate) step_ang_vel: Vec3,
    pub(crate) force: Vec3,
    pub(crate) torque: Vec3,
    pub(crate) mass: Fixed,
    /// The mass at 32 fractional bits; `mass` is this rounded.
    pub(crate) mass_fine: Hi,
    pub(crate) inv_mass: Hi,
    pub(crate) inertia: HiMat3,
    pub(crate) inv_inertia: HiMat3,
    pub(crate) lin_damping: Fixed,
    pub(crate) ang_damping: Fixed,
    pub(crate) gravity_scale: Fixed,
    pub(crate) locks: AxisLocks,
    pub(crate) can_sleep: bool,
    pub(crate) sleeping: bool,
    pub(crate) sleep_time: Fixed,
    pub(crate) ccd: bool,
    pub(crate) user_data: u64,
    pub(crate) colliders: Vec<ColliderHandle>,
    pub(crate) mass_override: Option<MassProperties>,
    pub(crate) kinematic_target: Option<Transform3>,
    /// Per-body speed caps; zero means the world's cap applies alone.
    pub(crate) max_linear_velocity: Fixed,
    pub(crate) max_angular_velocity: Fixed,
    /// Whether the body, its colliders or its joints were edited since the last step. The
    /// next step refreshes the pairs of an edited body even if it is static or asleep.
    pub(crate) edited: bool,
    /// Slot in the solver's body array for the step in progress; not state.
    pub(crate) solver_index: u32,
}

impl Body {
    pub(crate) fn new(desc: &BodyDesc) -> Self {
        let rotation = desc.rotation.normalize();
        let position = clamp_components(desc.position, POSITION_LIMIT);
        let moves = desc.kind != BodyKind::Static;
        let velocity = |v: Vec3| {
            if moves {
                clamp_components(v, VELOCITY_LIMIT)
            } else {
                Vec3::ZERO
            }
        };
        Self {
            kind: desc.kind,
            position,
            rotation,
            rotation_fine: crate::math::fine_quat(rotation),
            local_com: Vec3::ZERO,
            com: position,
            lin_vel: velocity(desc.linear_velocity),
            ang_vel: velocity(desc.angular_velocity),
            step_lin_vel: Vec3::ZERO,
            step_ang_vel: Vec3::ZERO,
            force: Vec3::ZERO,
            torque: Vec3::ZERO,
            mass: Fixed::ZERO,
            mass_fine: Hi::ZERO,
            inv_mass: Hi::ZERO,
            inertia: HiMat3::ZERO,
            inv_inertia: HiMat3::ZERO,
            lin_damping: desc.linear_damping.max(Fixed::ZERO),
            ang_damping: desc.angular_damping.max(Fixed::ZERO),
            gravity_scale: desc.gravity_scale,
            locks: desc.locks,
            can_sleep: desc.can_sleep,
            sleeping: desc.start_asleep && desc.kind == BodyKind::Dynamic,
            sleep_time: Fixed::ZERO,
            ccd: desc.ccd,
            user_data: desc.user_data,
            colliders: Vec::new(),
            mass_override: None,
            kinematic_target: None,
            max_linear_velocity: Fixed::ZERO,
            max_angular_velocity: Fixed::ZERO,
            edited: true,
            solver_index: 0,
        }
    }

    /// Sets the orientation (normalised), keeping the high-precision copy in step.
    pub(crate) fn set_rotation(&mut self, rotation: Quat) {
        self.rotation = rotation.normalize();
        self.rotation_fine = crate::math::fine_quat(self.rotation);
    }

    /// Re-derives the world centre of mass from the origin pose.
    pub(crate) fn sync_com(&mut self) {
        self.com = self.position + self.rotation.rotate(self.local_com);
    }

    /// Re-derives the origin position from the world centre of mass.
    pub(crate) fn sync_origin(&mut self) {
        self.position = self.com - self.rotation.rotate(self.local_com);
    }

    /// Static, kinematic or dynamic.
    #[must_use]
    pub fn kind(&self) -> BodyKind {
        self.kind
    }

    /// World position of the body origin.
    #[must_use]
    pub fn position(&self) -> Vec3 {
        self.position
    }

    /// World orientation.
    #[must_use]
    pub fn rotation(&self) -> Quat {
        self.rotation
    }

    /// World pose of the body origin.
    #[must_use]
    pub fn transform(&self) -> Transform3 {
        Transform3::new(self.position, self.rotation)
    }

    /// World position of the centre of mass.
    #[must_use]
    pub fn center_of_mass(&self) -> Vec3 {
        self.com
    }

    /// Centre of mass relative to the body origin, in body axes.
    #[must_use]
    pub fn local_center_of_mass(&self) -> Vec3 {
        self.local_com
    }

    /// Velocity of the centre of mass, m/s.
    #[must_use]
    pub fn linear_velocity(&self) -> Vec3 {
        self.lin_vel
    }

    /// Angular velocity, world rad/s.
    #[must_use]
    pub fn angular_velocity(&self) -> Vec3 {
        self.ang_vel
    }

    /// Velocity of the body's material at a world point, m/s.
    #[must_use]
    pub fn velocity_at_point(&self, world_point: Vec3) -> Vec3 {
        self.lin_vel + self.ang_vel.cross(world_point - self.com)
    }

    /// How fast the body's material at a world point moved over the last step, m/s. For a
    /// kinematic body moved by [`crate::World::set_kinematic_target`] that is the velocity
    /// that carried it to the target (its own velocity reads zero once it has arrived); for
    /// every other body it is the velocity it moved with, which for a dynamic body is its
    /// velocity at the end of the step. Zero before the first step and for a body that did
    /// not move (static, asleep).
    #[must_use]
    pub fn step_velocity_at_point(&self, world_point: Vec3) -> Vec3 {
        self.step_lin_vel + self.step_ang_vel.cross(world_point - self.com)
    }

    /// Mass in kilograms (zero for static and kinematic bodies), rounded to the 2⁻¹⁶ kg
    /// step of `Fixed`: a body lighter than about 8 mg reads zero here. The simulation uses
    /// the value [`Body::mass_fine`] returns, which is this at full precision except for a
    /// body too heavy or too large for the simulation's number format (see there).
    #[must_use]
    pub fn mass(&self) -> Fixed {
        if self.kind == BodyKind::Dynamic {
            self.mass
        } else {
            Fixed::ZERO
        }
    }

    /// The mass the simulation works with, in kilograms at 2⁻³² kg (zero for static and
    /// kinematic bodies).
    ///
    /// The simulation holds mass and inertia with 31 integer bits (about 2.1e9 kg and
    /// kg·m²). A body whose colliders give more than either — a 30 m cube of water already
    /// does, by its inertia — is simulated scaled down as a whole, mass and inertia by the
    /// same power of two: it keeps its proportions, falls and rests like any other body,
    /// but collides as the lighter body this value says it is. [`Body::mass`] keeps
    /// reporting the real mass.
    #[must_use]
    pub fn mass_fine(&self) -> Fine {
        if self.kind == BodyKind::Dynamic {
            Fine::from_bits(self.mass_fine.0)
        } else {
            Fine::ZERO
        }
    }

    /// Inverse mass, 1/kg (zero for static and kinematic bodies), rounded to the 2⁻¹⁶ step
    /// of `Fixed`: a body heavier than about 130 t reads zero here, and one of a tonne reads
    /// 0.00101. The simulation uses the value [`Body::inverse_mass_fine`] returns.
    #[must_use]
    pub fn inverse_mass(&self) -> Fixed {
        self.inv_mass.to_fixed()
    }

    /// Inverse mass, 1/kg, at the precision the simulation stores it, 2⁻³² (zero for static
    /// and kinematic bodies).
    #[must_use]
    pub fn inverse_mass_fine(&self) -> Fine {
        Fine::from_bits(self.inv_mass.0)
    }

    /// Inertia tensor about the centre of mass along the body axes, kg·m², rounded to the
    /// 2⁻¹⁶ step of `Fixed`: the tensor of a part of a few centimetres reads zero here. The
    /// simulation uses the value [`Body::local_inertia_fine`] returns. Like
    /// [`Body::mass_fine`], this is the inertia the simulation works with: for a body too
    /// heavy for the number format it is scaled down by the same power of two as the mass.
    #[must_use]
    pub fn local_inertia(&self) -> Mat3 {
        self.inertia.to_mat3()
    }

    /// Inertia tensor about the centre of mass along the body axes, kg·m², at the precision
    /// the simulation stores it, 2⁻³². Entries saturate at 2³¹ kg·m².
    #[must_use]
    pub fn local_inertia_fine(&self) -> FineMat3 {
        fine_mat(&self.inertia)
    }

    /// Inverse of the inertia tensor along the body axes, 1/(kg·m²), at the precision the
    /// simulation stores it, 2⁻³² (zero for static and kinematic bodies, and for a tensor
    /// too small to hold).
    #[must_use]
    pub fn inverse_local_inertia_fine(&self) -> FineMat3 {
        fine_mat(&self.inv_inertia)
    }

    /// A force, torque or impulse given in real units, brought to the units of the mass the
    /// simulation works with: unchanged for every ordinary body, and scaled down by the same
    /// power of two as the mass for a body too heavy for the number format (see
    /// [`Body::mass_fine`]), so the velocity it causes is what the real mass would give.
    pub(crate) fn to_simulated(&self, load: Vec3) -> Vec3 {
        let real = self.mass.to_bits();
        // Simulated mass over real mass, 32 fractional bits; one for an unscaled body.
        if real <= 0 || i128::from(self.mass_fine.0) >= i128::from(real) << 16 {
            return load;
        }
        let ratio = Hi(sat((i128::from(self.mass_fine.0) << 16) / i128::from(real)));
        Vec3::new(ratio.mul(load.x), ratio.mul(load.y), ratio.mul(load.z))
    }

    /// Whether the body is asleep.
    #[must_use]
    pub fn is_sleeping(&self) -> bool {
        self.sleeping
    }

    /// The caller's opaque value.
    #[must_use]
    pub fn user_data(&self) -> u64 {
        self.user_data
    }

    /// The locked world axes.
    #[must_use]
    pub fn locks(&self) -> AxisLocks {
        self.locks
    }

    /// The gravity multiplier.
    #[must_use]
    pub fn gravity_scale(&self) -> Fixed {
        self.gravity_scale
    }

    /// Whether swept collision is on.
    #[must_use]
    pub fn ccd(&self) -> bool {
        self.ccd
    }

    /// Linear and angular drag, 1/s.
    #[must_use]
    pub fn damping(&self) -> (Fixed, Fixed) {
        (self.lin_damping, self.ang_damping)
    }

    /// This body's own linear (m/s) and angular (rad/s) speed caps; zero means only the world's cap applies.
    #[must_use]
    pub fn velocity_limits(&self) -> (Fixed, Fixed) {
        (self.max_linear_velocity, self.max_angular_velocity)
    }

    /// The colliders attached to this body, in attachment order.
    #[must_use]
    pub fn colliders(&self) -> &[ColliderHandle] {
        &self.colliders
    }

    /// Whether the body can change the state of things it touches.
    pub(crate) fn is_active(&self) -> bool {
        match self.kind {
            BodyKind::Dynamic => !self.sleeping,
            BodyKind::Kinematic => {
                self.lin_vel != Vec3::ZERO
                    || self.ang_vel != Vec3::ZERO
                    || self.kinematic_target.is_some()
            }
            BodyKind::Static => false,
        }
    }
}
