//! One emitter at run time: a fixed-capacity structure-of-arrays pool,
//! the spawner that fills it, and the modules that move it.
//!
//! Every array is allocated when the emitter is built and never grows;
//! a step allocates nothing. The update is a handful of linear passes,
//! one per enabled module, each reading only the arrays it needs.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "counts and table indices are small non-negative integers by construction"
)]

use std::sync::Arc;

use renew_math::{Aabb3, Quat, Vec3};
use renew_rng::{Rng, Seed, StreamId};

use crate::desc::{Attractor, Collider, CollisionDesc, EmitterDesc, SimulationSpace, SubTrigger};
use crate::noise;
use crate::shape::{self, normalize_or};
use crate::trail::TrailStore;
use crate::value::{ColorLut, ScalarLut};

/// Air movement particles can be carried by.
#[derive(Clone, Copy, Default)]
pub enum Wind<'a> {
    /// Still air.
    #[default]
    None,
    /// The same velocity everywhere, metres per second.
    Uniform(Vec3),
    /// A velocity per world position — gusts, a fan, a passing vehicle.
    Field(&'a dyn Fn(Vec3) -> Vec3),
}

impl core::fmt::Debug for Wind<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::None => f.write_str("None"),
            Self::Uniform(velocity) => f.debug_tuple("Uniform").field(velocity).finish(),
            Self::Field(_) => f.write_str("Field(..)"),
        }
    }
}

/// The world an effect is stepped in: what the caller knows that the
/// effect's data cannot.
#[derive(Clone, Copy)]
pub struct Environment<'a> {
    /// Gravity, metres per second squared; each emitter scales it.
    pub gravity: Vec3,
    /// Air movement.
    pub wind: Wind<'a>,
    /// Ground height at a world `(x, z)`, for emitters that collide
    /// with the ground.
    pub ground: Option<&'a dyn Fn(f32, f32) -> f32>,
    /// The ground's surface normal at a world `(x, z)`, when the caller
    /// knows it; `None` derives it from two more height samples.
    pub ground_normal: Option<&'a dyn Fn(f32, f32) -> Vec3>,
    /// Solids in world space this step, for emitters that collide with
    /// the environment.
    pub colliders: &'a [Collider],
    /// Attractor points in world space this step, felt by every
    /// emitter.
    pub attractors: &'a [Attractor],
    /// Where the viewer is, for distance culling and level of detail;
    /// `None` disables both.
    pub viewer: Option<Vec3>,
}

impl Default for Environment<'_> {
    /// Earth gravity, still air, no ground, no solids, no viewer.
    fn default() -> Self {
        Self {
            gravity: Vec3::new(0.0, -9.81, 0.0),
            wind: Wind::None,
            ground: None,
            ground_normal: None,
            colliders: &[],
            attractors: &[],
            viewer: None,
        }
    }
}

impl core::fmt::Debug for Environment<'_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Environment")
            .field("gravity", &self.gravity)
            .field("wind", &self.wind)
            .field("ground", &self.ground.is_some())
            .field("ground_normal", &self.ground_normal.is_some())
            .field("colliders", &self.colliders.len())
            .field("attractors", &self.attractors.len())
            .field("viewer", &self.viewer)
            .finish()
    }
}

// Salts naming each module's per-particle random draw.
const SALT_GRAVITY: u32 = 1;
const SALT_COLOR: u32 = 2;
const SALT_ALPHA: u32 = 3;
const SALT_SIZE: u32 = 4;
const SALT_SIZE_X: u32 = 5;
const SALT_SIZE_Y: u32 = 6;
const SALT_VELOCITY: u32 = 7;
const SALT_SPEED: u32 = 10;
const SALT_SPIN: u32 = 11;
const SALT_TURBULENCE: u32 = 12;
const SALT_LIMIT: u32 = 13;

/// Sub-emitter triggers queued per emitter between dispatches, at most.
const MAX_EVENTS: usize = 1024;

/// The longest stretch of time one simulation step covers, seconds. A
/// longer update is split into sub-steps of at most this length.
pub const MAX_STEP: f32 = 0.1;

/// The most sub-steps one update is split into. An update longer than
/// `MAX_STEP * MAX_SUBSTEPS` is split into this many equal, longer
/// steps, so the work an update does stays bounded however long the
/// stall before it was.
pub const MAX_SUBSTEPS: u32 = 16;

/// The most particles one emitter holds, whatever its description asks
/// for (about 370 MB of pool).
pub const MAX_CAPACITY: u32 = 1 << 22;

/// Loop cycles one step walks through firing bursts; whole cycles past
/// this are skipped without firing (their time still passes).
const MAX_CYCLES: u32 = 32;

/// Burst batches one step walks, across every burst and cycle; batches
/// past this in one step are skipped (their time still passes), so a
/// timeline of many dense bursts costs bounded work per step.
const MAX_STEP_BATCHES: u32 = 4096;

/// How many sub-steps of at most [`MAX_STEP`] cover `dt`, at most
/// `most` (and at least one).
pub(crate) fn substeps(dt: f32, most: u32) -> u32 {
    if dt > MAX_STEP {
        ((dt / MAX_STEP).ceil() as u32).clamp(1, most.max(1))
    } else {
        1
    }
}

/// Batches one burst fires per cycle per step, at most.
const MAX_BATCHES: u32 = 1024;

/// `value` when finite, else `fallback`.
#[inline]
fn finite_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() { value } else { fallback }
}

/// `value` when finite and not negative, else zero.
#[inline]
fn non_negative(value: f32) -> f32 {
    if value.is_finite() {
        value.max(0.0)
    } else {
        0.0
    }
}

/// `value` inside `0.0..=1.0`; NaN reads as zero.
#[inline]
fn unit_interval(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(0.0, 1.0)
    }
}

/// The description with its capacity capped at [`MAX_CAPACITY`] and
/// every number the step divides by, raises to a power or treats as a
/// rate brought into the range the step assumes:
/// drags, wind, collision response and rates are finite and not
/// negative, fractions lie in `0.0..=1.0`. Effects built in code and
/// effects read from files go through the same gate.
fn sanitized(desc: &EmitterDesc) -> EmitterDesc {
    let mut desc = desc.clone();
    desc.capacity = desc.capacity.min(MAX_CAPACITY);
    desc.start_delay = non_negative(desc.start_delay);
    desc.duration = finite_or(desc.duration, 1.0).max(1.0e-4);
    desc.spawn.rate_over_distance = non_negative(desc.spawn.rate_over_distance);
    for burst in &mut desc.spawn.bursts {
        burst.time = non_negative(burst.time);
        burst.interval = non_negative(burst.interval);
        burst.probability = unit_interval(burst.probability);
    }
    desc.shape_offset = desc.shape_offset.map(|v| finite_or(v, 0.0));
    desc.wrap_volume = desc.wrap_volume.map(|half| half.map(non_negative));
    let init = &mut desc.init;
    init.spread = non_negative(init.spread);
    init.randomize_direction = unit_interval(init.randomize_direction);
    init.inherit_velocity = finite_or(init.inherit_velocity, 0.0);
    init.velocity = init.velocity.map(|v| finite_or(v, 0.0));
    init.flip_rotation = unit_interval(init.flip_rotation);
    let forces = &mut desc.forces;
    forces.acceleration = forces.acceleration.map(|v| finite_or(v, 0.0));
    forces.drag = non_negative(forces.drag);
    forces.drag_by_size = non_negative(forces.drag_by_size);
    forces.radial = finite_or(forces.radial, 0.0);
    forces.orbital = finite_or(forces.orbital, 0.0);
    forces.wind = non_negative(forces.wind);
    if let Some(turbulence) = &mut forces.turbulence {
        turbulence.strength = finite_or(turbulence.strength, 0.0);
        turbulence.frequency = finite_or(turbulence.frequency, 0.0);
        turbulence.scroll = finite_or(turbulence.scroll, 0.0);
    }
    if let Some(limit) = &mut forces.speed_limit {
        limit.dampen = unit_interval(limit.dampen);
    }
    for attractor in &mut forces.attractors {
        attractor.strength = finite_or(attractor.strength, 0.0);
        attractor.radius = non_negative(attractor.radius);
        attractor.kill_radius = non_negative(attractor.kill_radius);
    }
    for vortex in &mut forces.vortices {
        vortex.swirl = finite_or(vortex.swirl, 0.0);
        vortex.pull = finite_or(vortex.pull, 0.0);
        vortex.lift = finite_or(vortex.lift, 0.0);
        vortex.radius = non_negative(vortex.radius);
    }
    if let Some(collision) = &mut desc.collision {
        collision.bounce = non_negative(collision.bounce);
        collision.dampen = unit_interval(collision.dampen);
        collision.lifetime_loss = non_negative(collision.lifetime_loss);
        collision.radius_scale = non_negative(collision.radius_scale);
        collision.min_kill_speed = non_negative(collision.min_kill_speed);
    }
    for sub in &mut desc.sub_emitters {
        sub.probability = unit_interval(sub.probability);
        sub.inherit_velocity = finite_or(sub.inherit_velocity, 0.0);
    }
    if let Some(trail) = &mut desc.trail {
        trail.lifetime = non_negative(trail.lifetime);
        trail.min_vertex_distance = non_negative(trail.min_vertex_distance);
        trail.width = non_negative(trail.width);
    }
    if let Some(book) = &mut desc.render.flipbook {
        book.cycles = finite_or(book.cycles, 1.0);
        book.fps = finite_or(book.fps, 0.0);
    }
    desc.lod.cull_distance = non_negative(desc.lod.cull_distance);
    desc.lod.lod_start = non_negative(desc.lod.lod_start);
    desc.lod.min_rate_scale = non_negative(desc.lod.min_rate_scale);
    desc
}

