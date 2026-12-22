//! One step of the world: new pairs, the narrowphase, the soft-step solve,
//! continuous collision, joint breaking, sleep and sensors.

use renew_fixed::{Aabb2, Fine, Fixed, Vec2};

use crate::body::{Body, BodyKind};
use crate::cast::{Sweep, ToiInput, ToiState, time_of_impact};
use crate::distance::{DistanceInput, SimplexCache, shape_distance};
use crate::events::{
    ContactBeginEvent, ContactEndEvent, ContactHitEvent, ContactHooks, JointBreakEvent, NoHooks,
    PreSolveContact, SensorEvent,
};
use crate::geometry::{Geometry, ShapeProxy};
use crate::handle::JointHandle;
use crate::manifold::{Tolerance, collide};
use crate::math::{FZERO, Rot, Softness, V2, fine, radians_to_angle, tau};
use crate::shape::TreeKind;
use crate::solver::ContactConstraint;
use crate::step_context::{BodyFrame, SolverBody, StepContext};
use crate::world::{Integration, World};

fn overlaps(a: &Aabb2, b: &Aabb2) -> bool {
    !(a.max.x < b.min.x || b.max.x < a.min.x || a.max.y < b.min.y || b.max.y < a.min.y)
}

/// A body's pose and mass for preparing joints.
pub(crate) fn body_frame(body: &Body) -> BodyFrame {
    BodyFrame {
        slot: body.slot,
        center: body.center,
        rot: Rot::from_angle(body.angle),
        angle: body.angle,
        origin: body.origin,
        local_center: body.local_center,
        inv_mass: body.inv_mass,
        inv_inertia: body.inv_inertia,
    }
}

/// The centroid of a shape in its body's frame.
pub(crate) fn shape_centroid(g: &Geometry) -> Vec2 {
    match g {
        Geometry::Circle(c) => c.center,
        Geometry::Capsule(c) => (c.center1 + c.center2) * Fixed::HALF,
        Geometry::Segment(s) => (s.point1 + s.point2) * Fixed::HALF,
        Geometry::ChainSegment(s) => (s.segment.point1 + s.segment.point2) * Fixed::HALF,
        Geometry::Polygon(p) => p.centroid,
    }
}

fn moving(body: &Body) -> bool {
    body.v != V2::ZERO || body.w != FZERO
}

impl World {
    /// Advances the world by `dt` seconds (one fixed tick).
    pub fn step(&mut self, dt: Fixed) {
        self.step_with_hooks(dt, &mut NoHooks);
    }

    /// Advances the world by `dt` seconds, calling `hooks` for new pairs and
    /// for contacts whose shapes asked for pre-solve.
    pub fn step_with_hooks(&mut self, dt: Fixed, hooks: &mut dyn ContactHooks) {
        self.events.clear();
        self.counters.continuous_hits = 0;
        self.counters.islands = 0;
        if dt <= Fixed::ZERO {
            return;
        }
        let config = self.config.sanitized();
        self.update_pairs(hooks);
        self.update_contacts(hooks, &config, dt);
        self.solve(dt, &config);
        self.break_joints();
        self.update_sleep(dt, &config);
        self.update_sensors();
        self.events.sort();
        self.tick += 1;
    }

    fn pair_allowed(&self, x: u32, y: u32) -> bool {
        let (Some(a), Some(b)) = (self.shapes.at(x), self.shapes.at(y)) else {
            return false;
        };
        if a.body == b.body || a.sensor || b.sensor || !a.filter.should_collide(b.filter) {
            return false;
        }
        let (Some(ba), Some(bb)) = (
            self.bodies.at(a.body.index()),
            self.bodies.at(b.body.index()),
        ) else {
            return false;
        };
        if ba.kind != BodyKind::Dynamic && bb.kind != BodyKind::Dynamic {
            return false;
        }
        if crate::manifold::pair_order(&a.geometry, &b.geometry).is_none() {
            return false;
        }
        !self.joint_blocks(a.body.index(), b.body.index())
    }

