//! Playing effects: an instance of an [`Effect`] on its timeline, and a
//! pooled player that spawns, reuses and auto-releases instances.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    reason = "slot, emitter and sub-step counts are small, bounded far below u32::MAX and f32's exact-integer range"
)]

use std::sync::Arc;

use renew_math::{Aabb3, Quat, Vec3};
use renew_rng::{Seed, StreamId};

use crate::desc::Effect;
use crate::emitter::{Compiled, EmitterInstance, Environment, MAX_SUBSTEPS, substeps};
use crate::ribbon::{Ribbon, RibbonCompiled};

/// An effect with every emitter's curves baked, shared by all of its
/// instances.
#[derive(Debug)]
pub(crate) struct CompiledEffect {
    emitters: Vec<Arc<Compiled>>,
    ribbons: Vec<(Arc<RibbonCompiled>, Vec3)>,
}

impl CompiledEffect {
    fn new(effect: &Effect) -> Self {
        Self {
            emitters: effect
                .emitters
                .iter()
                .map(|desc| Arc::new(Compiled::new(desc)))
                .collect(),
            ribbons: effect
                .ribbons
                .iter()
                .map(|ribbon| {
                    let [x, y, z] = ribbon.offset;
                    (
                        Arc::new(RibbonCompiled::new(&ribbon.desc)),
                        Vec3::new(x, y, z),
                    )
                })
                .collect(),
        }
    }
}

impl Effect {
    /// The bytes one instance of this effect allocates for its pools:
    /// particle arrays, trail rings, sub-emitter queues and ribbon
    /// points. Shared baked tables, paid once per registered effect,
    /// are not counted. What [`crate::EffectLimits::instance_bytes`]
    /// bounds for a loaded effect, and what a caller budgets a pool of
    /// instances by.
    #[must_use]
    pub fn instance_bytes(&self) -> u64 {
        use core::mem::size_of;
        let size = |bytes: usize| u64::try_from(bytes).unwrap_or(u64::MAX);
        // Position, velocity, age, 1/lifetime, birth and current size,
        // angle, spin, birth and current colour, seed.
        let per_particle = size(
            2 * size_of::<Vec3>()
                + 2 * size_of::<f32>()
                + 2 * size_of::<[f32; 2]>()
                + 2 * size_of::<f32>()
                + 2 * size_of::<[f32; 4]>()
                + size_of::<u32>(),
        );
        let mut total = 0u64;
        for emitter in &self.emitters {
            let capacity = u64::from(emitter.capacity);
            let mut bytes = capacity.saturating_mul(per_particle);
            if emitter.collision.is_some() {
                bytes = bytes.saturating_add(capacity.saturating_mul(size(size_of::<Vec3>())));
            }
            if let Some(trail) = &emitter.trail {
                let ring = u64::from(trail.max_points.clamp(2, 1024));
                let orphans = if trail.die_with_particle || trail.connect {
                    0
                } else {
                    capacity.min(1024)
                };
                let point = size(size_of::<Vec3>() + size_of::<f32>());
                bytes = bytes
                    .saturating_add(
                        (capacity + orphans)
                            .saturating_mul(ring)
                            .saturating_mul(point),
                    )
                    .saturating_add(capacity.saturating_mul(4))
                    .saturating_add(orphans.saturating_mul(24));
            }
            if !emitter.sub_emitters.is_empty() {
                let links = size(emitter.sub_emitters.len());
                let events = capacity.saturating_mul(links).clamp(1, 1024);
                bytes = bytes.saturating_add(
                    events.saturating_mul(size(size_of::<crate::emitter::SpawnEvent>())),
                );
            }
            total = total.saturating_add(bytes);
        }
        for ribbon in &self.ribbons {
            let points = u64::from(ribbon.desc.max_points.max(2));
            total = total.saturating_add(
                points.saturating_mul(size(size_of::<crate::ribbon::RibbonPoint>())),
            );
        }
        total
    }
}