/// An emitter description with every per-particle curve baked.
#[derive(Debug)]
pub(crate) struct Compiled {
    pub desc: EmitterDesc,
    gravity: ScalarLut,
    color: Option<ColorLut>,
    alpha: Option<ScalarLut>,
    size: Option<ScalarLut>,
    size_x: Option<ScalarLut>,
    size_y: Option<ScalarLut>,
    velocity: Option<[ScalarLut; 3]>,
    speed: Option<ScalarLut>,
    spin: Option<ScalarLut>,
    turbulence: Option<ScalarLut>,
    speed_limit: Option<ScalarLut>,
    pub trail_style: Option<crate::ribbon::StyleLut>,
    /// Speed range start, one over its width, then the tables.
    by_speed: Option<(f32, f32, Option<ColorLut>, Option<ScalarLut>)>,
    births: bool,
    deaths: bool,
    hits: bool,
}

impl Compiled {
    pub fn new(desc: &EmitterDesc) -> Self {
        let desc = &sanitized(desc);
        let over = &desc.over_life;
        let bake = |value: &Option<renew_curve::MinMaxCurve>| value.as_ref().map(ScalarLut::bake);
        let has = |trigger: SubTrigger| desc.sub_emitters.iter().any(|sub| sub.trigger == trigger);
        let gravity = ScalarLut::bake(&desc.forces.gravity_scale);
        Self {
            gravity,
            color: over.color.as_ref().map(ColorLut::bake),
            alpha: bake(&over.alpha),
            size: bake(&over.size),
            size_x: bake(&over.size_x),
            size_y: bake(&over.size_y),
            velocity: over.velocity.as_ref().map(|axes| {
                [
                    ScalarLut::bake(&axes[0]),
                    ScalarLut::bake(&axes[1]),
                    ScalarLut::bake(&axes[2]),
                ]
            }),
            speed: bake(&over.speed),
            spin: bake(&over.angular_velocity),
            turbulence: desc
                .forces
                .turbulence
                .as_ref()
                .and_then(|turbulence| turbulence.over_life.as_ref())
                .map(ScalarLut::bake),
            speed_limit: desc
                .forces
                .speed_limit
                .as_ref()
                .map(|limit| ScalarLut::bake(&limit.limit)),
            by_speed: desc.by_speed.as_ref().map(|by| {
                let (low, high) = by.range;
                let width = high - low;
                (
                    low,
                    if width.abs() > 1.0e-6 {
                        1.0 / width
                    } else {
                        0.0
                    },
                    by.color.as_ref().map(ColorLut::bake_gradient),
                    by.size.as_ref().map(ScalarLut::bake_curve),
                )
            }),
            trail_style: desc
                .trail
                .as_ref()
                .map(|trail| crate::ribbon::StyleLut::bake(&trail.style)),
            births: has(SubTrigger::Birth),
            deaths: has(SubTrigger::Death),
            hits: has(SubTrigger::Collision),
            desc: desc.clone(),
        }
    }
}

/// A sub-emitter trigger waiting to be dispatched: which link fired,
/// and where the parent particle was (world space).
#[derive(Clone, Copy, Debug)]
pub(crate) struct SpawnEvent {
    pub sub: u32,
    pub position: Vec3,
    pub velocity: Vec3,
    /// The colour the parent particle was born with.
    pub color: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
struct BurstState {
    next: f32,
    done: u32,
}

/// One emitter of a playing effect: its particles and its place on the
/// timeline.
///
/// Particle data is exposed as parallel slices in pool order —
/// [`Self::positions`], [`Self::sizes`], [`Self::colors`] and so on —
/// which is what a renderer packs from and what a caller with its own
/// drawing reads.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent facts about the emitter's state, each read on its own"
)]
pub struct EmitterInstance {
    compiled: Arc<Compiled>,
    rng: Rng,
    pos: Vec<Vec3>,
    vel: Vec<Vec3>,
    age: Vec<f32>,
    inv_life: Vec<f32>,
    size0: Vec<[f32; 2]>,
    size: Vec<[f32; 2]>,
    rot: Vec<f32>,
    spin: Vec<f32>,
    color0: Vec<[f32; 4]>,
    color: Vec<[f32; 4]>,
    seed: Vec<u32>,
    /// Positions before this step's motion, for swept collision; empty
    /// (and never allocated) for an emitter without collision.
    prev: Vec<Vec3>,
    trail: Option<TrailStore>,
    events: Vec<SpawnEvent>,
    /// The most triggers `events` holds between dispatches.
    event_cap: usize,
    bursts: Vec<BurstState>,
    /// A particle was killed this step and waits to be retired.
    killed: bool,
    /// The first update has not run yet (a prewarm is still due).
    fresh: bool,
    time: f32,
    clock: f32,
    delay_left: f32,
    rate_carry: f32,
    distance_carry: f32,
    cycle_random: f32,
    rate_scale: f32,
    emission_scale: f32,
    tint: [f32; 4],
    scale: f32,
    emitting: bool,
    culled: bool,
    teleported: bool,
    position: Vec3,
    prev_position: Vec3,
    rotation: Quat,
    velocity: Vec3,
    bounds: Option<(Vec3, Vec3)>,
}

impl core::fmt::Debug for EmitterInstance {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("EmitterInstance")
            .field("name", &self.compiled.desc.name)
            .field("live", &self.pos.len())
            .field("capacity", &self.compiled.desc.capacity)
            .field("emitting", &self.emitting)
            .finish_non_exhaustive()
    }
}

#[inline]
fn v3(a: [f32; 3]) -> Vec3 {
    Vec3::new(a[0], a[1], a[2])
}

impl EmitterInstance {
    /// A standalone emitter for `desc`, seeded so the same seed and the
    /// same sequence of calls reproduce the same particles. Emission
    /// starts on the first [`Self::update`].
    #[must_use]
    pub fn new(desc: &EmitterDesc, seed: Seed) -> Self {
        Self::from_compiled(
            Arc::new(Compiled::new(desc)),
            seed,
            StreamId::from_name("emitter"),
        )
    }

    pub(crate) fn from_compiled(compiled: Arc<Compiled>, seed: Seed, stream: StreamId) -> Self {
        let capacity = compiled.desc.capacity as usize;
        let trail = compiled.desc.trail.as_ref().map(|trail| {
            // Trails that outlive their particles are kept in as many
            // orphan rings as there are particles, within reason.
            let orphans = if trail.die_with_particle || trail.connect {
                0
            } else {
                capacity.min(1024)
            };
            TrailStore::new(capacity, trail.max_points.clamp(2, 1024) as usize, orphans)
        });
        // One step can trigger each link at most once per particle born,
        // dying or hitting, so a small emitter needs a small queue.
        let event_cap = if compiled.births || compiled.deaths || compiled.hits {
            capacity
                .saturating_mul(compiled.desc.sub_emitters.len())
                .clamp(1, MAX_EVENTS)
        } else {
            0
        };
        let events = Vec::with_capacity(event_cap);
        let prev = if compiled.desc.collision.is_some() {
            Vec::with_capacity(capacity)
        } else {
            Vec::new()
        };
        let bursts = compiled
            .desc
            .spawn
            .bursts
            .iter()
            .map(|burst| BurstState {
                next: burst.time,
                done: 0,
            })
            .collect();
        let mut emitter = Self {
            rng: Rng::new(seed, stream),
            pos: Vec::with_capacity(capacity),
            vel: Vec::with_capacity(capacity),
            age: Vec::with_capacity(capacity),
            inv_life: Vec::with_capacity(capacity),
            size0: Vec::with_capacity(capacity),
            size: Vec::with_capacity(capacity),
            rot: Vec::with_capacity(capacity),
            spin: Vec::with_capacity(capacity),
            color0: Vec::with_capacity(capacity),
            color: Vec::with_capacity(capacity),
            seed: Vec::with_capacity(capacity),
            prev,
            trail,
            events,
            event_cap,
            bursts,
            killed: false,
            fresh: true,
            time: 0.0,
            clock: 0.0,
            delay_left: compiled.desc.start_delay,
            rate_carry: 0.0,
            distance_carry: 0.0,
            cycle_random: 0.5,
            rate_scale: 1.0,
            emission_scale: 1.0,
            tint: [1.0; 4],
            scale: 1.0,
            emitting: true,
            culled: false,
            teleported: true,
            position: Vec3::ZERO,
            prev_position: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            velocity: Vec3::ZERO,
            bounds: None,
            compiled,
        };
        emitter.cycle_random = emitter.unit();
        emitter
    }

    /// Clear every particle, forget any tint, emission scale and size
    /// scale, and
    /// rewind to the start of the timeline with a new seed — how a
    /// pooled instance is reused without allocating.
    pub fn restart(&mut self, seed: Seed, stream: StreamId) {
        self.rng = Rng::new(seed, stream);
        self.clear();
        self.clock = 0.0;
        self.rate_scale = 1.0;
        self.emission_scale = 1.0;
        self.tint = [1.0; 4];
        self.scale = 1.0;
        self.culled = false;
        self.teleported = true;
        self.fresh = true;
        self.velocity = Vec3::ZERO;
        self.rewind();
    }

    /// Return to the start of the timeline — delay, cycle and bursts —
    /// keeping the particles already alive.
    pub fn rewind(&mut self) {
        self.time = 0.0;
        self.delay_left = self.compiled.desc.start_delay;
        self.rate_carry = 0.0;
        self.distance_carry = 0.0;
        self.emitting = true;
        let compiled = Arc::clone(&self.compiled);
        for (state, burst) in self.bursts.iter_mut().zip(&compiled.desc.spawn.bursts) {
            *state = BurstState {
                next: burst.time,
                done: 0,
            };
        }
        self.cycle_random = self.unit();
    }