    /// Finds new overlapping pairs among moved proxies and creates their
    /// contacts, in ascending pair order.
    fn update_pairs(&mut self, hooks: &mut dyn ContactHooks) {
        let mut moved = core::mem::take(&mut self.move_buffer);
        moved.sort_unstable();
        moved.dedup();
        let mut pairs = core::mem::take(&mut self.pairs);
        pairs.clear();
        for &si in &moved {
            let Some(shape) = self.shapes.at(si) else {
                continue;
            };
            if shape.sensor {
                continue;
            }
            let Some(body) = self.bodies.at(shape.body.index()) else {
                continue;
            };
            let fat = shape.fat_aabb;
            let mask = shape.filter.candidate_mask();
            let trees: &[TreeKind] = if body.kind == BodyKind::Dynamic {
                &[TreeKind::Static, TreeKind::Kinematic, TreeKind::Dynamic]
            } else {
                &[TreeKind::Dynamic]
            };
            for t in trees {
                self.trees[*t as usize].query(&fat, mask, |_, other| {
                    if other != si {
                        pairs.push((si.min(other), si.max(other)));
                    }
                    true
                });
            }
        }
        pairs.sort_unstable();
        pairs.dedup();
        for &(x, y) in &pairs {
            if self.pair_allowed(x, y) && !self.contact_exists(x, y) {
                let (hx, hy) = (self.shape_handle(x), self.shape_handle(y));
                if hooks.should_collide(hx, hy) {
                    self.create_contact(x, y);
                }
            }
        }
        self.pairs = pairs;
        moved.clear();
        self.move_buffer = moved;
    }

    /// The narrowphase: recomputes every active contact's manifold, matches
    /// feature ids for warm starting, applies one-way and pre-solve rules,
    /// and reports touch changes.
    fn update_contacts(
        &mut self,
        hooks: &mut dyn ContactHooks,
        config: &crate::WorldConfig,
        dt: Fixed,
    ) {
        let tol = Tolerance {
            linear_slop: config.linear_slop,
            speculative: config.speculative_distance,
        };
        let cos45 = Fixed::from_ratio(7071, 10000);
        let mut to_destroy = core::mem::take(&mut self.scratch);
        let mut to_wake = core::mem::take(&mut self.scratch2);
        to_destroy.clear();
        to_wake.clear();
        let shapes = &self.shapes;
        let bodies = &self.bodies;
        let events = &mut self.events;
        for (ci, c) in self.contacts.iter_mut() {
            let (Some(sa), Some(sb)) = (shapes.at(c.shape_a.index()), shapes.at(c.shape_b.index()))
            else {
                to_destroy.push(ci);
                continue;
            };
            let (Some(ba), Some(bb)) = (bodies.at(c.body_a.index()), bodies.at(c.body_b.index()))
            else {
                to_destroy.push(ci);
                continue;
            };
            let active_a = ba.awake && ba.kind != BodyKind::Static;
            let active_b = bb.awake && bb.kind != BodyKind::Static;
            if !active_a && !active_b {
                continue;
            }
            if !overlaps(&sa.fat_aabb, &sb.fat_aabb) {
                to_destroy.push(ci);
                continue;
            }
            let was_touching = c.touching;
            let xa = ba.xf();
            let xb = bb.xf();
            let mut m = collide(&sa.geometry, &xa, &sb.geometry, &xb, &tol, &mut c.cache);
            let offset_a = ba.rot.rotate(ba.local_center);
            let offset_b = bb.rot.rotate(bb.local_center);
            for p in &mut m.points[..m.count] {
                p.anchor_a -= offset_a;
                p.anchor_b -= offset_b;
                for old in c.manifold.points() {
                    if old.id == p.id {
                        p.normal_impulse = old.normal_impulse;
                        p.tangent_impulse = old.tangent_impulse;
                        p.persisted = true;
                        break;
                    }
                }
            }
            if m.count > 0 {
                m.rolling_impulse = c.manifold.rolling_impulse;
            }
            if c.one_way != 0 {
                if m.count == 0 {
                    c.one_way_pass = false;
                } else {
                    let platform_is_a = c.one_way == 1;
                    let (platform, other) = if platform_is_a { (ba, bb) } else { (bb, ba) };
                    let up = platform.rot.rotate(Vec2::Y);
                    let n = if platform_is_a { m.normal } else { -m.normal };
                    let aligned = n.dot(up) >= cos45;
                    let mut min_sep = Fixed::MAX;
                    for p in m.points() {
                        min_sep = min_sep.min(p.separation);
                    }
                    if c.manifold.count == 0 {
                        let point = m.points[0].point;
                        let rel =
                            other.velocity_at_point(point) - platform.velocity_at_point(point);
                        let closing = (-rel.dot(up)).max(Fixed::ZERO);
                        let tolerance = config.linear_slop * Fixed::from_int(4) + closing * dt;
                        c.one_way_pass = !(aligned && min_sep >= -tolerance);
                    } else if c.one_way_pass && aligned && min_sep >= -config.linear_slop {
                        c.one_way_pass = false;
                    }
                }
            }
            let mut touching = m.count > 0 && !c.one_way_pass;
            let mut enabled = true;
            if touching && c.pre_solve {
                let ctx = PreSolveContact {
                    shape_a: c.shape_a,
                    shape_b: c.shape_b,
                    body_a: c.body_a,
                    body_b: c.body_b,
                    normal: m.normal,
                    points: m.points,
                    point_count: m.count,
                    velocity_a: ba.linear_velocity(),
                    velocity_b: bb.linear_velocity(),
                };
                enabled = hooks.pre_solve(&ctx);
                touching = enabled;
            }
            c.manifold = m;
            c.touching = touching;
            c.enabled = enabled;
            if touching && !was_touching && c.touch_events {
                events.begin.push(ContactBeginEvent {
                    shape_a: c.shape_a,
                    shape_b: c.shape_b,
                    body_a: c.body_a,
                    body_b: c.body_b,
                    point: c.manifold.points[0].point,
                    normal: c.manifold.normal,
                });
            }
            if !touching && was_touching && c.touch_events {
                events.end.push(ContactEndEvent {
                    shape_a: c.shape_a,
                    shape_b: c.shape_b,
                    body_a: c.body_a,
                    body_b: c.body_b,
                });
            }
            if !touching && was_touching {
                // Support taken away from under a sleeping body.
                if !ba.awake && ba.kind == BodyKind::Dynamic {
                    to_wake.push(c.body_a.index());
                }
                if !bb.awake && bb.kind == BodyKind::Dynamic {
                    to_wake.push(c.body_b.index());
                }
            }
            if touching {
                // A sleeping body touched by something moving wakes.
                let pushes = |s: &Body| {
                    s.awake
                        && (s.kind == BodyKind::Dynamic
                            || (s.kind == BodyKind::Kinematic && moving(s)))
                };
                if bb.kind == BodyKind::Dynamic && !bb.awake && pushes(ba) {
                    to_wake.push(c.body_b.index());
                }
                if ba.kind == BodyKind::Dynamic && !ba.awake && pushes(bb) {
                    to_wake.push(c.body_a.index());
                }
            }
        }
        for &ci in &to_destroy {
            // A touching pair that came apart wakes a sleeper it held up.
            self.destroy_contact(ci, false, true);
        }
        for &bi in &to_wake {
            self.wake_island(bi);
        }
        to_destroy.clear();
        to_wake.clear();
        self.scratch = to_destroy;
        self.scratch2 = to_wake;
    }

