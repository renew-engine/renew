//! Joints: constraints that tie two bodies together.
//!
//! A joint is described by a frame on each body. The frame's **X** axis is
//! the joint axis (hinge axis, slider axis, twist axis); Y and Z are the
//! swing axes. Angles are radians, measured as the rotation of frame B
//! relative to frame A.

use crate::handle::BodyHandle;
use crate::math::{HiMat3, HiVec3, rotation_between};
use crate::row::{AnchorError, Row, RowCtx, SolverBody};
use renew_fixed::{Fixed, Quat, Transform3, Vec3};

/// Most rows any joint emits; also the number of warm-start slots a joint keeps.
pub(crate) const MAX_JOINT_ROWS: usize = 20;

/// A spring-damper. Linear: N/m and N·s/m. Angular: N·m/rad and N·m·s/rad.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spring {
    /// Restoring force per unit of error. Negative values are taken as zero.
    pub stiffness: Fixed,
    /// Resisting force per unit of velocity. Negative values are taken as zero.
    pub damping: Fixed,
}

/// A velocity motor with a force (or torque) cap.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Motor {
    /// Desired speed along or about the joint axis (m/s or rad/s).
    pub target_velocity: Fixed,
    /// Largest force (N) or torque (N·m) the motor may apply.
    pub max_force: Fixed,
}

/// A range of travel, metres or radians. `lower <= upper`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Limit {
    /// Smallest allowed value.
    pub lower: Fixed,
    /// Largest allowed value.
    pub upper: Fixed,
}

impl Limit {
    /// A range from `lower` to `upper`.
    #[must_use]
    pub const fn new(lower: Fixed, upper: Fixed) -> Self {
        Self { lower, upper }
    }

    /// A range of `±half_range` about zero.
    #[must_use]
    pub fn symmetric(half_range: Fixed) -> Self {
        Self {
            lower: -half_range,
            upper: half_range,
        }
    }
}

/// How one degree of freedom of a generic joint behaves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum AxisMotion {
    /// No movement.
    #[default]
    Locked,
    /// Movement within a [`Limit`].
    Limited,
    /// Unrestricted.
    Free,
}

/// A spring-damper that turns frame B toward a target orientation relative to frame A.
///
/// Integrated implicitly and solved together with the other joint rows of the bodies it
/// connects: the step stays stable at any stiffness, damping and mass ratio (see the crate
/// README for what has been measured). Very stiff drives on long chains converge to their
/// pose over several steps rather than within one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AngularDrive {
    /// Desired rotation of frame B relative to frame A.
    pub target: Quat,
    /// N·m per radian of error (negative values are taken as zero).
    pub stiffness: Fixed,
    /// N·m per rad/s of relative angular velocity (negative values are taken as zero).
    pub damping: Fixed,
    /// Torque cap in N·m; zero means unlimited. The cap applies to each world axis of the
    /// drive torque separately, so the total torque can reach up to √3 times this value.
    pub max_force: Fixed,
}

/// A six-degree-of-freedom joint: each linear and angular axis locked, limited or free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SixDof {
    /// Translation of frame B's origin along frame A's X, Y, Z.
    pub linear: [AxisMotion; 3],
    /// Ranges for limited linear axes, metres.
    pub linear_limits: [Limit; 3],
    /// Rotation about the frame's X axis.
    pub twist: AxisMotion,
    /// Range for a limited twist, radians (may be asymmetric).
    pub twist_limit: Limit,
    /// Rotation about the frame's Y axis.
    pub swing_y: AxisMotion,
    /// Rotation about the frame's Z axis.
    pub swing_z: AxisMotion,
    /// Ranges for limited swing about Y and Z, radians (may be asymmetric).
    pub swing_limit: [Limit; 2],
    /// Orientation drive, if any.
    pub drive: Option<AngularDrive>,
    /// Spring pulling free or limited linear axes back to zero offset, if any.
    pub linear_spring: Option<Spring>,
}

impl Default for SixDof {
    /// Everything locked: behaves as a fixed joint until axes are opened.
    fn default() -> Self {
        Self {
            linear: [AxisMotion::Locked; 3],
            linear_limits: [Limit::default(); 3],
            twist: AxisMotion::Locked,
            twist_limit: Limit::default(),
            swing_y: AxisMotion::Locked,
            swing_z: AxisMotion::Locked,
            swing_limit: [Limit::default(); 2],
            drive: None,
            linear_spring: None,
        }
    }
}

/// The joint types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JointKind {
    /// Welds the two frames together.
    Fixed,
    /// Ball and socket: the frame origins coincide; rotation is free or limited.
    Spherical {
        /// Swing ranges about the frame's Y and Z axes.
        cone: Option<[Limit; 2]>,
        /// Twist range about the frame's X axis.
        twist: Option<Limit>,
    },
    /// Rotation about the frames' shared X axis only.
    Hinge {
        /// Angle range.
        limit: Option<Limit>,
        /// Velocity motor about the axis.
        motor: Option<Motor>,
        /// Spring toward a rest angle (the second field), radians.
        spring: Option<(Spring, Fixed)>,
    },
    /// Translation along the frames' shared X axis only.
    Prismatic {
        /// Travel range.
        limit: Option<Limit>,
        /// Velocity motor along the axis.
        motor: Option<Motor>,
        /// Spring toward a rest offset (the second field), metres.
        spring: Option<(Spring, Fixed)>,
    },
    /// Keeps the distance between the two frame origins within `[min, max]`.
    /// `min == max` is a rod; `min == 0` is a rope.
    Distance {
        /// Smallest allowed distance, metres.
        min: Fixed,
        /// Largest allowed distance, metres.
        max: Fixed,
        /// With a spring the joint pulls toward `min` softly instead of holding it rigidly.
        spring: Option<Spring>,
    },
    /// Per-axis lock / limit / free with an optional orientation drive.
    Generic(SixDof),
}

