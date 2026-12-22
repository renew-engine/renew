//! Joint behaviour driven through the solver interface: a static body in
//! slot 0, a one-kilogram dynamic body in slot 1, and the soft step run by
//! hand (integrate velocities, warm start, solve, integrate positions,
//! relax).

use renew_fixed::{Angle, Digest, Fine, Fixed, Vec2};

use super::*;
use crate::math::{Rot, Softness, V2, fine, radians_to_angle};
use crate::step_context::{BodyFrame, SolverBody, StepContext};

const SUBSTEPS: usize = 4;

fn fx(n: i32, d: i32) -> Fixed {
    Fixed::from_ratio(n, d)
}

fn int(n: i32) -> Fixed {
    Fixed::from_int(n)
}

fn context() -> StepContext {
    let h = fx(1, 240);
    StepContext {
        dt: fx(1, 60),
        inv_dt: int(60),
        h,
        inv_h: int(240),
        joint_softness: Softness::new(int(60), int(2), h),
        contact_softness: Softness::new(int(30), int(10), h),
        static_softness: Softness::new(int(30), int(10), h),
        max_bias_velocity: fine(int(3)),
        warm_starting: true,
    }
}

fn frame(slot: usize, center: Vec2, inv_mass: Fixed, inv_inertia: Fixed) -> BodyFrame {
    BodyFrame {
        slot,
        center: V2::from_vec2(center),
        rot: Rot::IDENTITY,
        angle: Angle::ZERO,
        origin: center,
        local_center: Vec2::ZERO,
        inv_mass: fine(inv_mass),
        inv_inertia: fine(inv_inertia),
    }
}

/// A static body A at the origin and a 1 kg body B (a unit box: inverse
/// inertia 6) at `b_at`, joined by `desc`'s kind and anchors.
struct Rig {
    joint: Joint,
    frames: [BodyFrame; 2],
    bodies: Vec<SolverBody>,
    ctx: StepContext,
    gravity: V2,
}

impl Rig {
    fn new(kind: JointKind, anchor_a: Vec2, b_at: Vec2, anchor_b: Vec2) -> Self {
        Self::with_inertia(kind, anchor_a, b_at, anchor_b, int(6))
    }

    fn with_inertia(
        kind: JointKind,
        anchor_a: Vec2,
        b_at: Vec2,
        anchor_b: Vec2,
        inv_inertia: Fixed,
    ) -> Self {
        let desc = JointDesc::new(
            BodyHandle::from_parts(0, 0),
            BodyHandle::from_parts(1, 0),
            kind,
        )
        .with_anchors(anchor_a, anchor_b);
        let mut b = SolverBody::STATIC;
        b.inv_mass = fine(Fixed::ONE);
        b.inv_inertia = fine(inv_inertia);
        Self {
            joint: Joint::new(&desc).unwrap(),
            frames: [
                frame(0, Vec2::ZERO, Fixed::ZERO, Fixed::ZERO),
                frame(1, b_at, Fixed::ONE, inv_inertia),
            ],
            bodies: vec![SolverBody::STATIC, b],
            ctx: context(),
            gravity: V2::ZERO,
        }
    }

    fn with_gravity(mut self) -> Self {
        self.gravity = V2::from_vec2(Vec2::from_ints(0, -10));
        self
    }

    fn step(&mut self) {
        let [fa, fb] = self.frames;
        self.joint.prepare(&fa, &fb, &self.ctx);
        let h = fine(self.ctx.h);
        for _ in 0..SUBSTEPS {
            self.bodies[1].v += self.gravity * h;
            self.joint.warm_start(&mut self.bodies);
            self.joint.solve(&mut self.bodies, &self.ctx, true);
            let b = &mut self.bodies[1];
            b.dp += b.v * h;
            b.da += b.w * h;
            b.dq = Rot::from_angle(radians_to_angle(b.da));
            self.joint.solve(&mut self.bodies, &self.ctx, false);
        }
        let b = &mut self.bodies[1];
        let f = &mut self.frames[1];
        f.center += b.dp;
        f.angle = f.angle + radians_to_angle(b.da);
        f.rot = Rot::from_angle(f.angle);
        f.origin = f.center.to_vec2();
        b.dp = V2::ZERO;
        b.da = Fine::ZERO;
        b.dq = Rot::IDENTITY;
    }