    /// Bring a looping, prewarmed emitter into flow in place, in
    /// `environment`, so it appears to have been running for a whole
    /// cycle. Only the end of the cycle leaves anything alive, so only
    /// that stretch is simulated — the longest particle life (plus the
    /// trail's) and a margin, at most the cycle — in at most 240 steps,
    /// with the timeline carried to the matching place first; the work
    /// does not grow with the cycle's length. A prewarm is never culled:
    /// it fills the emitter for whenever it is next seen. Sub-emitter
    /// triggers raised while prewarming are dropped: the emitters they
    /// feed start empty and fill in their own time.
    ///
    /// The first [`Self::update`] that finds the emitter within its cull
    /// distance calls this with its own environment, so a caller only
    /// calls it to prewarm somewhere else.
    pub fn prewarm(&mut self, environment: &Environment<'_>) {
        self.fresh = false;
        let compiled = Arc::clone(&self.compiled);
        let desc = &compiled.desc;
        if !(desc.looping && desc.prewarm) {
            return;
        }
        let environment = if self.cull_state(environment).0 {
            Environment {
                viewer: None,
                ..*environment
            }
        } else {
            *environment
        };
        let duration = desc.duration.max(1.0e-3);
        let trail = desc.trail.as_ref().map_or(0.0, |trail| trail.lifetime);
        let longest = desc.init.lifetime.max_magnitude().max(1.0e-4) + trail;
        // NaN or infinity (a curve-built lifetime) reads as the whole cycle.
        let window = (longest * 1.1 + 0.1).min(duration);
        let steps = ((window * 30.0).ceil() as u32).clamp(1, 240);
        let dt = window / steps as f32;
        self.delay_left = 0.0;
        self.skip_to(duration - window);
        for _ in 0..steps {
            self.advance(dt, &environment, 1);
            self.events.clear();
        }
    }

    /// Carry the timeline to `time` within the cycle without spawning:
    /// bursts due before it count as fired.
    fn skip_to(&mut self, time: f32) {
        // NaN, zero and negative times leave the timeline at its start.
        if time.is_nan() || time <= 0.0 {
            return;
        }
        let compiled = Arc::clone(&self.compiled);
        for (state, burst) in self.bursts.iter_mut().zip(&compiled.desc.spawn.bursts) {
            if burst.time >= time {
                continue;
            }
            if burst.interval > 0.0 {
                let mut passed = ((time - burst.time) / burst.interval).ceil();
                if burst.cycles != 0 {
                    passed = passed.min(burst.cycles as f32);
                }
                // Saturating: past u32::MAX only "spent or not" matters.
                state.done = passed as u32;
                state.next = burst.time + passed * burst.interval;
            } else {
                state.done = 1;
                state.next = f32::INFINITY;
            }
        }
        self.time = time;
    }

    /// Whether `environment`'s viewer is beyond the cull distance, and
    /// the spawn-rate scale its distance gives (emission scale
    /// included).
    fn cull_state(&self, environment: &Environment<'_>) -> (bool, f32) {
        let lod = self.compiled.desc.lod;
        let mut rate = self.emission_scale;
        if let (Some(viewer), true) = (environment.viewer, lod.cull_distance > 0.0) {
            let distance = (viewer - self.position).length();
            if distance > lod.cull_distance {
                return (true, rate);
            } else if distance > lod.lod_start && lod.cull_distance > lod.lod_start {
                let f = (distance - lod.lod_start) / (lod.cull_distance - lod.lod_start);
                rate *= 1.0 + (lod.min_rate_scale - 1.0) * f;
            }
        }
        (false, rate)
    }

    /// The description this emitter runs.
    #[must_use]
    pub fn desc(&self) -> &EmitterDesc {
        &self.compiled.desc
    }

    /// How many particles are alive.
    #[must_use]
    pub fn live(&self) -> u32 {
        self.pos.len() as u32
    }

    /// Particle centres, in the simulation space: world coordinates for
    /// a world-space emitter, the emitter's own frame for a local one
    /// (see [`Self::origin`] and [`Self::orientation`]).
    #[must_use]
    pub fn positions(&self) -> &[Vec3] {
        &self.pos
    }

    /// Particle velocities, metres per second, in the simulation space.
    #[must_use]
    pub fn velocities(&self) -> &[Vec3] {
        &self.vel
    }

    /// Current width and height of each particle, metres.
    #[must_use]
    pub fn sizes(&self) -> &[[f32; 2]] {
        &self.size
    }

    /// Current colour of each particle: linear RGBA, straight alpha.
    #[must_use]
    pub fn colors(&self) -> &[[f32; 4]] {
        &self.color
    }

    /// Current angle of each particle, radians.
    #[must_use]
    pub fn rotations(&self) -> &[f32] {
        &self.rot
    }

    /// Seconds each particle has lived.
    #[must_use]
    pub fn ages(&self) -> &[f32] {
        &self.age
    }

    /// One over each particle's lifetime, so `age * inverse_lifetime`
    /// is its progress from `0.0` to `1.0`.
    #[must_use]
    pub fn inverse_lifetimes(&self) -> &[f32] {
        &self.inv_life
    }

    /// Each particle's stable random seed — what per-particle choices
    /// such as a flipbook's start frame derive from.
    #[must_use]
    pub fn seeds(&self) -> &[u32] {
        &self.seed
    }

    /// Seconds this emitter has been simulated.
    #[must_use]
    pub fn clock(&self) -> f32 {
        self.clock
    }

    /// The emitter's world position.
    #[must_use]
    pub fn origin(&self) -> Vec3 {
        self.position
    }

    /// The emitter's world rotation.
    #[must_use]
    pub fn orientation(&self) -> Quat {
        self.rotation
    }

    /// Whether particles are stored in the emitter's own frame.
    #[must_use]
    pub fn is_local(&self) -> bool {
        self.compiled.desc.space == SimulationSpace::Local
    }

    /// Whether the emitter is still on its timeline (it may be spawning
    /// nothing right now, between bursts or before its delay).
    #[must_use]
    pub fn is_emitting(&self) -> bool {
        self.emitting
    }

