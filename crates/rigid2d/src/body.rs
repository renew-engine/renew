//! Bodies: kinds, descriptors, and the stored state.

use renew_fixed::{Angle, Fine, Fixed, Rot2, Transform2, Vec2};

use crate::geometry::MassData;
use crate::handle::{JointHandle, ShapeHandle};
use crate::math::{V2, Xf, fine};

/// How a body moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BodyKind {
    /// Never moves; infinite mass.
    Static,
    /// Moved by its velocity, which the caller sets; infinite mass, pushes
    /// dynamic bodies and is not pushed back.
    Kinematic,
    /// Moved by forces, contacts and joints.
    Dynamic,
}

/// Everything needed to create a body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BodyDesc {
    /// How the body moves.
    pub kind: BodyKind,
    /// World position of the body origin, metres.
    pub position: Vec2,
    /// World angle, counter-clockwise.
    pub angle: Angle,
    /// Initial velocity of the centre of mass, m/s.
    pub linear_velocity: Vec2,
    /// Initial angular velocity, rad/s counter-clockwise.
    pub angular_velocity: Fixed,
    /// Linear damping, 1/s. Default 0.
    pub linear_damping: Fixed,
    /// Angular damping, 1/s. Default 0.
    pub angular_damping: Fixed,
    /// Multiplies the world gravity for this body. Default 1.
    pub gravity_scale: Fixed,
    /// Never rotates (infinite rotational inertia).
    pub fixed_rotation: bool,
    /// Continuous collision against dynamic bodies too, not only static
    /// ones: for small fast projectiles.
    pub bullet: bool,
    /// May fall asleep when at rest. Default true.
    pub allow_sleep: bool,
    /// Starts awake. Default true.
    pub awake: bool,
    /// Speed below which the body counts as resting, m/s. Default 0.05.
    pub sleep_threshold: Fixed,
    /// Free for the caller.
    pub user_data: u64,
}

impl BodyDesc {
    fn with_kind(kind: BodyKind) -> Self {
        Self {
            kind,
            position: Vec2::ZERO,
            angle: Angle::ZERO,
            linear_velocity: Vec2::ZERO,
            angular_velocity: Fixed::ZERO,
            linear_damping: Fixed::ZERO,
            angular_damping: Fixed::ZERO,
            gravity_scale: Fixed::ONE,
            fixed_rotation: false,
            bullet: false,
            allow_sleep: true,
            awake: true,
            sleep_threshold: Fixed::from_ratio(5, 100),
            user_data: 0,
        }
    }

    /// A dynamic body at the origin.
    #[must_use]
    pub fn dynamic() -> Self {
        Self::with_kind(BodyKind::Dynamic)
    }

    /// A kinematic body at the origin.
    #[must_use]
    pub fn kinematic() -> Self {
        Self::with_kind(BodyKind::Kinematic)
    }

    /// A static body at the origin.
    #[must_use]
    pub fn fixed() -> Self {
        Self::with_kind(BodyKind::Static)
    }

    /// At a world position.
    #[must_use]
    pub fn at(mut self, position: Vec2) -> Self {
        self.position = position;
        self
    }

    /// Turned by an angle.
    #[must_use]
    pub fn rotated(mut self, angle: Angle) -> Self {
        self.angle = angle;
        self
    }

    /// With initial velocities (m/s, rad/s).
    #[must_use]
    pub fn with_velocity(mut self, linear: Vec2, angular: Fixed) -> Self {
        self.linear_velocity = linear;
        self.angular_velocity = angular;
        self
    }

    /// With damping (1/s).
    #[must_use]
    pub fn with_damping(mut self, linear: Fixed, angular: Fixed) -> Self {
        self.linear_damping = linear;
        self.angular_damping = angular;
        self
    }

    /// With a gravity scale.
    #[must_use]
    pub fn with_gravity_scale(mut self, scale: Fixed) -> Self {
        self.gravity_scale = scale;
        self
    }

    /// With rotation locked or not.
    #[must_use]
    pub fn with_fixed_rotation(mut self, on: bool) -> Self {
        self.fixed_rotation = on;
        self
    }

    /// As a bullet.
    #[must_use]
    pub fn as_bullet(mut self) -> Self {
        self.bullet = true;
        self
    }

    /// With sleeping allowed or not.
    #[must_use]
    pub fn with_sleep(mut self, allow: bool) -> Self {
        self.allow_sleep = allow;
        self
    }

    /// With caller data.
    #[must_use]
    pub fn with_user_data(mut self, data: u64) -> Self {
        self.user_data = data;
        self
    }
}

