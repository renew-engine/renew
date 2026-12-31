//! The world: what it stores and the calls that build and change it.

use renew_fixed::{Aabb2, Angle, Digest, Fine, Fixed, Vec2};

use crate::Rigid2dError;
use crate::body::{Body, BodyDesc, BodyKind};
use crate::distance::SimplexCache;
use crate::events::{
    ContactBeginEvent, ContactEndEvent, ContactHitEvent, Events, JointBreakEvent, SensorEvent,
};
use crate::geometry::{ChainSegment, Geometry, MassData, Segment};
use crate::handle::{Arena, BodyHandle, ChainHandle, JointHandle, ShapeHandle};
use crate::joint::{Joint, JointDesc};
use crate::manifold::{Manifold, ManifoldPoint};
use crate::mass::FineMass;
use crate::math::{V2, angle_to_radians, fine};
use crate::shape::{ChainDesc, Filter, Material, Shape, ShapeDesc, TreeKind};
use crate::solver::{ContactConstraint, Surface};
use crate::step::body_frame;
use crate::step_context::SolverBody;
use crate::tree::DynamicTree;

/// Tuning for a [`World`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorldConfig {
    /// Gravity, m/s². Default (0, −9.81).
    pub gravity: Vec2,
    /// Substeps per step. Default 4. More gives firmer stacks and joints.
    pub substeps: u32,
    /// Contact stiffness as a frequency, Hz. Default 30; capped at a quarter
    /// of the substep rate.
    pub contact_hertz: Fixed,
    /// Contact damping ratio. Default 10.
    pub contact_damping_ratio: Fixed,
    /// The fastest overlapping shapes are pushed apart, m/s. Default 3.
    pub contact_push_speed: Fixed,
    /// Stiffness of rigid joint rows as a frequency, Hz. Default 60; zero
    /// makes joints rigid with no positional feedback.
    pub joint_hertz: Fixed,
    /// Damping ratio of rigid joint rows. Default 2.
    pub joint_damping_ratio: Fixed,
    /// Approach speed below which restitution is ignored, m/s. Default 1.
    pub restitution_threshold: Fixed,
    /// Approach speed above which hit events are reported, m/s. Default 1.
    pub hit_event_threshold: Fixed,
    /// Allowed overlap, metres. Default 0.005.
    pub linear_slop: Fixed,
    /// Contact points are created this far apart ahead of touching, metres.
    /// Default 0.02.
    pub speculative_distance: Fixed,
    /// Bounds of moving shapes are fattened by this much in the broadphase,
    /// metres. Default 0.1.
    pub aabb_margin: Fixed,
    /// Speed cap, m/s. Default 400.
    pub max_linear_speed: Fixed,
    /// Whether resting islands fall asleep. Default true.
    pub allow_sleep: bool,
    /// How long an island must rest before it sleeps, seconds. Default 0.5.
    pub time_to_sleep: Fixed,
    /// Continuous collision for fast bodies. Default true.
    pub continuous: bool,
    /// Carry contact and joint impulses between steps. Default true.
    pub warm_starting: bool,
}

impl Default for WorldConfig {
    fn default() -> Self {
        Self {
            gravity: Vec2::new(Fixed::ZERO, -Fixed::from_ratio(981, 100)),
            substeps: 4,
            contact_hertz: Fixed::from_int(30),
            contact_damping_ratio: Fixed::from_int(10),
            contact_push_speed: Fixed::from_int(3),
            joint_hertz: Fixed::from_int(60),
            joint_damping_ratio: Fixed::from_int(2),
            restitution_threshold: Fixed::ONE,
            hit_event_threshold: Fixed::ONE,
            linear_slop: Fixed::from_ratio(5, 1000),
            speculative_distance: Fixed::from_ratio(2, 100),
            aabb_margin: Fixed::from_ratio(1, 10),
            max_linear_speed: Fixed::from_int(400),
            allow_sleep: true,
            time_to_sleep: Fixed::HALF,
            continuous: true,
            warm_starting: true,
        }
    }
}

impl WorldConfig {
    /// The configuration with every value brought into its valid range.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let mut c = *self;
        c.substeps = c.substeps.clamp(1, 64);
        c.contact_hertz = c.contact_hertz.max(Fixed::ZERO);
        c.contact_damping_ratio = c.contact_damping_ratio.max(Fixed::ZERO);
        c.contact_push_speed = c.contact_push_speed.max(Fixed::ZERO);
        c.joint_hertz = c.joint_hertz.max(Fixed::ZERO);
        c.joint_damping_ratio = c.joint_damping_ratio.max(Fixed::ZERO);
        c.restitution_threshold = c.restitution_threshold.max(Fixed::ZERO);
        c.hit_event_threshold = c.hit_event_threshold.max(Fixed::ZERO);
        c.linear_slop = c.linear_slop.max(Fixed::from_bits(16));
        c.speculative_distance = c.speculative_distance.max(c.linear_slop);
        c.aabb_margin = c.aabb_margin.max(Fixed::ZERO);
        c.max_linear_speed = c.max_linear_speed.max(Fixed::ONE);
        c.time_to_sleep = c.time_to_sleep.max(Fixed::ZERO);
        c
    }
}

/// Sizes of the world's state after the last step.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Counters {
    /// Live bodies.
    pub bodies: usize,
    /// Bodies simulated in the last step.
    pub awake_bodies: usize,
    /// Live shapes.
    pub shapes: usize,
    /// Contacts (shape pairs with overlapping fat bounds).
    pub contacts: usize,
    /// Contacts the solver worked on in the last step.
    pub solved_contacts: usize,
    /// Live joints.
    pub joints: usize,
    /// Islands checked for sleep in the last step.
    pub islands: usize,
    /// Bodies moved back to a time of impact in the last step.
    pub continuous_hits: usize,
}

/// A pair of shapes whose fat bounds overlap.
#[derive(Clone, Debug)]
pub(crate) struct Contact {
    pub shape_a: ShapeHandle,
    pub shape_b: ShapeHandle,
    pub body_a: BodyHandle,
    pub body_b: BodyHandle,
    pub manifold: Manifold,
    pub cache: SimplexCache,
    pub surface: Surface,
    pub touching: bool,
    pub enabled: bool,
    pub one_way_pass: bool,
    /// 0: neither shape is one-way; 1: shape A is; 2: shape B is.
    pub one_way: u8,
    pub touch_events: bool,
    pub hit_events: bool,
    pub pre_solve: bool,
}

impl Contact {
    fn digest(&self, d: &mut Digest) {
        d.write_u32(self.shape_a.index());
        d.write_u32(self.shape_b.index());
        d.write_vec2(self.manifold.normal);
        d.write_len(self.manifold.count);
        for p in self.manifold.points() {
            d.write_vec2(p.point);
            d.write_vec2(p.anchor_a);
            d.write_vec2(p.anchor_b);
            d.write_fixed(p.separation);
            d.write_u16(p.id);
            d.write_bool(p.persisted);
            d.write_fine(p.normal_impulse);
            d.write_fine(p.tangent_impulse);
            d.write_fine(p.total_normal_impulse);
            d.write_fine(p.normal_velocity);
        }
        d.write_fine(self.manifold.rolling_impulse);
        d.write_u8(self.cache.count);
        d.write_bytes(&self.cache.index_a);
        d.write_bytes(&self.cache.index_b);
        d.write_fixed(self.surface.friction);
        d.write_fixed(self.surface.restitution);
        d.write_fixed(self.surface.rolling_resistance);
        d.write_fixed(self.surface.tangent_speed);
        d.write_bool(self.touching);
        d.write_bool(self.enabled);
        d.write_bool(self.one_way_pass);
        d.write_u8(self.one_way);
        d.write_bool(self.touch_events);
        d.write_bool(self.hit_events);
        d.write_bool(self.pre_solve);
    }
}

/// A run of chain segments created together.
#[derive(Clone, Debug)]
pub(crate) struct Chain {
    pub body: BodyHandle,
    pub shapes: Vec<ShapeHandle>,
}

/// What a body's mass would be: see [`World::update_mass`].
#[derive(Clone, Copy, Debug)]
struct MassProps {
    mass: Fine,
    center: Vec2,
    inertia: Fine,
    min_extent: Fixed,
    max_extent: Fixed,
    fits: bool,
}

/// Per-body velocity integration terms for one step.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Integration {
    pub accel: V2,
    pub alpha: Fine,
    pub linear_damping: Fine,
    pub angular_damping: Fine,
    pub dynamic: bool,
}