/// What stopping an effect does to what it has already made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum StopMode {
    /// Stop spawning; live particles and laid ribbons finish naturally.
    #[default]
    Emitting,
    /// Stop spawning and remove everything at once.
    Clear,
}

/// How a spawned effect runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PlayMode {
    /// Play the timeline once (looping emitters keep looping until
    /// stopped); released automatically when nothing is left. An effect
    /// with no emitters has no timeline: its ribbons are laid until it
    /// is stopped, and it is released once they have faded.
    #[default]
    OneShot,
    /// Restart the whole timeline each time it ends, until stopped.
    Loop,
}

/// One playing copy of an effect: its emitters, its ribbons and its
/// place in the world.
///
/// A new instance is playing; it starts on its first
/// [`Self::update`]. Given the same effect, seed and sequence of calls
/// it produces the same particles on the same build, so an effect that
/// gameplay depends on replays identically.
#[derive(Debug)]
#[allow(
    clippy::struct_excessive_bools,
    reason = "four independent facts about playback, each read on its own"
)]
pub struct EffectInstance {
    compiled: Arc<CompiledEffect>,
    emitters: Vec<EmitterInstance>,
    ribbons: Vec<Ribbon>,
    position: Vec3,
    /// Where the last update left the emitters.
    placed: Vec3,
    rotation: Quat,
    time: f32,
    playing: bool,
    paused: bool,
    looping: bool,
    teleported: bool,
    time_scale: f32,
    scale: f32,
}

fn finite_pose(position: Vec3, rotation: Quat) -> bool {
    position.is_finite()
        && rotation.x.is_finite()
        && rotation.y.is_finite()
        && rotation.z.is_finite()
        && rotation.w.is_finite()
}

fn stream(index: usize) -> StreamId {
    StreamId::from_name("renew-particles/emitter").child(index as u64)
}

impl EffectInstance {
    /// An instance of `effect` at the origin, seeded with `seed`.
    #[must_use]
    pub fn new(effect: &Effect, seed: Seed) -> Self {
        Self::from_compiled(Arc::new(CompiledEffect::new(effect)), seed)
    }

    pub(crate) fn from_compiled(compiled: Arc<CompiledEffect>, seed: Seed) -> Self {
        let emitters = compiled
            .emitters
            .iter()
            .enumerate()
            .map(|(index, emitter)| {
                EmitterInstance::from_compiled(Arc::clone(emitter), seed, stream(index))
            })
            .collect();
        let ribbons = compiled
            .ribbons
            .iter()
            .map(|(ribbon, _)| Ribbon::from_compiled(Arc::clone(ribbon)))
            .collect();
        Self {
            compiled,
            emitters,
            ribbons,
            position: Vec3::ZERO,
            placed: Vec3::ZERO,
            rotation: Quat::IDENTITY,
            time: 0.0,
            playing: true,
            paused: false,
            looping: false,
            teleported: true,
            time_scale: 1.0,
            scale: 1.0,
        }
    }

    /// Remove everything and start again from the beginning of the
    /// timeline with a new seed, forgetting any tint, scale, emission
    /// scale and time scale. Allocates nothing.
    pub fn restart(&mut self, seed: Seed) {
        for (index, emitter) in self.emitters.iter_mut().enumerate() {
            emitter.restart(seed, stream(index));
        }
        for ribbon in &mut self.ribbons {
            ribbon.clear();
        }
        self.time = 0.0;
        self.playing = true;
        self.paused = false;
        self.teleported = true;
        self.time_scale = 1.0;
        self.scale = 1.0;
    }

    /// Start, or resume after [`Self::pause`]. An instance that was
    /// stopped or has finished begins its timeline again, keeping any
    /// particles still alive.
    pub fn play(&mut self) {
        self.paused = false;
        if !self.playing {
            self.playing = true;
            self.time = 0.0;
            for emitter in &mut self.emitters {
                emitter.rewind();
            }
        }
    }