    /// Whether anything remains: still emitting, particles alive, or
    /// trails their particles left behind not yet faded.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.emitting
            || !self.pos.is_empty()
            || self.trail.as_ref().is_some_and(TrailStore::has_orphans)
    }

    /// Whether the last update found the emitter beyond its cull
    /// distance.
    #[must_use]
    pub fn is_culled(&self) -> bool {
        self.culled
    }

    /// The world-space box around every live particle and every trail
    /// point as of the last update, padded by particle size and trail
    /// width; `None` when there is nothing to draw.
    #[must_use]
    pub fn bounds(&self) -> Option<Aabb3> {
        self.bounds.map(|(min, max)| Aabb3::new(min, max))
    }

    /// Move the emitter. Motion between updates feeds rate-over-distance
    /// spawning, inherited velocity and sub-step spawn placement. A
    /// position or rotation that is not finite is ignored (the emitter
    /// stays where it was).
    pub fn set_transform(&mut self, position: Vec3, rotation: Quat) {
        if let Some((position, rotation)) = sane_pose(position, rotation) {
            self.position = position;
            self.rotation = rotation;
        }
    }

    /// Move the emitter without it counting as motion: no particles
    /// from distance, no inherited velocity, no smear between the old
    /// place and the new. A pose that is not finite is ignored.
    pub fn teleport(&mut self, position: Vec3, rotation: Quat) {
        if let Some((position, rotation)) = sane_pose(position, rotation) {
            self.position = position;
            self.prev_position = position;
            self.rotation = rotation;
            self.teleported = true;
        }
    }

    /// Scale how much the timeline spawns from now on — rates, distance
    /// spawning and burst sizes alike. How a caller ties emission to
    /// something continuous: wheel slip, engine load, wind strength.
    pub fn set_emission_scale(&mut self, scale: f32) {
        self.emission_scale = if scale.is_finite() {
            scale.max(0.0)
        } else {
            0.0
        };
    }

    /// Multiply the birth colour of particles spawned from now on —
    /// the surface underfoot, the team, the material struck. Particles
    /// already alive keep the colour they were born with. A component
    /// that is not finite reads as one.
    pub fn set_tint(&mut self, tint: [f32; 4]) {
        self.tint = tint.map(|v| finite_or(v, 1.0));
    }

    /// Scale the emitter as a whole for particles spawned from now on:
    /// the shape, the particles' size and their starting velocity all
    /// grow by `scale`, so the same effect serves a small impact and a
    /// large one. Forces are not scaled.
    pub fn set_scale(&mut self, scale: f32) {
        self.scale = if scale.is_finite() {
            scale.max(0.0)
        } else {
            1.0
        };
    }

    /// Stop spawning; live particles finish their lives.
    pub fn stop_emitting(&mut self) {
        self.emitting = false;
    }

    /// Remove every particle at once.
    pub fn clear(&mut self) {
        self.pos.clear();
        self.vel.clear();
        self.age.clear();
        self.inv_life.clear();
        self.size0.clear();
        self.size.clear();
        self.rot.clear();
        self.spin.clear();
        self.color0.clear();
        self.color.clear();
        self.seed.clear();
        self.prev.clear();
        self.events.clear();
        self.killed = false;
        if let Some(trail) = &mut self.trail {
            trail.clear();
        }
        self.bounds = None;
    }

    /// Spawn `count` particles now from the emitter's shape, on top of
    /// whatever its timeline spawns. Saturates at capacity.
    pub fn emit(&mut self, count: u32) {
        let compiled = Arc::clone(&self.compiled);
        let origin = if self.is_local() {
            Vec3::ZERO
        } else {
            self.position
        };
        for _ in 0..count {
            if !self.spawn(&compiled, origin, Vec3::ZERO, 0.0) {
                break;
            }
        }
    }

    /// Spawn `count` particles with the shape centred on a world
    /// position, each starting with `velocity` (world space) on top of
    /// its own — how sub-emitters fire, and how a caller places impacts.
    pub fn emit_at(&mut self, position: Vec3, velocity: Vec3, count: u32) {
        let compiled = Arc::clone(&self.compiled);
        let (origin, inherit) = if self.is_local() {
            let inverse = self.rotation.conjugate();
            (
                inverse.rotate(position - self.position),
                inverse.rotate(velocity),
            )
        } else {
            (position, velocity)
        };
        for _ in 0..count {
            if !self.spawn(&compiled, origin, inherit, 0.0) {
                break;
            }
        }
    }

    /// [`Self::emit_at`] with the new particles' birth colour multiplied
    /// by `tint` (on top of any [`Self::set_tint`]) — children taking
    /// their parent's colour.
    pub fn emit_at_tinted(&mut self, position: Vec3, velocity: Vec3, count: u32, tint: [f32; 4]) {
        let own = self.tint;
        let tint = tint.map(|v| finite_or(v, 1.0));
        self.tint = [
            own[0] * tint[0],
            own[1] * tint[1],
            own[2] * tint[2],
            own[3] * tint[3],
        ];
        self.emit_at(position, velocity, count);
        self.tint = own;
    }

    /// Tessellate every particle's trail into rows facing `camera`
    /// (world space), appended to `out`: the particle itself is the
    /// head of its trail. Does nothing for an emitter without trails.
    #[allow(
        clippy::too_many_lines,
        reason = "three strip sources — joined particles, live trails, orphaned trails — feeding one builder"
    )]
    pub fn tessellate_trails(
        &self,
        camera: Vec3,
        scratch: &mut crate::ribbon::StripScratch,
        out: &mut Vec<crate::ribbon::RibbonRow>,
    ) {
        use crate::ribbon::{StripParams, StripPoint, build_strip};
        let c = &*self.compiled;
        let (Some(store), Some(trail), Some(lut)) = (&self.trail, &c.desc.trail, &c.trail_style)
        else {
            return;
        };
        let local = self.is_local();
        if trail.connect {
            // One ribbon through the particles themselves, youngest
            // first.
            scratch.order.clear();
            scratch.order.extend(0..self.live());
            let ages = &self.age;
            scratch
                .order
                .sort_unstable_by(|a, b| ages[*a as usize].total_cmp(&ages[*b as usize]));
            scratch.points.clear();
            let mut walked = 0.0;
            let mut previous = None;
            for &index in &scratch.order {
                let i = index as usize;
                let p = self.world_of(local, self.pos[i]);
                if let Some(before) = previous {
                    walked += (p - before).length();
                }
                previous = Some(p);
                scratch.points.push(StripPoint {
                    position: p,
                    normal: Vec3::ZERO,
                    color: if trail.inherit_color {
                        self.color[i]
                    } else {
                        [1.0; 4]
                    },
                    width: self.size[i][0],
                    age: (self.age[i] * self.inv_life[i]).clamp(0.0, 1.0),
                    distance: walked,
                });
            }
            let params = StripParams {
                style: &trail.style,
                lut,
                width: trail.width,
                offset: 0.0,
                camera,
            };
            build_strip(&scratch.points, &params, out);
            scratch.points.clear();
            return;
        }
        let lifetime = trail.lifetime.max(1.0e-4);
        for index in 0..self.pos.len() {
            let laid = store.len(index);
            if laid == 0 {
                continue;
            }
            let color = if trail.inherit_color {
                self.color[index]
            } else {
                [1.0; 4]
            };
            let head = self.world_of(local, self.pos[index]);
            scratch.points.clear();
            scratch.points.push(StripPoint {
                position: head,
                normal: Vec3::ZERO,
                color,
                width: 1.0,
                age: 0.0,
                distance: 0.0,
            });
            let mut walked = 0.0;
            let mut previous = head;
            for k in 0..laid {
                let (p, stamp) = store.point(index, k);
                let p = self.world_of(local, p);
                walked += (p - previous).length();
                previous = p;
                scratch.points.push(StripPoint {
                    position: p,
                    normal: Vec3::ZERO,
                    color,
                    width: 1.0,
                    age: (self.clock - stamp) / lifetime,
                    distance: walked,
                });
            }
            // A full ring drops its oldest point when the next is laid:
            // the tail is drawn retreating toward that moment, by how far
            // the particle has come toward laying it.
            let full_cut = if laid >= store.ring() && trail.min_vertex_distance > 0.0 {
                let newest = self.world_of(local, store.point(index, 0).0);
                (head - newest).length() / trail.min_vertex_distance
            } else {
                0.0
            };
            retract_tail(&mut scratch.points, full_cut);
            let params = StripParams {
                style: &trail.style,
                lut,
                width: trail.width * self.size[index][0],
                offset: 0.0,
                camera,
            };
            build_strip(&scratch.points, &params, out);
        }
        // Trails left behind by particles that have died.
        for slot in 0..store.orphan_slots() {
            let (laid, color, width) = store.orphan_info(slot);
            if laid < 2 {
                continue;
            }
            scratch.points.clear();
            let mut walked = 0.0;
            let mut previous = None;
            for k in 0..laid {
                let (p, stamp) = store.orphan_point(slot, k);
                let p = self.world_of(local, p);
                if let Some(before) = previous {
                    walked += (p - before).length();
                }
                previous = Some(p);
                scratch.points.push(StripPoint {
                    position: p,
                    normal: Vec3::ZERO,
                    color,
                    width: 1.0,
                    age: (self.clock - stamp) / lifetime,
                    distance: walked,
                });
            }
            retract_tail(&mut scratch.points, 0.0);
            let params = StripParams {
                style: &trail.style,
                lut,
                width,
                offset: 0.0,
                camera,
            };
            build_strip(&scratch.points, &params, out);
        }
        scratch.points.clear();
    }

    pub(crate) fn events_mut(&mut self) -> &mut Vec<SpawnEvent> {
        &mut self.events
    }

    #[inline]
    fn unit(&mut self) -> f32 {
        (self.rng.next_u32() >> 8) as f32 * (1.0 / 16_777_216.0)
    }

    /// Advance the emitter by `dt` seconds: age and retire particles,
    /// apply forces, move, collide, spawn, then evaluate size and
    /// colour for drawing.
    ///
    /// A `dt` that is not finite or is negative counts as zero. A `dt`
    /// longer than [`MAX_STEP`] is simulated in sub-steps (at most
    /// [`MAX_SUBSTEPS`]), with the emitter's motion spread across them,
    /// so a long frame neither tunnels nor fills the pool with
    /// particles that are already dead. Particles killed during the
    /// step (by a collision, an attractor) are retired in the same
    /// update, before they are drawn again. A particle whose position
    /// or velocity is no longer finite (a NaN from a wind field, say)
    /// is retired without triggering anything.
    pub fn update(&mut self, dt: f32, environment: &Environment<'_>) {
        self.advance(dt, environment, MAX_SUBSTEPS);
    }

    /// [`Self::update`] split into at most `max_steps` sub-steps. An
    /// effect instance splits long updates itself (one sub-step here at
    /// a time) so it can hand sub-emitter triggers on between them.
    pub(crate) fn advance(&mut self, dt: f32, environment: &Environment<'_>, max_steps: u32) {
        let (culled, rate_scale) = self.cull_state(environment);
        if self.fresh && !culled {
            self.prewarm(environment);
        }
        let compiled = Arc::clone(&self.compiled);
        let c = &*compiled;
        let lod = c.desc.lod;
        let dt = non_negative(dt);

        self.velocity = if dt > 0.0 && !self.teleported {
            (self.position - self.prev_position) * (1.0 / dt)
        } else {
            Vec3::ZERO
        };
        if self.teleported {
            self.prev_position = self.position;
        }

        self.culled = culled;
        self.rate_scale = rate_scale;
        if self.culled && lod.pause_when_culled {
            self.prev_position = self.position;
            self.teleported = false;
            return;
        }

        let steps = substeps(dt, max_steps);
        let h = dt / steps as f32;
        let (from, to) = (self.prev_position, self.position);
        for step in 0..steps {
            if steps > 1 {
                // The emitter's motion is spread across the sub-steps.
                self.prev_position = if step == 0 {
                    from
                } else {
                    from.lerp(to, step as f32 / steps as f32)
                };
                self.position = if step + 1 == steps {
                    to
                } else {
                    from.lerp(to, (step + 1) as f32 / steps as f32)
                };
            }
            self.step(c, h, environment);
        }
        self.evaluate(c);
        self.update_trails(c);
        self.update_bounds(c);
        self.prev_position = self.position;
        self.teleported = false;
    }

    /// One simulation step of `dt` seconds (at most [`MAX_STEP`] unless
    /// the update was split as far as it may be).
    fn step(&mut self, c: &Compiled, dt: f32, environment: &Environment<'_>) {
        self.clock += dt;
        if dt > 0.0 {
            for age in &mut self.age {
                *age += dt;
            }
            self.retire(c);
            let collision = c.desc.collision.as_ref();
            if collision.is_some() {
                self.prev.clear();
                self.prev.extend_from_slice(&self.pos);
            }
            self.apply_forces(c, dt, environment);
            self.integrate(c, dt);
            if let Some(collision) = collision {
                self.collide(c, collision, dt, environment);
            }
            self.wrap(c);
            if self.killed {
                self.killed = false;
                self.retire(c);
            }
        }
        // Culled emitters keep their place on the timeline, bursts
        // included, so a one-shot still ends and a burst is not skipped
        // when it comes back into range.
        let silent = self.culled;
        self.emit_step(c, dt, silent);
    }

    fn world_of(&self, local: bool, p: Vec3) -> Vec3 {
        if local {
            self.rotation.rotate(p) + self.position
        } else {
            p
        }
    }

    fn push_event(
        &mut self,
        c: &Compiled,
        trigger: SubTrigger,
        position: Vec3,
        velocity: Vec3,
        color: [f32; 4],
    ) {
        for (index, sub) in c.desc.sub_emitters.iter().enumerate() {
            if sub.trigger != trigger || self.events.len() >= self.event_cap {
                continue;
            }
            if sub.probability < 1.0 && self.unit() >= sub.probability {
                continue;
            }
            self.events.push(SpawnEvent {
                sub: index as u32,
                position,
                velocity,
                color,
            });
        }
    }

    fn remove(&mut self, index: usize) {
        self.pos.swap_remove(index);
        self.vel.swap_remove(index);
        self.age.swap_remove(index);
        self.inv_life.swap_remove(index);
        self.size0.swap_remove(index);
        self.size.swap_remove(index);
        self.rot.swap_remove(index);
        self.spin.swap_remove(index);
        self.color0.swap_remove(index);
        self.color.swap_remove(index);
        self.seed.swap_remove(index);
        if let Some(trail) = &mut self.trail {
            trail.swap_remove(index);
        }
    }

    /// Retire every particle at or past the end of its life, and every
    /// killed one (age set to infinity): firing death triggers and
    /// leaving trails behind.
    fn retire(&mut self, c: &Compiled) {
        let local = self.is_local();
        // Backwards, so a swap_remove never skips the element swapped
        // into the hole — it has already been visited.
        let mut index = self.pos.len();
        while index > 0 {
            index -= 1;
            // Written so NaN retires: a killed particle with an endless
            // life is `inf * 0`.
            let progress = self.age[index] * self.inv_life[index];
            if progress >= 1.0 || progress.is_nan() {
                if c.deaths {
                    let position = self.world_of(local, self.pos[index]);
                    let velocity = if local {
                        self.rotation.rotate(self.vel[index])
                    } else {
                        self.vel[index]
                    };
                    self.push_event(c, SubTrigger::Death, position, velocity, self.color0[index]);
                }
                if let (Some(store), Some(trail)) = (&mut self.trail, &c.desc.trail)
                    && !trail.die_with_particle
                    && !trail.connect
                {
                    // Close the trail at the particle's last place, then
                    // leave it behind.
                    store.update(index, self.pos[index], self.clock, 0.0, trail.lifetime);
                    let color = if trail.inherit_color {
                        self.color[index]
                    } else {
                        [1.0; 4]
                    };
                    store.orphan(index, color, trail.width * self.size[index][0]);
                }
                self.remove(index);
            }
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one short loop per force, kept together so the order forces apply in is readable in one place"
    )]
    fn apply_forces(&mut self, c: &Compiled, dt: f32, environment: &Environment<'_>) {
        let forces = &c.desc.forces;
        let local = self.is_local();
        let inverse = self.rotation.conjugate();
        let rotation = self.rotation;
        let position = self.position;
        let to_sim = |v: Vec3| if local { inverse.rotate(v) } else { v };
        // Emitter-relative things live at the origin of a local space
        // and at the emitter's pose in world space.
        let place = |offset: [f32; 3]| {
            if local {
                v3(offset)
            } else {
                rotation.rotate(v3(offset)) + position
            }
        };
        let orient = |axis: [f32; 3]| {
            let axis = normalize_or(v3(axis), Vec3::Y);
            if local { axis } else { rotation.rotate(axis) }
        };
        let count = self.pos.len();

        // Gravity and constant acceleration.
        let gravity = to_sim(environment.gravity);
        let acceleration = v3(forces.acceleration) * dt;
        if let Some(scale) = c.gravity.constant {
            let delta = gravity * (scale * dt) + acceleration;
            if delta != Vec3::ZERO {
                for velocity in &mut self.vel {
                    *velocity += delta;
                }
            }
        } else {
            for i in 0..count {
                let t = self.age[i] * self.inv_life[i];
                let scale = c.gravity.eval(t, self.seed[i], SALT_GRAVITY);
                self.vel[i] += gravity * (scale * dt) + acceleration;
            }
        }

        // Radial and orbital acceleration about the emitter.
        if forces.radial != 0.0 || forces.orbital != 0.0 {
            let centre = place([0.0; 3]);
            let axis = orient(forces.orbital_axis);
            let (radial, orbital) = (forces.radial * dt, forces.orbital * dt);
            for (velocity, p) in self.vel.iter_mut().zip(&self.pos) {
                let offset = *p - centre;
                let outward = normalize_or(offset, Vec3::ZERO);
                let around = normalize_or(axis.cross(offset), Vec3::ZERO);
                *velocity += outward * radial + around * orbital;
            }
        }

        // Vortices.
        for vortex in &forces.vortices {
            let centre = place(vortex.position);
            let axis = orient(vortex.axis);
            for (velocity, p) in self.vel.iter_mut().zip(&self.pos) {
                let offset = *p - centre;
                let radial = offset - axis * offset.dot(axis);
                let distance = radial.length();
                if distance < 1.0e-5 {
                    continue;
                }
                let falloff = if vortex.radius > 0.0 {
                    (1.0 - distance / vortex.radius).max(0.0)
                } else {
                    1.0
                };
                let outward = radial * (1.0 / distance);
                let push =
                    axis.cross(outward) * vortex.swirl - outward * vortex.pull + axis * vortex.lift;
                *velocity += push * (falloff * dt);
            }
        }

        // Attractors: the effect's own, then the environment's.
        let attract = |centre: Vec3, attractor: &Attractor, this: &mut Self| {
            for i in 0..this.pos.len() {
                let offset = centre - this.pos[i];
                let distance = offset.length();
                if distance < attractor.kill_radius {
                    this.age[i] = f32::INFINITY;
                    this.killed = true;
                    continue;
                }
                if distance < 1.0e-5 || (attractor.radius > 0.0 && distance > attractor.radius) {
                    continue;
                }
                let falloff = if attractor.radius > 0.0 {
                    1.0 - distance / attractor.radius
                } else {
                    1.0
                };
                this.vel[i] += offset * (attractor.strength * falloff * dt / distance);
            }
        };
        for attractor in &forces.attractors {
            attract(place(attractor.position), attractor, self);
        }
        for attractor in environment.attractors {
            let world = v3(attractor.position);
            let centre = if local {
                inverse.rotate(world - position)
            } else {
                world
            };
            attract(centre, attractor, self);
        }

        // Turbulence.
        if let Some(turbulence) = &forces.turbulence {
            let drift = self.clock * turbulence.scroll;
            let offset = Vec3::new(drift * 0.61, drift, drift * 0.37);
            let frequency = turbulence.frequency;
            let strength = turbulence.strength * dt;
            for i in 0..count {
                let scale = match &c.turbulence {
                    Some(lut) => lut.eval(
                        self.age[i] * self.inv_life[i],
                        self.seed[i],
                        SALT_TURBULENCE,
                    ),
                    None => 1.0,
                };
                let flow = noise::curl_fbm(self.pos[i] * frequency + offset, turbulence.octaves);
                self.vel[i] += flow * (strength * scale);
            }
        }

        // Wind: velocity relaxes toward the air's.
        if forces.wind > 0.0 {
            let blend = 1.0 - 1.0 / (1.0 + forces.wind * dt);
            match environment.wind {
                Wind::None => {}
                Wind::Uniform(air) => {
                    let air = to_sim(air);
                    for velocity in &mut self.vel {
                        *velocity += (air - *velocity) * blend;
                    }
                }
                Wind::Field(field) => {
                    for i in 0..count {
                        let air = to_sim(field(self.world_of(local, self.pos[i])));
                        let velocity = self.vel[i];
                        self.vel[i] = velocity + (air - velocity) * blend;
                    }
                }
            }
        }

        // Drag.
        if forces.drag_by_size > 0.0 {
            for (velocity, size) in self.vel.iter_mut().zip(&self.size) {
                let k = forces.drag + forces.drag_by_size * size[0] * size[1];
                *velocity *= 1.0 / (1.0 + k * dt);
            }
        } else if forces.drag > 0.0 {
            let factor = 1.0 / (1.0 + forces.drag * dt);
            for velocity in &mut self.vel {
                *velocity *= factor;
            }
        }

        // Speed limit.
        if let (Some(limit), Some(lut)) = (&forces.speed_limit, &c.speed_limit) {
            let keep = (1.0 - limit.dampen.clamp(0.0, 1.0)).powf(dt * 60.0);
            for i in 0..count {
                let cap = lut.eval(self.age[i] * self.inv_life[i], self.seed[i], SALT_LIMIT);
                let speed_squared = self.vel[i].length_squared();
                if speed_squared > cap * cap && speed_squared > 0.0 {
                    let speed = speed_squared.sqrt();
                    let target = cap + (speed - cap) * keep;
                    self.vel[i] *= target / speed;
                }
            }
        }
    }

    fn integrate(&mut self, c: &Compiled, dt: f32) {
        let count = self.pos.len();
        if c.velocity.is_none() && c.speed.is_none() {
            for (p, velocity) in self.pos.iter_mut().zip(&self.vel) {
                *p += *velocity * dt;
            }
        } else {
            for i in 0..count {
                let t = self.age[i] * self.inv_life[i];
                let seed = self.seed[i];
                let scale = c
                    .speed
                    .as_ref()
                    .map_or(1.0, |lut| lut.eval(t, seed, SALT_SPEED));
                let extra = c.velocity.as_ref().map_or(Vec3::ZERO, |axes| {
                    Vec3::new(
                        axes[0].eval(t, seed, SALT_VELOCITY),
                        axes[1].eval(t, seed, SALT_VELOCITY + 1),
                        axes[2].eval(t, seed, SALT_VELOCITY + 2),
                    )
                });
                self.pos[i] += (self.vel[i] * scale + extra) * dt;
            }
        }
        if let Some(lut) = &c.spin {
            for i in 0..count {
                let extra = lut.eval(self.age[i] * self.inv_life[i], self.seed[i], SALT_SPIN);
                self.rot[i] += (self.spin[i] + extra) * dt;
            }
        } else {
            for (angle, spin) in self.rot.iter_mut().zip(&self.spin) {
                *angle += *spin * dt;
            }
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one particle's whole contact resolution — colliders, ground, response — read in one place"
    )]
    fn collide(
        &mut self,
        c: &Compiled,
        collision: &CollisionDesc,
        dt: f32,
        environment: &Environment<'_>,
    ) {
        let local = self.is_local();
        let inverse = self.rotation.conjugate();
        let extra: &[Collider] = if collision.environment {
            environment.colliders
        } else {
            &[]
        };
        let ground = if collision.ground {
            environment.ground
        } else {
            None
        };
        if collision.colliders.is_empty() && extra.is_empty() && ground.is_none() {
            return;
        }
        // An approach no faster than what the particle's own weight
        // (gravity at its own scale plus the emitter's constant
        // acceleration), pressing into this surface, adds in one step is
        // a particle resting, not hitting: it is held out of the surface
        // without being charged a hit, and slides with friction applied
        // as a rate. Weight does not press into a wall or a ceiling, so
        // a slow hit there is a hit.
        let gravity = environment.gravity;
        let acceleration = if local {
            self.rotation.rotate(v3(c.desc.forces.acceleration))
        } else {
            v3(c.desc.forces.acceleration)
        };
        let constant_weight = c
            .gravity
            .constant
            .map(|scale| gravity * scale + acceleration);
        // `dampen` is what one hit takes; resting contact takes it per
        // sixtieth of a second, so friction does not depend on the
        // frame rate.
        let resting_keep = (1.0 - collision.dampen).powf(dt * 60.0);
        let mut index = self.pos.len();
        while index > 0 {
            index -= 1;
            let radius = self.size[index][0].max(self.size[index][1]) * collision.radius_scale;
            let (mut p, mut v, start) = if local {
                (
                    self.rotation.rotate(self.pos[index]) + self.position,
                    self.rotation.rotate(self.vel[index]),
                    self.rotation.rotate(self.prev[index]) + self.position,
                )
            } else {
                (self.pos[index], self.vel[index], self.prev[index])
            };
            let mut touched = false;
            let mut hit: Option<Vec3> = None;
            let (progress, seed) = (self.age[index] * self.inv_life[index], self.seed[index]);
            let weight = || {
                constant_weight.unwrap_or_else(|| {
                    gravity * c.gravity.eval(progress, seed, SALT_GRAVITY) + acceleration
                })
            };
            let mut respond = |normal: Vec3, depth: f32, p: &mut Vec3, v: &mut Vec3| {
                *p += normal * depth;
                touched = true;
                let into = v.dot(normal);
                if into < 0.0 {
                    let along = *v - normal * into;
                    // NaN (a NaN gravity) reads as no press.
                    let press = (-weight().dot(normal)).max(0.0);
                    let resting = press * dt * 1.5 + 1.0e-3;
                    if into < -resting {
                        *v = along * (1.0 - collision.dampen) - normal * (into * collision.bounce);
                        hit = Some(normal);
                    } else {
                        *v = along * resting_keep;
                    }
                }
            };
            for collider in collision.colliders.iter().chain(extra) {
                // The motion this step is traced, so a fast particle
                // cannot pass through a thin solid between two steps.
                if let Some((normal, at)) = sweep(collider, start, p, radius) {
                    p = at;
                    respond(normal, 0.0, &mut p, &mut v);
                } else if let Some((normal, depth)) = penetration(collider, p, radius, p - start) {
                    respond(normal, depth, &mut p, &mut v);
                }
            }
            if let Some(height) = ground {
                let surface = height(p.x, p.z);
                if p.y - radius < surface {
                    let normal = if let Some(normal) = environment.ground_normal {
                        normalize_or(normal(p.x, p.z), Vec3::Y)
                    } else {
                        // Forward differences from the height already
                        // taken: two more samples.
                        let e = radius.max(0.05);
                        normalize_or(
                            Vec3::new(
                                surface - height(p.x + e, p.z),
                                e,
                                surface - height(p.x, p.z + e),
                            ),
                            Vec3::Y,
                        )
                    };
                    let depth = (surface + radius - p.y) * normal.y.max(0.0);
                    if depth.is_finite() {
                        respond(normal, depth, &mut p, &mut v);
                    }
                }
            }
            if !touched {
                continue;
            }
            if local {
                self.pos[index] = inverse.rotate(p - self.position);
                self.vel[index] = inverse.rotate(v);
            } else {
                self.pos[index] = p;
                self.vel[index] = v;
            }
            if hit.is_some() {
                if c.hits {
                    self.push_event(c, SubTrigger::Collision, p, v, self.color0[index]);
                }
                let slow = v.length_squared() < collision.min_kill_speed * collision.min_kill_speed;
                if collision.kill || slow {
                    self.age[index] = f32::INFINITY;
                    self.killed = true;
                } else if collision.lifetime_loss > 0.0 && self.inv_life[index] > 0.0 {
                    // An endless life loses nothing to a fraction.
                    self.age[index] += collision.lifetime_loss / self.inv_life[index];
                    self.killed = true;
                }
            }
        }
    }

    /// Wrap particles into the wrap volume: a box around the shape's
    /// centre (the emitter's pose plus the shape offset), in the
    /// simulation space. A particle that wraps starts a new trail, so
    /// its trail does not streak across the volume.
    fn wrap(&mut self, c: &Compiled) {
        let Some(half) = c.desc.wrap_volume else {
            return;
        };
        let centre = if self.is_local() {
            v3(c.desc.shape_offset)
        } else {
            self.position + self.rotation.rotate(v3(c.desc.shape_offset))
        };
        // Only a coordinate outside the box is moved, so particles
        // inside keep their exact positions.
        let wrap = |value: &mut f32, centre: f32, half: f32| -> bool {
            let outside = half > 0.0 && (*value < centre - half || *value > centre + half);
            if outside {
                *value = centre + (*value - centre + half).rem_euclid(2.0 * half) - half;
            }
            outside
        };
        for (index, p) in self.pos.iter_mut().enumerate() {
            let x = wrap(&mut p.x, centre.x, half[0]);
            let y = wrap(&mut p.y, centre.y, half[1]);
            let z = wrap(&mut p.z, centre.z, half[2]);
            if (x || y || z)
                && let Some(store) = &mut self.trail
            {
                store.reset(index);
            }
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "the timeline walk is one sequence: delay, continuous spawning, bursts, cycle end"
    )]
    fn emit_step(&mut self, c: &Compiled, step: f32, silent: bool) {
        if !self.emitting {
            return;
        }
        let desc = &c.desc;
        let mut dt = step;
        if self.delay_left > 0.0 {
            self.delay_left -= dt;
            if self.delay_left > 0.0 {
                return;
            }
            dt = (-self.delay_left).min(step);
            self.delay_left = 0.0;
        }
        // Seconds of the step that passed before the delay ran out.
        let lead = step - dt;
        let local = self.is_local();
        let duration = desc.duration.max(1.0e-4);
        let start = self.time;

        // Continuous emission, spread across the part of the step the
        // emitter is active in and along its path, so a fast emitter
        // leaves an even stream and a one-shot that ends mid-step does
        // not smear births past its end.
        let active = if desc.looping {
            dt
        } else {
            (duration - start).clamp(0.0, dt)
        };
        let inherit = if local {
            Vec3::ZERO
        } else {
            self.velocity * desc.init.inherit_velocity
        };
        if !silent {
            let progress = (start / duration).min(1.0);
            let rate = non_negative(
                desc.spawn
                    .rate_over_time
                    .evaluate(progress, self.cycle_random),
            );
            self.rate_carry += rate * self.rate_scale * active;
            if active > 0.0 && desc.spawn.rate_over_distance > 0.0 {
                let moved = (self.position - self.prev_position).length();
                self.distance_carry += moved * desc.spawn.rate_over_distance * self.rate_scale;
            }
            let due_time = self.rate_carry.floor();
            self.rate_carry -= due_time;
            let due_distance = self.distance_carry.floor();
            self.distance_carry -= due_distance;
            if !self.rate_carry.is_finite() || !self.distance_carry.is_finite() {
                self.rate_carry = 0.0;
                self.distance_carry = 0.0;
            }
            // Saturating; births that cannot fit are the oldest of the
            // step, so the youngest are the ones spawned.
            let due = non_negative(due_time + due_distance).min(u32::MAX as f32) as u32;
            let room = (desc.capacity as usize).saturating_sub(self.pos.len()) as u32;
            for index in due.saturating_sub(room)..due {
                // When in the step this particle is born.
                let fraction = (index as f32 + 0.5) / due as f32;
                let born = lead + fraction * active;
                let origin = if local {
                    Vec3::ZERO
                } else if step > 0.0 {
                    self.prev_position + (self.position - self.prev_position) * (born / step)
                } else {
                    self.position
                };
                if !self.spawn(c, origin, inherit, (step - born).max(0.0)) {
                    break;
                }
            }
        }

        // Bursts, walking the timeline across however many cycle ends
        // this step crosses.
        let origin = if local { Vec3::ZERO } else { self.position };
        let mut end = start + dt;
        let mut cycles = 0;
        let mut budget = MAX_STEP_BATCHES;
        loop {
            let reach = end.min(duration);
            for index in 0..self.bursts.len() {
                let burst = desc.spawn.bursts[index];
                for _ in 0..MAX_BATCHES {
                    if budget == 0 {
                        break;
                    }
                    budget -= 1;
                    let state = self.bursts[index];
                    let spent = burst.cycles != 0 && state.done >= burst.cycles;
                    if spent || state.next > reach {
                        break;
                    }
                    self.bursts[index].done += 1;
                    self.bursts[index].next = if burst.interval > 0.0 {
                        state.next + burst.interval
                    } else {
                        f32::INFINITY
                    };
                    if silent || (burst.probability < 1.0 && self.unit() >= burst.probability) {
                        continue;
                    }
                    let (low, high) = (
                        burst.count.0.min(burst.count.1),
                        burst.count.0.max(burst.count.1),
                    );
                    let span = (high - low) as f32 + 1.0;
                    let amount = low + ((self.unit() * span) as u32).min(high - low);
                    let amount = (amount as f32 * self.rate_scale).round() as u32;
                    for _ in 0..amount {
                        if !self.spawn(c, origin, inherit, 0.0) {
                            break;
                        }
                    }
                }
            }
            if end < duration {
                break;
            }
            if !desc.looping {
                end = duration;
                self.emitting = false;
                break;
            }
            end -= duration;
            for (state, burst) in self.bursts.iter_mut().zip(&desc.spawn.bursts) {
                *state = BurstState {
                    next: burst.time,
                    done: 0,
                };
            }
            self.cycle_random = self.unit();
            cycles += 1;
            if cycles >= MAX_CYCLES && end >= duration {
                // Whole cycles past the bound pass without firing; the
                // phase within the cycle is kept.
                end = end.rem_euclid(duration);
            }
        }
        self.time = end.min(duration);
    }

    /// Spawn one particle with the shape centred on `origin` (simulation
    /// space), `inherit` added to its velocity, already `pre` seconds
    /// old. Answers whether there was room.
    #[allow(
        clippy::similar_names,
        reason = "position and rotation, local and world, are the words for these things"
    )]
    fn spawn(&mut self, c: &Compiled, origin: Vec3, inherit: Vec3, pre: f32) -> bool {
        let desc = &c.desc;
        if self.pos.len() >= desc.capacity as usize {
            return false;
        }
        let init = &desc.init;
        let local = self.is_local();
        let progress = (self.time / desc.duration.max(1.0e-4)).clamp(0.0, 1.0);
        let rng = &mut self.rng;
        let mut unit = || (rng.next_u32() >> 8) as f32 * (1.0 / 16_777_216.0);

        let (local_position, mut direction) = shape::sample(&desc.shape, &mut unit);
        if init.spread > 0.0 {
            direction = shape::cone_around(direction, init.spread, &mut unit);
        }
        if init.randomize_direction > 0.0 {
            let random = shape::unit_sphere(&mut unit);
            direction = normalize_or(
                direction.lerp(random, init.randomize_direction.min(1.0)),
                direction,
            );
        }
        let speed = init.speed.evaluate(progress, unit());
        let local_velocity = direction * speed + v3(init.velocity);
        let local_position = local_position + v3(desc.shape_offset);
        let lifetime = init.lifetime.evaluate(progress, unit()).max(1.0e-4);
        if pre >= lifetime {
            // Born and already dead within the step: there was room, but
            // nothing to show.
            return true;
        }
        let width = init.size.evaluate(progress, unit());
        let height = match &init.size_y {
            Some(value) => value.evaluate(progress, unit()),
            None => width,
        };
        let mut rotation = init.rotation.evaluate(progress, unit());
        let mut spin = init.angular_velocity.evaluate(progress, unit());
        if init.flip_rotation > 0.0 && unit() < init.flip_rotation {
            rotation = -rotation;
            spin = -spin;
        }
        let born = crate::value::rgba_of(&init.color, progress, unit());
        let tint = self.tint;
        let color = [
            born[0] * tint[0],
            born[1] * tint[1],
            born[2] * tint[2],
            born[3] * tint[3],
        ];
        let seed = rng.next_u32();
        let scale = self.scale;
        let (local_position, local_velocity) = (local_position * scale, local_velocity * scale);
        let (width, height) = (width * scale, height * scale);

        let (position, velocity) = if local {
            (origin + local_position, local_velocity + inherit)
        } else {
            (
                origin + self.rotation.rotate(local_position),
                self.rotation.rotate(local_velocity) + inherit,
            )
        };
        let position = position + velocity * pre;
        self.pos.push(position);
        self.vel.push(velocity);
        self.age.push(pre);
        self.inv_life.push(1.0 / lifetime);
        self.size0.push([width, height]);
        self.size.push([width, height]);
        self.rot.push(rotation + spin * pre);
        self.spin.push(spin);
        self.color0.push(color);
        self.color.push(color);
        self.seed.push(seed);
        if let Some(trail) = &mut self.trail {
            trail.push_particle();
        }
        if c.births {
            let world = self.world_of(local, position);
            let world_velocity = if local {
                self.rotation.rotate(velocity)
            } else {
                velocity
            };
            self.push_event(c, SubTrigger::Birth, world, world_velocity, color);
        }
        true
    }

    /// Size and colour for drawing, and the bounds of what is alive.
    #[allow(
        clippy::many_single_char_names,
        reason = "t, x, y, p and c[olour] are the conventional names for exactly these"
    )]
    fn evaluate(&mut self, c: &Compiled) {
        // A particle that left the finite numbers (a NaN wind, a solid
        // at infinity) can neither be drawn nor recover: it is dropped
        // quietly, with no trigger and no trail left behind.
        let mut index = self.pos.len();
        while index > 0 {
            index -= 1;
            if !(self.pos[index].is_finite() && self.vel[index].is_finite()) {
                self.remove(index);
            }
        }
        let count = self.pos.len();
        let (speed_low, speed_scale, speed_color, speed_size) = match &c.by_speed {
            Some((low, scale, color, size)) => (*low, *scale, color.as_ref(), size.as_ref()),
            None => (0.0, 0.0, None, None),
        };
        if c.size.is_some() || c.size_x.is_some() || c.size_y.is_some() || speed_size.is_some() {
            for i in 0..count {
                let t = self.age[i] * self.inv_life[i];
                let seed = self.seed[i];
                let both = c
                    .size
                    .as_ref()
                    .map_or(1.0, |lut| lut.eval(t, seed, SALT_SIZE));
                let x = c
                    .size_x
                    .as_ref()
                    .map_or(1.0, |lut| lut.eval(t, seed, SALT_SIZE_X));
                let y = c
                    .size_y
                    .as_ref()
                    .map_or(1.0, |lut| lut.eval(t, seed, SALT_SIZE_Y));
                let both = match speed_size {
                    Some(lut) => {
                        let s = (self.vel[i].length() - speed_low) * speed_scale;
                        both * lut.eval(s, 0, 0)
                    }
                    None => both,
                };
                self.size[i] = [self.size0[i][0] * both * x, self.size0[i][1] * both * y];
            }
        }
        if c.color.is_some() || c.alpha.is_some() || speed_color.is_some() {
            for i in 0..count {
                let t = self.age[i] * self.inv_life[i];
                let seed = self.seed[i];
                let mut color = self.color0[i];
                if let Some(lut) = speed_color {
                    let s = (self.vel[i].length() - speed_low) * speed_scale;
                    let m = lut.eval(s, 0, 0);
                    color = [
                        color[0] * m[0],
                        color[1] * m[1],
                        color[2] * m[2],
                        color[3] * m[3],
                    ];
                }
                if let Some(lut) = &c.color {
                    let m = lut.eval(t, seed, SALT_COLOR);
                    color = [
                        color[0] * m[0],
                        color[1] * m[1],
                        color[2] * m[2],
                        color[3] * m[3],
                    ];
                }
                if let Some(lut) = &c.alpha {
                    color[3] *= lut.eval(t, seed, SALT_ALPHA);
                }
                self.color[i] = color;
            }
        }
    }

    /// The bounds of what is drawn: every live particle and every trail
    /// point (its own or one left behind), padded by particle size and
    /// trail width. Never a box with `min > max`.
    fn update_bounds(&mut self, c: &Compiled) {
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        let mut pad = 0.0f32;
        let mut widest = 0.0f32;
        for (p, size) in self.pos.iter().zip(&self.size) {
            min = min.min(*p);
            max = max.max(*p);
            pad = pad.max(size[0]).max(size[1]);
            widest = widest.max(size[0]);
        }
        if let (Some(store), Some(trail)) = (&self.trail, &c.desc.trail) {
            store.extend_bounds(&mut min, &mut max, &mut pad);
            pad = pad.max(trail.width * widest);
        }
        if !(min.x <= max.x && min.y <= max.y && min.z <= max.z && pad.is_finite()) {
            self.bounds = None;
            return;
        }
        let pad = Vec3::splat(pad);
        let (min, max) = (min - pad, max + pad);
        self.bounds = Some(if self.is_local() {
            // The local box's corners, carried to the world.
            let mut world_min = Vec3::splat(f32::INFINITY);
            let mut world_max = Vec3::splat(f32::NEG_INFINITY);
            for corner in 0..8 {
                let p = Vec3::new(
                    if corner & 1 == 0 { min.x } else { max.x },
                    if corner & 2 == 0 { min.y } else { max.y },
                    if corner & 4 == 0 { min.z } else { max.z },
                );
                let world = self.rotation.rotate(p) + self.position;
                world_min = world_min.min(world);
                world_max = world_max.max(world);
            }
            (world_min, world_max)
        } else {
            (min, max)
        });
    }

    fn update_trails(&mut self, c: &Compiled) {
        let (Some(store), Some(trail)) = (&mut self.trail, &c.desc.trail) else {
            return;
        };
        if trail.connect {
            // The ribbon runs through the particles; no history is kept.
            return;
        }
        let now = self.clock;
        for (index, p) in self.pos.iter().enumerate() {
            store.update(index, *p, now, trail.min_vertex_distance, trail.lifetime);
        }
        store.age_orphans(now, trail.lifetime);
    }
}