    fn run(&mut self, steps: usize, mut check: impl FnMut(&Self)) {
        for _ in 0..steps {
            self.step();
            check(self);
        }
    }

    fn center(&self) -> Vec2 {
        self.frames[1].center.to_vec2()
    }

    /// The distance between the two anchors in the world, m.
    fn gap(&self) -> Fixed {
        let [a, b] = &self.frames;
        let pa = a.center + a.anchor(self.joint.local_anchor_a);
        let pb = b.center + b.anchor(self.joint.local_anchor_b);
        (pb - pa).length().to_fixed()
    }

    fn angle(&self) -> Fixed {
        self.joint.measure_angle(&self.frames[0], &self.frames[1])
    }

    fn translation(&self) -> Fixed {
        self.joint
            .measure_translation(&self.frames[0], &self.frames[1])
    }

    fn spin(&self) -> Fixed {
        self.bodies[1].w.to_fixed()
    }
}

fn near(value: Fixed, expected: Fixed, tolerance: Fixed) -> bool {
    (value - expected).abs() <= tolerance
}

#[test]
fn revolute_pendulum_keeps_its_pivot() {
    let mut rig = Rig::new(
        JointKind::revolute(),
        Vec2::ZERO,
        Vec2::from_ints(1, 0),
        Vec2::from_ints(-1, 0),
    )
    .with_gravity();
    let mut lowest = Fixed::ZERO;
    rig.run(120, |r| {
        assert!(r.gap() < fx(1, 200), "pivot opened to {:?}", r.gap());
        lowest = lowest.min(r.center().y);
    });
    assert!(lowest < fx(-9, 10), "never swung down: {lowest:?}");
}

#[test]
fn hanging_load_reports_its_weight() {
    let mut rig = Rig::new(
        JointKind::revolute(),
        Vec2::ZERO,
        Vec2::from_ints(0, -1),
        Vec2::from_ints(0, 1),
    )
    .with_gravity();
    rig.run(60, |_| {});
    let force = rig.joint.constraint_force();
    assert!(near(force.y, int(10), fx(1, 20)), "{force:?}");
    assert!(near(force.x, Fixed::ZERO, fx(1, 20)), "{force:?}");
}

#[test]
fn revolute_limit_holds_and_motor_reaches_speed() {
    let limited = JointKind::revolute().with_limit(Some(Limit::symmetric(fx(1, 2))));
    let mut rig = Rig::new(
        limited,
        Vec2::ZERO,
        Vec2::from_ints(1, 0),
        Vec2::from_ints(-1, 0),
    )
    .with_gravity();
    rig.run(120, |r| {
        assert!(r.angle() >= fx(-52, 100), "limit passed: {:?}", r.angle());
    });
    assert!(near(rig.angle(), fx(-1, 2), fx(1, 50)), "{:?}", rig.angle());

    let driven = JointKind::revolute().with_motor(Some(Motor::new(int(2), int(100))));
    let mut rig = Rig::new(driven, Vec2::ZERO, Vec2::ZERO, Vec2::ZERO);
    rig.run(30, |_| {});
    assert!(near(rig.spin(), int(2), fx(1, 1000)), "{:?}", rig.spin());

    // A weak motor accelerates at torque / inertia: 0.1 N·m on 1/6 kg·m²
    // reaches 0.6 rad/s in one second.
    let weak = JointKind::revolute().with_motor(Some(Motor::new(int(10), fx(1, 10))));
    let mut rig = Rig::new(weak, Vec2::ZERO, Vec2::ZERO, Vec2::ZERO);
    rig.run(60, |_| {});
    assert!(near(rig.spin(), fx(6, 10), fx(1, 100)), "{:?}", rig.spin());
    assert!(near(rig.joint.motor_force(), fx(1, 10), fx(1, 1000)));
}