    /// Freeze the instance: updates do nothing until [`Self::play`].
    pub fn pause(&mut self) {
        self.paused = true;
    }

    /// Stop the instance.
    pub fn stop(&mut self, mode: StopMode) {
        self.playing = false;
        for emitter in &mut self.emitters {
            emitter.stop_emitting();
            if mode == StopMode::Clear {
                emitter.clear();
            }
        }
        for ribbon in &mut self.ribbons {
            ribbon.break_strip();
            if mode == StopMode::Clear {
                ribbon.clear();
            }
        }
    }

    /// Scale how much every emitter spawns from now on; see
    /// [`EmitterInstance::set_emission_scale`].
    pub fn set_emission_scale(&mut self, scale: f32) {
        for emitter in &mut self.emitters {
            emitter.set_emission_scale(scale);
        }
    }

    /// Multiply the birth colour of every emitter's new particles; see
    /// [`EmitterInstance::set_tint`].
    pub fn set_tint(&mut self, tint: [f32; 4]) {
        for emitter in &mut self.emitters {
            emitter.set_tint(tint);
        }
    }

    /// Scale the whole effect for what it spawns from now on — shapes,
    /// particle sizes, starting velocities and ribbon widths; see
    /// [`EmitterInstance::set_scale`].
    pub fn set_scale(&mut self, scale: f32) {
        self.scale = if scale.is_finite() {
            scale.max(0.0)
        } else {
            1.0
        };
        for emitter in &mut self.emitters {
            emitter.set_scale(scale);
        }
    }

    /// Run the effect faster or slower than the time it is given:
    /// every update's `dt` is multiplied by this. Zero freezes it.
    pub fn set_time_scale(&mut self, time_scale: f32) {
        self.time_scale = if time_scale.is_finite() {
            time_scale.max(0.0)
        } else {
            1.0
        };
    }

    /// Whether the whole timeline restarts when it ends.
    pub fn set_looping(&mut self, looping: bool) {
        self.looping = looping;
    }

    /// Move the instance; emitters see the motion (distance spawning,
    /// inherited velocity) and ribbons are laid along it. A position or
    /// rotation that is not finite is ignored.
    pub fn set_transform(&mut self, position: Vec3, rotation: Quat) {
        if finite_pose(position, rotation) {
            self.position = position;
            self.rotation = rotation;
        }
    }

    /// Move the instance without the move counting as motion. A pose
    /// that is not finite is ignored.
    pub fn teleport(&mut self, position: Vec3, rotation: Quat) {
        if finite_pose(position, rotation) {
            self.position = position;
            self.rotation = rotation;
            self.teleported = true;
        }
    }

    /// Where the instance is.
    #[must_use]
    pub fn position(&self) -> Vec3 {
        self.position
    }

