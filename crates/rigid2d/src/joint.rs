//! Joints: constraints between two bodies.
//!
//! A joint names two bodies, an anchor on each (in the body's own frame,
//! relative to its origin), a reference angle, and a [`JointKind`] that says
//! what is constrained. Joint angles are B's angle relative to A's minus the
//! reference angle, in radians; translations are metres along an axis fixed
//! in A.
//!
//! Rigid parts are solved with the world's joint softness, so a joint pulled
//! apart closes its gap within a few steps instead of exploding. Springs are
//! given by frequency and damping ratio and behave the same whatever the
//! masses. Motors are velocity drives with a force or torque cap. Limits are
//! one-sided: they push only when the joint reaches them.

mod distance;
mod motor;
mod prismatic;
mod revolute;
pub(crate) mod solver;
mod target;
#[cfg(test)]
mod tests;
mod weld;
mod wheel;

use renew_fixed::{Angle, Digest, Fixed, Vec2};

use self::solver::{Impulses, Prepared, Tag, Velocities, unit_axis};
use crate::Rigid2dError;
use crate::handle::BodyHandle;
use crate::math::{FZERO, V2, angle_to_radians, pair_mut};
use crate::step_context::{BodyFrame, STATIC_SLOT, SolverBody, StepContext};

/// A spring given by how fast it oscillates rather than by a stiffness, so
/// it behaves the same whatever the masses it moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Spring {
    /// Natural frequency, Hz. Zero exerts no force.
    pub hertz: Fixed,
    /// Damping ratio, dimensionless: 0 undamped, 1 critically damped.
    pub damping_ratio: Fixed,
}

impl Spring {
    /// A spring of `hertz` (Hz) and `damping_ratio` (dimensionless).
    #[must_use]
    pub const fn new(hertz: Fixed, damping_ratio: Fixed) -> Self {
        Self {
            hertz,
            damping_ratio,
        }
    }
}

/// A velocity drive with a cap on the force or torque it may apply.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Motor {
    /// Target speed: rad/s for an angular motor, m/s for a linear one.
    pub speed: Fixed,
    /// Largest torque (N·m, angular) or force (N, linear) the motor applies.
    pub max_force: Fixed,
}

impl Motor {
    /// A motor driving toward `speed` (rad/s or m/s) with at most
    /// `max_force` (N·m or N).
    #[must_use]
    pub const fn new(speed: Fixed, max_force: Fixed) -> Self {
        Self { speed, max_force }
    }
}

/// A range of travel: radians for angles, metres for translations.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Limit {
    /// Smallest allowed value, radians or m.
    pub lower: Fixed,
    /// Largest allowed value, radians or m.
    pub upper: Fixed,
}

impl Limit {
    /// The range from `lower` to `upper` (radians or m).
    #[must_use]
    pub const fn new(lower: Fixed, upper: Fixed) -> Self {
        Self { lower, upper }
    }

    /// The range of `±half_range` about zero (radians or m).
    #[must_use]
    pub fn symmetric(half_range: Fixed) -> Self {
        Self {
            lower: -half_range,
            upper: half_range,
        }
    }
}