/// A 2D physics world. Cloning it gives an independent world that steps
/// identically.
#[derive(Clone, Debug)]
pub struct World {
    pub(crate) config: WorldConfig,
    pub(crate) bodies: Arena<Body>,
    pub(crate) shapes: Arena<Shape>,
    pub(crate) joints: Arena<Joint>,
    pub(crate) chains: Arena<Chain>,
    pub(crate) contacts: Arena<Contact>,
    pub(crate) trees: [DynamicTree; 3],
    pub(crate) move_buffer: Vec<u32>,
    pub(crate) sensors: Vec<u32>,
    pub(crate) events: Events,
    pub(crate) tick: u64,
    pub(crate) counters: Counters,
    // Scratch, reused from step to step.
    pub(crate) solver_bodies: Vec<SolverBody>,
    pub(crate) slot_bodies: Vec<u32>,
    pub(crate) integration: Vec<Integration>,
    pub(crate) constraints: Vec<ContactConstraint>,
    pub(crate) joint_order: Vec<u32>,
    pub(crate) pairs: Vec<(u32, u32)>,
    pub(crate) scratch: Vec<u32>,
    pub(crate) scratch2: Vec<u32>,
    pub(crate) island: Vec<u32>,
    pub(crate) fast: Vec<u32>,
}

impl Default for World {
    fn default() -> Self {
        Self::new(WorldConfig::default())
    }
}

/// A touching contact, read-only.
#[derive(Clone, Copy, Debug)]
pub struct ContactView<'a> {
    contact: &'a Contact,
}

impl ContactView<'_> {
    /// The first shape; the normal points away from it.
    #[must_use]
    pub fn shape_a(&self) -> ShapeHandle {
        self.contact.shape_a
    }

    /// The second shape.
    #[must_use]
    pub fn shape_b(&self) -> ShapeHandle {
        self.contact.shape_b
    }

    /// Body of the first shape.
    #[must_use]
    pub fn body_a(&self) -> BodyHandle {
        self.contact.body_a
    }

    /// Body of the second shape.
    #[must_use]
    pub fn body_b(&self) -> BodyHandle {
        self.contact.body_b
    }

    /// Unit normal from A toward B.
    #[must_use]
    pub fn normal(&self) -> Vec2 {
        self.contact.manifold.normal
    }

    /// The manifold points.
    #[must_use]
    pub fn points(&self) -> &[ManifoldPoint] {
        self.contact.manifold.points()
    }

    /// The whole manifold.
    #[must_use]
    pub fn manifold(&self) -> &Manifold {
        &self.contact.manifold
    }

    /// Whether the shapes touch (and the contact is enabled).
    #[must_use]
    pub fn is_touching(&self) -> bool {
        self.contact.touching
    }
}

/// The largest coordinate magnitude accepted for shape geometry, metres.
const MAX_GEOMETRY: Fixed = Fixed::from_int(1 << 20);

/// The largest coordinate magnitude a body may be placed at, metres:
/// centres of mass are held at 32 fractional bits, which reach 2³¹.
pub const MAX_POSITION: Fixed = Fixed::from_int(1 << 30);

/// A position brought within [`MAX_POSITION`] on each axis.
fn clamp_position(p: Vec2) -> Vec2 {
    Vec2::new(
        p.x.clamp(-MAX_POSITION, MAX_POSITION),
        p.y.clamp(-MAX_POSITION, MAX_POSITION),
    )
}

fn valid_point(p: Vec2) -> bool {
    p.x.abs() <= MAX_GEOMETRY && p.y.abs() <= MAX_GEOMETRY
}

fn valid_geometry(g: &Geometry, slop: Fixed) -> bool {
    match g {
        Geometry::Circle(c) => {
            c.radius > Fixed::ZERO && c.radius <= MAX_GEOMETRY && valid_point(c.center)
        }
        Geometry::Capsule(c) => {
            c.radius > Fixed::ZERO
                && c.radius <= MAX_GEOMETRY
                && valid_point(c.center1)
                && valid_point(c.center2)
        }
        Geometry::Segment(s) => {
            valid_point(s.point1) && valid_point(s.point2) && (s.point2 - s.point1).length() > slop
        }
        Geometry::ChainSegment(s) => {
            valid_point(s.segment.point1)
                && valid_point(s.segment.point2)
                && valid_point(s.ghost1)
                && valid_point(s.ghost2)
                && (s.segment.point2 - s.segment.point1).length() > slop
        }
        Geometry::Polygon(p) => {
            // A sharp polygon needs an area; a rounded one may have a core
            // that is a segment or a point.
            let core_area_twice = {
                let v = p.vertices();
                let mut sum = 0i128;
                for i in 1..v.len().saturating_sub(1) {
                    let e1 = v[i] - v[0];
                    let e2 = v[i + 1] - v[0];
                    sum += e1.x.wide_mul(e2.y).to_bits() - e1.y.wide_mul(e2.x).to_bits();
                }
                sum
            };
            p.count >= 2
                && p.radius >= Fixed::ZERO
                && p.radius <= MAX_GEOMETRY
                && (p.radius > Fixed::ZERO || (p.count >= 3 && core_area_twice > 0))
                && p.vertices().iter().all(|v| valid_point(*v))
        }
    }
}

impl World {
    /// An empty world.
    #[must_use]
    pub fn new(config: WorldConfig) -> Self {
        Self {
            config,
            bodies: Arena::default(),
            shapes: Arena::default(),
            joints: Arena::default(),
            chains: Arena::default(),
            contacts: Arena::default(),
            trees: [
                DynamicTree::default(),
                DynamicTree::default(),
                DynamicTree::default(),
            ],
            move_buffer: Vec::new(),
            sensors: Vec::new(),
            events: Events::default(),
            tick: 0,
            counters: Counters::default(),
            solver_bodies: Vec::new(),
            slot_bodies: Vec::new(),
            integration: Vec::new(),
            constraints: Vec::new(),
            joint_order: Vec::new(),
            pairs: Vec::new(),
            scratch: Vec::new(),
            scratch2: Vec::new(),
            island: Vec::new(),
            fast: Vec::new(),
        }
    }

    /// The configuration.
    #[must_use]
    pub fn config(&self) -> &WorldConfig {
        &self.config
    }

    /// The configuration, to change. Takes effect on the next step.
    pub fn config_mut(&mut self) -> &mut WorldConfig {
        &mut self.config
    }

    /// Gravity, m/s².
    #[must_use]
    pub fn gravity(&self) -> Vec2 {
        self.config.gravity
    }

    /// Sets gravity. Sleeping bodies stay asleep until something wakes them.
    pub fn set_gravity(&mut self, gravity: Vec2) {
        self.config.gravity = gravity;
    }

    /// Steps taken.
    #[must_use]
    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// Sizes of the world after the last step.
    #[must_use]
    pub fn counters(&self) -> Counters {
        let mut c = self.counters;
        c.bodies = self.bodies.len();
        c.shapes = self.shapes.len();
        c.contacts = self.contacts.len();
        c.joints = self.joints.len();
        c
    }