/// Cut a trail's tail at the end of its life: the oldest point, kept
/// past its lifetime while its neighbour lives, is moved to where the
/// age along the last segment reaches one — or `full_cut` of the way
/// to its neighbour, if that is further (a full ring retiring its
/// oldest point by count). Ages are then clamped.
fn retract_tail(points: &mut [crate::ribbon::StripPoint], full_cut: f32) {
    let count = points.len();
    if count >= 2 {
        let newer = points[count - 2];
        let cut = crate::ribbon::expired_share(newer.age, points[count - 1].age).max(full_cut);
        points[count - 1] = crate::ribbon::retract(points[count - 1], &newer, cut);
    }
    for point in points {
        point.age = crate::value::saturate(point.age);
    }
}

/// A pose with every number finite, or `None`.
fn sane_pose(position: Vec3, rotation: Quat) -> Option<(Vec3, Quat)> {
    let finite = position.is_finite()
        && rotation.x.is_finite()
        && rotation.y.is_finite()
        && rotation.z.is_finite()
        && rotation.w.is_finite();
    finite.then_some((position, rotation))
}

/// Where a ball of `radius` moving from `a` to `b` first touches a
/// sphere or box collider, and the surface normal there; `None` when it
/// does not, and for planes (a half-space cannot be passed through).
///
/// A ball that already touches the solid at `a` (resting on it, or
/// spawned against it) is traced by its centre against the bare solid
/// instead: if the centre would enter it, the ball is stopped touching
/// the face it entered by, so a ball starting in contact cannot pass
/// through a thin solid either. Contact that does not drive the centre
/// in (resting, sliding) is left to [`penetration`].
fn sweep(collider: &Collider, a: Vec3, b: Vec3, radius: f32) -> Option<(Vec3, Vec3)> {
    let d = b - a;
    if d.length_squared() <= 1.0e-12 {
        return None;
    }
    match *collider {
        Collider::Plane { .. } => None,
        Collider::Sphere {
            center,
            radius: sphere,
        } => {
            let center = v3(center);
            match ray_sphere(a, d, center, sphere + radius) {
                Entry::At(t) => {
                    let at = a + d * t;
                    Some((normalize_or(at - center, Vec3::Y), at))
                }
                Entry::Inside => match ray_sphere(a, d, center, sphere) {
                    Entry::At(t) => {
                        let normal = normalize_or(a + d * t - center, Vec3::Y);
                        Some((normal, center + normal * (sphere + radius)))
                    }
                    _ => None,
                },
                Entry::Miss => None,
            }
        }
        Collider::Box { min, max } => {
            let (min, max) = (v3(min), v3(max));
            let grow = Vec3::splat(radius);
            match ray_box(a, d, min - grow, max + grow) {
                (Entry::At(t), normal) => Some((normal, a + d * t)),
                (Entry::Inside, _) => match ray_box(a, d, min, max) {
                    (Entry::At(t), normal) => Some((normal, a + d * t + normal * radius)),
                    _ => None,
                },
                (Entry::Miss, _) => None,
            }
        }
    }
}