/// What a joint constrains, with its tunable parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum JointKind {
    /// A hinge: the anchors are held together and B turns about the shared
    /// point relative to A.
    Revolute {
        /// Range of the joint angle, radians; clamped to `[−π, π]`.
        limit: Option<Limit>,
        /// Drives the joint angle's rate: rad/s, capped in N·m.
        motor: Option<Motor>,
        /// Pulls the joint angle toward `target_angle`.
        spring: Option<Spring>,
        /// The joint angle the spring pulls toward, radians.
        target_angle: Fixed,
    },
    /// A slider: B's anchor moves along an axis fixed in A, and B does not
    /// turn relative to A.
    Prismatic {
        /// The axis in A's frame; normalised when the joint is created.
        axis: Vec2,
        /// Range of the translation along the axis, m.
        limit: Option<Limit>,
        /// Drives the translation's rate: m/s, capped in N.
        motor: Option<Motor>,
        /// Pulls the translation toward `target_translation`.
        spring: Option<Spring>,
        /// The translation the spring pulls toward, m.
        target_translation: Fixed,
    },
    /// The anchors kept at a distance. Rigid at `length` when there is no
    /// spring or when `min_length == max_length`; otherwise the spring pulls
    /// toward `length` and the bounds are hard. Lengths are clamped to at
    /// least the linear slop (0.005 m) and `length` into the bounds.
    Distance {
        /// Rest length, m.
        length: Fixed,
        /// Shortest length, m.
        min_length: Fixed,
        /// Longest length, m.
        max_length: Fixed,
        /// Makes the joint springy between its bounds; a zero-hertz spring
        /// leaves it slack between them.
        spring: Option<Spring>,
        /// Drives the rate of change of the length: m/s, capped in N. Only
        /// when the joint is not rigid.
        motor: Option<Motor>,
    },
    /// B held at a fixed position and angle relative to A.
    Weld {
        /// Softens the linear part; `None` is rigid.
        linear: Option<Spring>,
        /// Softens the angular part; `None` is rigid.
        angular: Option<Spring>,
    },
    /// A wheel on a suspension: B's anchor stays on a line through A's
    /// anchor, sprung along it, and B turns freely.
    Wheel {
        /// The suspension axis in A's frame; normalised when the joint is
        /// created.
        axis: Vec2,
        /// The suspension spring along the axis, rest at zero translation;
        /// `None` leaves the axis free.
        spring: Option<Spring>,
        /// Range of the translation along the axis, m.
        limit: Option<Limit>,
        /// Drives B's spin relative to A: rad/s, capped in N·m.
        motor: Option<Motor>,
    },
    /// Drives B toward a position and angle relative to A with a capped
    /// force and torque. Nothing in it is rigid.
    Motor {
        /// B's anchor relative to A's anchor, in A's frame, m.
        linear_offset: Vec2,
        /// The joint angle to reach, radians.
        angular_offset: Fixed,
        /// Largest force, N.
        max_force: Fixed,
        /// Largest torque, N·m.
        max_torque: Fixed,
        /// Fraction of the remaining offset to close per substep, in
        /// `[0, 1]` (dimensionless).
        correction_factor: Fixed,
    },
    /// Pulls B's anchor toward a world point through a spring with a capped
    /// force, and damps B's spin a little: the joint for dragging a body
    /// with a pointer. Body A only names the joint's other end.
    Target {
        /// The world point B's anchor is pulled toward, m.
        target: Vec2,
        /// The pull; zero hertz pulls as hard as a rigid joint.
        spring: Spring,
        /// Largest force, N.
        max_force: Fixed,
    },
    /// The anchors at most `max_length` apart: slack below it, rigid at it.
    Rope {
        /// Longest length, m; at least the linear slop (0.005 m).
        max_length: Fixed,
    },
}

impl JointKind {
    /// A free hinge.
    #[must_use]
    pub const fn revolute() -> Self {
        Self::Revolute {
            limit: None,
            motor: None,
            spring: None,
            target_angle: Fixed::ZERO,
        }
    }

    /// A free slider along `axis` (in A's frame).
    #[must_use]
    pub const fn prismatic(axis: Vec2) -> Self {
        Self::Prismatic {
            axis,
            limit: None,
            motor: None,
            spring: None,
            target_translation: Fixed::ZERO,
        }
    }

    /// A rigid rod of `length` (m).
    #[must_use]
    pub const fn distance(length: Fixed) -> Self {
        Self::Distance {
            length,
            min_length: length,
            max_length: length,
            spring: None,
            motor: None,
        }
    }

    /// A rigid weld.
    #[must_use]
    pub const fn weld() -> Self {
        Self::Weld {
            linear: None,
            angular: None,
        }
    }

    /// A wheel on `axis` (in A's frame) with a soft suspension: 1 Hz,
    /// damping ratio 0.7.
    #[must_use]
    pub const fn wheel(axis: Vec2) -> Self {
        Self::Wheel {
            axis,
            spring: Some(Spring::new(Fixed::ONE, Fixed::from_ratio(7, 10))),
            limit: None,
            motor: None,
        }
    }

    /// A motor joint holding the current offsets of zero, with a force of
    /// 1 N, a torque of 1 N·m and a correction factor of 0.3.
    #[must_use]
    pub const fn motor() -> Self {
        Self::Motor {
            linear_offset: Vec2::ZERO,
            angular_offset: Fixed::ZERO,
            max_force: Fixed::ONE,
            max_torque: Fixed::ONE,
            correction_factor: Fixed::from_ratio(3, 10),
        }
    }