    /// The soft step over every awake body, contact and joint.
    fn solve(&mut self, dt: Fixed, config: &crate::WorldConfig) {
        let substeps = config.substeps;
        let h = (dt / Fixed::from_int(substeps as i32)).max(Fixed::EPSILON);
        let inv_h = Fixed::ONE.div_or_zero(h);
        let contact_hertz = config.contact_hertz.min(inv_h / Fixed::from_int(4));
        let ctx = StepContext {
            dt,
            inv_dt: Fixed::ONE.div_or_zero(dt),
            h,
            inv_h,
            joint_softness: Softness::new(config.joint_hertz, config.joint_damping_ratio, h),
            contact_softness: Softness::new(contact_hertz, config.contact_damping_ratio, h),
            static_softness: Softness::new(
                contact_hertz * Fixed::TWO,
                config.contact_damping_ratio,
                h,
            ),
            max_bias_velocity: fine(config.contact_push_speed),
            warm_starting: config.warm_starting,
        };
        let gravity = V2::from_vec2(config.gravity);
        let hf = fine(h);

        // Gather the awake bodies.
        let mut solver_bodies = core::mem::take(&mut self.solver_bodies);
        let mut slot_bodies = core::mem::take(&mut self.slot_bodies);
        let mut integration = core::mem::take(&mut self.integration);
        solver_bodies.clear();
        slot_bodies.clear();
        integration.clear();
        solver_bodies.push(SolverBody::STATIC);
        slot_bodies.push(u32::MAX);
        integration.push(Integration::default());
        for (bi, body) in self.bodies.iter_mut() {
            if body.kind == BodyKind::Static || !body.awake {
                body.slot = 0;
                continue;
            }
            body.slot = solver_bodies.len();
            solver_bodies.push(SolverBody {
                v: body.v,
                w: body.w,
                dp: V2::ZERO,
                da: FZERO,
                dq: Rot::IDENTITY,
                inv_mass: body.inv_mass,
                inv_inertia: body.inv_inertia,
            });
            slot_bodies.push(bi);
            let dynamic = body.kind == BodyKind::Dynamic;
            integration.push(if dynamic {
                Integration {
                    accel: gravity.scale(fine(body.gravity_scale))
                        + body.force.scale(body.inv_mass),
                    alpha: body.inv_inertia * body.torque,
                    linear_damping: crate::math::finv(Fine::ONE + hf * fine(body.linear_damping)),
                    angular_damping: crate::math::finv(Fine::ONE + hf * fine(body.angular_damping)),
                    dynamic: true,
                }
            } else {
                Integration::default()
            });
        }
        self.counters.awake_bodies = solver_bodies.len() - 1;

        // Contacts.
        let mut constraints = core::mem::take(&mut self.constraints);
        constraints.clear();
        for (ci, _, c) in self.contacts.iter() {
            if !c.touching || !c.enabled {
                continue;
            }
            let sa = self.bodies.at(c.body_a.index()).map_or(0, |b| b.slot);
            let sb = self.bodies.at(c.body_b.index()).map_or(0, |b| b.slot);
            if sa == sb {
                continue;
            }
            constraints.push(ContactConstraint::prepare(
                ci,
                &c.manifold,
                &c.surface,
                sa,
                sb,
                &solver_bodies,
                &ctx,
            ));
        }
        self.counters.solved_contacts = constraints.len();

        // Joints.
        let mut joint_order = core::mem::take(&mut self.joint_order);
        joint_order.clear();
        {
            let bodies = &self.bodies;
            for (ji, j) in self.joints.iter_mut() {
                let (a, b) = j.bodies();
                let (Some(ba), Some(bb)) = (bodies.at(a.index()), bodies.at(b.index())) else {
                    continue;
                };
                if ba.slot == bb.slot {
                    continue;
                }
                j.prepare(&body_frame(ba), &body_frame(bb), &ctx);
                joint_order.push(ji);
            }
        }

        // Substeps.
        let max_v = fine(config.max_linear_speed);
        let max_w = (tau() * Fine::from_ratio(1, 8)) * fine(inv_h);
        for _ in 0..substeps {
            for k in 1..solver_bodies.len() {
                let it = integration[k];
                if !it.dynamic {
                    continue;
                }
                let sb = &mut solver_bodies[k];
                let mut v = sb.v.scale(it.linear_damping) + it.accel.scale(hf);
                let mut w = sb.w * it.angular_damping + it.alpha * hf;
                if v.longer_than(max_v) {
                    v = v.scale(crate::math::fdiv(max_v, v.length()));
                }
                w = crate::math::fclamp(w, -max_w, max_w);
                sb.v = v;
                sb.w = w;
            }
            for &ji in &joint_order {
                if let Some(j) = self.joints.at_mut(ji) {
                    j.warm_start(&mut solver_bodies);
                }
            }
            for c in &constraints {
                c.warm_start(&mut solver_bodies);
            }
            for &ji in &joint_order {
                if let Some(j) = self.joints.at_mut(ji) {
                    j.solve(&mut solver_bodies, &ctx, true);
                }
            }
            for c in &mut constraints {
                c.solve(&mut solver_bodies, &ctx, true);
            }
            for sb in &mut solver_bodies[1..] {
                sb.dp += sb.v.scale(hf);
                if sb.w != FZERO {
                    sb.da += sb.w * hf;
                    sb.dq = Rot::from_angle(radians_to_angle(sb.da));
                }
            }
            for &ji in &joint_order {
                if let Some(j) = self.joints.at_mut(ji) {
                    j.solve(&mut solver_bodies, &ctx, false);
                }
            }
            for c in &mut constraints {
                c.solve(&mut solver_bodies, &ctx, false);
            }
            // The caps bound constrained motion too: a motor or a stiff
            // joint must not spin a body past what a substep can resolve.
            for k in 1..solver_bodies.len() {
                if !integration[k].dynamic {
                    continue;
                }
                let sb = &mut solver_bodies[k];
                if sb.v.longer_than(max_v) {
                    sb.v = sb.v.scale(crate::math::fdiv(max_v, sb.v.length()));
                }
                sb.w = crate::math::fclamp(sb.w, -max_w, max_w);
            }
        }
        let threshold = fine(config.restitution_threshold);
        for c in &mut constraints {
            c.restitution(&mut solver_bodies, threshold);
        }
        let hit_threshold = fine(config.hit_event_threshold);
        for c in &constraints {
            let Some(contact) = self.contacts.at_mut(c.contact) else {
                continue;
            };
            c.store(&mut contact.manifold);
            if contact.hit_events {
                let mut best: Option<(Fine, usize)> = None;
                for (i, p) in contact.manifold.points().iter().enumerate() {
                    let approach = -p.normal_velocity;
                    if p.total_normal_impulse > FZERO
                        && approach > hit_threshold
                        && best.is_none_or(|(s, _)| approach > s)
                    {
                        best = Some((approach, i));
                    }
                }
                if let Some((approach, i)) = best {
                    self.events.hit.push(ContactHitEvent {
                        shape_a: contact.shape_a,
                        shape_b: contact.shape_b,
                        body_a: contact.body_a,
                        body_b: contact.body_b,
                        point: contact.manifold.points[i].point,
                        normal: contact.manifold.normal,
                        approach_speed: approach.to_fixed(),
                    });
                }
            }
        }

        // Finalize bodies.
        let mut fast = core::mem::take(&mut self.fast);
        let mut normal = core::mem::take(&mut self.scratch);
        fast.clear();
        normal.clear();
        for k in 1..solver_bodies.len() {
            let bi = slot_bodies[k];
            let sb = solver_bodies[k];
            let Some(body) = self.bodies.at_mut(bi) else {
                continue;
            };
            body.v = sb.v;
            body.w = sb.w;
            body.center0 = body.center;
            body.angle0 = body.angle;
            body.sweep_da = sb.da;
            body.center += sb.dp;
            body.angle = body.angle + radians_to_angle(sb.da);
            body.sync_pose();
            body.force = V2::ZERO;
            body.torque = FZERO;
            let speed = body.v.length().to_fixed();
            let spin = body.w.abs().to_fixed();
            if body.kind == BodyKind::Kinematic {
                if moving(body) || !config.allow_sleep || !body.allow_sleep {
                    body.sleep_time = Fixed::ZERO;
                } else {
                    body.sleep_time += dt;
                }
            } else {
                let sleep_velocity = speed.max(body.max_extent * spin);
                if !config.allow_sleep || !body.allow_sleep || sleep_velocity > body.sleep_threshold
                {
                    body.sleep_time = Fixed::ZERO;
                } else {
                    body.sleep_time += dt;
                }
            }
            let travel = (speed + body.max_extent * spin) * dt;
            if config.continuous
                && body.kind == BodyKind::Dynamic
                && travel >= body.min_extent * Fixed::HALF
            {
                fast.push(bi);
            } else {
                normal.push(bi);
            }
        }
        for &bi in &normal {
            self.refresh_body_bounds(bi, false);
        }
        normal.clear();
        self.scratch = normal;
        // Non-bullets against static geometry first, then bullets against
        // everything at its final pose.
        for pass_bullets in [false, true] {
            for i in 0..fast.len() {
                let bi = fast[i];
                let bullet = self.bodies.at(bi).is_some_and(|b| b.bullet);
                if bullet == pass_bullets {
                    self.solve_continuous(bi, config);
                }
            }
        }
        fast.clear();
        self.fast = fast;
        self.solver_bodies = solver_bodies;
        self.slot_bodies = slot_bodies;
        self.integration = integration;
        self.constraints = constraints;
        self.joint_order = joint_order;
    }