/// Everything needed to create a joint.
#[derive(Clone, Copy, Debug)]
pub struct JointDesc {
    /// First body.
    pub body_a: BodyHandle,
    /// Second body.
    pub body_b: BodyHandle,
    /// Joint frame in body A's local space.
    pub frame_a: Transform3,
    /// Joint frame in body B's local space.
    pub frame_b: Transform3,
    /// The joint type and its parameters.
    pub kind: JointKind,
    /// Whether the two bodies still collide with each other.
    pub collide_connected: bool,
    /// Force in N above which the joint breaks; zero never breaks.
    pub break_force: Fixed,
    /// Torque in N·m above which the joint breaks; zero never breaks.
    pub break_torque: Fixed,
}

impl JointDesc {
    /// A joint of `kind` between `a` and `b` with both frames at the bodies' origins.
    #[must_use]
    pub fn new(a: BodyHandle, b: BodyHandle, kind: JointKind) -> Self {
        Self {
            body_a: a,
            body_b: b,
            frame_a: Transform3::IDENTITY,
            frame_b: Transform3::IDENTITY,
            kind,
            collide_connected: false,
            break_force: Fixed::ZERO,
            break_torque: Fixed::ZERO,
        }
    }

    /// Sets both local frames.
    #[must_use]
    pub fn with_frames(mut self, a: Transform3, b: Transform3) -> Self {
        self.frame_a = a;
        self.frame_b = b;
        self
    }

    /// Sets both local anchor points, keeping the frame orientations.
    #[must_use]
    pub fn with_anchors(mut self, a: Vec3, b: Vec3) -> Self {
        self.frame_a.translation = a;
        self.frame_b.translation = b;
        self
    }

    /// Derives both local frames from one world-space frame and the bodies' current poses.
    #[must_use]
    pub fn at_world(mut self, world: &crate::World, frame: Transform3) -> Self {
        if let (Some(a), Some(b)) = (world.body(self.body_a), world.body(self.body_b)) {
            self.frame_a = a.transform().inverse() * frame;
            self.frame_b = b.transform().inverse() * frame;
        }
        self
    }

    /// Sets whether the jointed bodies collide with each other.
    #[must_use]
    pub fn with_collision(mut self, on: bool) -> Self {
        self.collide_connected = on;
        self
    }

    /// Sets the breaking force (N) and torque (N·m); zero never breaks.
    #[must_use]
    pub fn with_break(mut self, force: Fixed, torque: Fixed) -> Self {
        self.break_force = force;
        self.break_torque = torque;
        self
    }
}

/// A joint. Parameters may be edited in place through [`crate::World::joint_mut`].
#[derive(Clone, Debug)]
pub struct Joint {
    /// The joint type and its parameters.
    pub kind: JointKind,
    /// Joint frame in body A's local space.
    pub frame_a: Transform3,
    /// Joint frame in body B's local space.
    pub frame_b: Transform3,
    /// Force in N above which the joint breaks; zero never breaks.
    pub break_force: Fixed,
    /// Torque in N·m above which the joint breaks; zero never breaks.
    pub break_torque: Fixed,
    /// Whether the two bodies still collide with each other.
    pub collide_connected: bool,
    /// Multiplier on drive stiffness, damping and force cap (1 = as configured, 0 = limp).
    pub drive_scale: Fixed,
    pub(crate) body_a: BodyHandle,
    pub(crate) body_b: BodyHandle,
    /// Warm-start impulses, one per row slot.
    pub(crate) impulses: [crate::math::Hi; MAX_JOINT_ROWS],
    pub(crate) broken: bool,
    pub(crate) applied_force: Fixed,
    pub(crate) applied_torque: Fixed,
}

/// One of a joint's two bodies as the row builder sees it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct JointBody<'a> {
    /// Index into the solver's body array.
    pub index: u32,
    /// Velocity and inverse mass.
    pub state: &'a SolverBody,
    /// World centre of mass at the start of the step.
    pub com: Vec3,
    /// World orientation at the start of the step.
    pub rot: Quat,
    /// Centre of mass in the body's local frame (joint frames are relative to the body origin).
    pub local_com: Vec3,
}

impl Joint {
    pub(crate) fn new(desc: &JointDesc) -> Self {
        Self {
            kind: desc.kind,
            frame_a: desc.frame_a,
            frame_b: desc.frame_b,
            break_force: desc.break_force,
            break_torque: desc.break_torque,
            collide_connected: desc.collide_connected,
            drive_scale: Fixed::ONE,
            body_a: desc.body_a,
            body_b: desc.body_b,
            impulses: [crate::math::Hi::ZERO; MAX_JOINT_ROWS],
            broken: false,
            applied_force: Fixed::ZERO,
            applied_torque: Fixed::ZERO,
        }
    }