    /// FNV-1a over every piece of state that can change a future step:
    /// bodies, shapes (with their broadphase bounds), joints, chains,
    /// contacts with their impulses, the slab layouts that decide future
    /// indices, pending removal events and the tick. Leaves out the event
    /// lists of the last step, the trees (rebuilt identically from the same
    /// history, and visited only through order-independent results) and
    /// scratch memory.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_u64(self.tick);
        let c = &self.config;
        d.write_vec2(c.gravity);
        d.write_u32(c.substeps);
        for v in [
            c.contact_hertz,
            c.contact_damping_ratio,
            c.contact_push_speed,
            c.joint_hertz,
            c.joint_damping_ratio,
            c.restitution_threshold,
            c.hit_event_threshold,
            c.linear_slop,
            c.speculative_distance,
            c.aabb_margin,
            c.max_linear_speed,
            c.time_to_sleep,
        ] {
            d.write_fixed(v);
        }
        d.write_bool(c.allow_sleep);
        d.write_bool(c.continuous);
        d.write_bool(c.warm_starting);
        self.bodies.digest_layout(&mut d);
        for (_, _, b) in self.bodies.iter() {
            b.digest(&mut d);
        }
        self.shapes.digest_layout(&mut d);
        for (_, _, s) in self.shapes.iter() {
            s.digest(&mut d);
        }
        self.joints.digest_layout(&mut d);
        for (_, _, j) in self.joints.iter() {
            j.digest(&mut d);
        }
        self.chains.digest_layout(&mut d);
        for (_, _, ch) in self.chains.iter() {
            d.write_u32(ch.body.index());
            d.write_len(ch.shapes.len());
            for s in &ch.shapes {
                d.write_u32(s.index());
            }
        }
        self.contacts.digest_layout(&mut d);
        for (_, _, ct) in self.contacts.iter() {
            ct.digest(&mut d);
        }
        d.write_len(self.move_buffer.len());
        for s in &self.move_buffer {
            d.write_u32(*s);
        }
        // Removed slots may already have been reused. Hash the handles the
        // next step will report, not just the indices in the current slabs.
        let write_pair = |d: &mut Digest, shapes: [ShapeHandle; 2], bodies: [BodyHandle; 2]| {
            for shape in shapes {
                d.write_u32(shape.index());
                d.write_u32(shape.generation());
            }
            for body in bodies {
                d.write_u32(body.index());
                d.write_u32(body.generation());
            }
        };
        d.write_len(self.events.pending_end.len());
        for e in &self.events.pending_end {
            write_pair(&mut d, [e.shape_a, e.shape_b], [e.body_a, e.body_b]);
        }
        d.write_len(self.events.pending_sensor_end.len());
        for e in &self.events.pending_sensor_end {
            write_pair(
                &mut d,
                [e.sensor, e.visitor],
                [e.sensor_body, e.visitor_body],
            );
        }
        d.finish()
    }

    // ------------------------------------------------------------------
    // Lookups.

    pub(crate) fn body_ref(&self, body: BodyHandle) -> Option<&Body> {
        self.bodies.get(body.index(), body.generation())
    }

    pub(crate) fn body_mut(&mut self, body: BodyHandle) -> Option<&mut Body> {
        self.bodies.get_mut(body.index(), body.generation())
    }

    pub(crate) fn body_handle(&self, index: u32) -> BodyHandle {
        BodyHandle::from_parts(index, self.bodies.generation(index))
    }

    pub(crate) fn shape_handle(&self, index: u32) -> ShapeHandle {
        ShapeHandle::from_parts(index, self.shapes.generation(index))
    }

    /// A body, read-only.
    #[must_use]
    pub fn body(&self, body: BodyHandle) -> Option<&Body> {
        self.body_ref(body)
    }

    /// All bodies, in index order.
    pub fn bodies(&self) -> impl Iterator<Item = (BodyHandle, &Body)> {
        self.bodies
            .iter()
            .map(|(i, g, b)| (BodyHandle::from_parts(i, g), b))
    }

    /// Number of live bodies.
    #[must_use]
    pub fn body_count(&self) -> usize {
        self.bodies.len()
    }

    /// A shape, read-only.
    #[must_use]
    pub fn shape(&self, shape: ShapeHandle) -> Option<&Shape> {
        self.shapes.get(shape.index(), shape.generation())
    }

    /// All shapes, in index order.
    pub fn shapes(&self) -> impl Iterator<Item = (ShapeHandle, &Shape)> {
        self.shapes
            .iter()
            .map(|(i, g, s)| (ShapeHandle::from_parts(i, g), s))
    }

    /// The shapes of a body (empty for a stale handle).
    #[must_use]
    pub fn body_shapes(&self, body: BodyHandle) -> &[ShapeHandle] {
        self.body_ref(body).map_or(&[], |b| b.shapes.as_slice())
    }

    /// A shape's world bounds at the end of the last step.
    #[must_use]
    pub fn shape_aabb(&self, shape: ShapeHandle) -> Option<Aabb2> {
        self.shape(shape).map(|s| s.aabb)
    }

    /// A joint, read-only.
    #[must_use]
    pub fn joint(&self, joint: JointHandle) -> Option<&Joint> {
        self.joints.get(joint.index(), joint.generation())
    }

    /// A joint, to tune (motor, spring, limits, target). Wakes both bodies.
    pub fn joint_mut(&mut self, joint: JointHandle) -> Option<&mut Joint> {
        let (a, b) = self.joint(joint)?.bodies();
        self.wake_body(a);
        self.wake_body(b);
        self.joints.get_mut(joint.index(), joint.generation())
    }

    /// All joints, in index order.
    pub fn joints(&self) -> impl Iterator<Item = (JointHandle, &Joint)> {
        self.joints
            .iter()
            .map(|(i, g, j)| (JointHandle::from_parts(i, g), j))
    }

    /// The shapes of a chain (empty for a stale handle).
    #[must_use]
    pub fn chain_shapes(&self, chain: ChainHandle) -> &[ShapeHandle] {
        self.chains
            .get(chain.index(), chain.generation())
            .map_or(&[], |c| c.shapes.as_slice())
    }

    /// The angle of a joint: body B relative to body A, minus the reference
    /// angle, radians in (−π, π].
    #[must_use]
    pub fn joint_angle(&self, joint: JointHandle) -> Option<Fixed> {
        let j = self.joint(joint)?;
        let (a, b) = j.bodies();
        let fa = body_frame(self.body_ref(a)?);
        let fb = body_frame(self.body_ref(b)?);
        Some(j.measure_angle(&fa, &fb))
    }

    /// The translation of a joint: along the axis for prismatic and wheel
    /// joints, the anchor distance for distance and rope joints, zero
    /// otherwise. Metres.
    #[must_use]
    pub fn joint_translation(&self, joint: JointHandle) -> Option<Fixed> {
        let j = self.joint(joint)?;
        let (a, b) = j.bodies();
        let fa = body_frame(self.body_ref(a)?);
        let fb = body_frame(self.body_ref(b)?);
        Some(j.measure_translation(&fa, &fb))
    }

    // ------------------------------------------------------------------
    // Events.

    /// Contacts that started touching in the last step.
    #[must_use]
    pub fn contact_begin_events(&self) -> &[ContactBeginEvent] {
        &self.events.begin
    }

    /// Contacts that stopped touching in the last step (or whose shapes were
    /// removed before it).
    #[must_use]
    pub fn contact_end_events(&self) -> &[ContactEndEvent] {
        &self.events.end
    }

    /// Impacts above the hit threshold in the last step.
    #[must_use]
    pub fn contact_hit_events(&self) -> &[ContactHitEvent] {
        &self.events.hit
    }

    /// Shapes that entered a sensor in the last step.
    #[must_use]
    pub fn sensor_begin_events(&self) -> &[SensorEvent] {
        &self.events.sensor_begin
    }

    /// Shapes that left a sensor in the last step.
    #[must_use]
    pub fn sensor_end_events(&self) -> &[SensorEvent] {
        &self.events.sensor_end
    }

    /// Joints broken in the last step.
    #[must_use]
    pub fn joint_break_events(&self) -> &[JointBreakEvent] {
        &self.events.joint_break
    }

    /// Every touching contact, in contact order.
    pub fn contacts(&self) -> impl Iterator<Item = ContactView<'_>> {
        self.contacts
            .iter()
            .filter(|(_, _, c)| c.touching)
            .map(|(_, _, contact)| ContactView { contact })
    }

    /// The touching contacts of one body.
    pub fn body_contacts(&self, body: BodyHandle) -> impl Iterator<Item = ContactView<'_>> {
        let list: &[u32] = self.body_ref(body).map_or(&[], |b| b.contacts.as_slice());
        list.iter().filter_map(|ci| {
            let contact = self.contacts.at(*ci)?;
            contact.touching.then_some(ContactView { contact })
        })
    }

    /// The shapes overlapping a sensor at the end of the last step,
    /// ascending shape index.
    pub fn sensor_overlaps(&self, sensor: ShapeHandle) -> impl Iterator<Item = ShapeHandle> + '_ {
        let list: &[u32] = self
            .shape(sensor)
            .map_or(&[], |s| s.sensor_overlaps.as_slice());
        list.iter().map(|i| self.shape_handle(*i))
    }

    // ------------------------------------------------------------------
    // Bodies.

    /// Creates a body. Its position is brought within ±[`MAX_POSITION`].
    pub fn create_body(&mut self, desc: &BodyDesc) -> BodyHandle {
        let mut desc = *desc;
        desc.position = clamp_position(desc.position);
        let mut body = Body::new(&desc);
        body.min_extent = Fixed::MAX;
        let (index, generation) = self.bodies.insert(body);
        BodyHandle::from_parts(index, generation)
    }

    /// Removes a body with its shapes, chains and joints. Contacts it had are
    /// reported as ended with the next step; bodies touching it wake.
    pub fn remove_body(&mut self, body: BodyHandle) -> bool {
        let Some(b) = self.body_ref(body) else {
            return false;
        };
        let joints = b.joints.clone();
        let shapes = b.shapes.clone();
        for j in joints {
            self.remove_joint(j);
        }
        let chains: Vec<ChainHandle> = shapes
            .iter()
            .filter_map(|s| self.shape(*s).and_then(Shape::chain))
            .collect();
        for c in chains {
            self.remove_chain(c);
        }
        for s in shapes {
            self.remove_shape_inner(s, false);
        }
        self.bodies
            .remove(body.index(), body.generation())
            .is_some()
    }

    /// Wakes a body and everything resting on or jointed to it.
    pub(crate) fn wake_body(&mut self, body: BodyHandle) {
        if self.body_ref(body).is_some() {
            self.wake_island(body.index());
        }
    }

    /// Wakes the connected group of a body (through touching contacts and
    /// joints to other movable bodies).
    pub(crate) fn wake_island(&mut self, start: u32) {
        let Some(b) = self.bodies.at(start) else {
            return;
        };
        if b.kind == BodyKind::Static {
            return;
        }
        let mut stack = core::mem::take(&mut self.island);
        stack.clear();
        stack.push(start);
        while let Some(bi) = stack.pop() {
            let Some(body) = self.bodies.at_mut(bi) else {
                continue;
            };
            body.sleep_time = Fixed::ZERO;
            body.ever_awake = true;
            if body.awake {
                if bi != start {
                    continue;
                }
            } else {
                body.awake = true;
            }
            // A dynamic body passes the wake on; so does the body the wake
            // started from even when it is kinematic, so moving a kinematic
            // anchor wakes what hangs from it or rests on it.
            if body.kind != BodyKind::Dynamic && bi != start {
                continue;
            }
            self.push_sleeping_neighbors(bi, true, &mut stack);
        }
        self.island = stack;
    }

    /// Pushes the sleeping movable bodies linked to `bi` by a joint or by a
    /// contact (only touching contacts when `touching_only`).
    fn push_sleeping_neighbors(&self, bi: u32, touching_only: bool, stack: &mut Vec<u32>) {
        let Some(body) = self.bodies.at(bi) else {
            return;
        };
        for ci in &body.contacts {
            let Some(c) = self.contacts.at(*ci) else {
                continue;
            };
            if touching_only && !c.touching {
                continue;
            }
            let other = if c.body_a.index() == bi {
                c.body_b
            } else {
                c.body_a
            };
            if self
                .bodies
                .at(other.index())
                .is_some_and(|o| o.kind == BodyKind::Dynamic && !o.awake)
            {
                stack.push(other.index());
            }
        }
        for jh in &body.joints {
            let Some(j) = self.joint(*jh) else {
                continue;
            };
            let (a, b) = j.bodies();
            let other = if a.index() == bi { b } else { a };
            if self
                .bodies
                .at(other.index())
                .is_some_and(|o| o.kind != BodyKind::Static && !o.awake)
            {
                stack.push(other.index());
            }
        }
    }

    /// Wakes every sleeping body that has a contact or a joint with `bi`, or
    /// whose shapes' bounds overlap `bi`'s: what a teleported body leaves or
    /// lands in. Works for static bodies too.
    pub(crate) fn wake_surroundings(&mut self, bi: u32) {
        let mut found = core::mem::take(&mut self.scratch2);
        found.clear();
        self.push_sleeping_neighbors(bi, false, &mut found);
        if let Some(body) = self.bodies.at(bi) {
            for h in &body.shapes {
                let Some(shape) = self.shapes.get(h.index(), h.generation()) else {
                    continue;
                };
                let bounds = shape.fat_aabb;
                for tree in &self.trees {
                    tree.query(&bounds, None, |_, other| {
                        if let Some(o) = self.shapes.at(other) {
                            if o.body.index() != bi
                                && self
                                    .bodies
                                    .at(o.body.index())
                                    .is_some_and(|ob| ob.kind == BodyKind::Dynamic && !ob.awake)
                            {
                                found.push(o.body.index());
                            }
                        }
                        true
                    });
                }
            }
        }
        found.sort_unstable();
        found.dedup();
        for k in 0..found.len() {
            self.wake_island(found[k]);
        }
        found.clear();
        self.scratch2 = found;
    }

    fn with_body(&mut self, body: BodyHandle, wake: bool, f: impl FnOnce(&mut Body)) -> bool {
        let Some(b) = self.body_mut(body) else {
            return false;
        };
        f(b);
        if wake {
            self.wake_island(body.index());
        }
        true
    }

    /// Teleports a body (origin and angle), within ±[`MAX_POSITION`]. Wakes
    /// it, every sleeping body that touched it where it was, and every
    /// sleeping body it now overlaps, whatever kind it is.
    pub fn set_transform(&mut self, body: BodyHandle, position: Vec2, angle: Angle) -> bool {
        if self.body_ref(body).is_none() {
            return false;
        }
        // What rested on or touched the body at its old place must not be
        // left floating; it wakes, whatever kind the body is.
        self.wake_surroundings(body.index());
        let position = clamp_position(position);
        self.with_body(body, true, |b| b.place(position, angle));
        // Impulses remembered for a pose the body no longer has would kick
        // it on the next step.
        let joints = self
            .body_ref(body)
            .map(|b| b.joints.clone())
            .unwrap_or_default();
        for jh in joints {
            if let Some(j) = self.joints.get_mut(jh.index(), jh.generation()) {
                j.clear_impulses();
            }
        }
        self.refresh_body_bounds(body.index(), true);
        // And what it now lands in wakes too.
        self.wake_surroundings(body.index());
        true
    }

    /// Sets the velocity of the centre of mass, m/s. Wakes the body.
    pub fn set_linear_velocity(&mut self, body: BodyHandle, velocity: Vec2) -> bool {
        self.with_body(body, true, |b| {
            if b.kind != BodyKind::Static {
                b.v = V2::from_vec2(velocity);
            }
        })
    }

    /// Sets the angular velocity, rad/s. Wakes the body.
    pub fn set_angular_velocity(&mut self, body: BodyHandle, velocity: Fixed) -> bool {
        self.with_body(body, true, |b| {
            if b.kind != BodyKind::Static && !b.fixed_rotation {
                b.w = fine(velocity);
            }
        })
    }

    /// Sets a kinematic (or dynamic) body's velocities so it arrives at the
    /// given origin and angle after `dt` seconds. Wakes it.
    pub fn set_kinematic_target(
        &mut self,
        body: BodyHandle,
        position: Vec2,
        angle: Angle,
        dt: Fixed,
    ) -> bool {
        if dt <= Fixed::ZERO {
            return false;
        }
        self.with_body(body, true, |b| {
            if b.kind == BodyKind::Static {
                return;
            }
            let rot = renew_fixed::Rot2::from_angle(angle);
            let target_center = V2::from_vec2(position + rot.rotate(b.local_center));
            let inv_dt = fine(Fixed::ONE.div_or_zero(dt));
            b.v = (target_center - b.center).scale(inv_dt);
            if !b.fixed_rotation {
                b.w = angle_to_radians(angle - b.angle) * inv_dt;
            }
        })
    }

    /// Changes how a body moves. Its contacts are rebuilt and it wakes.
    /// Returns `false` (and changes nothing) for a stale handle, or when the
    /// body would become dynamic with a mass or inertia beyond 2³¹ (kg,
    /// kg·m²).
    pub fn set_body_kind(&mut self, body: BodyHandle, kind: BodyKind) -> bool {
        let Some(b) = self.body_ref(body) else {
            return false;
        };
        if b.kind == kind {
            return true;
        }
        let slop = self.config.linear_slop;
        if kind == BodyKind::Dynamic
            && !Self::mass_properties(&self.shapes, slop, b, kind, b.custom_mass).fits
        {
            return false;
        }
        let shapes = b.shapes.clone();
        self.wake_surroundings(body.index());
        self.destroy_body_contacts(body.index(), true);
        if let Some(b) = self.body_mut(body) {
            b.kind = kind;
            if kind == BodyKind::Static {
                b.v = V2::ZERO;
                b.w = Fine::ZERO;
            }
            b.awake = true;
            b.sleep_time = Fixed::ZERO;
        }
        let tree = tree_of(kind);
        for s in shapes {
            let Some(shape) = self.shapes.get_mut(s.index(), s.generation()) else {
                continue;
            };
            let old = shape.tree;
            let proxy = shape.proxy;
            let fat = shape.fat_aabb;
            let layer = shape.filter.layer;
            if !shape.sensor {
                self.trees[old as usize].destroy_proxy(proxy);
                let new_proxy = self.trees[tree as usize].create_proxy(fat, layer, s.index());
                if let Some(shape) = self.shapes.get_mut(s.index(), s.generation()) {
                    shape.proxy = new_proxy;
                    shape.tree = tree;
                }
            } else if let Some(shape) = self.shapes.get_mut(s.index(), s.generation()) {
                shape.tree = tree;
            }
            self.move_buffer.push(s.index());
        }
        self.update_mass(body.index());
        self.wake_island(body.index());
        true
    }

    /// Sets the gravity multiplier. Wakes the body.
    pub fn set_gravity_scale(&mut self, body: BodyHandle, scale: Fixed) -> bool {
        self.with_body(body, true, |b| b.gravity_scale = scale)
    }

    /// Sets linear and angular damping, 1/s.
    pub fn set_damping(&mut self, body: BodyHandle, linear: Fixed, angular: Fixed) -> bool {
        self.with_body(body, false, |b| {
            b.linear_damping = linear.max(Fixed::ZERO);
            b.angular_damping = angular.max(Fixed::ZERO);
        })
    }

    /// Locks or unlocks rotation. Wakes the body.
    pub fn set_fixed_rotation(&mut self, body: BodyHandle, on: bool) -> bool {
        if !self.with_body(body, true, |b| {
            b.fixed_rotation = on;
            if on {
                b.w = Fine::ZERO;
            }
        }) {
            return false;
        }
        self.update_mass(body.index());
        true
    }

    /// Makes the body a bullet (continuous collision against dynamic bodies
    /// too) or not.
    pub fn set_bullet(&mut self, body: BodyHandle, on: bool) -> bool {
        self.with_body(body, false, |b| b.bullet = on)
    }

    /// Wakes a body (and its island) or puts it to sleep (with its island).
    pub fn set_awake(&mut self, body: BodyHandle, awake: bool) -> bool {
        if awake {
            return self.with_body(body, true, |_| {});
        }
        let Some(b) = self.body_ref(body) else {
            return false;
        };
        if b.kind == BodyKind::Static {
            return true;
        }
        self.sleep_island(body.index());
        true
    }

    /// Allows or forbids sleeping for a body. Forbidding wakes it.
    pub fn set_sleep_enabled(&mut self, body: BodyHandle, on: bool) -> bool {
        self.with_body(body, !on, |b| b.allow_sleep = on)
    }

    /// Sets the resting speed threshold, m/s.
    pub fn set_sleep_threshold(&mut self, body: BodyHandle, threshold: Fixed) -> bool {
        self.with_body(body, false, |b| {
            b.sleep_threshold = threshold.max(Fixed::ZERO);
        })
    }

    /// Overrides the mass, centre and inertia, or (`None`) goes back to
    /// computing them from the shapes. Dynamic bodies only. Returns `false`
    /// (and changes nothing) for a stale handle or a mass or inertia beyond
    /// 2³¹ (kg, kg·m²).
    pub fn set_mass_data(&mut self, body: BodyHandle, mass: Option<MassData>) -> bool {
        let Some(b) = self.body_ref(body) else {
            return false;
        };
        // Applying even a temporary override can discard spin or wake the island.
        let props = Self::mass_properties(&self.shapes, self.config.linear_slop, b, b.kind, mass);
        if !props.fits {
            return false;
        }
        self.with_body(body, true, |b| {
            b.custom_mass = mass;
            Self::apply_mass(b, props);
        })
    }

    /// Sets caller data.
    pub fn set_user_data(&mut self, body: BodyHandle, data: u64) -> bool {
        self.with_body(body, false, |b| b.user_data = data)
    }

    fn load(&mut self, body: BodyHandle, wake: bool, f: impl FnOnce(&mut Body)) -> bool {
        let Some(b) = self.body_ref(body) else {
            return false;
        };
        if b.kind != BodyKind::Dynamic {
            return true;
        }
        if !b.awake {
            if !wake {
                return true;
            }
            self.wake_island(body.index());
        }
        if let Some(b) = self.body_mut(body) {
            f(b);
        }
        true
    }

    /// Applies a force (N) at a world point until the end of the next step.
    pub fn apply_force(
        &mut self,
        body: BodyHandle,
        force: Vec2,
        world_point: Vec2,
        wake: bool,
    ) -> bool {
        self.load(body, wake, |b| {
            let f = V2::from_vec2(force);
            b.force += f;
            b.torque += (V2::from_vec2(world_point) - b.center).cross(f);
        })
    }

    /// Applies a force (N) at the centre of mass.
    pub fn apply_force_to_center(&mut self, body: BodyHandle, force: Vec2, wake: bool) -> bool {
        self.load(body, wake, |b| b.force += V2::from_vec2(force))
    }

    /// Applies a torque (N·m).
    pub fn apply_torque(&mut self, body: BodyHandle, torque: Fixed, wake: bool) -> bool {
        self.load(body, wake, |b| b.torque += fine(torque))
    }

    /// Applies an impulse (N·s) at a world point, changing the velocity now.
    pub fn apply_linear_impulse(
        &mut self,
        body: BodyHandle,
        impulse: Vec2,
        world_point: Vec2,
        wake: bool,
    ) -> bool {
        self.load(body, wake, |b| {
            let p = V2::from_vec2(impulse);
            b.v += p * b.inv_mass;
            b.w += b.inv_inertia * (V2::from_vec2(world_point) - b.center).cross(p);
        })
    }

    /// Applies an impulse (N·s) at the centre of mass.
    pub fn apply_linear_impulse_to_center(
        &mut self,
        body: BodyHandle,
        impulse: Vec2,
        wake: bool,
    ) -> bool {
        self.load(body, wake, |b| b.v += V2::from_vec2(impulse) * b.inv_mass)
    }

    /// Applies an angular impulse (N·m·s).
    pub fn apply_angular_impulse(&mut self, body: BodyHandle, impulse: Fixed, wake: bool) -> bool {
        self.load(body, wake, |b| b.w += b.inv_inertia * fine(impulse))
    }

    /// A body's mass, centre, inertia and extents as they would be with the
    /// given kind, from its shapes (or its override). Masses and inertias are
    /// summed at 32 fractional bits so that small shapes keep their inertia.
    fn mass_properties(
        shapes: &Arena<Shape>,
        slop: Fixed,
        body: &Body,
        kind: BodyKind,
        custom_mass: Option<MassData>,
    ) -> MassProps {
        let mut min_extent = Fixed::MAX;
        let mut parts: Vec<FineMass> = Vec::with_capacity(body.shapes.len());
        let mut locals: Vec<Aabb2> = Vec::with_capacity(body.shapes.len());
        for s in &body.shapes {
            let Some(shape) = shapes.get(s.index(), s.generation()) else {
                continue;
            };
            locals.push(shape.geometry.aabb_xf(&crate::math::Xf::IDENTITY));
            if shape.sensor {
                continue;
            }
            // Thin shapes still count as a slop thick, so a body at rest is
            // not swept every step.
            min_extent = min_extent.min(shape.geometry.extent_radius().max(slop));
            // Static and kinematic bodies have no use for a mass, and a
            // planet-sized static shape must not be integrated.
            if kind == BodyKind::Dynamic && shape.density > Fixed::ZERO {
                parts.push(shape.geometry.mass_fine(shape.density));
            }
        }
        let (mass, center, inertia) = if kind != BodyKind::Dynamic {
            (Fine::ZERO, Vec2::ZERO, Fine::ZERO)
        } else if let Some(m) = custom_mass {
            (fine(m.mass), m.center, fine(m.rotational_inertia))
        } else {
            let mut mass = Fine::ZERO;
            let mut moment = V2::ZERO;
            for p in &parts {
                mass += p.mass;
                moment += V2::from_vec2(p.center).scale(p.mass);
            }
            let center = if mass > Fine::ZERO {
                V2::new(
                    crate::math::fdiv(moment.x, mass),
                    crate::math::fdiv(moment.y, mass),
                )
                .to_vec2()
            } else {
                Vec2::ZERO
            };
            let mut inertia = Fine::ZERO;
            for p in &parts {
                let d = V2::from_vec2(p.center - center);
                inertia += p.inertia + p.mass * d.dot(d);
            }
            (mass, center, inertia)
        };
        let mut max_extent = Fixed::ZERO;
        for b in &locals {
            for corner in b.corners() {
                max_extent = max_extent.max((corner - center).length());
            }
        }
        let saturated = |f: Fine| f.to_bits() == i64::MAX;
        let fits = !(saturated(mass)
            || saturated(inertia)
            || parts
                .iter()
                .any(|p| saturated(p.mass) || saturated(p.inertia)));
        MassProps {
            mass,
            center,
            inertia,
            min_extent,
            max_extent,
            fits,
        }
    }

    /// Recomputes a body's mass, centre and inertia from its shapes (or its
    /// override), keeping the velocity of the centre consistent.
    ///
    /// Returns `false` when the body is dynamic and its mass or inertia
    /// does not fit the solver's range (both below 2³¹, in kg and kg·m²); the
    /// values are then saturated.
    pub(crate) fn update_mass(&mut self, bi: u32) -> bool {
        let Some(body) = self.bodies.at_mut(bi) else {
            return true;
        };
        let slop = self.config.linear_slop;
        let props = Self::mass_properties(&self.shapes, slop, body, body.kind, body.custom_mass);
        Self::apply_mass(body, props);
        props.fits
    }

    fn apply_mass(body: &mut Body, props: MassProps) {
        body.min_extent = props.min_extent;
        body.max_extent = props.max_extent;
        if body.kind == BodyKind::Dynamic {
            let mass = if props.mass > Fine::ZERO {
                props.mass
            } else {
                Fine::ONE
            };
            body.mass = mass.to_fixed();
            body.inv_mass = mass.recip();
            if props.inertia > Fine::ZERO && !body.fixed_rotation {
                body.inertia = props.inertia.to_fixed();
                body.inv_inertia = props.inertia.recip();
            } else {
                body.inertia = Fixed::ZERO;
                body.inv_inertia = Fine::ZERO;
                body.w = Fine::ZERO;
            }
        } else {
            body.mass = Fixed::ZERO;
            body.inv_mass = Fine::ZERO;
            body.inertia = Fixed::ZERO;
            body.inv_inertia = Fine::ZERO;
        }
        let old_center = body.center;
        body.local_center = props.center;
        body.center = V2::from_vec2(body.origin + body.rot.rotate(props.center));
        body.center0 = body.center;
        let shift = body.center - old_center;
        body.v += V2::cross_sv(body.w, shift);
    }

    // ------------------------------------------------------------------
    // Shapes.

    pub(crate) fn margin_for(&self, kind: BodyKind) -> Fixed {
        if kind == BodyKind::Static {
            self.config.speculative_distance
        } else {
            self.config.aabb_margin
        }
    }

    /// Attaches a shape to a body.
    ///
    /// # Errors
    ///
    /// [`Rigid2dError::StaleBody`] for a stale body handle;
    /// [`Rigid2dError::InvalidShape`] for a non-positive radius, a segment
    /// shorter than the linear slop, coordinates beyond a million metres or a
    /// negative density.
    pub fn create_shape(
        &mut self,
        body: BodyHandle,
        desc: &ShapeDesc,
    ) -> Result<ShapeHandle, Rigid2dError> {
        self.create_shape_inner(body, desc, None)
    }

    fn create_shape_inner(
        &mut self,
        body: BodyHandle,
        desc: &ShapeDesc,
        chain: Option<ChainHandle>,
    ) -> Result<ShapeHandle, Rigid2dError> {
        let slop = self.config.linear_slop;
        let Some(b) = self.body_ref(body) else {
            return Err(Rigid2dError::StaleBody);
        };
        if !valid_geometry(&desc.geometry, slop) || desc.density < Fixed::ZERO {
            return Err(Rigid2dError::InvalidShape);
        }
        let kind = b.kind;
        let xf = b.xf();
        let aabb = desc.geometry.aabb_xf(&xf);
        let fat = aabb.expand(self.margin_for(kind));
        let tree = tree_of(kind);
        let shape = Shape {
            body,
            geometry: desc.geometry,
            density: desc.density,
            material: desc.material,
            filter: desc.filter,
            sensor: desc.sensor,
            one_way: desc.one_way,
            contact_events: desc.contact_events,
            hit_events: desc.hit_events,
            pre_solve: desc.pre_solve,
            sensor_events: desc.sensor_events,
            user_data: desc.user_data,
            chain,
            aabb,
            fat_aabb: fat,
            proxy: -1,
            tree,
            sensor_overlaps: Vec::new(),
        };
        let (index, generation) = self.shapes.insert(shape);
        let handle = ShapeHandle::from_parts(index, generation);
        if desc.sensor {
            self.sensors.push(index);
            self.sensors.sort_unstable();
        } else {
            let proxy = self.trees[tree as usize].create_proxy(fat, desc.filter.layer, index);
            if let Some(s) = self.shapes.at_mut(index) {
                s.proxy = proxy;
            }
            self.move_buffer.push(index);
        }
        if let Some(b) = self.body_mut(body) {
            b.shapes.push(handle);
        }
        if !self.update_mass(body.index()) {
            // Too heavy for the solver's range: take the shape back off.
            self.remove_shape_inner(handle, false);
            self.update_mass(body.index());
            return Err(Rigid2dError::InvalidShape);
        }
        // A body created asleep stays asleep while it is being built, so a
        // settled scene can be created settled.
        if self.body_ref(body).is_some_and(|b| b.ever_awake) {
            self.wake_island(body.index());
        }
        Ok(handle)
    }

    /// Removes a shape. Its contacts are reported as ended with the next
    /// step and the body's mass is recomputed.
    pub fn remove_shape(&mut self, shape: ShapeHandle) -> bool {
        if self.shape(shape).is_some_and(|s| s.chain.is_some()) {
            return false;
        }
        self.remove_shape_inner(shape, true)
    }

    fn remove_shape_inner(&mut self, shape: ShapeHandle, update_body: bool) -> bool {
        let Some(s) = self.shape(shape) else {
            return false;
        };
        let body = s.body;
        let index = shape.index();
        // Contacts of this shape.
        let contacts: Vec<u32> = self
            .body_ref(body)
            .map(|b| b.contacts.clone())
            .unwrap_or_default();
        for ci in contacts {
            let hit = self
                .contacts
                .at(ci)
                .is_some_and(|c| c.shape_a.index() == index || c.shape_b.index() == index);
            if hit {
                self.destroy_contact(ci, true, true);
            }
        }
        // Sensor bookkeeping.
        let Some(s) = self.shapes.get(index, shape.generation()) else {
            return false;
        };
        if s.sensor {
            for visitor in s.sensor_overlaps.clone() {
                let visitor_body = self
                    .shapes
                    .at(visitor)
                    .map_or(BodyHandle::INVALID, |v| v.body);
                self.events.pending_sensor_end.push(SensorEvent {
                    sensor: shape,
                    visitor: self.shape_handle(visitor),
                    sensor_body: body,
                    visitor_body,
                });
            }
            self.sensors.retain(|x| *x != index);
        } else {
            let (tree, proxy) = (s.tree, s.proxy);
            self.trees[tree as usize].destroy_proxy(proxy);
            for si in self.sensors.clone() {
                let Some(sensor) = self.shapes.at_mut(si) else {
                    continue;
                };
                if let Ok(pos) = sensor.sensor_overlaps.binary_search(&index) {
                    sensor.sensor_overlaps.remove(pos);
                    let sensor_body = sensor.body;
                    self.events.pending_sensor_end.push(SensorEvent {
                        sensor: self.shape_handle(si),
                        visitor: shape,
                        sensor_body,
                        visitor_body: body,
                    });
                }
            }
        }
        self.move_buffer.retain(|x| *x != index);
        self.shapes.remove(index, shape.generation());
        if let Some(b) = self.body_mut(body) {
            b.shapes.retain(|h| *h != shape);
        }
        if update_body {
            self.update_mass(body.index());
            self.wake_island(body.index());
        }
        true
    }

    /// Sets a shape's surface properties. Its existing contacts take the
    /// new combined values at once.
    pub fn set_shape_material(&mut self, shape: ShapeHandle, material: Material) -> bool {
        let Some(s) = self.shapes.get_mut(shape.index(), shape.generation()) else {
            return false;
        };
        s.material = material;
        let body = s.body;
        self.refresh_contact_surfaces(body.index(), shape.index());
        true
    }

    /// Sets a shape's collision filter. Contacts it no longer allows end;
    /// new ones form on the next step.
    pub fn set_shape_filter(&mut self, shape: ShapeHandle, filter: Filter) -> bool {
        let Some(s) = self.shapes.get_mut(shape.index(), shape.generation()) else {
            return false;
        };
        s.filter = filter;
        let (body, tree, proxy, sensor) = (s.body, s.tree, s.proxy, s.sensor);
        if !sensor {
            self.trees[tree as usize].set_layer(proxy, filter.layer);
            self.move_buffer.push(shape.index());
        }
        let contacts: Vec<u32> = self
            .body_ref(body)
            .map(|b| b.contacts.clone())
            .unwrap_or_default();
        for ci in contacts {
            let Some(c) = self.contacts.at(ci) else {
                continue;
            };
            if c.shape_a.index() != shape.index() && c.shape_b.index() != shape.index() {
                continue;
            }
            let (Some(a), Some(b)) = (
                self.shapes.at(c.shape_a.index()),
                self.shapes.at(c.shape_b.index()),
            ) else {
                continue;
            };
            if !a.filter.should_collide(b.filter) {
                self.destroy_contact(ci, true, true);
            }
        }
        self.wake_island(body.index());
        true
    }

    /// Sets a shape's density (kg/m²) and recomputes the body's mass.
    /// Returns `false` (and changes nothing) for a stale handle or when the
    /// body's mass or inertia would go beyond 2³¹ (kg, kg·m²).
    pub fn set_shape_density(&mut self, shape: ShapeHandle, density: Fixed) -> bool {
        let Some(s) = self.shapes.get_mut(shape.index(), shape.generation()) else {
            return false;
        };
        let old = s.density;
        s.density = density.max(Fixed::ZERO);
        let body = s.body;
        if !self.update_mass(body.index()) {
            if let Some(s) = self.shapes.get_mut(shape.index(), shape.generation()) {
                s.density = old;
            }
            self.update_mass(body.index());
            return false;
        }
        self.wake_island(body.index());
        true
    }

    fn refresh_contact_surfaces(&mut self, body: u32, shape: u32) {
        let contacts: Vec<u32> = self
            .bodies
            .at(body)
            .map(|b| b.contacts.clone())
            .unwrap_or_default();
        for ci in contacts {
            let Some(c) = self.contacts.at(ci) else {
                continue;
            };
            if c.shape_a.index() != shape && c.shape_b.index() != shape {
                continue;
            }
            let (Some(a), Some(b)) = (
                self.shapes.at(c.shape_a.index()),
                self.shapes.at(c.shape_b.index()),
            ) else {
                continue;
            };
            let surface = mix_surface(a, b);
            if let Some(c) = self.contacts.at_mut(ci) {
                c.surface = surface;
            }
        }
    }

    /// Recomputes a body's shape bounds after it moved, re-inserting proxies
    /// whose fat bounds no longer contain them.
    pub(crate) fn refresh_body_bounds(&mut self, bi: u32, force_move: bool) {
        let Some(body) = self.bodies.at(bi) else {
            return;
        };
        let xf = body.xf();
        let margin = self.margin_for(body.kind);
        let shapes = &body.shapes;
        for h in shapes {
            let Some(shape) = self.shapes.at_mut(h.index()) else {
                continue;
            };
            let aabb = shape.geometry.aabb_xf(&xf);
            shape.aabb = aabb;
            if shape.sensor {
                shape.fat_aabb = aabb;
                continue;
            }
            if force_move || !shape.fat_aabb.contains_aabb(aabb) {
                shape.fat_aabb = aabb.expand(margin);
                self.trees[shape.tree as usize].move_proxy(shape.proxy, shape.fat_aabb);
                self.move_buffer.push(h.index());
            }
        }
    }

    // ------------------------------------------------------------------
    // Chains.

    /// Creates a chain of smooth one-sided segments on a body.
    ///
    /// # Errors
    ///
    /// [`Rigid2dError::StaleBody`] for a stale body handle;
    /// [`Rigid2dError::InvalidChain`] for too few points or two consecutive
    /// points closer than the linear slop.
    pub fn create_chain(
        &mut self,
        body: BodyHandle,
        desc: &ChainDesc,
    ) -> Result<ChainHandle, Rigid2dError> {
        if self.body_ref(body).is_none() {
            return Err(Rigid2dError::StaleBody);
        }
        let n = desc.points.len();
        let min_points = if desc.looped { 3 } else { 2 };
        if n < min_points || !desc.points.iter().all(|p| valid_point(*p)) {
            return Err(Rigid2dError::InvalidChain);
        }
        let slop = self.config.linear_slop;
        let links = if desc.looped { n } else { n - 1 };
        for i in 0..links {
            let a = desc.points[i];
            let b = desc.points[(i + 1) % n];
            if (b - a).length() <= slop {
                return Err(Rigid2dError::InvalidChain);
            }
        }
        let (ci, cg) = self.chains.insert(Chain {
            body,
            shapes: Vec::with_capacity(links),
        });
        let chain = ChainHandle::from_parts(ci, cg);
        let p = &desc.points;
        for i in 0..links {
            let a = p[i];
            let b = p[(i + 1) % n];
            let (ghost1, ghost2) = if desc.looped {
                (p[(i + n - 1) % n], p[(i + 2) % n])
            } else {
                let g1 = if i == 0 { a - (b - a) } else { p[i - 1] };
                let g2 = if i + 2 < n { p[i + 2] } else { b + (b - a) };
                (g1, g2)
            };
            let geometry = Geometry::ChainSegment(ChainSegment {
                ghost1,
                segment: Segment::new(a, b),
                ghost2,
                chain: ci,
            });
            let mut shape_desc = ShapeDesc::new(geometry)
                .with_material(desc.material)
                .with_filter(desc.filter)
                .with_user_data(desc.user_data);
            shape_desc.density = Fixed::ZERO;
            shape_desc.contact_events = desc.contact_events;
            match self.create_shape_inner(body, &shape_desc, Some(chain)) {
                Ok(h) => {
                    if let Some(c) = self.chains.at_mut(ci) {
                        c.shapes.push(h);
                    }
                }
                Err(e) => {
                    self.remove_chain(chain);
                    return Err(e);
                }
            }
        }
        Ok(chain)
    }

    /// Removes a chain and its segments.
    pub fn remove_chain(&mut self, chain: ChainHandle) -> bool {
        let Some(c) = self.chains.remove(chain.index(), chain.generation()) else {
            return false;
        };
        for s in &c.shapes {
            self.remove_shape_inner(*s, false);
        }
        self.update_mass(c.body.index());
        self.wake_island(c.body.index());
        true
    }

    // ------------------------------------------------------------------
    // Joints.

    /// Creates a joint between two bodies. Unless the joint allows it, the
    /// two bodies stop colliding with each other.
    ///
    /// # Errors
    ///
    /// [`Rigid2dError::StaleBody`] for a stale body handle,
    /// [`Rigid2dError::SameBody`] when both handles name one body, and
    /// [`Rigid2dError::InvalidJoint`] for out-of-range parameters.
    pub fn create_joint(&mut self, desc: &JointDesc) -> Result<JointHandle, Rigid2dError> {
        if self.body_ref(desc.body_a).is_none() || self.body_ref(desc.body_b).is_none() {
            return Err(Rigid2dError::StaleBody);
        }
        let joint = Joint::new(desc)?;
        let (index, generation) = self.joints.insert(joint);
        let handle = JointHandle::from_parts(index, generation);
        if let Some(b) = self.body_mut(desc.body_a) {
            b.joints.push(handle);
        }
        if let Some(b) = self.body_mut(desc.body_b) {
            b.joints.push(handle);
        }
        if !desc.collide_connected {
            self.destroy_contacts_between(desc.body_a.index(), desc.body_b.index());
        }
        self.wake_island(desc.body_a.index());
        self.wake_island(desc.body_b.index());
        Ok(handle)
    }

    /// Removes a joint. Its bodies wake and may collide again.
    pub fn remove_joint(&mut self, joint: JointHandle) -> bool {
        let Some(j) = self.joints.remove(joint.index(), joint.generation()) else {
            return false;
        };
        let (a, b) = j.bodies();
        for body in [a, b] {
            if let Some(bd) = self.body_mut(body) {
                bd.joints.retain(|h| *h != joint);
            }
        }
        // Let the pair be found again by the broadphase.
        for body in [a, b] {
            let shapes: Vec<ShapeHandle> = self.body_shapes(body).to_vec();
            for s in shapes {
                if self.shape(s).is_some_and(|sh| !sh.sensor) {
                    self.move_buffer.push(s.index());
                }
            }
            self.wake_body(body);
        }
        true
    }

    /// Whether a joint keeps two bodies from colliding.
    pub(crate) fn joint_blocks(&self, a: u32, b: u32) -> bool {
        let (Some(ba), Some(bb)) = (self.bodies.at(a), self.bodies.at(b)) else {
            return false;
        };
        let (list, other) = if ba.joints.len() <= bb.joints.len() {
            (&ba.joints, b)
        } else {
            (&bb.joints, a)
        };
        list.iter().any(|h| {
            self.joint(*h).is_some_and(|j| {
                let (x, y) = j.bodies();
                (x.index() == other || y.index() == other) && !j.collide_connected
            })
        })
    }

    // ------------------------------------------------------------------
    // Contacts.

    /// Whether a contact between two shapes exists.
    pub(crate) fn contact_exists(&self, sa: u32, sb: u32) -> bool {
        let (Some(a), Some(b)) = (self.shapes.at(sa), self.shapes.at(sb)) else {
            return false;
        };
        let (Some(ba), Some(bb)) = (
            self.bodies.at(a.body.index()),
            self.bodies.at(b.body.index()),
        ) else {
            return false;
        };
        let list = if ba.contacts.len() <= bb.contacts.len() {
            &ba.contacts
        } else {
            &bb.contacts
        };
        list.iter().any(|ci| {
            self.contacts.at(*ci).is_some_and(|c| {
                let (x, y) = (c.shape_a.index(), c.shape_b.index());
                (x == sa && y == sb) || (x == sb && y == sa)
            })
        })
    }

    /// Creates the contact for a shape pair, primary shape first.
    pub(crate) fn create_contact(&mut self, sa: u32, sb: u32) {
        let (Some(a), Some(b)) = (self.shapes.at(sa), self.shapes.at(sb)) else {
            return;
        };
        let Some(swap) = crate::manifold::pair_order(&a.geometry, &b.geometry) else {
            return;
        };
        let (sa, sb, a, b) = if swap { (sb, sa, b, a) } else { (sa, sb, a, b) };
        let one_way = if a.one_way {
            1
        } else if b.one_way {
            2
        } else {
            0
        };
        let contact = Contact {
            shape_a: self.shape_handle(sa),
            shape_b: self.shape_handle(sb),
            body_a: a.body,
            body_b: b.body,
            manifold: Manifold::default(),
            cache: SimplexCache::default(),
            surface: mix_surface(a, b),
            touching: false,
            enabled: true,
            one_way_pass: false,
            one_way,
            touch_events: a.contact_events || b.contact_events,
            hit_events: a.hit_events || b.hit_events,
            pre_solve: a.pre_solve || b.pre_solve,
        };
        let (body_a, body_b) = (a.body, b.body);
        let (ci, _) = self.contacts.insert(contact);
        if let Some(b) = self.body_mut(body_a) {
            b.contacts.push(ci);
        }
        if let Some(b) = self.body_mut(body_b) {
            b.contacts.push(ci);
        }
    }

    /// Destroys a contact. A touching contact with events on is reported as
    /// ended: with the next step when `pending`, in this step otherwise.
    pub(crate) fn destroy_contact(&mut self, ci: u32, pending: bool, wake: bool) {
        let gen_ = self.contacts.generation(ci);
        let Some(c) = self.contacts.remove(ci, gen_) else {
            return;
        };
        for body in [c.body_a, c.body_b] {
            if let Some(b) = self.body_mut(body) {
                if let Some(pos) = b.contacts.iter().position(|x| *x == ci) {
                    b.contacts.remove(pos);
                }
            }
        }
        if c.touching && c.touch_events {
            let e = ContactEndEvent {
                shape_a: c.shape_a,
                shape_b: c.shape_b,
                body_a: c.body_a,
                body_b: c.body_b,
            };
            if pending {
                self.events.pending_end.push(e);
            } else {
                self.events.end.push(e);
            }
        }
        if wake && c.touching {
            self.wake_body(c.body_a);
            self.wake_body(c.body_b);
        }
    }

    pub(crate) fn destroy_body_contacts(&mut self, bi: u32, pending: bool) {
        let contacts: Vec<u32> = self
            .bodies
            .at(bi)
            .map(|b| b.contacts.clone())
            .unwrap_or_default();
        for ci in contacts {
            self.destroy_contact(ci, pending, true);
        }
    }

    fn destroy_contacts_between(&mut self, a: u32, b: u32) {
        let contacts: Vec<u32> = self
            .bodies
            .at(a)
            .map(|x| x.contacts.clone())
            .unwrap_or_default();
        for ci in contacts {
            let between = self.contacts.at(ci).is_some_and(|c| {
                let (x, y) = (c.body_a.index(), c.body_b.index());
                (x == a && y == b) || (x == b && y == a)
            });
            if between {
                self.destroy_contact(ci, true, false);
            }
        }
    }

    /// Puts a body's island to sleep now.
    pub(crate) fn sleep_island(&mut self, start: u32) {
        let mut stack = core::mem::take(&mut self.island);
        let mut members = core::mem::take(&mut self.scratch2);
        stack.clear();
        members.clear();
        stack.push(start);
        while let Some(bi) = stack.pop() {
            if members.contains(&bi) {
                continue;
            }
            let Some(body) = self.bodies.at(bi) else {
                continue;
            };
            if body.kind == BodyKind::Static {
                continue;
            }
            members.push(bi);
            if body.kind != BodyKind::Dynamic {
                continue;
            }
            for ci in &body.contacts {
                if let Some(c) = self.contacts.at(*ci) {
                    if c.touching {
                        let other = if c.body_a.index() == bi {
                            c.body_b
                        } else {
                            c.body_a
                        };
                        if self
                            .bodies
                            .at(other.index())
                            .is_some_and(|o| o.kind == BodyKind::Dynamic)
                        {
                            stack.push(other.index());
                        }
                    }
                }
            }
            for jh in &body.joints {
                if let Some(j) = self.joint(*jh) {
                    let (a, b) = j.bodies();
                    let other = if a.index() == bi { b } else { a };
                    if self
                        .bodies
                        .at(other.index())
                        .is_some_and(|o| o.kind == BodyKind::Dynamic)
                    {
                        stack.push(other.index());
                    }
                }
            }
        }
        for bi in &members {
            if let Some(b) = self.bodies.at_mut(*bi) {
                b.awake = false;
                b.v = V2::ZERO;
                b.w = Fine::ZERO;
                b.force = V2::ZERO;
                b.torque = Fine::ZERO;
                b.sleep_time = Fixed::ZERO;
            }
        }
        self.island = stack;
        self.scratch2 = members;
    }
}