    /// A pull toward the world point `target` (m) through `spring`, with at
    /// most `max_force` (N).
    #[must_use]
    pub const fn target(target: Vec2, spring: Spring, max_force: Fixed) -> Self {
        Self::Target {
            target,
            spring,
            max_force,
        }
    }

    /// A rope of `max_length` (m).
    #[must_use]
    pub const fn rope(max_length: Fixed) -> Self {
        Self::Rope { max_length }
    }

    /// This kind with `limit` set, where it has one (revolute, prismatic,
    /// wheel; the bounds of a distance joint; the length of a rope).
    #[must_use]
    pub fn with_limit(mut self, limit: Option<Limit>) -> Self {
        self.set_limit(limit);
        self
    }

    /// This kind with `motor` set, where it has one (revolute, prismatic,
    /// distance, wheel).
    #[must_use]
    pub fn with_motor(mut self, motor: Option<Motor>) -> Self {
        self.set_motor(motor);
        self
    }

    /// This kind with `spring` set, where it has one (revolute, prismatic,
    /// distance, wheel; both parts of a weld; the pull of a target joint).
    #[must_use]
    pub fn with_spring(mut self, spring: Option<Spring>) -> Self {
        self.set_spring(spring);
        self
    }

    fn set_limit(&mut self, new: Option<Limit>) {
        match self {
            Self::Revolute { limit, .. }
            | Self::Prismatic { limit, .. }
            | Self::Wheel { limit, .. } => {
                *limit = new;
            }
            Self::Distance {
                min_length,
                max_length,
                ..
            } => {
                let range = new.unwrap_or(Limit::new(Fixed::ZERO, distance::MAX_LENGTH));
                *min_length = range.lower;
                *max_length = range.upper;
            }
            Self::Rope { max_length } => {
                if let Some(range) = new {
                    *max_length = range.upper;
                }
            }
            Self::Weld { .. } | Self::Motor { .. } | Self::Target { .. } => {}
        }
    }

    fn set_motor(&mut self, new: Option<Motor>) {
        match self {
            Self::Revolute { motor, .. }
            | Self::Prismatic { motor, .. }
            | Self::Distance { motor, .. }
            | Self::Wheel { motor, .. } => *motor = new,
            Self::Weld { .. } | Self::Motor { .. } | Self::Target { .. } | Self::Rope { .. } => {}
        }
    }

    fn set_spring(&mut self, new: Option<Spring>) {
        match self {
            Self::Revolute { spring, .. }
            | Self::Prismatic { spring, .. }
            | Self::Distance { spring, .. }
            | Self::Wheel { spring, .. } => *spring = new,
            Self::Weld { linear, angular } => {
                *linear = new;
                *angular = new;
            }
            Self::Target { spring, .. } => {
                if let Some(s) = new {
                    *spring = s;
                }
            }
            Self::Motor { .. } | Self::Rope { .. } => {}
        }
    }

    /// Which solver runs this kind.
    const fn tag(&self) -> Tag {
        match self {
            Self::Revolute { .. } => Tag::Revolute,
            Self::Prismatic { .. } => Tag::Prismatic,
            Self::Distance { .. } => Tag::Distance,
            Self::Weld { .. } => Tag::Weld,
            Self::Wheel { .. } => Tag::Wheel,
            Self::Motor { .. } => Tag::Motor,
            Self::Target { .. } => Tag::Target,
            Self::Rope { .. } => Tag::Rope,
        }
    }