    /// The two bodies this joint connects.
    #[must_use]
    pub fn bodies(&self) -> (BodyHandle, BodyHandle) {
        (self.body_a, self.body_b)
    }

    /// Whether the joint has broken; a broken joint no longer constrains anything.
    #[must_use]
    pub fn is_broken(&self) -> bool {
        self.broken
    }

    /// Magnitude of the constraint force applied in the last step, N.
    #[must_use]
    pub fn applied_force(&self) -> Fixed {
        self.applied_force
    }

    /// Magnitude of the constraint torque applied in the last step, N·m.
    #[must_use]
    pub fn applied_torque(&self) -> Fixed {
        self.applied_torque
    }

    /// Sets the target orientation of a generic joint's drive; no effect on other kinds.
    pub fn set_drive_target(&mut self, target: Quat) {
        if let JointKind::Generic(six) = &mut self.kind {
            if let Some(drive) = &mut six.drive {
                drive.target = target.normalize();
            }
        }
    }

    /// Replaces a generic joint's drive; no effect on other kinds.
    pub fn set_drive(&mut self, drive: Option<AngularDrive>) {
        if let JointKind::Generic(six) = &mut self.kind {
            six.drive = drive;
        }
    }

    /// Replaces the motor of a hinge or prismatic joint; no effect on other kinds.
    pub fn set_motor(&mut self, new_motor: Option<Motor>) {
        match &mut self.kind {
            JointKind::Hinge { motor, .. } | JointKind::Prismatic { motor, .. } => {
                *motor = new_motor;
            }
            _ => {}
        }
    }

    /// Whether the joint holds its two anchors together (rather than letting them slide
    /// apart along an axis or to a distance).
    pub(crate) fn pins(&self) -> bool {
        match &self.kind {
            JointKind::Fixed | JointKind::Spherical { .. } | JointKind::Hinge { .. } => true,
            JointKind::Generic(six) => six.linear == [AxisMotion::Locked; 3],
            JointKind::Prismatic { .. } | JointKind::Distance { .. } => false,
        }
    }

    /// Where along the gap between its anchors (0 at anchor A, 1 at anchor B) every row of
    /// this joint pushes the two bodies (see [`lever_offsets`]).
    ///
    /// All rows of a joint act at one point, so each pair of impulses has a common line of
    /// action and exerts no net torque: a free jointed assembly keeps its angular momentum.
    /// (Pushed at anchor A on body A and at anchor B on body B, the two impulses would be
    /// offset by the gap, and the drift a fast turn opens in every substep would turn the
    /// assembly against its spin.) The anchor rows then hold the gap along axes that turn
    /// with that point, at the bodies' angular velocities weighted by the share (the share of
    /// body A's).
    ///
    /// A joint to a static or kinematic body acts at that body's anchor, so a body turning on
    /// a fixed pivot keeps its angular momentum about the pivot. Between two moving bodies it
    /// acts at the lighter body's anchor, so the axes turn with the heavier body (midway for
    /// equal masses). The other way round, the axes of a light part swinging on a heavy
    /// spinning one turned with the part, and the joint's damping, acting along axes that
    /// followed neither body's motion through the joint, fed energy into the swing; even a
    /// share of the part's turn in the axes did. A joint whose anchors slide apart along an
    /// axis of frame A acts at anchor B, where its rows are the exact rate of change of what
    /// they hold.
    pub(crate) fn lever_share(&self, a: &SolverBody, b: &SolverBody) -> Fixed {
        if !self.pins() {
            return Fixed::ONE;
        }
        let largest = |m: crate::math::HiVec3| m.x.0.max(m.y.0).max(m.z.0).max(0);
        let (ma, mb) = (largest(a.inv_mass), largest(b.inv_mass));
        // At the anchor of whichever body cannot move; else at the lighter body's.
        let at_b = if ma == 0 || mb == 0 { mb == 0 } else { ma < mb };
        if ma == mb {
            Fixed::HALF
        } else if at_b {
            Fixed::ONE
        } else {
            Fixed::ZERO
        }
    }

    /// Emits this joint's rows for the step, warm-started from the stored impulses.
    ///
    /// Rows are built once per step from the start-of-step poses of the two bodies, and act
    /// at the point [`Joint::lever_share`] names. The solver never asks a broken joint for
    /// rows: it skips them when gathering joints.
    pub(crate) fn build_rows(
        &self,
        ctx: &RowCtx,
        a: JointBody<'_>,
        b: JointBody<'_>,
        out: &mut Vec<Row>,
    ) {
        debug_assert!(!self.broken, "a broken joint emits no rows");
        let share = self.lever_share(a.state, b.state);
        let pins = self.pins();
        let mut e = Emitter::new(self, ctx, a, b, (share, pins), out);
        match &self.kind {
            JointKind::Fixed => {
                e.point();
                e.angular_lock();
            }
            JointKind::Spherical { cone, twist } => {
                e.point();
                if let Some(cone) = cone {
                    e.swing_limit(0, cone[0]);
                    e.swing_limit(1, cone[1]);
                }
                if let Some(twist) = twist {
                    e.twist_limit(*twist);
                }
            }
            JointKind::Hinge {
                limit,
                motor,
                spring,
            } => {
                e.point();
                e.hinge(*limit, *motor, *spring);
            }
            JointKind::Prismatic {
                limit,
                motor,
                spring,
            } => {
                e.angular_lock();
                e.linear_axis(1, AxisMotion::Locked, Limit::default());
                e.linear_axis(2, AxisMotion::Locked, Limit::default());
                e.slider(*limit, *motor, *spring);
            }
            JointKind::Distance { min, max, spring } => e.distance(*min, *max, *spring),
            JointKind::Generic(six) => e.generic(six, self.drive_scale),
        }
    }