    /// Advance by `dt` seconds in `environment`. A `dt` that is not
    /// finite or is negative counts as zero.
    ///
    /// An update longer than [`crate::MAX_STEP`] is split into sub-steps
    /// as [`EmitterInstance::update`] describes, here across the whole
    /// effect: every emitter takes each sub-step, the instance's motion
    /// is spread across them, and sub-emitter triggers are handed on
    /// after each one — so a long frame neither drops a chain of
    /// triggers nor fires it all at the frame's end.
    pub fn update(&mut self, dt: f32, environment: &Environment<'_>) {
        if self.paused {
            return;
        }
        let dt = dt * self.time_scale;
        let dt = if dt.is_finite() { dt.max(0.0) } else { 0.0 };
        let teleported = self.teleported;
        let steps = substeps(dt, MAX_SUBSTEPS);
        let h = dt / steps as f32;
        let from = if teleported {
            self.position
        } else {
            self.placed
        };
        let mut ended = false;
        for step in 0..steps {
            let at = if step + 1 == steps {
                self.position
            } else {
                from.lerp(self.position, (step + 1) as f32 / steps as f32)
            };
            for emitter in &mut self.emitters {
                if teleported && step == 0 {
                    emitter.teleport(at, self.rotation);
                } else {
                    emitter.set_transform(at, self.rotation);
                }
            }
            self.time += h;
            for index in 0..self.emitters.len() {
                self.emitters[index].advance(h, environment, 1);
                self.dispatch(index);
            }
            if self.playing && !ended && self.emitters.iter().all(|emitter| !emitter.is_emitting())
            {
                if self.looping {
                    self.time = 0.0;
                    for emitter in &mut self.emitters {
                        emitter.rewind();
                    }
                } else if !self.emitters.is_empty() {
                    ended = true;
                }
            }
        }
        let head = self.position;
        for (ribbon, (_, offset)) in self.ribbons.iter_mut().zip(&self.compiled.ribbons) {
            if self.playing {
                if teleported {
                    ribbon.break_strip();
                }
                ribbon.push_with(
                    head + self.rotation.rotate(*offset * self.scale),
                    Vec3::ZERO,
                    [1.0; 4],
                    self.scale,
                );
            }
            ribbon.update(dt);
        }
        if ended {
            // The timeline has run out; ribbons stop being laid.
            self.playing = false;
            for ribbon in &mut self.ribbons {
                ribbon.break_strip();
            }
        }
        self.placed = self.position;
        self.teleported = false;
    }

    /// Hand emitter `index`'s queued sub-emitter triggers to their
    /// targets.
    fn dispatch(&mut self, index: usize) {
        if self.emitters[index].events_mut().is_empty() {
            return;
        }
        let mut events = core::mem::take(self.emitters[index].events_mut());
        let compiled = Arc::clone(&self.compiled);
        let links = &compiled.emitters[index].desc.sub_emitters;
        for event in &events {
            let Some(link) = links.get(event.sub as usize) else {
                continue;
            };
            let target = link.emitter as usize;
            // An emitter triggering itself would feed on its own output.
            if target == index || target >= self.emitters.len() {
                continue;
            }
            let tint = if link.inherit_color {
                event.color
            } else {
                [1.0; 4]
            };
            self.emitters[target].emit_at_tinted(
                event.position,
                event.velocity * link.inherit_velocity,
                link.count,
                tint,
            );
        }
        events.clear();
        *self.emitters[index].events_mut() = events;
    }

    /// Seconds since the timeline (last) started.
    #[must_use]
    pub fn time(&self) -> f32 {
        self.time
    }

    /// Whether the timeline is still running.
    #[must_use]
    pub fn is_playing(&self) -> bool {
        self.playing
    }

    /// Whether anything remains to simulate or draw: the timeline is
    /// running, particles are alive, or ribbons have not yet faded.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        self.playing
            || self.emitters.iter().any(EmitterInstance::is_alive)
            || self.ribbons.iter().any(|ribbon| !ribbon.is_empty())
    }

    /// Particles alive across every emitter.
    #[must_use]
    pub fn live_particles(&self) -> u32 {
        self.emitters.iter().map(EmitterInstance::live).sum()
    }

    /// The emitters, in the effect's order.
    #[must_use]
    pub fn emitters(&self) -> &[EmitterInstance] {
        &self.emitters
    }

    /// One emitter, for manual emission or inspection.
    pub fn emitter_mut(&mut self, index: usize) -> Option<&mut EmitterInstance> {
        self.emitters.get_mut(index)
    }

    /// The effect's ribbons.
    #[must_use]
    pub fn ribbons(&self) -> &[Ribbon] {
        &self.ribbons
    }

    /// The world-space box around everything the instance draws: every
    /// live particle, every trail (including trails left by particles
    /// that have died) and every ribbon, as of the last update; `None`
    /// when nothing is left to draw.
    #[must_use]
    pub fn bounds(&self) -> Option<Aabb3> {
        self.emitters
            .iter()
            .filter_map(EmitterInstance::bounds)
            .chain(self.ribbons.iter().filter_map(Ribbon::bounds))
            .reduce(Aabb3::union)
    }
}