    /// Moves a fast body back to its first time of impact along the step's
    /// sweep, so it cannot pass through thin geometry.
    fn solve_continuous(&mut self, bi: u32, config: &crate::WorldConfig) {
        let Some(body) = self.bodies.at(bi) else {
            return;
        };
        let sweep = Sweep {
            local_center: body.local_center,
            c1: body.center0.to_vec2(),
            c2: body.center.to_vec2(),
            a1: body.angle0,
            delta_angle: body.sweep_da,
        };
        let xf1 = sweep.transform_at(Fixed::ZERO);
        let xf2 = body.xf();
        let bullet = body.bullet;
        let reach = body.max_extent;
        let body_handle = self.body_handle(bi);
        let mut fraction = Fixed::ONE;
        let trees: &[TreeKind] = if bullet {
            &[TreeKind::Static, TreeKind::Kinematic, TreeKind::Dynamic]
        } else {
            &[TreeKind::Static]
        };
        let slop = config.linear_slop;
        for sh in &body.shapes {
            let Some(fast_shape) = self.shapes.get(sh.index(), sh.generation()) else {
                continue;
            };
            if fast_shape.sensor {
                continue;
            }
            let box1 = fast_shape.geometry.aabb_xf(&xf1);
            let box2 = fast_shape.geometry.aabb_xf(&xf2);
            let mut swept = box1.union(box2);
            if sweep.delta_angle != FZERO {
                // A turning body sweeps points outside both end boxes: cover
                // the disc its shapes reach around the centre's path.
                let path = Aabb2::new(
                    sweep.c1.component_min(sweep.c2),
                    sweep.c1.component_max(sweep.c2),
                );
                swept = swept.union(path.expand(reach));
            }
            let fast_proxy = fast_shape.geometry.proxy();
            let centroid = shape_centroid(&fast_shape.geometry);
            let c1 = xf1.apply(centroid);
            let c2 = xf2.apply(centroid);
            for t in trees {
                self.trees[*t as usize].query(
                    &swept,
                    fast_shape.filter.candidate_mask(),
                    |_, other| {
                        let Some(shape) = self.shapes.at(other) else {
                            return true;
                        };
                        if shape.body == body_handle
                            || shape.sensor
                            || !shape.filter.should_collide(fast_shape.filter)
                        {
                            return true;
                        }
                        let Some(other_body) = self.bodies.at(shape.body.index()) else {
                            return true;
                        };
                        if other_body.bullet && other_body.kind == BodyKind::Dynamic {
                            return true;
                        }
                        let oxf = other_body.xf();
                        if shape.one_way {
                            // Only a fall onto the top counts: the shape starts
                            // at or above the platform's highest point and
                            // moves down.
                            let up = oxf.rotate(Vec2::Y);
                            let other_proxy = shape.geometry.proxy();
                            let mut top = Fixed::MIN;
                            for p in other_proxy.points() {
                                top = top.max(oxf.apply(*p).dot(up));
                            }
                            top += other_proxy.radius;
                            let mut bottom = Fixed::MAX;
                            for p in fast_proxy.points() {
                                bottom = bottom.min(xf1.apply(*p).dot(up));
                            }
                            bottom -= fast_proxy.radius;
                            if bottom < top - slop || (c2 - c1).dot(up) >= Fixed::ZERO {
                                return true;
                            }
                        }
                        if let Geometry::ChainSegment(seg) = &shape.geometry {
                            // Only crossings from the open side count.
                            let p1 = oxf.apply(seg.segment.point1);
                            let p2 = oxf.apply(seg.segment.point2);
                            let e = p2 - p1;
                            let o1 = e.cross(c1 - p1);
                            let o2 = e.cross(c2 - p1);
                            if o1 < Fixed::ZERO || o2 > Fixed::ZERO || o1 == o2 {
                                return true;
                            }
                        }
                        let other_center = other_body.center.to_vec2();
                        let input = ToiInput {
                            proxy_a: shape.geometry.proxy(),
                            proxy_b: fast_proxy,
                            sweep_a: Sweep {
                                local_center: other_body.local_center,
                                c1: other_center,
                                c2: other_center,
                                a1: other_body.angle,
                                delta_angle: FZERO,
                            },
                            sweep_b: sweep,
                            max_fraction: fraction,
                        };
                        let out = time_of_impact(&input, slop);
                        if matches!(out.state, ToiState::Hit | ToiState::Failed)
                            && out.fraction > Fixed::ZERO
                            && out.fraction < fraction
                        {
                            fraction = out.fraction;
                        } else if out.fraction == Fixed::ZERO {
                            // Already touching at the start: sweep a small core
                            // around the centroid instead, so sliding along one
                            // surface does not let the body tunnel through
                            // another.
                            let core = ShapeProxy::new(
                                &[centroid],
                                fast_shape.geometry.extent_radius() * Fixed::from_ratio(1, 4),
                            );
                            let retry = time_of_impact(
                                &ToiInput {
                                    proxy_b: core,
                                    ..input
                                },
                                slop,
                            );
                            if matches!(retry.state, ToiState::Hit | ToiState::Failed)
                                && retry.fraction > Fixed::ZERO
                                && retry.fraction < fraction
                            {
                                fraction = retry.fraction;
                            }
                        }
                        true
                    },
                );
            }
        }
        if fraction < Fixed::ONE {
            let at = sweep.transform_at(fraction);
            if let Some(body) = self.bodies.at_mut(bi) {
                body.angle = at.angle;
                body.rot = at.q;
                body.origin = at.p;
                body.center = V2::from_vec2(at.apply(body.local_center));
            }
            self.counters.continuous_hits += 1;
        }
        self.refresh_body_bounds(bi, false);
    }