/// Where a ray first enters a solid, as a fraction of its step.
enum Entry {
    /// It enters at this fraction of the step, `0.0..=1.0`.
    At(f32),
    /// It starts inside.
    Inside,
    /// It does not enter during the step.
    Miss,
}

/// The ray `a + t d`, `t` in `0..=1`, against the sphere of `reach`
/// about `center`.
#[allow(
    clippy::many_single_char_names,
    reason = "a, d, m, c and t are the textbook names for a ray-sphere test"
)]
fn ray_sphere(a: Vec3, d: Vec3, center: Vec3, reach: f32) -> Entry {
    let m = a - center;
    let c = m.length_squared() - reach * reach;
    if c <= 0.0 {
        return Entry::Inside;
    }
    let b_half = m.dot(d);
    if b_half >= 0.0 {
        return Entry::Miss;
    }
    let a_quad = d.length_squared();
    let disc = b_half * b_half - a_quad * c;
    if disc < 0.0 {
        return Entry::Miss;
    }
    let t = (-b_half - disc.sqrt()) / a_quad;
    if (0.0..=1.0).contains(&t) {
        Entry::At(t)
    } else {
        Entry::Miss
    }
}

/// The ray `a + t d`, `t` in `0..=1`, against the box `min..max` (the
/// slab test), with the outward normal of the face it enters by: the
/// face of the slab it crosses last.
fn ray_box(a: Vec3, d: Vec3, min: Vec3, max: Vec3) -> (Entry, Vec3) {
    let start = [a.x, a.y, a.z];
    let step = [d.x, d.y, d.z];
    let low = [min.x, min.y, min.z];
    let high = [max.x, max.y, max.z];
    let mut enter = f32::NEG_INFINITY;
    let mut leave = f32::INFINITY;
    let mut axis = 0;
    for k in 0..3 {
        if step[k].abs() < 1.0e-12 {
            if start[k] < low[k] || start[k] > high[k] {
                return (Entry::Miss, Vec3::ZERO);
            }
            continue;
        }
        let inverse = 1.0 / step[k];
        let (mut t0, mut t1) = (
            (low[k] - start[k]) * inverse,
            (high[k] - start[k]) * inverse,
        );
        if t0 > t1 {
            core::mem::swap(&mut t0, &mut t1);
        }
        if t0 > enter {
            enter = t0;
            axis = k;
        }
        leave = leave.min(t1);
    }
    let mut normal = [0.0; 3];
    normal[axis] = if step[axis] > 0.0 { -1.0 } else { 1.0 };
    let normal = Vec3::new(normal[0], normal[1], normal[2]);
    let entry = if enter > leave || leave < 0.0 || enter > 1.0 {
        Entry::Miss
    } else if enter < 0.0 {
        Entry::Inside
    } else {
        Entry::At(enter)
    };
    (entry, normal)
}