    /// Feeds the joint's parameters and warm-start state into a digest.
    pub(crate) fn digest(&self, h: &mut crate::math::Fnv) {
        let limit = |h: &mut crate::math::Fnv, l: &Limit| {
            h.fixed(l.lower);
            h.fixed(l.upper);
        };
        match &self.kind {
            JointKind::Fixed => h.u32(1),
            JointKind::Spherical { cone, twist } => {
                h.u32(2);
                h.bool(cone.is_some());
                for l in cone.iter().flatten() {
                    limit(h, l);
                }
                h.bool(twist.is_some());
                if let Some(l) = twist {
                    limit(h, l);
                }
            }
            JointKind::Hinge {
                limit: l,
                motor,
                spring,
            }
            | JointKind::Prismatic {
                limit: l,
                motor,
                spring,
            } => {
                h.u32(if matches!(self.kind, JointKind::Hinge { .. }) {
                    3
                } else {
                    4
                });
                h.bool(l.is_some());
                if let Some(l) = l {
                    limit(h, l);
                }
                h.bool(motor.is_some());
                if let Some(m) = motor {
                    h.fixed(m.target_velocity);
                    h.fixed(m.max_force);
                }
                h.bool(spring.is_some());
                if let Some((s, rest)) = spring {
                    h.fixed(s.stiffness);
                    h.fixed(s.damping);
                    h.fixed(*rest);
                }
            }
            JointKind::Distance { min, max, spring } => {
                h.u32(5);
                h.fixed(*min);
                h.fixed(*max);
                h.bool(spring.is_some());
                if let Some(s) = spring {
                    h.fixed(s.stiffness);
                    h.fixed(s.damping);
                }
            }
            JointKind::Generic(six) => {
                h.u32(6);
                for i in 0..3 {
                    h.u32(six.linear[i] as u32);
                    limit(h, &six.linear_limits[i]);
                }
                h.u32(six.twist as u32);
                limit(h, &six.twist_limit);
                h.u32(six.swing_y as u32);
                h.u32(six.swing_z as u32);
                limit(h, &six.swing_limit[0]);
                limit(h, &six.swing_limit[1]);
                h.bool(six.drive.is_some());
                if let Some(d) = &six.drive {
                    h.quat(d.target);
                    h.fixed(d.stiffness);
                    h.fixed(d.damping);
                    h.fixed(d.max_force);
                }
                h.bool(six.linear_spring.is_some());
                if let Some(s) = &six.linear_spring {
                    h.fixed(s.stiffness);
                    h.fixed(s.damping);
                }
            }
        }
        h.fixed(self.break_force);
        h.fixed(self.break_torque);
        h.bool(self.collide_connected);
        h.fixed(self.drive_scale);
        h.bool(self.broken);
        for i in &self.impulses {
            h.i64(i.0);
        }
    }

    /// Stores the solved impulses for the next step's warm start and records the
    /// force and torque the joint applied. Returns true if the joint broke.
    ///
    /// The anchor rows end the step along axes that have turned with the bodies (see the
    /// solver); their impulses are stored along the world axes the next step builds them on.
    pub(crate) fn finish(&mut self, rows: &[Row], inv_h: Fixed, arm_b: Vec3) -> bool {
        self.impulses = [crate::math::Hi::ZERO; MAX_JOINT_ROWS];
        let mut force = Vec3::ZERO;
        let mut torque = Vec3::ZERO;
        // The anchor rows' impulse as a vector in world axes, N·s with 32 fractional bits.
        let mut anchor = [0i128; 3];
        for row in rows {
            // A spring row whose solve did not converge starts the next step from nothing.
            let carried = if row.stale {
                crate::math::Hi::ZERO
            } else {
                row.true_impulse_fine()
            };
            if row.anchor == AnchorError::Point {
                for (k, c) in [row.lin.x, row.lin.y, row.lin.z].into_iter().enumerate() {
                    anchor[k] += (i128::from(carried.0) * i128::from(c.to_bits())) >> 16;
                }
            } else if let Some(slot) = self.impulses.get_mut(row.slot as usize) {
                *slot = carried;
            }
            let impulse = row.true_impulse();
            // Every row pushes body B with a force at the anchor and a torque about it.
            force += row.lin * impulse;
            torque += (row.ang_b - arm_b.cross(row.lin)) * impulse;
        }
        if rows.iter().any(|r| r.anchor == AnchorError::Point) {
            for (k, c) in anchor.into_iter().enumerate() {
                if let Some(slot) = self.impulses.get_mut(usize::from(SLOT_LIN) + k) {
                    *slot = crate::math::Hi(crate::math::sat(c));
                }
            }
        }
        self.applied_force = crate::math::length(force) * inv_h;
        self.applied_torque = crate::math::length(torque) * inv_h;
        let broke = (self.break_force > Fixed::ZERO && self.applied_force > self.break_force)
            || (self.break_torque > Fixed::ZERO && self.applied_torque > self.break_torque);
        if broke {
            self.broken = true;
        }
        broke
    }
}