/// A body in the world. Read through [`crate::World::body`]; change through
/// the world's setters so contacts, islands and the broadphase stay in step.
#[derive(Clone, Debug)]
pub struct Body {
    pub(crate) kind: BodyKind,
    // Authoritative motion state.
    pub(crate) center: V2,
    pub(crate) angle: Angle,
    pub(crate) v: V2,
    pub(crate) w: Fine,
    // Derived pose.
    pub(crate) origin: Vec2,
    pub(crate) rot: Rot2,
    // Mass.
    pub(crate) local_center: Vec2,
    pub(crate) mass: Fixed,
    pub(crate) inv_mass: Fine,
    pub(crate) inertia: Fixed,
    pub(crate) inv_inertia: Fine,
    pub(crate) custom_mass: Option<MassData>,
    // Accumulated loads, cleared by each step.
    pub(crate) force: V2,
    pub(crate) torque: Fine,
    // Settings.
    pub(crate) linear_damping: Fixed,
    pub(crate) angular_damping: Fixed,
    pub(crate) gravity_scale: Fixed,
    pub(crate) fixed_rotation: bool,
    pub(crate) bullet: bool,
    pub(crate) allow_sleep: bool,
    pub(crate) sleep_threshold: Fixed,
    pub(crate) user_data: u64,
    // Sleep.
    pub(crate) awake: bool,
    /// False until a body created asleep is first woken.
    pub(crate) ever_awake: bool,
    pub(crate) sleep_time: Fixed,
    // Membership.
    pub(crate) shapes: Vec<ShapeHandle>,
    pub(crate) joints: Vec<JointHandle>,
    pub(crate) contacts: Vec<u32>,
    // Continuous collision: the centre and angle at the start of the step.
    pub(crate) center0: V2,
    pub(crate) angle0: Angle,
    /// Radians turned over the last step.
    pub(crate) sweep_da: Fine,
    /// Thinnest shape radius, for deciding whether the body is fast.
    pub(crate) min_extent: Fixed,
    /// Farthest shape point from the centre of mass.
    pub(crate) max_extent: Fixed,
    // Step scratch.
    pub(crate) slot: usize,
    pub(crate) island_mark: u32,
}

impl Body {
    pub(crate) fn new(desc: &BodyDesc) -> Self {
        let rot = Rot2::from_angle(desc.angle);
        let dynamic = desc.kind == BodyKind::Dynamic;
        Self {
            kind: desc.kind,
            center: V2::from_vec2(desc.position),
            angle: desc.angle,
            v: if desc.kind == BodyKind::Static {
                V2::ZERO
            } else {
                V2::from_vec2(desc.linear_velocity)
            },
            w: if desc.kind == BodyKind::Static || desc.fixed_rotation {
                Fine::ZERO
            } else {
                fine(desc.angular_velocity)
            },
            origin: desc.position,
            rot,
            local_center: Vec2::ZERO,
            mass: if dynamic { Fixed::ONE } else { Fixed::ZERO },
            inv_mass: if dynamic { Fine::ONE } else { Fine::ZERO },
            inertia: Fixed::ZERO,
            inv_inertia: Fine::ZERO,
            custom_mass: None,
            force: V2::ZERO,
            torque: Fine::ZERO,
            linear_damping: desc.linear_damping.max(Fixed::ZERO),
            angular_damping: desc.angular_damping.max(Fixed::ZERO),
            gravity_scale: desc.gravity_scale,
            fixed_rotation: desc.fixed_rotation,
            bullet: desc.bullet,
            allow_sleep: desc.allow_sleep,
            sleep_threshold: desc.sleep_threshold.max(Fixed::ZERO),
            user_data: desc.user_data,
            awake: desc.awake,
            ever_awake: desc.awake,
            sleep_time: Fixed::ZERO,
            shapes: Vec::new(),
            joints: Vec::new(),
            contacts: Vec::new(),
            center0: V2::from_vec2(desc.position),
            angle0: desc.angle,
            sweep_da: Fine::ZERO,
            min_extent: Fixed::ZERO,
            max_extent: Fixed::ZERO,
            slot: 0,
            island_mark: 0,
        }
    }

    /// The geometry pose.
    pub(crate) fn xf(&self) -> Xf {
        Xf {
            p: self.origin,
            angle: self.angle,
            q: self.rot,
        }
    }

    /// Recomputes the origin and rotation from the centre and angle.
    pub(crate) fn sync_pose(&mut self) {
        self.rot = Rot2::from_angle(self.angle);
        self.origin = self.center.to_vec2() - self.rot.rotate(self.local_center);
    }

    /// Places the body origin and angle, moving the centre with it.
    pub(crate) fn place(&mut self, position: Vec2, angle: Angle) {
        self.angle = angle;
        self.rot = Rot2::from_angle(angle);
        self.origin = position;
        self.center = V2::from_vec2(position + self.rot.rotate(self.local_center));
        self.center0 = self.center;
        self.angle0 = angle;
    }

    /// How the body moves.
    #[must_use]
    pub fn kind(&self) -> BodyKind {
        self.kind
    }

    /// World position of the body origin.
    #[must_use]
    pub fn position(&self) -> Vec2 {
        self.origin
    }

    /// World angle.
    #[must_use]
    pub fn angle(&self) -> Angle {
        self.angle
    }

    /// The body's pose: origin and angle.
    #[must_use]
    pub fn transform(&self) -> Transform2 {
        Transform2::new(self.origin, self.angle)
    }