/// How deep a ball of `radius` at `p` sits inside `collider`, and the
/// direction that pushes it out; `None` when clear. A centre inside a
/// box leaves through the face `motion` (this step's displacement)
/// entered through, or the nearest face when it did not move.
fn penetration(collider: &Collider, p: Vec3, radius: f32, motion: Vec3) -> Option<(Vec3, f32)> {
    match *collider {
        Collider::Plane { normal, offset } => {
            let normal = normalize_or(v3(normal), Vec3::Y);
            let distance = normal.dot(p) - offset - radius;
            (distance < 0.0).then_some((normal, -distance))
        }
        Collider::Sphere {
            center,
            radius: sphere,
        } => {
            let offset = p - v3(center);
            let distance = offset.length();
            let reach = sphere + radius;
            (distance < reach).then(|| (normalize_or(offset, Vec3::Y), reach - distance))
        }
        Collider::Box { min, max } => {
            let (min, max) = (v3(min), v3(max));
            let nearest = p.clamp(min, max);
            let offset = p - nearest;
            let distance_squared = offset.length_squared();
            if distance_squared > 0.0 {
                let distance = distance_squared.sqrt();
                return (distance < radius).then(|| (offset * (1.0 / distance), radius - distance));
            }
            let faces = [
                (p.x - min.x, Vec3::new(-1.0, 0.0, 0.0)),
                (max.x - p.x, Vec3::X),
                (p.y - min.y, Vec3::new(0.0, -1.0, 0.0)),
                (max.y - p.y, Vec3::Y),
                (p.z - min.z, Vec3::new(0.0, 0.0, -1.0)),
                (max.z - p.z, Vec3::Z),
            ];
            // Inside the box: back out along the motion. The face that
            // ray leaves through first is the face the particle came
            // in by; without motion, the nearest face.
            let mut best: Option<(f32, usize)> = None;
            if motion.length_squared() > 1.0e-12 {
                for (k, face) in faces.iter().enumerate() {
                    let against = -motion.dot(face.1);
                    if against > 0.0 {
                        let t = face.0 / against;
                        if best.is_none_or(|(least, _)| t < least) {
                            best = Some((t, k));
                        }
                    }
                }
            }
            let chosen = if let Some((_, k)) = best {
                faces[k]
            } else {
                let mut nearest = faces[0];
                for face in &faces[1..] {
                    if face.0 < nearest.0 {
                        nearest = *face;
                    }
                }
                nearest
            };
            Some((chosen.1, chosen.0 + radius))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ribbon::StripPoint;

    fn point(age: f32) -> StripPoint {
        StripPoint {
            position: Vec3::ZERO,
            normal: Vec3::ZERO,
            color: [1.0; 4],
            width: 1.0,
            age,
            distance: 0.0,
        }
    }

    #[test]
    fn a_trail_of_one_point_only_has_its_age_clamped() {
        let mut points = [point(1.7)];
        retract_tail(&mut points, 0.0);
        assert_eq!(points[0].age, 1.0);
    }

    #[test]
    fn the_oldest_point_of_a_trail_is_cut_back_to_the_end_of_its_life() {
        let mut points = [point(0.5), point(1.5)];
        points[1].position = Vec3::new(2.0, 0.0, 0.0);
        retract_tail(&mut points, 0.0);
        assert!(points[1].position.x < 2.0 && points[1].position.x > 0.0);
        assert!((points[1].age - 1.0).abs() < 1e-5);
    }
}