    /// The parameters checked, with axes normalised.
    fn validated(self) -> Result<Self, Rigid2dError> {
        let spring_ok = |s: Option<Spring>| {
            s.is_none_or(|s| s.hertz >= Fixed::ZERO && s.damping_ratio >= Fixed::ZERO)
        };
        let motor_ok = |m: Option<Motor>| m.is_none_or(|m| m.max_force >= Fixed::ZERO);
        let limit_ok = |l: Option<Limit>| l.is_none_or(|l| l.lower <= l.upper);
        let invalid = Err(Rigid2dError::InvalidJoint);
        match self {
            Self::Revolute {
                limit,
                motor,
                spring,
                ..
            } => {
                if limit_ok(limit) && motor_ok(motor) && spring_ok(spring) {
                    Ok(self)
                } else {
                    invalid
                }
            }
            Self::Prismatic {
                axis,
                limit,
                motor,
                spring,
                target_translation,
            } => match axis.normalize() {
                Some(axis) if limit_ok(limit) && motor_ok(motor) && spring_ok(spring) => {
                    Ok(Self::Prismatic {
                        axis,
                        limit,
                        motor,
                        spring,
                        target_translation,
                    })
                }
                _ => invalid,
            },
            Self::Distance {
                length,
                min_length,
                max_length,
                spring,
                motor,
            } => {
                if length >= Fixed::ZERO
                    && min_length >= Fixed::ZERO
                    && min_length <= max_length
                    && spring_ok(spring)
                    && motor_ok(motor)
                {
                    Ok(self)
                } else {
                    invalid
                }
            }
            Self::Weld { linear, angular } => {
                if spring_ok(linear) && spring_ok(angular) {
                    Ok(self)
                } else {
                    invalid
                }
            }
            Self::Wheel {
                axis,
                spring,
                limit,
                motor,
            } => match axis.normalize() {
                Some(axis) if limit_ok(limit) && motor_ok(motor) && spring_ok(spring) => {
                    Ok(Self::Wheel {
                        axis,
                        spring,
                        limit,
                        motor,
                    })
                }
                _ => invalid,
            },
            Self::Motor {
                max_force,
                max_torque,
                correction_factor,
                ..
            } => {
                if max_force >= Fixed::ZERO
                    && max_torque >= Fixed::ZERO
                    && (Fixed::ZERO..=Fixed::ONE).contains(&correction_factor)
                {
                    Ok(self)
                } else {
                    invalid
                }
            }
            Self::Target {
                spring, max_force, ..
            } => {
                if spring_ok(Some(spring)) && max_force >= Fixed::ZERO {
                    Ok(self)
                } else {
                    invalid
                }
            }
            Self::Rope { max_length } => {
                if max_length >= Fixed::ZERO {
                    Ok(self)
                } else {
                    invalid
                }
            }
        }
    }

    /// Folds the kind and every parameter into a digest.
    fn digest(&self, d: &mut Digest) {
        d.write_u8(self.tag().code());
        match *self {
            Self::Revolute {
                limit,
                motor,
                spring,
                target_angle,
            } => {
                write_limit(d, limit);
                write_motor(d, motor);
                write_spring(d, spring);
                d.write_fixed(target_angle);
            }
            Self::Prismatic {
                axis,
                limit,
                motor,
                spring,
                target_translation,
            } => {
                d.write_vec2(axis);
                write_limit(d, limit);
                write_motor(d, motor);
                write_spring(d, spring);
                d.write_fixed(target_translation);
            }
            Self::Distance {
                length,
                min_length,
                max_length,
                spring,
                motor,
            } => {
                d.write_fixed(length);
                d.write_fixed(min_length);
                d.write_fixed(max_length);
                write_spring(d, spring);
                write_motor(d, motor);
            }
            Self::Weld { linear, angular } => {
                write_spring(d, linear);
                write_spring(d, angular);
            }
            Self::Wheel {
                axis,
                spring,
                limit,
                motor,
            } => {
                d.write_vec2(axis);
                write_spring(d, spring);
                write_limit(d, limit);
                write_motor(d, motor);
            }
            Self::Motor {
                linear_offset,
                angular_offset,
                max_force,
                max_torque,
                correction_factor,
            } => {
                d.write_vec2(linear_offset);
                d.write_fixed(angular_offset);
                d.write_fixed(max_force);
                d.write_fixed(max_torque);
                d.write_fixed(correction_factor);
            }
            Self::Target {
                target,
                spring,
                max_force,
            } => {
                d.write_vec2(target);
                write_spring(d, Some(spring));
                d.write_fixed(max_force);
            }
            Self::Rope { max_length } => d.write_fixed(max_length),
        }
    }
}

fn write_spring(d: &mut Digest, spring: Option<Spring>) {
    d.write_bool(spring.is_some());
    if let Some(s) = spring {
        d.write_fixed(s.hertz);
        d.write_fixed(s.damping_ratio);
    }
}

fn write_motor(d: &mut Digest, motor: Option<Motor>) {
    d.write_bool(motor.is_some());
    if let Some(m) = motor {
        d.write_fixed(m.speed);
        d.write_fixed(m.max_force);
    }
}

fn write_limit(d: &mut Digest, limit: Option<Limit>) {
    d.write_bool(limit.is_some());
    if let Some(l) = limit {
        d.write_fixed(l.lower);
        d.write_fixed(l.upper);
    }
}