/// The widest gap (metres) across which a pinning joint pushes its two bodies at one point.
///
/// A joint holding its anchors within this acts at one point between them and keeps the
/// angular momentum of what it joins (see [`Joint::lever_share`]); the drift a fast spin
/// opens in a substep is a few centimetres at most below the angular speed cap. A joint torn
/// open wider (a rope whipping beyond what the substeps hold) pushes each body at its own
/// anchor instead: lever arms reaching far past the bodies they turn made such a joint
/// drive itself further apart. Either way the rows are the exact rate of change of the gap
/// they close, so switching between the two adds no energy; any span in between (a point
/// part way) would not be, and gained energy.
pub(crate) const LEVER_REACH: Fixed = Fixed::from_ratio(1, 10);

/// The offsets from anchor A and from anchor B, world space, of the points a joint pushes
/// bodies A and B at, for the gap `gap` (anchor B minus anchor A), the share `share` from
/// [`Joint::lever_share`] and whether the joint pins its anchors (`pins`); and whether the
/// two points are one (then one, else zero).
pub(crate) fn lever_offsets(gap: Vec3, share: Fixed, pins: bool) -> (Vec3, Vec3, Fixed) {
    if !pins {
        return (gap, Vec3::ZERO, Fixed::ONE);
    }
    if gap.length_squared() > LEVER_REACH * LEVER_REACH {
        return (Vec3::ZERO, Vec3::ZERO, Fixed::ZERO);
    }
    (gap * share, -(gap * (Fixed::ONE - share)), Fixed::ONE)
}

/// Which world axis (0, 1, 2 for X, Y, Z) an anchor row (built by `Emitter::point`) holds
/// the gap along at the start of a step, from its warm-start slot.
pub(crate) fn anchor_index(slot: u8) -> usize {
    usize::from(slot.wrapping_sub(SLOT_LIN).min(2))
}

// Warm-start slots. Each role keeps its slot whether or not the row is emitted this step,
// so an impulse is never handed to a different constraint.
const SLOT_LIN: u8 = 0;
const SLOT_LIN_UPPER: u8 = 3;
const SLOT_ANG: u8 = 6;
const SLOT_ANG_UPPER: u8 = 9;
const SLOT_DRIVE: u8 = 12;
const SLOT_MOTOR: u8 = 15;
const SLOT_LIN_SPRING: u8 = 16;

/// A limit row is only emitted once the joint is within this distance (m or rad) of the limit.
const LIMIT_REACH: Fixed = Fixed::from_ratio(1, 2);

/// Builds one joint's rows from the world-space joint frames.
struct Emitter<'j, 'b, 'o> {
    joint: &'j Joint,
    ctx: &'j RowCtx,
    a: JointBody<'b>,
    b: JointBody<'b>,
    out: &'o mut Vec<Row>,
    /// Lever arms from each centre of mass to the point every row of the joint acts at,
    /// world space (see [`Joint::lever_share`]).
    pa: Vec3,
    pb: Vec3,
    /// Anchor B minus anchor A, world space.
    gap: Vec3,
    /// World orientation of each joint frame.
    fa: Quat,
    fb: Quat,
    /// Axes of frame A and the X axis of frame B, world space.
    axes_a: [Vec3; 3],
    xb: Vec3,
    /// Set once the joint has pinned its anchors together.
    pin: Option<Pin>,
}

/// What an angular row needs to act about a pinned anchor instead of about the bodies'
/// centres of mass.
struct Pin {
    /// Inverse of the anchor constraint's 3×3 mass matrix (world axes).
    inverse: HiMat3,
    /// Each body's inverse inertia applied to its lever arm crossed with each world axis.
    turn_a: [HiVec3; 3],
    turn_b: [HiVec3; 3],
}

impl<'j, 'b, 'o> Emitter<'j, 'b, 'o> {
    fn new(
        joint: &'j Joint,
        ctx: &'j RowCtx,
        a: JointBody<'b>,
        b: JointBody<'b>,
        (share, pins): (Fixed, bool),
        out: &'o mut Vec<Row>,
    ) -> Self {
        let ra = a.rot.rotate(joint.frame_a.translation - a.local_com);
        let rb = b.rot.rotate(joint.frame_b.translation - b.local_com);
        let gap = (b.com + rb) - (a.com + ra);
        let (off_a, off_b, _) = lever_offsets(gap, share, pins);
        let fa = (a.rot * joint.frame_a.rotation).normalize();
        let fb = (b.rot * joint.frame_b.rotation).normalize();
        let ma = fa.to_mat3();
        Self {
            joint,
            ctx,
            a,
            b,
            out,
            pa: ra + off_a,
            pb: rb + off_b,
            gap,
            fa,
            fb,
            axes_a: [ma.cols[0], ma.cols[1], ma.cols[2]],
            xb: fb.rotate(Vec3::X),
            pin: None,
        }
    }