/// The most instances one [`EffectPlayer::reserve`] call builds.
pub const MAX_RESERVE: u32 = 4096;

/// Names an effect registered with an [`EffectPlayer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EffectId(u32);

/// Names a spawned instance in an [`EffectPlayer`]; stale once the
/// instance has been released.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EffectHandle {
    index: u32,
    generation: u32,
}

#[derive(Debug)]
struct PlayerSlot {
    instance: EffectInstance,
    effect: u32,
    generation: u32,
    active: bool,
}

/// A pool of effect instances: register effects once, spawn them by id,
/// and let finished ones release themselves.
///
/// A released instance is kept and reused the next time the same effect
/// is spawned, so a steady stream of impacts allocates nothing once the
/// pool has grown to the busiest moment.
#[derive(Debug)]
pub struct EffectPlayer {
    effects: Vec<Arc<CompiledEffect>>,
    slots: Vec<PlayerSlot>,
    seed: u64,
    spawned: u64,
}

impl EffectPlayer {
    /// An empty player. Every instance's seed derives from `seed` and
    /// the order of spawns, so the same spawns replay the same picture.
    #[must_use]
    pub fn new(seed: Seed) -> Self {
        Self {
            effects: Vec::new(),
            slots: Vec::new(),
            seed: seed.get(),
            spawned: 0,
        }
    }

    /// Make `effect` spawnable.
    pub fn register(&mut self, effect: &Effect) -> EffectId {
        self.effects.push(Arc::new(CompiledEffect::new(effect)));
        EffectId(self.effects.len() as u32 - 1)
    }

    fn next_seed(&mut self) -> Seed {
        self.spawned += 1;
        Seed::from_u64(self.seed ^ self.spawned.wrapping_mul(0x9E37_79B9_7F4A_7C15))
    }

    /// Build `count` dormant instances of `id` now (at most
    /// [`MAX_RESERVE`] per call), so that many can be alive at once
    /// later without any allocation at spawn time.
    pub fn reserve(&mut self, id: EffectId, count: u32) {
        let Some(compiled) = self.effects.get(id.0 as usize).map(Arc::clone) else {
            return;
        };
        for _ in 0..count.min(MAX_RESERVE) {
            let mut instance =
                EffectInstance::from_compiled(Arc::clone(&compiled), Seed::from_u64(0));
            instance.stop(StopMode::Clear);
            self.slots.push(PlayerSlot {
                instance,
                effect: id.0,
                generation: 0,
                active: false,
            });
        }
    }

    /// Start an instance of `id` at a pose. Reuses a released instance
    /// of the same effect when there is one. `None` for an id this
    /// player did not hand out, and for a position that is not finite;
    /// a rotation that is not finite reads as the identity.
    pub fn spawn(
        &mut self,
        id: EffectId,
        position: Vec3,
        rotation: Quat,
        mode: PlayMode,
    ) -> Option<EffectHandle> {
        if !position.is_finite() {
            return None;
        }
        let rotation = if finite_pose(position, rotation) {
            rotation
        } else {
            Quat::IDENTITY
        };
        let compiled = self.effects.get(id.0 as usize).map(Arc::clone)?;
        let seed = self.next_seed();
        let index = if let Some(index) = self
            .slots
            .iter()
            .position(|slot| !slot.active && slot.effect == id.0)
        {
            self.slots[index].instance.restart(seed);
            index
        } else {
            self.slots.push(PlayerSlot {
                instance: EffectInstance::from_compiled(compiled, seed),
                effect: id.0,
                generation: 0,
                active: false,
            });
            self.slots.len() - 1
        };
        let slot = &mut self.slots[index];
        slot.active = true;
        slot.generation = slot.generation.wrapping_add(1);
        slot.instance.set_looping(mode == PlayMode::Loop);
        slot.instance.teleport(position, rotation);
        Some(EffectHandle {
            index: index as u32,
            generation: slot.generation,
        })
    }