#[test]
fn revolute_spring_settles_on_its_target() {
    let kind = JointKind::Revolute {
        limit: None,
        motor: None,
        spring: Some(Spring::new(int(2), Fixed::ONE)),
        target_angle: fx(1, 2),
    };
    let mut rig = Rig::new(kind, Vec2::ZERO, Vec2::ZERO, Vec2::ZERO);
    rig.run(180, |_| {});
    assert!(near(rig.angle(), fx(1, 2), fx(1, 100)), "{:?}", rig.angle());
}

#[test]
fn prismatic_slides_on_its_axis_and_stops_at_its_limit() {
    let kind =
        JointKind::prismatic(Vec2::from_ints(1, 1)).with_limit(Some(Limit::new(int(-1), int(1))));
    let mut rig = Rig::new(kind, Vec2::ZERO, Vec2::ZERO, Vec2::ZERO).with_gravity();
    rig.run(120, |r| {
        let c = r.center();
        assert!(near(c.x, c.y, fx(1, 200)), "left the axis: {c:?}");
        assert!(r.angle().abs() < fx(1, 200), "turned: {:?}", r.angle());
        assert!(
            r.translation() >= fx(-101, 100),
            "limit passed: {:?}",
            r.translation()
        );
    });
    assert!(
        near(rig.translation(), int(-1), fx(1, 100)),
        "{:?}",
        rig.translation()
    );
}

#[test]
fn prismatic_motor_and_spring() {
    let driven =
        JointKind::prismatic(Vec2::from_ints(1, 0)).with_motor(Some(Motor::new(int(3), int(1000))));
    let mut rig = Rig::new(driven, Vec2::ZERO, Vec2::ZERO, Vec2::ZERO).with_gravity();
    rig.run(30, |_| {});
    assert!(near(rig.bodies[1].v.x.to_fixed(), int(3), fx(1, 1000)));
    assert!(near(rig.center().y, Fixed::ZERO, fx(1, 200)));

    let sprung = JointKind::Prismatic {
        axis: Vec2::from_ints(0, 1),
        limit: None,
        motor: None,
        spring: Some(Spring::new(int(2), Fixed::ONE)),
        target_translation: Fixed::ZERO,
    };
    // Gravity against a 2 Hz spring on 1 kg sags g / ω² ≈ 0.0633 m.
    let mut rig = Rig::new(sprung, Vec2::ZERO, Vec2::ZERO, Vec2::ZERO).with_gravity();
    rig.run(180, |_| {});
    assert!(
        near(rig.translation(), fx(-633, 10_000), fx(3, 1000)),
        "{:?}",
        rig.translation()
    );
}

#[test]
fn rope_is_slack_then_taut() {
    let mut rig = Rig::new(
        JointKind::rope(int(2)),
        Vec2::ZERO,
        Vec2::from_ints(0, -1),
        Vec2::ZERO,
    )
    .with_gravity();
    rig.step();
    // Slack: the first step is free fall.
    assert!(near(rig.bodies[1].v.y.to_fixed(), fx(-1, 6), fx(1, 1000)));
    let mut longest = Fixed::ZERO;
    rig.run(120, |r| longest = longest.max(r.gap()));
    assert!(longest <= int(2) + fx(1, 100), "stretched to {longest:?}");
    assert!(near(rig.gap(), int(2), fx(1, 100)), "{:?}", rig.gap());
}