/// The broadphase tree for a body kind.
pub(crate) fn tree_of(kind: BodyKind) -> TreeKind {
    match kind {
        BodyKind::Static => TreeKind::Static,
        BodyKind::Kinematic => TreeKind::Kinematic,
        BodyKind::Dynamic => TreeKind::Dynamic,
    }
}

/// The combined surface of two shapes.
pub(crate) fn mix_surface(a: &Shape, b: &Shape) -> Surface {
    let ma = a.material;
    let mb = b.material;
    let rolling = ma.rolling_resistance.max(mb.rolling_resistance)
        * a.geometry.rolling_radius().max(b.geometry.rolling_radius());
    Surface {
        friction: crate::shape::Combine::mix(
            ma.friction,
            ma.friction_combine,
            mb.friction,
            mb.friction_combine,
        ),
        restitution: crate::shape::Combine::mix(
            ma.restitution,
            ma.restitution_combine,
            mb.restitution,
            mb.restitution_combine,
        ),
        rolling_resistance: rolling,
        tangent_speed: ma.tangent_speed + mb.tangent_speed,
    }
}

impl JointDesc {
    /// The joint description with both anchors placed at a world point and
    /// the reference angle taken from the bodies' current angles. Stale
    /// handles leave the description unchanged.
    #[must_use]
    pub fn at_world(mut self, world: &World, anchor: Vec2) -> Self {
        let (Some(a), Some(b)) = (world.body_ref(self.body_a), world.body_ref(self.body_b)) else {
            return self;
        };
        self.local_anchor_a = a.transform().inverse_apply(anchor);
        self.local_anchor_b = b.transform().inverse_apply(anchor);
        self.reference_angle = b.angle - a.angle;
        self
    }
}