/// Everything needed to create a joint.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct JointDesc {
    /// The first body.
    pub body_a: BodyHandle,
    /// The second body; must differ from `body_a`.
    pub body_b: BodyHandle,
    /// Anchor on A, in A's frame relative to its origin, m.
    pub local_anchor_a: Vec2,
    /// Anchor on B, in B's frame relative to its origin, m.
    pub local_anchor_b: Vec2,
    /// B's angle minus A's at which the joint angle is zero.
    pub reference_angle: Angle,
    /// What the joint constrains.
    pub kind: JointKind,
    /// Whether the two bodies still collide with each other (default no).
    pub collide_connected: bool,
    /// Constraint force above which the joint breaks, N; zero never breaks.
    pub break_force: Fixed,
    /// Constraint torque above which the joint breaks, N·m; zero never
    /// breaks.
    pub break_torque: Fixed,
    /// Free for the caller.
    pub user_data: u64,
}

impl JointDesc {
    /// A joint of `kind` between `body_a` and `body_b`, anchored at both
    /// origins, with a zero reference angle, no collision between the two
    /// bodies, unbreakable.
    #[must_use]
    pub const fn new(body_a: BodyHandle, body_b: BodyHandle, kind: JointKind) -> Self {
        Self {
            body_a,
            body_b,
            local_anchor_a: Vec2::ZERO,
            local_anchor_b: Vec2::ZERO,
            reference_angle: Angle::ZERO,
            kind,
            collide_connected: false,
            break_force: Fixed::ZERO,
            break_torque: Fixed::ZERO,
            user_data: 0,
        }
    }

    /// With anchors `a` on A and `b` on B, each in its body's frame (m).
    #[must_use]
    pub const fn with_anchors(mut self, a: Vec2, b: Vec2) -> Self {
        self.local_anchor_a = a;
        self.local_anchor_b = b;
        self
    }

    /// With the reference angle: B's angle minus A's at which the joint
    /// angle is zero.
    #[must_use]
    pub const fn with_reference_angle(mut self, angle: Angle) -> Self {
        self.reference_angle = angle;
        self
    }

    /// With collision between the two bodies on or off.
    #[must_use]
    pub const fn with_collision(mut self, on: bool) -> Self {
        self.collide_connected = on;
        self
    }

    /// Breaking above `force` (N) or `torque` (N·m); zero disables either.
    #[must_use]
    pub const fn with_break(mut self, force: Fixed, torque: Fixed) -> Self {
        self.break_force = force;
        self.break_torque = torque;
        self
    }

    /// With a value free for the caller.
    #[must_use]
    pub const fn with_user_data(mut self, data: u64) -> Self {
        self.user_data = data;
        self
    }
}

/// A joint in a world.
///
/// The public fields may be changed between steps. Changing `kind` to a
/// different variant restarts the joint's accumulated impulses; parameters
/// set through it are not checked as at creation, but are made safe at the
/// next step (bounds ordered, negative caps taken as zero, a zero axis
/// taken as +X).
#[derive(Clone, Debug)]
pub struct Joint {
    body_a: BodyHandle,
    body_b: BodyHandle,
    /// What the joint constrains and its parameters.
    pub kind: JointKind,
    /// Anchor on A, in A's frame relative to its origin, m.
    pub local_anchor_a: Vec2,
    /// Anchor on B, in B's frame relative to its origin, m.
    pub local_anchor_b: Vec2,
    /// B's angle minus A's at which the joint angle is zero.
    pub reference_angle: Angle,
    /// Whether the two bodies still collide with each other.
    pub collide_connected: bool,
    /// Constraint force above which the joint breaks, N; zero never breaks.
    pub break_force: Fixed,
    /// Constraint torque above which the joint breaks, N·m; zero never
    /// breaks.
    pub break_torque: Fixed,
    /// Free for the caller.
    pub user_data: u64,
    /// This step's prepared values.
    prepared: Prepared,
    /// Accumulated impulses, per substep.
    impulses: Impulses,
    /// The kind the accumulated impulses belong to.
    impulse_tag: Tag,
    /// One over the substep of the last step, 1/s.
    inv_h: Fixed,
    /// The axis or line direction at the end of the last step.
    report_axis: V2,
}

impl Joint {
    /// The two bodies, A then B.
    #[must_use]
    pub const fn bodies(&self) -> (BodyHandle, BodyHandle) {
        (self.body_a, self.body_b)
    }