    /// World centre of mass.
    #[must_use]
    pub fn center_of_mass(&self) -> Vec2 {
        self.center.to_vec2()
    }

    /// Centre of mass in the body's local frame.
    #[must_use]
    pub fn local_center_of_mass(&self) -> Vec2 {
        self.local_center
    }

    /// Velocity of the centre of mass, m/s.
    #[must_use]
    pub fn linear_velocity(&self) -> Vec2 {
        self.v.to_vec2()
    }

    /// Angular velocity, rad/s counter-clockwise.
    #[must_use]
    pub fn angular_velocity(&self) -> Fixed {
        self.w.to_fixed()
    }

    /// Velocity of the material point at a world position, m/s.
    #[must_use]
    pub fn velocity_at_point(&self, world_point: Vec2) -> Vec2 {
        let r = V2::from_vec2(world_point) - self.center;
        (self.v + V2::cross_sv(self.w, r)).to_vec2()
    }

    /// Mass, kg (zero for static and kinematic bodies).
    #[must_use]
    pub fn mass(&self) -> Fixed {
        self.mass
    }

    /// Inverse mass, 1/kg, at Q31.32.
    #[must_use]
    pub fn inverse_mass(&self) -> Fine {
        self.inv_mass
    }

    /// Rotational inertia about the centre of mass, kg·m².
    #[must_use]
    pub fn rotational_inertia(&self) -> Fixed {
        self.inertia
    }

    /// Mass, local centre and inertia together.
    #[must_use]
    pub fn mass_data(&self) -> MassData {
        MassData {
            mass: self.mass,
            center: self.local_center,
            rotational_inertia: self.inertia,
        }
    }

    /// Gravity multiplier.
    #[must_use]
    pub fn gravity_scale(&self) -> Fixed {
        self.gravity_scale
    }

    /// Linear and angular damping, 1/s.
    #[must_use]
    pub fn damping(&self) -> (Fixed, Fixed) {
        (self.linear_damping, self.angular_damping)
    }

    /// Whether the body is simulated this step (not asleep).
    #[must_use]
    pub fn is_awake(&self) -> bool {
        self.awake
    }

    /// How long the body has been resting (below its sleep threshold),
    /// seconds. An island sleeps when all its bodies have rested for the
    /// world's `time_to_sleep`.
    #[must_use]
    pub fn sleep_time(&self) -> Fixed {
        self.sleep_time
    }

    /// Whether the body is a bullet.
    #[must_use]
    pub fn is_bullet(&self) -> bool {
        self.bullet
    }

    /// Whether rotation is locked.
    #[must_use]
    pub fn fixed_rotation(&self) -> bool {
        self.fixed_rotation
    }

    /// Whether the body may sleep.
    #[must_use]
    pub fn sleep_enabled(&self) -> bool {
        self.allow_sleep
    }

    /// Caller data.
    #[must_use]
    pub fn user_data(&self) -> u64 {
        self.user_data
    }

    /// The body's shapes, in creation order.
    #[must_use]
    pub fn shapes(&self) -> &[ShapeHandle] {
        &self.shapes
    }

    /// The joints attached to this body.
    #[must_use]
    pub fn joints(&self) -> &[JointHandle] {
        &self.joints
    }

    pub(crate) fn digest(&self, d: &mut renew_fixed::Digest) {
        d.write_u8(self.kind as u8);
        d.write_fine(self.center.x);
        d.write_fine(self.center.y);
        d.write_angle(self.angle);
        d.write_fine(self.v.x);
        d.write_fine(self.v.y);
        d.write_fine(self.w);
        d.write_vec2(self.local_center);
        d.write_fixed(self.mass);
        d.write_fine(self.inv_mass);
        d.write_fixed(self.inertia);
        d.write_fine(self.inv_inertia);
        d.write_bool(self.custom_mass.is_some());
        // Unlocking rotation or making the body dynamic can restore these values.
        if let Some(mass) = self.custom_mass {
            d.write_fixed(mass.mass);
            d.write_vec2(mass.center);
            d.write_fixed(mass.rotational_inertia);
        }
        d.write_fine(self.force.x);
        d.write_fine(self.force.y);
        d.write_fine(self.torque);
        d.write_fixed(self.linear_damping);
        d.write_fixed(self.angular_damping);
        d.write_fixed(self.gravity_scale);
        d.write_bool(self.fixed_rotation);
        d.write_bool(self.bullet);
        d.write_bool(self.allow_sleep);
        d.write_fixed(self.sleep_threshold);
        d.write_u64(self.user_data);
        d.write_bool(self.awake);
        d.write_bool(self.ever_awake);
        d.write_fixed(self.sleep_time);
        d.write_len(self.shapes.len());
        for s in &self.shapes {
            d.write_u32(s.index());
        }
        d.write_len(self.joints.len());
        for j in &self.joints {
            d.write_u32(j.index());
        }
        d.write_len(self.contacts.len());
        for c in &self.contacts {
            d.write_u32(*c);
        }
    }
}