    /// The Jacobian of relative rotation about the unit axis `u`.
    ///
    /// On its own that is `(0, -u, u)`: equal and opposite torques. Once the anchors are
    /// pinned, a torque on a body must turn it about the anchor, not about its centre of
    /// mass, or the anchor rows spend the next iterations undoing the difference. So the
    /// row is combined with the anchor rows such that it leaves the anchor velocity alone
    /// (it is made orthogonal to them in the mass metric). The row then sees the bodies'
    /// true inertia about the joint, and limits and drives converge in one pass however
    /// long the lever arms are.
    fn angular(&self, u: Vec3) -> (Vec3, Vec3, Vec3) {
        let Some(pin) = &self.pin else {
            return (Vec3::ZERO, -u, u);
        };
        // Coupling of this row to each anchor row, Q32.
        let mut coupling = [0i128; 3];
        for k in 0..3 {
            coupling[k] = i128::from(pin.turn_a[k].dot(u).0) + i128::from(pin.turn_b[k].dot(u).0);
        }
        let mut alpha = [Fixed::ZERO; 3];
        for (k, a) in alpha.iter_mut().enumerate() {
            let mut sum = 0i128;
            for (l, c) in coupling.iter().enumerate() {
                sum += i128::from(pin.inverse.m[k][l]) * *c;
            }
            *a = Fixed::from_bits(crate::math::shr_round(-sum, 48));
        }
        let lin = Vec3::new(alpha[0], alpha[1], alpha[2]);
        (lin, -u - self.pa.cross(lin), u + self.pb.cross(lin))
    }

    fn push(&mut self, mut row: Row, slot: u8) {
        row.slot = slot;
        row.c_start = row.c0;
        row.set_true_impulse_fine(
            self.joint
                .impulses
                .get(slot as usize)
                .copied()
                .unwrap_or(crate::math::Hi::ZERO),
        );
        self.out.push(row);
    }

    fn bodies(&self) -> ((u32, &'b SolverBody), (u32, &'b SolverBody)) {
        ((self.a.index, self.a.state), (self.b.index, self.b.state))
    }

    /// Jacobian of `u · (anchor_b - anchor_a)` for a direction fixed in body A. Exact for a
    /// joint that acts at anchor B, as every joint that uses it does (see
    /// [`Joint::lever_share`]).
    fn linear_jacobian(&self, u: Vec3) -> (Vec3, Vec3, Vec3) {
        (u, -self.pa.cross(u), self.pb.cross(u))
    }

    fn equality(&mut self, jac: (Vec3, Vec3, Vec3), c0: Fixed, slot: u8) {
        let (a, b) = self.bodies();
        let row = Row::equality(self.ctx, a, b, jac.0, jac.1, jac.2, c0);
        self.push(row, slot);
    }

    /// Keeps `value` inside `limit`, where `jac` is the Jacobian of `value`.
    fn limited(
        &mut self,
        jac: (Vec3, Vec3, Vec3),
        value: Fixed,
        limit: Limit,
        lower_slot: u8,
        upper_slot: u8,
    ) {
        let (a, b) = self.bodies();
        if limit.upper <= limit.lower {
            let row = Row::equality(self.ctx, a, b, jac.0, jac.1, jac.2, value - limit.lower);
            self.push(row, lower_slot);
            return;
        }
        let reach = self.reach(jac);
        if value - limit.lower < reach {
            let row = Row::limit(self.ctx, a, b, jac.0, jac.1, jac.2, value - limit.lower);
            self.push(row, lower_slot);
        }
        if limit.upper - value < reach {
            let row = Row::limit(self.ctx, a, b, -jac.0, -jac.1, -jac.2, limit.upper - value);
            self.push(row, upper_slot);
        }
    }

    /// How close to a limit (m or rad) the value with Jacobian `jac` must be for its limit
    /// row to be emitted this step: [`LIMIT_REACH`] plus how far the joint's relative motion
    /// along `jac` carries it in the step, so a joint turning fast cannot skip past a limit
    /// between two steps.
    fn reach(&self, jac: (Vec3, Vec3, Vec3)) -> Fixed {
        let (a, b) = (self.a.state, self.b.state);
        let speed = (jac.0.dot(b.v - a.v) + jac.1.dot(a.w) + jac.2.dot(b.w)).abs();
        LIMIT_REACH + speed * self.ctx.dt
    }

    fn spring(
        &mut self,
        jac: (Vec3, Vec3, Vec3),
        c0: Fixed,
        spring: Spring,
        max_force: Fixed,
        slot: u8,
    ) {
        let (a, b) = self.bodies();
        if let Some(row) = Row::spring(
            self.ctx,
            a,
            b,
            jac.0,
            jac.1,
            jac.2,
            c0,
            spring.stiffness,
            spring.damping,
            max_force,
        ) {
            self.push(row, slot);
        }
    }