    /// The force the joint applied to B in the last step, N (A received
    /// the opposite). Includes the spring, motor and limit forces along an
    /// axis or line.
    #[must_use]
    pub fn constraint_force(&self) -> Vec2 {
        let imp = &self.impulses;
        let axis = self.report_axis;
        let impulse = match self.impulse_tag {
            Tag::Revolute | Tag::Weld | Tag::Motor | Tag::Target => imp.linear,
            Tag::Prismatic => {
                axis * (imp.spring + imp.motor + imp.lower - imp.upper) + axis.perp() * imp.linear.x
            }
            Tag::Wheel => axis * (imp.spring + imp.lower - imp.upper) + axis.perp() * imp.axial,
            Tag::Distance => axis * (imp.axial + imp.spring + imp.motor + imp.lower - imp.upper),
            Tag::Rope => axis * -imp.upper,
        };
        Vec2::new(
            impulse.x.mul_fixed(self.inv_h),
            impulse.y.mul_fixed(self.inv_h),
        )
    }

    /// The torque the joint applied to B in the last step, N·m (A received
    /// the opposite): the angular rows, not the moment of the force.
    #[must_use]
    pub fn constraint_torque(&self) -> Fixed {
        let imp = &self.impulses;
        let impulse = match self.impulse_tag {
            Tag::Revolute => imp.spring + imp.motor + imp.lower - imp.upper,
            Tag::Prismatic => imp.linear.y,
            Tag::Weld | Tag::Motor | Tag::Target => imp.angular,
            Tag::Wheel => imp.motor,
            Tag::Distance | Tag::Rope => FZERO,
        };
        impulse.mul_fixed(self.inv_h)
    }

    /// What the motor applied in the last step: N·m for an angular motor
    /// (revolute, wheel), N for a linear one (prismatic, distance), the size
    /// of the linear force for a motor joint (N); zero for other kinds.
    #[must_use]
    pub fn motor_force(&self) -> Fixed {
        let impulse = match self.impulse_tag {
            Tag::Revolute | Tag::Prismatic | Tag::Distance | Tag::Wheel => self.impulses.motor,
            Tag::Motor => self.impulses.linear.length(),
            Tag::Weld | Tag::Target | Tag::Rope => FZERO,
        };
        impulse.mul_fixed(self.inv_h)
    }

    /// Sets the motor (revolute, prismatic, distance, wheel); other kinds
    /// ignore it.
    pub fn set_motor(&mut self, motor: Option<Motor>) {
        self.kind.set_motor(motor);
    }

    /// Sets the spring (revolute, prismatic, distance, wheel; both parts of
    /// a weld; the pull of a target joint, where `None` is ignored); other
    /// kinds ignore it.
    pub fn set_spring(&mut self, spring: Option<Spring>) {
        self.kind.set_spring(spring);
    }

    /// Sets the limit (revolute, prismatic, wheel). On a distance joint it
    /// sets the bounds (`None`: from zero to 100 km); on a rope its upper
    /// end is the length (`None` is ignored). Other kinds ignore it.
    pub fn set_limit(&mut self, limit: Option<Limit>) {
        self.kind.set_limit(limit);
    }

    /// Moves a target joint's target to the world point `point` (m); other
    /// kinds ignore it.
    pub fn set_target(&mut self, point: Vec2) {
        if let JointKind::Target { target, .. } = &mut self.kind {
            *target = point;
        }
    }

    /// A joint from its description, its parameters checked. Body handles
    /// are not checked here.
    pub(crate) fn new(desc: &JointDesc) -> Result<Self, Rigid2dError> {
        if desc.body_a == desc.body_b {
            return Err(Rigid2dError::SameBody);
        }
        if desc.break_force < Fixed::ZERO || desc.break_torque < Fixed::ZERO {
            return Err(Rigid2dError::InvalidJoint);
        }
        let kind = desc.kind.validated()?;
        Ok(Self {
            body_a: desc.body_a,
            body_b: desc.body_b,
            kind,
            local_anchor_a: desc.local_anchor_a,
            local_anchor_b: desc.local_anchor_b,
            reference_angle: desc.reference_angle,
            collide_connected: desc.collide_connected,
            break_force: desc.break_force,
            break_torque: desc.break_torque,
            user_data: desc.user_data,
            prepared: Prepared::EMPTY,
            impulses: Impulses::default(),
            impulse_tag: kind.tag(),
            inv_h: Fixed::ZERO,
            report_axis: V2::ZERO,
        })
    }