#[test]
fn distance_rod_and_spring() {
    let mut rig = Rig::new(
        JointKind::distance(int(2)),
        Vec2::ZERO,
        Vec2::from_ints(2, 0),
        Vec2::ZERO,
    )
    .with_gravity();
    rig.run(120, |r| {
        assert!(near(r.gap(), int(2), fx(1, 100)), "{:?}", r.gap());
    });

    // An undamped 1 Hz spring released 0.5 m short swings to about 0.5 m
    // long and back.
    let sprung = JointKind::Distance {
        length: int(2),
        min_length: Fixed::ZERO,
        max_length: int(10),
        spring: Some(Spring::new(Fixed::ONE, Fixed::ZERO)),
        motor: None,
    };
    let mut rig = Rig::new(sprung, Vec2::ZERO, Vec2::X * fx(3, 2), Vec2::ZERO);
    let (mut shortest, mut longest) = (int(10), Fixed::ZERO);
    rig.run(120, |r| {
        shortest = shortest.min(r.gap());
        longest = longest.max(r.gap());
    });
    assert!(longest > fx(23, 10) && longest < fx(26, 10), "{longest:?}");
    assert!(shortest < fx(16, 10), "{shortest:?}");
}

#[test]
fn weld_holds_a_cantilever() {
    let mut rig = Rig::new(
        JointKind::weld(),
        Vec2::from_ints(1, 0),
        Vec2::from_ints(1, 0),
        Vec2::ZERO,
    )
    .with_gravity();
    rig.run(120, |r| {
        assert!(r.gap() < fx(1, 100), "{:?}", r.gap());
        assert!(r.angle().abs() < fx(1, 100), "{:?}", r.angle());
    });
}

#[test]
fn wheel_sags_on_its_spring_and_spins() {
    let kind = JointKind::Wheel {
        axis: Vec2::from_ints(0, 1),
        spring: Some(Spring::new(int(2), Fixed::ONE)),
        limit: None,
        motor: Some(Motor::new(int(5), int(100))),
    };
    let mut rig = Rig::new(kind, Vec2::ZERO, Vec2::ZERO, Vec2::ZERO).with_gravity();
    rig.run(180, |r| {
        assert!(r.center().x.abs() < fx(1, 200), "{:?}", r.center());
    });
    assert!(
        near(rig.translation(), fx(-633, 10_000), fx(3, 1000)),
        "{:?}",
        rig.translation()
    );
    assert!(near(rig.spin(), int(5), fx(1, 1000)), "{:?}", rig.spin());
}

#[test]
fn motor_joint_and_target_joint_reach_their_goals() {
    let kind = JointKind::Motor {
        linear_offset: Vec2::from_ints(1, 0),
        angular_offset: fx(1, 2),
        max_force: int(100),
        max_torque: int(100),
        correction_factor: fx(3, 10),
    };
    let mut rig = Rig::new(kind, Vec2::ZERO, Vec2::ZERO, Vec2::ZERO);
    rig.run(240, |_| {});
    let c = rig.center();
    assert!(
        near(c.x, Fixed::ONE, fx(1, 100)) && c.y.abs() < fx(1, 100),
        "{c:?}"
    );
    assert!(near(rig.angle(), fx(1, 2), fx(1, 100)), "{:?}", rig.angle());

    let goal = Vec2::from_ints(2, 1);
    let kind = JointKind::target(goal, Spring::new(int(5), Fixed::ONE), int(1000));
    let mut rig = Rig::new(kind, Vec2::ZERO, Vec2::ZERO, Vec2::ZERO);
    rig.run(120, |_| {});
    assert!(
        (rig.center() - goal).length() < fx(1, 100),
        "{:?}",
        rig.center()
    );

    // A small force cap: 1 N moves 1 kg at most 0.5 m in one second.
    let kind = JointKind::target(goal, Spring::new(int(5), Fixed::ONE), Fixed::ONE);
    let mut rig = Rig::new(kind, Vec2::ZERO, Vec2::ZERO, Vec2::ZERO);
    rig.run(60, |_| {});
    assert!(rig.center().length() <= fx(51, 100), "{:?}", rig.center());
}