    /// Holds the two anchors together: three rows along the world axes, each pushing both
    /// bodies at the joint's point (see [`Joint::lever_share`]), which the gap they close
    /// keeps within a few millimetres of either anchor.
    fn point(&mut self) {
        for (i, u) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
            let c0 = self.gap.dot(u);
            let (a, b) = self.bodies();
            let mut row = Row::equality(self.ctx, a, b, u, -self.pa.cross(u), self.pb.cross(u), c0);
            row.anchor = AnchorError::Point;
            self.push(row, SLOT_LIN + i as u8);
        }
        // The anchor rows' mass matrix, for `angular`.
        let axes = [Vec3::X, Vec3::Y, Vec3::Z];
        let (state_a, state_b) = (self.a.state, self.b.state);
        let lever_a = axes.map(|u| self.pa.cross(u));
        let lever_b = axes.map(|u| self.pb.cross(u));
        let turn_a = lever_a.map(|t| state_a.inv_inertia.mul_vec(t));
        let turn_b = lever_b.map(|t| state_b.inv_inertia.mul_vec(t));
        let masses = [
            state_a.inv_mass.x.add(state_b.inv_mass.x),
            state_a.inv_mass.y.add(state_b.inv_mass.y),
            state_a.inv_mass.z.add(state_b.inv_mass.z),
        ];
        let mut matrix = HiMat3::ZERO;
        for k in 0..3 {
            for l in 0..3 {
                let mut entry = turn_a[l].dot(lever_a[k]).add(turn_b[l].dot(lever_b[k]));
                if k == l {
                    entry = entry.add(masses[k]);
                }
                matrix.m[k][l] = entry.0;
            }
        }
        self.pin = Some(Pin {
            inverse: matrix.inverse(),
            turn_a,
            turn_b,
        });
    }

    /// Holds frame B's orientation on frame A's: three rows about the world axes.
    fn angular_lock(&mut self) {
        let error = rotation_between(self.fa, self.fb);
        for (i, u) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
            self.equality(self.angular(u), error.dot(u), SLOT_ANG + i as u8);
        }
    }

    /// One translation axis of frame A: locked, limited or free.
    fn linear_axis(&mut self, axis: usize, motion: AxisMotion, limit: Limit) {
        let u = self.axes_a[axis];
        let jac = self.linear_jacobian(u);
        let value = self.gap.dot(u);
        match motion {
            AxisMotion::Locked => self.equality(jac, value, SLOT_LIN + axis as u8),
            AxisMotion::Limited => self.limited(
                jac,
                value,
                limit,
                SLOT_LIN + axis as u8,
                SLOT_LIN_UPPER + axis as u8,
            ),
            AxisMotion::Free => {}
        }
    }

    /// Swing of frame B about frame A's Y (`which == 0`) or Z (`which == 1`), and twist about X,
    /// as angles in radians.
    fn swing_twist(&self) -> (Fixed, [Fixed; 2]) {
        let relative = (self.fa.conjugate() * self.fb).normalize();
        let (swing, twist) = relative.swing_twist(Vec3::X);
        let twist = if twist.w < Fixed::ZERO { -twist } else { twist };
        let twist_angle =
            renew_fixed::Angle::atan2(twist.x, twist.w).to_radians() * Fixed::from_int(2);
        let s = swing.to_scaled_axis();
        (twist_angle, [s.y, s.z])
    }

    fn swing_limit(&mut self, which: usize, limit: Limit) {
        let (_, swing) = self.swing_twist();
        let u = self.axes_a[which + 1];
        let slot = which as u8 + 1;
        self.limited(
            self.angular(u),
            swing[which],
            limit,
            SLOT_ANG + slot,
            SLOT_ANG_UPPER + slot,
        );
    }

    fn twist_limit(&mut self, limit: Limit) {
        let (twist, _) = self.swing_twist();
        let u = self.xb;
        self.limited(self.angular(u), twist, limit, SLOT_ANG, SLOT_ANG_UPPER);
    }

    /// The angular part of a hinge about frame A's X axis.
    fn hinge(
        &mut self,
        limit: Option<Limit>,
        motor: Option<Motor>,
        spring: Option<(Spring, Fixed)>,
    ) {
        let [xa, ya, za] = self.axes_a;
        // Keep B's axis on A's: the cross product is the misalignment, resolved on the two other axes.
        let off = xa.cross(self.xb);
        self.equality(self.angular(ya), off.dot(ya), SLOT_ANG + 1);
        self.equality(self.angular(za), off.dot(za), SLOT_ANG + 2);
        let yb = self.fb.rotate(Vec3::Y);
        let angle = renew_fixed::Angle::atan2(yb.dot(za), yb.dot(ya)).to_radians();
        let jac = self.angular(xa);
        if let Some((spring, rest)) = spring {
            // Springs act as plain equal-and-opposite torques (see `generic`).
            self.spring(
                (Vec3::ZERO, -xa, xa),
                angle - rest,
                spring,
                Fixed::ZERO,
                SLOT_DRIVE,
            );
        }
        if let Some(motor) = motor {
            let (a, b) = self.bodies();
            let row = Row::motor(
                self.ctx,
                a,
                b,
                jac.0,
                jac.1,
                jac.2,
                motor.target_velocity,
                motor.max_force,
            );
            self.push(row, SLOT_MOTOR);
        }
        if let Some(limit) = limit {
            self.limited(jac, angle, limit, SLOT_ANG, SLOT_ANG_UPPER);
        }
    }

    /// The free axis of a slider along frame A's X axis.
    fn slider(
        &mut self,
        limit: Option<Limit>,
        motor: Option<Motor>,
        spring: Option<(Spring, Fixed)>,
    ) {
        let u = self.axes_a[0];
        let jac = self.linear_jacobian(u);
        let offset = self.gap.dot(u);
        if let Some((spring, rest)) = spring {
            self.spring(jac, offset - rest, spring, Fixed::ZERO, SLOT_LIN_SPRING);
        }
        if let Some(motor) = motor {
            let (a, b) = self.bodies();
            let row = Row::motor(
                self.ctx,
                a,
                b,
                jac.0,
                jac.1,
                jac.2,
                motor.target_velocity,
                motor.max_force,
            );
            self.push(row, SLOT_MOTOR);
        }
        if let Some(limit) = limit {
            self.limited(jac, offset, limit, SLOT_LIN, SLOT_LIN_UPPER);
        }
    }

    /// Distance between the anchors: a rod, a rope, or a spring with a hard maximum.
    fn distance(&mut self, min: Fixed, max: Fixed, spring: Option<Spring>) {
        let (n, len) = crate::math::normalize(self.gap).unwrap_or((Vec3::Y, Fixed::ZERO));
        let jac = (n, -self.pa.cross(n), self.pb.cross(n));
        let (a, b) = self.bodies();
        let first = self.out.len();
        match spring {
            None if max <= min => self.equality(jac, len - max, SLOT_LIN),
            None => self.limited(jac, len, Limit::new(min, max), SLOT_LIN, SLOT_LIN_UPPER),
            Some(spring) => {
                self.spring(jac, len - min, spring, Fixed::ZERO, SLOT_LIN_SPRING);
                if max > min && max - len < self.reach(jac) {
                    let row = Row::limit(self.ctx, a, b, -jac.0, -jac.1, -jac.2, max - len);
                    self.push(row, SLOT_LIN_UPPER);
                }
            }
        }
        for row in &mut self.out[first..] {
            row.anchor = AnchorError::Radial;
        }
    }

    /// Per-axis lock / limit / free, plus the orientation drive.
    fn generic(&mut self, six: &SixDof, drive_scale: Fixed) {
        let pinned = six.linear == [AxisMotion::Locked; 3];
        if pinned {
            // The common case (ragdoll joints): the same rows a ball joint uses, whose error
            // follows the anchors exactly however fast the bodies turn.
            self.point();
        }
        for axis in 0..3 {
            if !pinned {
                self.linear_axis(axis, six.linear[axis], six.linear_limits[axis]);
            }
            if let Some(spring) = six.linear_spring {
                if six.linear[axis] != AxisMotion::Locked {
                    let u = self.axes_a[axis];
                    let jac = self.linear_jacobian(u);
                    self.spring(
                        jac,
                        self.gap.dot(u),
                        spring,
                        Fixed::ZERO,
                        SLOT_LIN_SPRING + axis as u8,
                    );
                }
            }
        }
        let all_locked = six.twist == AxisMotion::Locked
            && six.swing_y == AxisMotion::Locked
            && six.swing_z == AxisMotion::Locked;
        if all_locked {
            self.angular_lock();
        } else {
            let (twist, swing) = self.swing_twist();
            let xb = self.xb;
            let parts = [
                (six.twist, twist, six.twist_limit, xb, 0u8),
                (six.swing_y, swing[0], six.swing_limit[0], self.axes_a[1], 1),
                (six.swing_z, swing[1], six.swing_limit[1], self.axes_a[2], 2),
            ];
            for (motion, value, limit, u, slot) in parts {
                let jac = self.angular(u);
                match motion {
                    AxisMotion::Locked => self.equality(jac, value, SLOT_ANG + slot),
                    AxisMotion::Limited => {
                        self.limited(jac, value, limit, SLOT_ANG + slot, SLOT_ANG_UPPER + slot);
                    }
                    AxisMotion::Free => {}
                }
            }
        }
        if let Some(drive) = six.drive {
            if drive_scale > Fixed::ZERO {
                // Rotation that takes the target pose of frame B to its actual pose, in world axes;
                // its rate of change is the relative angular velocity, so the rows below are consistent.
                // The drive is a plain pair of equal and opposite torques, not solved about the
                // anchor like the rigid rows: a spring row must measure exactly the quantity it
                // stores energy in, or its implicit step loses the bound documented on `Row::spring`.
                let target = (self.fa * drive.target).normalize();
                let error = rotation_between(target, self.fb);
                let spring = Spring {
                    stiffness: drive.stiffness * drive_scale,
                    damping: drive.damping * drive_scale,
                };
                for (i, u) in [Vec3::X, Vec3::Y, Vec3::Z].into_iter().enumerate() {
                    self.spring(
                        (Vec3::ZERO, -u, u),
                        error.dot(u),
                        spring,
                        drive.max_force * drive_scale,
                        SLOT_DRIVE + i as u8,
                    );
                }
            }
        }
    }
}

#[test]
fn a_stale_impulse_counts_towards_breakage_but_is_not_warm_started() {
    let mut world = crate::World::default();
    let a = world.create_body(&crate::BodyDesc::dynamic());
    let b = world.create_body(&crate::BodyDesc::dynamic());
    let mut joint = Joint::new(&JointDesc::new(a, b, JointKind::Fixed));
    let mut row = Row::EMPTY;
    row.lin = Vec3::X;
    row.set_true_impulse(Fixed::ONE);
    assert!(!joint.finish(&[row], Fixed::ONE, Vec3::ZERO));
    assert_ne!(joint.impulses[0].0, 0);
    row.stale = true;
    joint.break_force = Fixed::HALF;
    assert!(joint.finish(&[row], Fixed::ONE, Vec3::ZERO));
    assert_eq!(joint.applied_force, Fixed::ONE);
    assert_eq!(joint.impulses[0].0, 0);
}