    /// Records the step-start geometry and the rows in use for the
    /// substeps of this step.
    pub(crate) fn prepare(&mut self, a: &BodyFrame, b: &BodyFrame, ctx: &StepContext) {
        let tag = self.kind.tag();
        if tag != self.impulse_tag || !ctx.warm_starting {
            self.impulses = Impulses::default();
            self.impulse_tag = tag;
        }
        self.inv_h = ctx.inv_h;
        let (ma, ia) = movable(a);
        let (mb, ib) = movable(b);
        let mut p = Prepared {
            tag,
            slot_a: a.slot,
            slot_b: b.slot,
            ma,
            ia,
            mb,
            ib,
            ra: a.anchor(self.local_anchor_a),
            rb: b.anchor(self.local_anchor_b),
            delta_center: b.center - a.center,
            delta_angle: angle_to_radians(b.angle - a.angle - self.reference_angle),
            ..Prepared::EMPTY
        };
        let imp = &mut self.impulses;
        match self.kind {
            JointKind::Revolute {
                limit,
                motor,
                spring,
                target_angle,
            } => revolute::prepare(&mut p, limit, motor, spring, target_angle, ctx),
            JointKind::Prismatic {
                axis,
                limit,
                motor,
                spring,
                target_translation,
            } => prismatic::prepare(
                &mut p,
                a,
                axis,
                limit,
                motor,
                spring,
                target_translation,
                ctx,
            ),
            JointKind::Distance {
                length,
                min_length,
                max_length,
                spring,
                motor,
            } => distance::prepare_distance(
                &mut p, imp, length, min_length, max_length, spring, motor, ctx,
            ),
            JointKind::Weld { linear, angular } => weld::prepare(&mut p, linear, angular, ctx),
            JointKind::Wheel {
                axis,
                spring,
                limit,
                motor,
            } => wheel::prepare(&mut p, a, axis, spring, limit, motor, ctx),
            JointKind::Motor {
                linear_offset,
                angular_offset,
                max_force,
                max_torque,
                correction_factor,
            } => motor::prepare(
                &mut p,
                a,
                linear_offset,
                angular_offset,
                max_force,
                max_torque,
                correction_factor,
                ctx,
            ),
            JointKind::Target {
                target,
                spring,
                max_force,
            } => target::prepare(&mut p, b, target, spring, max_force, ctx),
            JointKind::Rope { max_length } => distance::prepare_rope(&mut p, max_length),
        }
        // A row switched off since the last step must not be warm-started
        // with an impulse nothing will ever solve again.
        if p.spring.is_none() {
            imp.spring = FZERO;
        }
        if p.motor.is_none() {
            imp.motor = FZERO;
        }
        if p.limit.is_none() {
            imp.lower = FZERO;
            imp.upper = FZERO;
        }
        self.prepared = p;
    }

    /// Applies the accumulated impulses at the start of a substep.
    pub(crate) fn warm_start(&mut self, bodies: &mut [SolverBody]) {
        let p = &self.prepared;
        let imp = &self.impulses;
        let Some((a, b)) = body_pair(bodies, p.slot_a, p.slot_b) else {
            return;
        };
        let mut vel = Velocities::of(a, b);
        match p.tag {
            Tag::Revolute => revolute::warm_start(p, imp, a, b, &mut vel),
            Tag::Prismatic => prismatic::warm_start(p, imp, a, b, &mut vel),
            Tag::Distance | Tag::Rope => distance::warm_start(p, imp, a, b, &mut vel),
            Tag::Weld | Tag::Motor => weld::warm_start(p, imp, a, b, &mut vel),
            Tag::Wheel => wheel::warm_start(p, imp, a, b, &mut vel),
            Tag::Target => target::warm_start(p, imp, b, &mut vel),
        }
        store(p, a, b, &vel);
    }