#[test]
fn bodies_that_cannot_turn_do_not_break_the_solver() {
    // Fixed rotation: no inverse inertia. The angular rows have no mass and
    // the prismatic block must not divide by zero.
    let kind = JointKind::revolute()
        .with_motor(Some(Motor::new(int(2), int(10))))
        .with_limit(Some(Limit::symmetric(Fixed::ONE)));
    let mut rig = Rig::with_inertia(
        kind,
        Vec2::ZERO,
        Vec2::from_ints(1, 0),
        Vec2::from_ints(-1, 0),
        Fixed::ZERO,
    )
    .with_gravity();
    rig.run(60, |r| assert!(r.gap() < fx(1, 100), "{:?}", r.gap()));
    assert_eq!(rig.spin(), Fixed::ZERO);

    let kind = JointKind::prismatic(Vec2::from_ints(1, 0));
    let mut rig =
        Rig::with_inertia(kind, Vec2::ZERO, Vec2::ZERO, Vec2::ZERO, Fixed::ZERO).with_gravity();
    rig.run(60, |r| {
        assert!(r.center().y.abs() < fx(1, 200), "{:?}", r.center());
    });

    // Both ends in the same slot: nothing to solve, nothing touched.
    let mut rig = Rig::new(JointKind::weld(), Vec2::ZERO, Vec2::ZERO, Vec2::ZERO);
    rig.frames[1].slot = 0;
    rig.step();
    assert_eq!(rig.bodies[0], SolverBody::STATIC);
}

#[test]
fn creation_checks_its_parameters() {
    let a = BodyHandle::from_parts(0, 0);
    let b = BodyHandle::from_parts(1, 0);
    let make = |kind| Joint::new(&JointDesc::new(a, b, kind)).map(|j| j.kind);
    let invalid = Err(Rigid2dError::InvalidJoint);

    assert_eq!(
        Joint::new(&JointDesc::new(a, a, JointKind::weld())).map(|_| ()),
        Err(Rigid2dError::SameBody)
    );
    assert_eq!(make(JointKind::distance(int(-1))), invalid);
    assert_eq!(make(JointKind::rope(int(-1))), invalid);
    assert_eq!(make(JointKind::prismatic(Vec2::ZERO)), invalid);
    assert_eq!(make(JointKind::wheel(Vec2::ZERO)), invalid);
    assert_eq!(
        make(JointKind::revolute().with_limit(Some(Limit::new(Fixed::ONE, Fixed::ZERO)))),
        invalid
    );
    assert_eq!(
        make(JointKind::revolute().with_spring(Some(Spring::new(int(-1), Fixed::ZERO)))),
        invalid
    );
    assert_eq!(
        make(JointKind::revolute().with_motor(Some(Motor::new(Fixed::ONE, int(-1))))),
        invalid
    );
    let desc = JointDesc::new(a, b, JointKind::weld()).with_break(int(-1), Fixed::ZERO);
    assert_eq!(
        Joint::new(&desc).map(|_| ()),
        Err(Rigid2dError::InvalidJoint)
    );

    // Axes are normalised.
    let Ok(JointKind::Prismatic { axis, .. }) = make(JointKind::prismatic(Vec2::from_ints(0, 3)))
    else {
        panic!("a prismatic joint on +Y is valid");
    };
    assert!(near(axis.y, Fixed::ONE, fx(1, 10_000)) && axis.x == Fixed::ZERO);
}

#[test]
fn same_inputs_give_the_same_digest() {
    let run = || {
        let kind = JointKind::revolute()
            .with_limit(Some(Limit::symmetric(fx(1, 3))))
            .with_spring(Some(Spring::new(int(3), fx(1, 2))));
        let mut rig = Rig::new(
            kind,
            Vec2::ZERO,
            Vec2::from_ints(1, 0),
            Vec2::from_ints(-1, 0),
        )
        .with_gravity();
        rig.run(90, |_| {});
        let mut d = Digest::new();
        rig.joint.digest(&mut d);
        (d.finish(), rig.frames[1].center)
    };
    assert_eq!(run(), run());

    // The digest sees the accumulated impulses.
    let mut rig = Rig::new(JointKind::weld(), Vec2::ZERO, Vec2::ZERO, Vec2::ZERO).with_gravity();
    let before = {
        let mut d = Digest::new();
        rig.joint.digest(&mut d);
        d.finish()
    };
    rig.step();
    let mut d = Digest::new();
    rig.joint.digest(&mut d);
    assert_ne!(before, d.finish());
}