    /// Removes joints whose constraint force or torque exceeded their limit.
    fn break_joints(&mut self) {
        let mut broken: Vec<(JointHandle, Fixed, Fixed)> = Vec::new();
        for (index, generation, j) in self.joints.iter() {
            let force = j.constraint_force().length();
            let torque = j.constraint_torque().abs();
            let over_force = j.break_force > Fixed::ZERO && force > j.break_force;
            let over_torque = j.break_torque > Fixed::ZERO && torque > j.break_torque;
            if over_force || over_torque {
                broken.push((JointHandle::from_parts(index, generation), force, torque));
            }
        }
        for (handle, force, torque) in broken {
            let Some(j) = self.joint(handle) else {
                continue;
            };
            let (a, b) = j.bodies();
            self.remove_joint(handle);
            self.events.joint_break.push(JointBreakEvent {
                joint: handle,
                body_a: a,
                body_b: b,
                force,
                torque,
            });
        }
    }

    /// Builds islands of awake dynamic bodies and puts to sleep those that
    /// have rested long enough.
    fn update_sleep(&mut self, _dt: Fixed, config: &crate::WorldConfig) {
        let mark = (self.tick as u32).wrapping_add(1).max(1);
        let mut stack = core::mem::take(&mut self.island);
        let mut members = core::mem::take(&mut self.scratch2);
        for bi in 0..self.bodies.capacity_index() as u32 {
            let Some(body) = self.bodies.at(bi) else {
                continue;
            };
            if body.kind == BodyKind::Kinematic {
                if body.awake
                    && config.allow_sleep
                    && body.allow_sleep
                    && body.sleep_time >= config.time_to_sleep
                {
                    if let Some(b) = self.bodies.at_mut(bi) {
                        b.awake = false;
                    }
                }
                continue;
            }
            if body.kind != BodyKind::Dynamic || !body.awake || body.island_mark == mark {
                continue;
            }
            stack.clear();
            members.clear();
            stack.push(bi);
            if let Some(b) = self.bodies.at_mut(bi) {
                b.island_mark = mark;
            }
            let mut min_sleep = Fixed::MAX;
            let mut can_sleep = config.allow_sleep;
            while let Some(i) = stack.pop() {
                members.push(i);
                let Some(b) = self.bodies.at(i) else {
                    continue;
                };
                min_sleep = min_sleep.min(b.sleep_time);
                if !b.allow_sleep {
                    can_sleep = false;
                }
                for k in 0..b.contacts.len() {
                    let Some(b) = self.bodies.at(i) else {
                        break;
                    };
                    let ci = b.contacts[k];
                    let Some(c) = self.contacts.at(ci) else {
                        continue;
                    };
                    if !c.touching {
                        continue;
                    }
                    let other = if c.body_a.index() == i {
                        c.body_b.index()
                    } else {
                        c.body_a.index()
                    };
                    self.visit_island_neighbor(
                        other,
                        mark,
                        &mut stack,
                        &mut can_sleep,
                        &mut min_sleep,
                    );
                }
                let joint_count = self.bodies.at(i).map_or(0, |b| b.joints.len());
                for k in 0..joint_count {
                    let Some(jh) = self.bodies.at(i).map(|b| b.joints[k]) else {
                        break;
                    };
                    let Some(j) = self.joint(jh) else {
                        continue;
                    };
                    let (a, b) = j.bodies();
                    let other = if a.index() == i { b.index() } else { a.index() };
                    self.visit_island_neighbor(
                        other,
                        mark,
                        &mut stack,
                        &mut can_sleep,
                        &mut min_sleep,
                    );
                }
            }
            self.counters.islands += 1;
            if can_sleep && min_sleep >= config.time_to_sleep {
                for &i in &members {
                    if let Some(b) = self.bodies.at_mut(i) {
                        b.awake = false;
                        b.v = V2::ZERO;
                        b.w = FZERO;
                        b.sleep_time = Fixed::ZERO;
                    }
                }
            }
        }
        self.island = stack;
        self.scratch2 = members;
    }