    /// One pass over the joint's rows: with position feedback (`use_bias`)
    /// or the relax pass after the positions moved.
    pub(crate) fn solve(&mut self, bodies: &mut [SolverBody], ctx: &StepContext, use_bias: bool) {
        let p = &self.prepared;
        let imp = &mut self.impulses;
        let Some((a, b)) = body_pair(bodies, p.slot_a, p.slot_b) else {
            return;
        };
        let mut vel = Velocities::of(a, b);
        let v = &mut vel;
        let axis = match p.tag {
            Tag::Revolute => {
                revolute::solve(p, imp, a, b, v, ctx, use_bias);
                None
            }
            Tag::Prismatic => Some(prismatic::solve(p, imp, a, b, v, ctx, use_bias)),
            Tag::Distance => Some(distance::solve_distance(p, imp, a, b, v, ctx, use_bias)),
            Tag::Rope => Some(distance::solve_rope(p, imp, a, b, v, ctx, use_bias)),
            Tag::Weld => {
                weld::solve(p, imp, a, b, v, ctx, use_bias);
                None
            }
            Tag::Wheel => Some(wheel::solve(p, imp, a, b, v, ctx, use_bias)),
            Tag::Motor => {
                motor::solve(p, imp, a, b, v);
                None
            }
            Tag::Target => {
                target::solve(p, imp, b, v, ctx, use_bias);
                None
            }
        };
        store(p, a, b, &vel);
        if let Some(axis) = axis {
            self.report_axis = axis;
        }
    }

    /// Drops the accumulated impulses (after a teleport, or with warm
    /// starting off).
    pub(crate) fn clear_impulses(&mut self) {
        self.impulses = Impulses::default();
    }

    /// B's angle relative to A's minus the reference angle, radians in
    /// `(−π, π]`.
    pub(crate) fn measure_angle(&self, a: &BodyFrame, b: &BodyFrame) -> Fixed {
        angle_to_radians(b.angle - a.angle - self.reference_angle).to_fixed()
    }

    /// Prismatic and wheel joints: B's anchor along the axis from A's, m.
    /// Distance and rope joints: the distance between the anchors, m.
    /// Other kinds: zero.
    pub(crate) fn measure_translation(&self, a: &BodyFrame, b: &BodyFrame) -> Fixed {
        let d =
            (b.center + b.anchor(self.local_anchor_b)) - (a.center + a.anchor(self.local_anchor_a));
        match self.kind {
            JointKind::Prismatic { axis, .. } | JointKind::Wheel { axis, .. } => {
                a.rot.rotate(unit_axis(axis)).dot(d).to_fixed()
            }
            JointKind::Distance { .. } | JointKind::Rope { .. } => d.length().to_fixed(),
            JointKind::Revolute { .. }
            | JointKind::Weld { .. }
            | JointKind::Motor { .. }
            | JointKind::Target { .. } => Fixed::ZERO,
        }
    }

    /// Folds everything that can affect the future into a digest: the
    /// bodies, the parameters, the anchors, the reference angle, the flags,
    /// the accumulated impulses and what the force reports read.
    pub(crate) fn digest(&self, d: &mut Digest) {
        d.write_u32(self.body_a.index());
        d.write_u32(self.body_a.generation());
        d.write_u32(self.body_b.index());
        d.write_u32(self.body_b.generation());
        self.kind.digest(d);
        d.write_vec2(self.local_anchor_a);
        d.write_vec2(self.local_anchor_b);
        d.write_angle(self.reference_angle);
        d.write_bool(self.collide_connected);
        d.write_fixed(self.break_force);
        d.write_fixed(self.break_torque);
        d.write_u64(self.user_data);
        d.write_u8(self.impulse_tag.code());
        self.impulses.digest(d);
        d.write_fixed(self.inv_h);
        d.write_fine(self.report_axis.x);
        d.write_fine(self.report_axis.y);
    }
}

/// A body's inverse mass and inertia, or zero for the static slot.
fn movable(frame: &BodyFrame) -> (renew_fixed::Fine, renew_fixed::Fine) {
    if frame.slot == STATIC_SLOT {
        (FZERO, FZERO)
    } else {
        (frame.inv_mass, frame.inv_inertia)
    }
}

/// The two bodies of a joint, or `None` when they share a slot or a slot is
/// out of range.
fn body_pair(
    bodies: &mut [SolverBody],
    a: usize,
    b: usize,
) -> Option<(&mut SolverBody, &mut SolverBody)> {
    if a == b || a >= bodies.len() || b >= bodies.len() {
        return None;
    }
    Some(pair_mut(bodies, a, b))
}

/// Writes the velocities back, leaving the static slot untouched.
fn store(p: &Prepared, a: &mut SolverBody, b: &mut SolverBody, vel: &Velocities) {
    if p.slot_a != STATIC_SLOT {
        a.v = vel.va;
        a.w = vel.wa;
    }
    if p.slot_b != STATIC_SLOT {
        b.v = vel.vb;
        b.w = vel.wb;
    }
}