    /// [`Self::spawn`] with the effect's +Y turned to point along
    /// `direction` — an impact thrown off a surface along its normal, a
    /// jet along a barrel. A zero direction leaves the effect upright.
    pub fn spawn_along(
        &mut self,
        id: EffectId,
        position: Vec3,
        direction: Vec3,
        mode: PlayMode,
    ) -> Option<EffectHandle> {
        let rotation = match direction.try_normalize() {
            Some(unit) => Quat::from_rotation_arc(Vec3::Y, unit),
            None => Quat::IDENTITY,
        };
        self.spawn(id, position, rotation, mode)
    }

    fn slot_mut(&mut self, handle: EffectHandle) -> Option<&mut PlayerSlot> {
        self.slots
            .get_mut(handle.index as usize)
            .filter(|slot| slot.active && slot.generation == handle.generation)
    }

    /// The instance `handle` names, while it lives.
    #[must_use]
    pub fn get(&self, handle: EffectHandle) -> Option<&EffectInstance> {
        self.slots
            .get(handle.index as usize)
            .filter(|slot| slot.active && slot.generation == handle.generation)
            .map(|slot| &slot.instance)
    }

    /// The instance `handle` names, to move or stop it.
    pub fn get_mut(&mut self, handle: EffectHandle) -> Option<&mut EffectInstance> {
        self.slot_mut(handle).map(|slot| &mut slot.instance)
    }

    /// Stop an instance; with [`StopMode::Emitting`] it lingers until
    /// its particles are gone and then releases itself. Answers whether
    /// the handle was live.
    pub fn stop(&mut self, handle: EffectHandle, mode: StopMode) -> bool {
        match self.slot_mut(handle) {
            Some(slot) => {
                slot.instance.set_looping(false);
                slot.instance.stop(mode);
                true
            }
            None => false,
        }
    }

    /// Remove an instance at once. Answers whether the handle was live.
    pub fn release(&mut self, handle: EffectHandle) -> bool {
        match self.slot_mut(handle) {
            Some(slot) => {
                slot.instance.stop(StopMode::Clear);
                slot.active = false;
                true
            }
            None => false,
        }
    }

    /// Advance every live instance and release the ones with nothing
    /// left.
    pub fn update(&mut self, dt: f32, environment: &Environment<'_>) {
        for slot in &mut self.slots {
            if !slot.active {
                continue;
            }
            slot.instance.update(dt, environment);
            if !slot.instance.is_alive() {
                slot.active = false;
            }
        }
    }

    /// Every live instance, in slot order.
    pub fn instances(&self) -> impl Iterator<Item = &EffectInstance> {
        self.slots
            .iter()
            .filter(|slot| slot.active)
            .map(|slot| &slot.instance)
    }

    /// Every live instance with its slot number.
    pub(crate) fn slots(&self) -> impl Iterator<Item = (usize, &EffectInstance)> {
        self.slots
            .iter()
            .enumerate()
            .filter(|(_, slot)| slot.active)
            .map(|(index, slot)| (index, &slot.instance))
    }

    /// The instance in slot `index`.
    pub(crate) fn slot(&self, index: usize) -> Option<&EffectInstance> {
        self.slots.get(index).map(|slot| &slot.instance)
    }

    /// How many instances are live.
    #[must_use]
    pub fn active(&self) -> u32 {
        self.slots.iter().filter(|slot| slot.active).count() as u32
    }

    /// Particles alive across every live instance.
    #[must_use]
    pub fn live_particles(&self) -> u32 {
        self.instances().map(EffectInstance::live_particles).sum()
    }
}