    fn visit_island_neighbor(
        &mut self,
        other: u32,
        mark: u32,
        stack: &mut Vec<u32>,
        can_sleep: &mut bool,
        min_sleep: &mut Fixed,
    ) {
        let Some(o) = self.bodies.at_mut(other) else {
            return;
        };
        match o.kind {
            BodyKind::Static => {}
            BodyKind::Kinematic => {
                if o.awake && moving(o) {
                    *can_sleep = false;
                }
            }
            BodyKind::Dynamic => {
                if o.island_mark != mark {
                    o.island_mark = mark;
                    if !o.awake {
                        o.awake = true;
                        o.sleep_time = Fixed::ZERO;
                        *min_sleep = Fixed::ZERO;
                    }
                    stack.push(other);
                }
            }
        }
    }

    /// Recomputes which shapes overlap each sensor and reports the changes.
    fn update_sensors(&mut self) {
        let mut found = core::mem::take(&mut self.scratch);
        for k in 0..self.sensors.len() {
            let si = self.sensors[k];
            let Some(sensor) = self.shapes.at(si) else {
                continue;
            };
            let Some(sensor_body) = self.bodies.at(sensor.body.index()) else {
                continue;
            };
            found.clear();
            if sensor.sensor_events {
                let trees: &[TreeKind] = if sensor_body.kind == BodyKind::Static {
                    &[TreeKind::Kinematic, TreeKind::Dynamic]
                } else {
                    &[TreeKind::Static, TreeKind::Kinematic, TreeKind::Dynamic]
                };
                let sxf = sensor_body.xf();
                let proxy = sensor.geometry.proxy();
                for t in trees {
                    self.trees[*t as usize].query(
                        &sensor.aabb,
                        sensor.filter.candidate_mask(),
                        |_, other| {
                            let Some(shape) = self.shapes.at(other) else {
                                return true;
                            };
                            if shape.body == sensor.body
                                || shape.sensor
                                || !shape.sensor_events
                                || !sensor.filter.should_collide(shape.filter)
                                || !overlaps(&sensor.aabb, &shape.aabb)
                            {
                                return true;
                            }
                            let Some(ob) = self.bodies.at(shape.body.index()) else {
                                return true;
                            };
                            let out = shape_distance(
                                &DistanceInput {
                                    proxy_a: proxy,
                                    proxy_b: shape.geometry.proxy(),
                                    xf_a: sxf,
                                    xf_b: ob.xf(),
                                    use_radii: true,
                                },
                                &mut SimplexCache::default(),
                            );
                            if out.distance <= Fixed::ZERO {
                                found.push(other);
                            }
                            true
                        },
                    );
                }
                found.sort_unstable();
                found.dedup();
            }
            let sensor_handle = self.shape_handle(si);
            let sensor_body_handle = sensor.body;
            let old = &sensor.sensor_overlaps;
            let (mut i, mut j) = (0, 0);
            while i < old.len() || j < found.len() {
                let take_old = j >= found.len() || (i < old.len() && old[i] < found[j]);
                let take_new = i >= old.len() || (j < found.len() && found[j] < old[i]);
                if take_old {
                    let v = old[i];
                    self.events.sensor_end.push(SensorEvent {
                        sensor: sensor_handle,
                        visitor: self.shape_handle(v),
                        sensor_body: sensor_body_handle,
                        visitor_body: self
                            .shapes
                            .at(v)
                            .map_or(crate::BodyHandle::INVALID, |s| s.body),
                    });
                    i += 1;
                } else if take_new {
                    let v = found[j];
                    self.events.sensor_begin.push(SensorEvent {
                        sensor: sensor_handle,
                        visitor: self.shape_handle(v),
                        sensor_body: sensor_body_handle,
                        visitor_body: self
                            .shapes
                            .at(v)
                            .map_or(crate::BodyHandle::INVALID, |s| s.body),
                    });
                    j += 1;
                } else {
                    i += 1;
                    j += 1;
                }
            }
            if let Some(sensor) = self.shapes.at_mut(si) {
                sensor.sensor_overlaps.clear();
                sensor.sensor_overlaps.extend_from_slice(&found);
            }
        }
        found.clear();
        self.scratch = found;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BodyDesc, ShapeDesc};

    #[test]
    fn candidate_pairs_require_a_dynamic_body_and_two_live_compatible_shapes() {
        let mut world = World::default();
        let fixed = world.create_body(&BodyDesc::fixed());
        let actor = world.create_body(&BodyDesc::kinematic());
        let edge = ShapeDesc::segment(-Vec2::X, Vec2::X);
        let a = world.create_shape(fixed, &edge).unwrap();
        let b = world
            .create_shape(actor, &ShapeDesc::circle(Fixed::ONE))
            .unwrap();
        assert!(!world.pair_allowed(a.index(), b.index()));
        assert!(world.set_body_kind(actor, BodyKind::Dynamic));
        assert!(world.pair_allowed(a.index(), b.index()));
        let link = world.create_shape(actor, &edge).unwrap();
        world.create_contact(a.index(), link.index());
        assert_eq!(world.contacts().count(), 0);
        assert!(world.remove_body(actor));
        assert!(!world.pair_allowed(a.index(), b.index()));
        world.create_contact(a.index(), b.index());
        assert!(!world.contact_exists(a.index(), b.index()));
        assert_eq!(world.contacts().count(), 0);
    }

    #[test]
    fn extending_an_island_to_a_sleeper_resets_the_group_timer() {
        let mut world = World::default();
        let mut desc = BodyDesc::dynamic();
        desc.awake = false;
        let body = world.create_body(&desc);
        let mut queue = Vec::new();
        let mut timer = Fixed::ONE;
        let mut can_sleep = true;
        for _ in 0..2 {
            world.visit_island_neighbor(body.index(), 1, &mut queue, &mut can_sleep, &mut timer);
        }
        assert_eq!(queue, [body.index()]);
        assert_eq!(timer, Fixed::ZERO);
        assert!(can_sleep);
        assert!(world.body(body).unwrap().is_awake());
    }
}
