//! The animation graph: layered state machines that decide which clips
//! play, how they blend, and when to move on.
//!
//! A [`Graph`] is the immutable description, shared by every character of a
//! kind. An [`Animator`] is one character's state: parameter values and,
//! per machine, the playing state, its time, and any transition in flight.
//! [`Animator::update`] advances that state and is all a simulation needs;
//! [`Animator::evaluate`] turns it into a pose and changes nothing.

use renew_fixed::{Fixed, Quat, Transform3, Vec2};

use crate::blend::{BlendSpace1D, BlendSpace2D, FadeCurve, add, blend_in_place};
use crate::clip::{Clip, ClipCursor, LoopMode};
use crate::clip_ops::{RootMotion, SyncTrack};
use crate::error::AnimError;
use crate::math::{self, Fnv};
use crate::skeleton::{JointMask, Pose, Skeleton};

/// The most samples a blend-space state may hold.
pub const MAX_BLEND_SAMPLES: usize = 16;

/// How many outgoing states a machine keeps blending when transitions are
/// interrupted in quick succession. A ninth interruption inside one fade
/// drops the weakest of the eight, which changes the pose in that tick by
/// up to the dropped state's share (at most a ninth of the difference
/// between poses, and only for interruptions that outpace the fades).
const MAX_FADING: usize = 8;

/// A parameter of a graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ParamId(u16);

/// A state machine within a graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MachineId(u16);

/// A state within its machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StateId(u16);

impl StateId {
    /// The state's index within its machine, in the order states were added.
    #[must_use]
    pub fn index(self) -> usize {
        usize::from(self.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParamKind {
    Number,
    Flag,
    Trigger,
}

#[derive(Clone, Debug)]
struct ParamDef {
    name: String,
    kind: ParamKind,
    default: Fixed,
}

/// What a state plays.
#[derive(Clone, Debug)]
pub enum Motion {
    /// Nothing: the rest pose (or no change, on an additive layer).
    Empty,
    /// One clip, by index into the clip list given to the graph.
    Clip(usize),
    /// Clips placed along one number parameter.
    Blend1D {
        /// The parameter that picks the blend.
        param: ParamId,
        /// Where each clip sits along the parameter.
        space: BlendSpace1D,
        /// One clip per sample of `space`.
        clips: Vec<usize>,
        /// Optional sync track per clip (empty for none): with tracks, the
        /// clips stay in step marker to marker; without, by normalised time.
        sync: Vec<Option<SyncTrack>>,
    },
    /// Clips placed on a plane of two number parameters.
    Blend2D {
        /// The parameter along the plane's first axis.
        x: ParamId,
        /// The parameter along the plane's second axis.
        y: ParamId,
        /// Where each clip sits on the plane.
        space: BlendSpace2D,
        /// One clip per sample of `space`.
        clips: Vec<usize>,
        /// As for [`Motion::Blend1D`].
        sync: Vec<Option<SyncTrack>>,
    },
    /// Clips each weighted by a number parameter of its own (negative
    /// values count as zero; the weights are normalised). For mixes with
    /// no geometry to them: facial expressions, damage states.
    BlendDirect {
        /// One weight parameter per clip.
        params: Vec<ParamId>,
        /// The clips.
        clips: Vec<usize>,
        /// As for [`Motion::Blend1D`].
        sync: Vec<Option<SyncTrack>>,
    },
    /// One clip whose normalised time is a number parameter instead of
    /// the clock: a steering wheel following the steering input, a bow
    /// following its draw, a lean following speed.
    Scrub {
        /// The clip, by index into the clip list given to the graph.
        clip: usize,
        /// The parameter giving normalised time, `0..=1` across the clip.
        param: ParamId,
    },
    /// A nested state machine. Each machine may be used in one place.
    Machine(MachineId),
}

/// A state to add to a machine.
#[derive(Clone, Debug)]
pub struct StateDesc {
    /// The state's name, unique within its machine.
    pub name: String,
    /// What it plays.
    pub motion: Motion,
    /// Playback rate; negative plays backwards.
    pub speed: Fixed,
    /// A number parameter multiplied into the rate.
    pub speed_param: Option<ParamId>,
    /// What happens at the end of the motion.
    pub loop_mode: LoopMode,
}

impl StateDesc {
    /// A looping state at normal speed.
    #[must_use]
    pub fn new(name: &str, motion: Motion) -> Self {
        Self {
            name: name.to_owned(),
            motion,
            speed: Fixed::ONE,
            speed_param: None,
            loop_mode: LoopMode::Loop,
        }
    }

    /// The same state, holding its last frame instead of looping.
    #[must_use]
    pub fn once(mut self) -> Self {
        self.loop_mode = LoopMode::Clamp;
        self
    }
}

/// One test a transition makes against the parameters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Condition {
    /// A number is above a threshold.
    Greater(ParamId, Fixed),
    /// A number is below a threshold.
    Less(ParamId, Fixed),
    /// A number equals a value exactly.
    Equal(ParamId, Fixed),
    /// A number differs from a value.
    NotEqual(ParamId, Fixed),
    /// A flag is set.
    IsTrue(ParamId),
    /// A flag is clear.
    IsFalse(ParamId),
    /// A trigger is set; taking the transition consumes it.
    Trigger(ParamId),
}

/// Which transitions may cut in while one is already blending.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Interruption {
    /// The transition always runs to completion.
    #[default]
    None,
    /// Transitions out of the state being left (and any-state transitions).
    Source,
    /// Transitions out of the state being entered.
    Destination,
    /// Source transitions first, then destination.
    SourceThenDestination,
    /// Destination transitions first, then source.
    DestinationThenSource,
}

/// A transition to add between states.
#[derive(Clone, Debug)]
pub struct TransitionDesc {
    /// All must hold. With none (and no exit time) the transition is taken
    /// immediately.
    pub conditions: Vec<Condition>,
    /// If set, the transition waits until the source state's normalised
    /// time passes this point (in every loop, when at most 1).
    pub exit_time: Option<Fixed>,
    /// Cross-fade length in seconds; zero switches at once.
    pub duration: Fixed,
    /// Shape of the cross-fade.
    pub curve: FadeCurve,
    /// What may interrupt this transition while it blends.
    pub interruption: Interruption,
    /// With source interruption: only transitions listed before this one
    /// may interrupt it.
    pub ordered_interruption: bool,
    /// Normalised time at which the destination state starts.
    pub offset: Fixed,
    /// Whether the transition may re-enter the state it leaves.
    pub to_self: bool,
    /// Keep the two states in phase while they cross-fade: the destination
    /// starts at the source's point in its cycle (plus `offset`), and both
    /// advance at one shared rate that slides from the source's cycle
    /// length to the destination's. This is what keeps feet in step when
    /// walk and run are separate states rather than one blend space.
    pub sync: bool,
}

impl Default for TransitionDesc {
    fn default() -> Self {
        Self {
            conditions: Vec::new(),
            exit_time: None,
            duration: Fixed::from_ratio(1, 4),
            curve: FadeCurve::Smooth,
            interruption: Interruption::None,
            ordered_interruption: false,
            offset: Fixed::ZERO,
            to_self: false,
            sync: false,
        }
    }
}

impl TransitionDesc {
    /// A transition taken when every condition holds, fading over
    /// `duration` seconds.
    #[must_use]
    pub fn when(conditions: &[Condition], duration: Fixed) -> Self {
        Self {
            conditions: conditions.to_vec(),
            duration,
            ..Self::default()
        }
    }

    /// A transition taken when the source state reaches `exit_time`
    /// (normalised), fading over `duration` seconds.
    #[must_use]
    pub fn at_exit(exit_time: Fixed, duration: Fixed) -> Self {
        Self {
            exit_time: Some(exit_time),
            duration,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug)]
struct TransitionDef {
    to: u16,
    desc: TransitionDesc,
}

#[derive(Clone, Debug)]
struct StateDef {
    desc: StateDesc,
    transitions: Vec<TransitionDef>,
}

#[derive(Clone, Debug, Default)]
struct MachineDef {
    states: Vec<StateDef>,
    /// The names in `states`, so that adding a state does not scan them all.
    names: std::collections::BTreeSet<String>,
    any: Vec<TransitionDef>,
    entry: u16,
}

/// How a layer combines with the layers below it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum LayerMode {
    /// The layer's pose replaces the one below, by weight and mask.
    #[default]
    Override,
    /// The layer's pose is added on top; its clips should be additive.
    Additive,
}

/// A layer to add to a graph. The first layer is the base.
#[derive(Clone, Debug)]
pub struct LayerDesc {
    /// The layer's name.
    pub name: String,
    /// The machine that drives it.
    pub machine: MachineId,
    /// The joints it affects; `None` for all.
    pub mask: Option<JointMask>,
    /// Starting weight, `0..=1`.
    pub weight: Fixed,
    /// How it combines with the layers below.
    pub mode: LayerMode,
}

/// Builds a [`Graph`].
#[derive(Clone, Debug, Default)]
pub struct GraphBuilder {
    params: Vec<ParamDef>,
    machines: Vec<MachineDef>,
    layers: Vec<LayerDesc>,
    root_motion: Option<RootMotion>,
}

impl GraphBuilder {
    /// An empty builder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn param(&mut self, name: &str, kind: ParamKind, default: Fixed) -> ParamId {
        let id = ParamId(u16::try_from(self.params.len()).unwrap_or(u16::MAX));
        self.params.push(ParamDef {
            name: name.to_owned(),
            kind,
            default,
        });
        id
    }

    /// Declares a number parameter.
    pub fn number(&mut self, name: &str, default: Fixed) -> ParamId {
        self.param(name, ParamKind::Number, default)
    }

    /// Declares a flag parameter.
    pub fn flag(&mut self, name: &str, default: bool) -> ParamId {
        let value = if default { Fixed::ONE } else { Fixed::ZERO };
        self.param(name, ParamKind::Flag, value)
    }

    /// Declares a trigger: a flag that the transition using it clears.
    pub fn trigger(&mut self, name: &str) -> ParamId {
        self.param(name, ParamKind::Trigger, Fixed::ZERO)
    }

    /// Adds an empty state machine.
    pub fn machine(&mut self) -> MachineId {
        let id = MachineId(u16::try_from(self.machines.len()).unwrap_or(u16::MAX));
        self.machines.push(MachineDef::default());
        id
    }

    /// Adds a state to a machine. The first state added is the entry state
    /// unless [`Self::entry`] says otherwise.
    ///
    /// # Errors
    ///
    /// If the machine does not exist or the name is taken in it.
    pub fn state(&mut self, machine: MachineId, desc: StateDesc) -> Result<StateId, AnimError> {
        let m = self
            .machines
            .get_mut(usize::from(machine.0))
            .ok_or(AnimError::InvalidGraph("no such machine"))?;
        if m.names.contains(&desc.name) {
            return Err(AnimError::DuplicateName(desc.name));
        }
        let id = u16::try_from(m.states.len())
            .map_err(|_| AnimError::InvalidGraph("too many states"))?;
        m.names.insert(desc.name.clone());
        m.states.push(StateDef {
            desc,
            transitions: Vec::new(),
        });
        Ok(StateId(id))
    }

    /// Chooses the state a machine starts in.
    pub fn entry(&mut self, machine: MachineId, state: StateId) -> &mut Self {
        if let Some(m) = self.machines.get_mut(usize::from(machine.0)) {
            m.entry = state.0;
        }
        self
    }

    /// Adds a transition between two states of a machine. Transitions out
    /// of a state are tried in the order they were added.
    ///
    /// # Errors
    ///
    /// If the machine or the source state does not exist.
    pub fn transition(
        &mut self,
        machine: MachineId,
        from: StateId,
        to: StateId,
        desc: TransitionDesc,
    ) -> Result<&mut Self, AnimError> {
        let state = self
            .machines
            .get_mut(usize::from(machine.0))
            .and_then(|m| m.states.get_mut(from.index()))
            .ok_or(AnimError::InvalidGraph("no such source state"))?;
        state.transitions.push(TransitionDef { to: to.0, desc });
        Ok(self)
    }

    /// Adds a transition that can be taken from any state of a machine.
    /// These are tried before a state's own transitions.
    ///
    /// # Errors
    ///
    /// If the machine does not exist.
    pub fn any_transition(
        &mut self,
        machine: MachineId,
        to: StateId,
        desc: TransitionDesc,
    ) -> Result<&mut Self, AnimError> {
        let m = self
            .machines
            .get_mut(usize::from(machine.0))
            .ok_or(AnimError::InvalidGraph("no such machine"))?;
        m.any.push(TransitionDef { to: to.0, desc });
        Ok(self)
    }

    /// Adds a layer. Layers are applied in the order they are added.
    pub fn layer(&mut self, desc: LayerDesc) -> &mut Self {
        self.layers.push(desc);
        self
    }

    /// Turns on root motion: the base layer's travel is reported by
    /// [`Animator::root_motion`] and removed from evaluated poses.
    pub fn root_motion(&mut self, config: RootMotion) -> &mut Self {
        self.root_motion = Some(config);
        self
    }

    fn check_param(&self, id: ParamId, kind: ParamKind) -> Result<(), AnimError> {
        match self.params.get(usize::from(id.0)) {
            Some(p) if p.kind == kind => Ok(()),
            Some(_) => Err(AnimError::InvalidGraph("parameter has the wrong kind")),
            None => Err(AnimError::InvalidGraph("no such parameter")),
        }
    }

    fn check_transition(&self, m: &MachineDef, t: &TransitionDef) -> Result<(), AnimError> {
        if usize::from(t.to) >= m.states.len() {
            return Err(AnimError::InvalidGraph("transition to a missing state"));
        }
        if t.desc.duration < Fixed::ZERO || t.desc.exit_time.is_some_and(|e| e < Fixed::ZERO) {
            return Err(AnimError::InvalidGraph("negative transition time"));
        }
        for c in &t.desc.conditions {
            match *c {
                Condition::Greater(p, _)
                | Condition::Less(p, _)
                | Condition::Equal(p, _)
                | Condition::NotEqual(p, _) => self.check_param(p, ParamKind::Number)?,
                Condition::IsTrue(p) | Condition::IsFalse(p) => {
                    self.check_param(p, ParamKind::Flag)?;
                }
                Condition::Trigger(p) => self.check_param(p, ParamKind::Trigger)?,
            }
        }
        Ok(())
    }

    fn check_blend(
        samples: usize,
        clips: &[usize],
        sync: &[Option<SyncTrack>],
        available: &[Clip],
    ) -> Result<(), AnimError> {
        if samples != clips.len() || !(sync.is_empty() || sync.len() == samples) {
            return Err(AnimError::InvalidGraph(
                "blend space needs one clip per sample",
            ));
        }
        if samples > MAX_BLEND_SAMPLES {
            return Err(AnimError::InvalidGraph("blend space has too many samples"));
        }
        if clips.iter().any(|c| *c >= available.len()) {
            return Err(AnimError::InvalidGraph("no such clip"));
        }
        Ok(())
    }

    /// Validates the description against the clips it will play.
    ///
    /// # Errors
    ///
    /// [`AnimError::InvalidGraph`] naming the first inconsistency: no
    /// layers, an empty machine, a missing clip, state, machine or
    /// parameter, a parameter of the wrong kind, a machine used twice, or
    /// a malformed blend space.
    pub fn build(self, clips: &[Clip]) -> Result<Graph, AnimError> {
        if self.layers.is_empty() {
            return Err(AnimError::InvalidGraph("a graph needs a layer"));
        }
        for (i, p) in self.params.iter().enumerate() {
            if self.params[..i].iter().any(|other| other.name == p.name) {
                return Err(AnimError::DuplicateName(p.name.clone()));
            }
        }
        let mut uses = vec![0u32; self.machines.len()];
        for layer in &self.layers {
            *uses
                .get_mut(usize::from(layer.machine.0))
                .ok_or(AnimError::InvalidGraph("layer uses a missing machine"))? += 1;
        }
        for m in &self.machines {
            if m.states.is_empty() {
                return Err(AnimError::InvalidGraph("a machine needs a state"));
            }
            if usize::from(m.entry) >= m.states.len() {
                return Err(AnimError::InvalidGraph("entry state is missing"));
            }
            for t in &m.any {
                self.check_transition(m, t)?;
            }
            for s in &m.states {
                for t in &s.transitions {
                    self.check_transition(m, t)?;
                }
                if let Some(p) = s.desc.speed_param {
                    self.check_param(p, ParamKind::Number)?;
                }
                match &s.desc.motion {
                    Motion::Empty => {}
                    Motion::Clip(c) => {
                        if *c >= clips.len() {
                            return Err(AnimError::InvalidGraph("no such clip"));
                        }
                    }
                    Motion::Blend1D {
                        param,
                        space,
                        clips: samples,
                        sync,
                    } => {
                        self.check_param(*param, ParamKind::Number)?;
                        Self::check_blend(space.len(), samples, sync, clips)?;
                    }
                    Motion::Blend2D {
                        x,
                        y,
                        space,
                        clips: samples,
                        sync,
                    } => {
                        self.check_param(*x, ParamKind::Number)?;
                        self.check_param(*y, ParamKind::Number)?;
                        Self::check_blend(space.len(), samples, sync, clips)?;
                    }
                    Motion::BlendDirect {
                        params,
                        clips: samples,
                        sync,
                    } => {
                        for p in params {
                            self.check_param(*p, ParamKind::Number)?;
                        }
                        Self::check_blend(params.len(), samples, sync, clips)?;
                    }
                    Motion::Scrub { clip, param } => {
                        self.check_param(*param, ParamKind::Number)?;
                        if *clip >= clips.len() {
                            return Err(AnimError::InvalidGraph("no such clip"));
                        }
                    }
                    Motion::Machine(sub) => {
                        *uses
                            .get_mut(usize::from(sub.0))
                            .ok_or(AnimError::InvalidGraph("state uses a missing machine"))? += 1;
                    }
                }
            }
        }
        if uses.iter().any(|u| *u > 1) {
            return Err(AnimError::InvalidGraph("a machine is used more than once"));
        }
        Ok(Graph {
            params: self.params,
            machines: self.machines,
            layers: self.layers,
            root_motion: self.root_motion,
            clip_count: clips.len(),
        })
    }
}

/// An immutable animation graph: parameters, state machines and layers.
/// Shared by every [`Animator`] that runs it.
#[derive(Clone, Debug)]
pub struct Graph {
    params: Vec<ParamDef>,
    machines: Vec<MachineDef>,
    layers: Vec<LayerDesc>,
    root_motion: Option<RootMotion>,
    /// How many clips the graph was built against.
    clip_count: usize,
}

impl Graph {
    /// The parameter with this name.
    #[must_use]
    pub fn find_param(&self, name: &str) -> Option<ParamId> {
        let i = self.params.iter().position(|p| p.name == name)?;
        u16::try_from(i).ok().map(ParamId)
    }

    /// The state with this name in a machine.
    #[must_use]
    pub fn find_state(&self, machine: MachineId, name: &str) -> Option<StateId> {
        let m = self.machines.get(usize::from(machine.0))?;
        let i = m.states.iter().position(|s| s.desc.name == name)?;
        u16::try_from(i).ok().map(StateId)
    }

    /// A state's name; empty if it does not exist.
    #[must_use]
    pub fn state_name(&self, machine: MachineId, state: StateId) -> &str {
        self.machines
            .get(usize::from(machine.0))
            .and_then(|m| m.states.get(state.index()))
            .map_or("", |s| s.desc.name.as_str())
    }

    /// Number of layers.
    #[must_use]
    pub fn layer_count(&self) -> usize {
        self.layers.len()
    }

    /// The machine that drives a layer.
    #[must_use]
    pub fn layer_machine(&self, layer: usize) -> Option<MachineId> {
        self.layers.get(layer).map(|l| l.machine)
    }

    fn param_value(params: &[Fixed], id: ParamId) -> Fixed {
        params
            .get(usize::from(id.0))
            .copied()
            .unwrap_or(Fixed::ZERO)
    }

    /// Fills `out` with a blend motion's sample weights and returns the
    /// clips and sync tracks; other motions have neither.
    fn blend_weights<'a>(
        motion: &'a Motion,
        params: &[Fixed],
        out: &mut [Fixed; MAX_BLEND_SAMPLES],
    ) -> (&'a [usize], &'a [Option<SyncTrack>]) {
        match motion {
            Motion::Blend1D {
                param,
                space,
                clips,
                sync,
            } => {
                space.weights(Self::param_value(params, *param), &mut out[..clips.len()]);
                (clips, sync)
            }
            Motion::Blend2D {
                x,
                y,
                space,
                clips,
                sync,
            } => {
                let p = Vec2::new(Self::param_value(params, *x), Self::param_value(params, *y));
                space.weights(p, &mut out[..clips.len()]);
                (clips, sync)
            }
            Motion::BlendDirect {
                params: weights,
                clips,
                sync,
            } => {
                let mut total = Fixed::ZERO;
                for (w, p) in out.iter_mut().zip(weights) {
                    *w = Self::param_value(params, *p).max(Fixed::ZERO);
                    total += *w;
                }
                if total > Fixed::ZERO {
                    for w in &mut out[..clips.len()] {
                        *w /= total;
                    }
                }
                (clips, sync)
            }
            Motion::Empty | Motion::Clip(_) | Motion::Scrub { .. } | Motion::Machine(_) => {
                (&[], &[])
            }
        }
    }
}

/// Normalised time (seconds, for states that play no clip) held to 32
/// fractional bits.
///
/// The public sixteen are not enough to carry a playback rate: one tick of
/// a long clip, or of a short one in slow motion, is a fraction of a
/// sixteen-bit unit, and rounding it every tick is a rate error (or no
/// movement at all). Phase is kept this fine, and what the division into
/// it leaves over is carried to the next tick, so time is never lost.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
struct Phase(i64);

impl Phase {
    /// One whole pass.
    const ONE: i64 = 1 << 32;

    fn from_fixed(v: Fixed) -> Self {
        Self(v.to_bits().saturating_mul(1 << 16))
    }

    /// Rounded to the public sixteen fractional bits.
    fn to_fixed(self) -> Fixed {
        Fixed::from_bits(self.0.saturating_add(1 << 15) >> 16)
    }

    /// The position within the current pass, `0..1`.
    fn fract(self) -> Self {
        Self(self.0.rem_euclid(Self::ONE))
    }

    /// This many passes of something `seconds` long, in seconds.
    fn times(self, seconds: Fixed) -> Fixed {
        let product = i128::from(self.0) * i128::from(seconds.to_bits());
        Fixed::from_bits(saturate((product + (1 << 31)) >> 32))
    }

    /// Where a motion with this loop mode shows the phase, `0..=1`.
    fn wrapped(self, loop_mode: LoopMode) -> Self {
        match loop_mode {
            LoopMode::Clamp => Self(self.0.clamp(0, Self::ONE)),
            LoopMode::Loop => self.fract(),
            LoopMode::PingPong => {
                let m = self.0.rem_euclid(2 * Self::ONE);
                Self(if m > Self::ONE { 2 * Self::ONE - m } else { m })
            }
        }
    }
}

/// Narrows to an `i64`, saturating.
fn saturate(v: i128) -> i64 {
    i64::try_from(v).unwrap_or(if v < 0 { i64::MIN } else { i64::MAX })
}

/// Clip time in seconds of one blend sample at a state's phase.
fn blend_sample_time(
    sync: &[Option<SyncTrack>],
    sample: usize,
    phase: Phase,
    loop_mode: LoopMode,
    duration: Fixed,
) -> Fixed {
    if loop_mode == LoopMode::Loop
        && let Some(track) = sync.get(sample).and_then(Option::as_ref)
    {
        return track.from_sync(phase.fract().to_fixed()) * duration;
    }
    phase.wrapped(loop_mode).times(duration)
}

/// Seconds one unit of phase takes for one blend sample at `phase`.
fn blend_sample_period(
    sync: &[Option<SyncTrack>],
    sample: usize,
    phase: Phase,
    duration: Fixed,
) -> Fixed {
    match sync.get(sample).and_then(Option::as_ref) {
        Some(track) => {
            let count = Fixed::from_int(i32::try_from(track.len()).unwrap_or(i32::MAX));
            let segment = track.segment_at(phase.fract().to_fixed());
            duration * track.segment_length(segment) * count
        }
        None => duration,
    }
}

/// A state being played: which, and where in it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct Instance {
    state: u16,
    /// Normalised time, unwrapped: 2.25 is a quarter into the third loop.
    phase: Phase,
    previous: Phase,
    /// Time that has passed but is not yet in `phase`: what the last
    /// division by the cycle length left over, in seconds at 48 fractional
    /// bits. Always less than one phase unit's worth.
    carry: i64,
    /// The lowest and highest phase the state has shown since it was
    /// entered. An exit time is "reached" while it lies between them, which
    /// is what keeps a transition from being lost when it cannot be taken
    /// on the tick the time is crossed.
    low: Phase,
    high: Phase,
    /// Not advanced yet.
    fresh: bool,
    /// The last advance was the first.
    first: bool,
}

impl Instance {
    fn start(state: u16, phase: Phase) -> Self {
        Self {
            state,
            phase,
            previous: phase,
            carry: 0,
            low: phase,
            high: phase,
            fresh: true,
            first: false,
        }
    }

    fn moved_to(mut self, phase: Phase) -> Self {
        self.phase = phase;
        self.low = self.low.min(phase);
        self.high = self.high.max(phase);
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
struct Fading {
    instance: Instance,
    weight: Fixed,
}

/// One machine's runtime state.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about a transition in flight"
)]
struct MachineRuntime {
    current: Instance,
    /// States being faded out, with weights that sum to one. The last is
    /// the source of the transition in flight.
    fading: [Fading; MAX_FADING],
    fading_len: usize,
    in_transition: bool,
    /// Seconds into the fade, at 32 fractional bits.
    elapsed: i64,
    duration: Fixed,
    curve: FadeCurve,
    interruption: Interruption,
    ordered: bool,
    from_any: bool,
    index: usize,
    /// A transition began during the last update, or was scripted since.
    started: bool,
    /// A scripted switch waiting to be reported by the next update.
    pending: bool,
    /// The transition in flight keeps source and destination in phase.
    sync: bool,
}

impl MachineRuntime {
    fn at_entry(def: &MachineDef) -> Self {
        Self {
            current: Instance::start(def.entry, Phase(0)),
            ..Self::default()
        }
    }

    /// Weight of the current state against the fading ones.
    fn fade_weight(&self) -> Fixed {
        if self.in_transition && self.duration > Fixed::ZERO {
            // Seconds at 32 bits over seconds at 16 is progress at 16.
            let progress = i128::from(self.elapsed) / i128::from(self.duration.to_bits());
            self.curve.apply(Fixed::from_bits(saturate(progress)))
        } else {
            Fixed::ONE
        }
    }
}

/// An event that fired during [`Animator::update`]. Its name and payload
/// are `clips[clip].events()[event]`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FiredEvent {
    /// The layer whose state played the clip.
    pub layer: u32,
    /// Index of the clip in the list given to `update`.
    pub clip: u32,
    /// Index of the event within the clip.
    pub event: u32,
    /// How much the clip contributed to its layer when the event fired,
    /// `0..=1`: lets a game ignore footsteps from a state that has almost
    /// faded out.
    pub weight: Fixed,
}

/// What one playing state needs worked out before it advances: its blend
/// weights (computed once a tick) and the cycle length they give.
#[derive(Clone, Copy)]
struct Prepared {
    period: Fixed,
    weights: [Fixed; MAX_BLEND_SAMPLES],
}

struct Update<'a> {
    graph: &'a Graph,
    clips: &'a [Clip],
    params: &'a mut [Fixed],
    machines: &'a mut [MachineRuntime],
    /// Machines already advanced this update: a nested machine shown by
    /// two states at once (one fading out) still moves once.
    visited: &'a mut [bool],
    /// Triggers used by transitions taken this update, cleared when the
    /// update ends so that every layer gets to see them.
    consumed: &'a mut Vec<u16>,
    events: &'a mut Vec<FiredEvent>,
    scratch: &'a mut Vec<usize>,
    root: &'a mut Transform3,
    layer: usize,
}

fn holds(condition: &Condition, params: &[Fixed]) -> bool {
    let value = |p: ParamId| Graph::param_value(params, p);
    match *condition {
        Condition::Greater(p, v) => value(p) > v,
        Condition::Less(p, v) => value(p) < v,
        Condition::Equal(p, v) => value(p) == v,
        Condition::NotEqual(p, v) => value(p) != v,
        Condition::IsTrue(p) | Condition::Trigger(p) => value(p) != Fixed::ZERO,
        Condition::IsFalse(p) => value(p) == Fixed::ZERO,
    }
}

/// Whether a state's exit time lets its transition go.
///
/// For a looping state and an exit time within one pass, the transition
/// leaves at that point of a cycle: the test is whether the last advance
/// passed it, and it comes round again every loop. Otherwise (a state that
/// plays once, or an exit time counted in passes) the test is whether the
/// state's time has been at or beyond the point since it was entered — a
/// level, not an edge, so a transition that could not be taken on the tick
/// the time was crossed is taken as soon as it can be, and a state entered
/// part-way through, past its exit time, leaves at once. "Beyond" follows
/// the direction the state plays in.
fn exit_reached(instance: &Instance, exit: Fixed, looping: bool, backwards: bool) -> bool {
    let exit = Phase::from_fixed(exit);
    if !(looping && exit.0 <= Phase::ONE) {
        return if backwards {
            instance.low <= exit
        } else {
            instance.high >= exit
        };
    }
    let (from, to) = if instance.previous <= instance.phase {
        (instance.previous, instance.phase)
    } else {
        (instance.phase, instance.previous)
    };
    // The latest crossing point at or before `to`.
    let loops = (to.0.saturating_sub(exit.0)).div_euclid(Phase::ONE);
    if loops < 0 {
        return false;
    }
    let point = exit.0.saturating_add(loops.saturating_mul(Phase::ONE));
    if instance.first {
        point >= from.0
    } else {
        point > from.0
    }
}

impl Update<'_> {
    fn reset_machine(&mut self, machine: usize) {
        let def = &self.graph.machines[machine];
        self.machines[machine] = MachineRuntime::at_entry(def);
        if let Motion::Machine(sub) = def.states[usize::from(def.entry)].desc.motion {
            self.reset_machine(usize::from(sub.0));
        }
    }

    fn clip_progress(
        &mut self,
        clip_index: usize,
        from: Fixed,
        to: Fixed,
        loop_mode: LoopMode,
        first: bool,
        weight: Fixed,
    ) {
        let clip = &self.clips[clip_index];
        self.scratch.clear();
        clip.events_over(from, to, loop_mode, first, self.scratch);
        for event in self.scratch.iter() {
            self.events.push(FiredEvent {
                layer: u32::try_from(self.layer).unwrap_or(u32::MAX),
                clip: u32::try_from(clip_index).unwrap_or(u32::MAX),
                event: u32::try_from(*event).unwrap_or(u32::MAX),
                weight,
            });
        }
        if self.layer == 0
            && let Some(config) = &self.graph.root_motion
        {
            let delta = clip.root_motion(config, from, to, loop_mode);
            self.root.translation += delta.translation * weight;
            let turn = math::nlerp(Quat::IDENTITY, delta.rotation, weight);
            self.root.rotation = math::quat_mul(self.root.rotation, turn);
        }
    }

    /// Works out a playing state's blend weights and cycle length: seconds
    /// per unit of phase at normal speed. A clip's length, a blend's
    /// weighted cycle length, one for states whose phase is plain time,
    /// zero for a blend with nothing to play.
    fn prepare(&self, machine: usize, instance: &Instance) -> Prepared {
        let state = &self.graph.machines[machine].states[usize::from(instance.state)].desc;
        let mut weights = [Fixed::ZERO; MAX_BLEND_SAMPLES];
        let period = match &state.motion {
            Motion::Empty | Motion::Machine(_) | Motion::Scrub { .. } => Fixed::ONE,
            Motion::Clip(c) => {
                let d = self.clips[*c].duration();
                if d > Fixed::ZERO { d } else { Fixed::ONE }
            }
            motion @ (Motion::Blend1D { .. }
            | Motion::Blend2D { .. }
            | Motion::BlendDirect { .. }) => {
                let mut period = Fixed::ZERO;
                let (clips, sync) = Graph::blend_weights(motion, self.params, &mut weights);
                for (i, c) in clips.iter().enumerate() {
                    if weights[i] > Fixed::ZERO {
                        let d = self.clips[*c].duration();
                        period += weights[i] * blend_sample_period(sync, i, instance.phase, d);
                    }
                }
                period
            }
        };
        Prepared { period, weights }
    }

    /// Moves one playing state on by `dt` (seconds at 48 fractional bits).
    /// `shared_period` replaces the state's own cycle length while a
    /// synchronised transition has it advancing in step with another
    /// state; `nested_weight` is what a nested machine's events carry.
    #[expect(
        clippy::too_many_arguments,
        reason = "one state's whole tick, one arm per kind of motion"
    )]
    fn advance(
        &mut self,
        machine: usize,
        instance: Instance,
        dt: i128,
        weight: Fixed,
        nested_weight: Fixed,
        prepared: &Prepared,
        shared_period: Option<Fixed>,
    ) -> Instance {
        let graph = self.graph;
        let state = &graph.machines[machine].states[usize::from(instance.state)].desc;
        let mut speed = state.speed;
        if let Some(p) = state.speed_param {
            speed *= Graph::param_value(self.params, p);
        }
        // The state's own share of time, still at 48 bits.
        let step = dt.checked_mul(i128::from(speed.to_bits())).map_or(
            if (dt < 0) == (speed < Fixed::ZERO) {
                i128::MAX
            } else {
                i128::MIN
            },
            |p| (p + (1 << 15)) >> 16,
        );
        // Time into phase, keeping what the division leaves over.
        let period = i128::from(shared_period.unwrap_or(prepared.period).to_bits());
        let (turn, carry) = if period > 0 {
            let time = step.saturating_add(i128::from(instance.carry));
            (
                saturate(time.div_euclid(period)),
                saturate(time.rem_euclid(period)),
            )
        } else {
            (0, 0)
        };
        let mut out = instance;
        out.first = instance.fresh;
        out.fresh = false;
        out.previous = instance.phase;
        out.carry = carry;
        let moved = Phase(instance.phase.0.saturating_add(turn));
        match &state.motion {
            Motion::Empty => out = out.moved_to(moved),
            Motion::Machine(sub) => {
                out = out.moved_to(moved);
                self.update_machine(usize::from(sub.0), step, nested_weight);
            }
            Motion::Clip(c) => {
                let d = self.clips[*c].duration();
                out = out.moved_to(moved);
                // Events fire even at zero weight (a state just starting to
                // fade in): the weight is reported so the game can decide.
                self.clip_progress(
                    *c,
                    instance.phase.times(d),
                    out.phase.times(d),
                    state.loop_mode,
                    out.first,
                    weight,
                );
            }
            Motion::Scrub { clip, param } => {
                let d = self.clips[*clip].duration();
                let shown = Phase::from_fixed(Graph::param_value(self.params, *param));
                // Entering the state is a jump, not a sweep: nothing fires
                // for the distance between the start offset and the value.
                let from = if out.first { shown } else { instance.phase };
                out.previous = from;
                out.carry = 0;
                out = out.moved_to(shown);
                self.clip_progress(
                    *clip,
                    from.times(d),
                    shown.times(d),
                    state.loop_mode,
                    out.first,
                    weight,
                );
            }
            Motion::Blend1D { clips, sync, .. }
            | Motion::Blend2D { clips, sync, .. }
            | Motion::BlendDirect { clips, sync, .. } => {
                out = out.moved_to(moved);
                for (i, c) in clips.iter().enumerate() {
                    let sample_weight = prepared.weights[i];
                    if sample_weight <= Fixed::ZERO {
                        continue;
                    }
                    let d = self.clips[*c].duration();
                    let synced = state.loop_mode == LoopMode::Loop
                        && sync.get(i).is_some_and(Option::is_some);
                    // Events and root motion want unwrapped time, as a clip
                    // state gives them: wrapped positions cannot tell a turn
                    // or a wrap from standing still. Only a synchronised
                    // sample has no unwrapped time; its wrapped one is
                    // unwrapped by the direction of the step.
                    let (from, to) = if synced {
                        let from = blend_sample_time(sync, i, instance.phase, state.loop_mode, d);
                        let mut to = blend_sample_time(sync, i, out.phase, state.loop_mode, d);
                        if turn >= 0 && to < from {
                            to += d;
                        } else if turn < 0 && to > from {
                            to -= d;
                        }
                        (from, to)
                    } else {
                        (instance.phase.times(d), out.phase.times(d))
                    };
                    self.clip_progress(
                        *c,
                        from,
                        to,
                        state.loop_mode,
                        out.first,
                        weight * sample_weight,
                    );
                }
            }
        }
        out
    }

    fn passes(&self, machine: usize, t: &TransitionDef, instance: &Instance, current: u16) -> bool {
        if (t.to == instance.state || t.to == current) && !t.desc.to_self {
            return false;
        }
        if !t.desc.conditions.iter().all(|c| holds(c, self.params)) {
            return false;
        }
        let Some(exit) = t.desc.exit_time else {
            return true;
        };
        let state = &self.graph.machines[machine].states[usize::from(instance.state)].desc;
        let rate = state
            .speed_param
            .map_or(Fixed::ONE, |p| Graph::param_value(self.params, p));
        let backwards = (state.speed < Fixed::ZERO) != (rate < Fixed::ZERO);
        exit_reached(instance, exit, state.loop_mode == LoopMode::Loop, backwards)
    }

    /// The first transition that may be taken now: whether it is an
    /// any-state transition, its index in its list, its target, and the
    /// state whose list holds it.
    fn pick(&self, machine: usize, rt: &MachineRuntime) -> Option<(bool, usize, u16, u16)> {
        let def = &self.graph.machines[machine];
        let current = rt.current.state;
        let scan = |from_any: bool, instance: &Instance, limit: usize| {
            let list = if from_any {
                &def.any
            } else {
                &def.states[usize::from(instance.state)].transitions
            };
            list.iter()
                .take(limit)
                .position(|t| self.passes(machine, t, instance, current))
                .map(|i| (from_any, i, list[i].to, instance.state))
        };
        if !rt.in_transition {
            return scan(true, &rt.current, usize::MAX)
                .or_else(|| scan(false, &rt.current, usize::MAX));
        }
        let source = rt.fading[rt.fading_len.saturating_sub(1)].instance;
        let limit = |from_any: bool| {
            if rt.ordered && rt.from_any == from_any {
                rt.index
            } else if rt.ordered && rt.from_any {
                // An any-state transition outranks every state transition.
                0
            } else {
                usize::MAX
            }
        };
        let from_source =
            || scan(true, &source, limit(true)).or_else(|| scan(false, &source, limit(false)));
        let from_destination = || scan(false, &rt.current, usize::MAX);
        match rt.interruption {
            Interruption::None => None,
            Interruption::Source => from_source(),
            Interruption::Destination => from_destination(),
            Interruption::SourceThenDestination => from_source().or_else(from_destination),
            Interruption::DestinationThenSource => from_destination().or_else(from_source),
        }
    }

    fn begin(
        &mut self,
        machine: usize,
        rt: &mut MachineRuntime,
        to: u16,
        desc: &TransitionDesc,
        from_any: bool,
        index: usize,
    ) {
        // A trigger stays set until the update is over, so a transition on
        // another layer that waits for the same trigger sees it too.
        for c in &desc.conditions {
            if let Condition::Trigger(p) = c {
                self.consumed.push(p.0);
            }
        }
        // The outgoing mix becomes: what was fading, scaled down, plus the
        // state that was current.
        let w = rt.fade_weight();
        let mut list = [Fading::default(); MAX_FADING + 1];
        let mut len = 0;
        if rt.in_transition {
            for f in &rt.fading[..rt.fading_len] {
                list[len] = Fading {
                    instance: f.instance,
                    weight: f.weight * (Fixed::ONE - w),
                };
                len += 1;
            }
        }
        list[len] = Fading {
            instance: rt.current,
            weight: if rt.in_transition { w } else { Fixed::ONE },
        };
        len += 1;
        if len > MAX_FADING {
            // Drop the weakest of the older entries; the newest stays last.
            let weakest = (0..len - 1).min_by_key(|i| list[*i].weight).unwrap_or(0);
            list.copy_within(weakest + 1..len, weakest);
            len -= 1;
        }
        let total: Fixed = list[..len].iter().map(|f| f.weight).sum();
        if total > Fixed::ZERO {
            for f in &mut list[..len] {
                f.weight /= total;
            }
        } else {
            list[len - 1].weight = Fixed::ONE;
        }
        rt.fading[..len].copy_from_slice(&list[..len]);
        rt.fading_len = len;
        let offset = Phase::from_fixed(desc.offset);
        let start = if desc.sync {
            Phase(rt.current.phase.fract().0.saturating_add(offset.0))
        } else {
            offset
        };
        rt.current = Instance::start(to, start);
        rt.sync = desc.sync && desc.duration > Fixed::ZERO;
        rt.elapsed = 0;
        rt.duration = desc.duration;
        rt.curve = desc.curve;
        rt.interruption = desc.interruption;
        rt.ordered = desc.ordered_interruption;
        rt.from_any = from_any;
        rt.index = index;
        rt.in_transition = desc.duration > Fixed::ZERO;
        rt.started = true;
        if !rt.in_transition {
            rt.fading_len = 0;
        }
        // A nested machine starts afresh — unless a state still fading out
        // is showing it, in which case it carries on: restarting it would
        // snap the outgoing pose.
        let def = &self.graph.machines[machine];
        if let Motion::Machine(sub) = def.states[usize::from(to)].desc.motion {
            let shown = rt.fading[..rt.fading_len]
                .iter()
                .any(|f| f.instance.state == to);
            if !shown {
                self.reset_machine(usize::from(sub.0));
            }
        }
    }

    /// Advances one machine by `dt` (seconds at 48 fractional bits). A
    /// machine reached twice in one update moves only the first time.
    fn update_machine(&mut self, machine: usize, dt: i128, weight: Fixed) {
        if core::mem::replace(&mut self.visited[machine], true) {
            return;
        }
        let graph = self.graph;
        let def = &graph.machines[machine];
        let mut rt = self.machines[machine];
        rt.started = core::mem::take(&mut rt.pending);
        let w = rt.fade_weight();
        let len = rt.fading_len;

        // Slot 0 is the current state; the fading ones follow.
        let instance_at = |rt: &MachineRuntime, slot: usize| {
            if slot == 0 {
                rt.current
            } else {
                rt.fading[slot - 1].instance
            }
        };
        let mut shares = [Fixed::ZERO; MAX_FADING + 1];
        let mut prepared = [Prepared {
            period: Fixed::ZERO,
            weights: [Fixed::ZERO; MAX_BLEND_SAMPLES],
        }; MAX_FADING + 1];
        shares[0] = weight * w;
        for k in 0..len {
            shares[k + 1] = weight * (Fixed::ONE - w) * rt.fading[k].weight;
        }
        for (slot, p) in prepared.iter_mut().enumerate().take(len + 1) {
            *p = self.prepare(machine, &instance_at(&rt, slot));
        }
        // A synchronised transition has its two states share one cycle
        // length, sliding from the source's to the destination's.
        let common = if rt.in_transition && rt.sync && len > 0 {
            Some(math::lerp(prepared[len].period, prepared[0].period, w))
        } else {
            None
        };
        for slot in 0..=len {
            let instance = instance_at(&rt, slot);
            // A nested machine is advanced by the first state that shows
            // it, with the weight of every state that does.
            let is_nested = matches!(
                def.states[usize::from(instance.state)].desc.motion,
                Motion::Machine(_)
            );
            let nested_weight = if is_nested {
                (0..=len)
                    .filter(|other| instance_at(&rt, *other).state == instance.state)
                    .map(|other| shares[other])
                    .sum()
            } else {
                Fixed::ZERO
            };
            let period = if slot == 0 || slot == len {
                common
            } else {
                None
            };
            let advanced = self.advance(
                machine,
                instance,
                dt,
                shares[slot],
                nested_weight,
                &prepared[slot],
                period,
            );
            if slot == 0 {
                rt.current = advanced;
            } else {
                rt.fading[slot - 1].instance = advanced;
            }
        }
        if let Some((from_any, index, to, source)) = self.pick(machine, &rt) {
            let list = if from_any {
                &def.any
            } else {
                &def.states[usize::from(source)].transitions
            };
            self.begin(machine, &mut rt, to, &list[index].desc, from_any, index);
        } else if rt.in_transition {
            // A fade runs on elapsed time, which only goes forwards: a
            // nested machine shown by a state played backwards is handed a
            // negative step, which its states play backwards, but its fade
            // still has to finish.
            let elapsed = dt.checked_abs().unwrap_or(i128::MAX);
            rt.elapsed = rt
                .elapsed
                .saturating_add(saturate((elapsed + (1 << 15)) >> 16));
            if i128::from(rt.elapsed) >= i128::from(rt.duration.to_bits()) << 16 {
                rt.in_transition = false;
                rt.fading_len = 0;
            }
        }
        self.machines[machine] = rt;
    }
}

/// Reusable pose buffers for [`Animator::evaluate`]. Grows to the deepest
/// blend it has seen, then never allocates again. One per thread of
/// evaluation, shared across characters.
#[derive(Clone, Debug, Default)]
pub struct EvalScratch {
    free: Vec<Pose>,
    /// The cursors of the character being evaluated, borrowed from its
    /// [`EvalCache`] for the length of one evaluation.
    cursors: Vec<ClipCursor>,
    next: usize,
    cached: bool,
}

impl EvalScratch {
    /// An empty scratch.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn take(&mut self) -> Pose {
        self.free.pop().unwrap_or_default()
    }

    fn give(&mut self, pose: Pose) {
        self.free.push(pose);
    }

    /// Samples a clip, through the next cursor in line when a cache is
    /// attached. Clips are visited in the same order every tick while the
    /// playing states stay the same, so each keeps meeting its own cursor;
    /// after a change a cursor may meet a different clip, which costs one
    /// search and nothing else.
    fn sample(&mut self, clip: &Clip, time: Fixed, out: &mut Pose) {
        if !self.cached {
            clip.sample_at(time, out);
            return;
        }
        if self.cursors.len() <= self.next {
            self.cursors.resize_with(self.next + 1, ClipCursor::default);
        }
        clip.sample(time, &mut self.cursors[self.next], out);
        self.next += 1;
    }
}

/// One character's sampling cursors for [`Animator::evaluate_cached`].
///
/// Purely an accelerator: it never changes the pose, so it is not part of
/// any digest and need not be saved, rolled back or kept in step between
/// machines.
#[derive(Clone, Debug, Default)]
pub struct EvalCache {
    cursors: Vec<ClipCursor>,
}

impl EvalCache {
    /// An empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

struct Eval<'a> {
    graph: &'a Graph,
    clips: &'a [Clip],
    skeleton: &'a Skeleton,
    params: &'a [Fixed],
    machines: &'a [MachineRuntime],
    additive: bool,
    /// An override layer above the base: a state with nothing to play
    /// contributes nothing, so the layers below show through it.
    pass_through: bool,
}

impl Eval<'_> {
    fn base(&self, out: &mut Pose) {
        if self.additive {
            out.resize(self.skeleton.joint_count());
            out.reset_to_identity();
        } else {
            out.reset_to_rest(self.skeleton);
        }
    }

    /// How much of a pose a state with nothing to play stands for.
    fn nothing(&self) -> Fixed {
        if self.pass_through {
            Fixed::ZERO
        } else {
            Fixed::ONE
        }
    }

    /// Evaluates one playing state into `out` and returns its presence:
    /// one when it produced a pose, zero when it has nothing to show and
    /// the layer passes through.
    fn instance(
        &self,
        machine: usize,
        instance: &Instance,
        out: &mut Pose,
        scratch: &mut EvalScratch,
    ) -> Fixed {
        let state = &self.graph.machines[machine].states[usize::from(instance.state)].desc;
        match &state.motion {
            Motion::Empty => {
                self.base(out);
                self.nothing()
            }
            Motion::Machine(sub) => self.machine(usize::from(sub.0), out, scratch),
            Motion::Clip(c) | Motion::Scrub { clip: c, .. } => {
                self.base(out);
                let clip = &self.clips[*c];
                let d = clip.duration();
                scratch.sample(clip, state.loop_mode.wrap(instance.phase.times(d), d), out);
                Fixed::ONE
            }
            motion @ (Motion::Blend1D { .. }
            | Motion::Blend2D { .. }
            | Motion::BlendDirect { .. }) => {
                self.base(out);
                let mut weights = [Fixed::ZERO; MAX_BLEND_SAMPLES];
                let (clips, sync) = Graph::blend_weights(motion, self.params, &mut weights);
                let mut total = Fixed::ZERO;
                let mut tmp = scratch.take();
                for (i, c) in clips.iter().enumerate() {
                    if weights[i] <= Fixed::ZERO {
                        continue;
                    }
                    let clip = &self.clips[*c];
                    let time = blend_sample_time(
                        sync,
                        i,
                        instance.phase,
                        state.loop_mode,
                        clip.duration(),
                    );
                    if total == Fixed::ZERO {
                        scratch.sample(clip, time, out);
                        total = weights[i];
                    } else {
                        self.base(&mut tmp);
                        scratch.sample(clip, time, &mut tmp);
                        total += weights[i];
                        blend_in_place(out, &tmp, weights[i] / total, None);
                    }
                }
                scratch.give(tmp);
                if total > Fixed::ZERO {
                    Fixed::ONE
                } else {
                    self.nothing()
                }
            }
        }
    }

    /// Evaluates a machine — its current state and whatever is still
    /// fading out — into `out`, and returns the presence of the result.
    /// States are folded in by weight times presence, so a fade between a
    /// state with nothing to play and one with a pose is a fade of
    /// presence, not a blend with the rest pose.
    fn machine(&self, machine: usize, out: &mut Pose, scratch: &mut EvalScratch) -> Fixed {
        let rt = &self.machines[machine];
        let presence = self.instance(machine, &rt.current, out, scratch);
        let w = rt.fade_weight();
        if rt.fading_len == 0 || w >= Fixed::ONE {
            return presence;
        }
        let mut total = w * presence;
        let mut tmp = scratch.take();
        for f in &rt.fading[..rt.fading_len] {
            let share = (Fixed::ONE - w) * f.weight;
            if share <= Fixed::ZERO {
                continue;
            }
            let contribution = share * self.instance(machine, &f.instance, &mut tmp, scratch);
            if contribution <= Fixed::ZERO {
                continue;
            }
            if total == Fixed::ZERO {
                out.copy_from(&tmp);
                total = contribution;
            } else {
                total += contribution;
                blend_in_place(out, &tmp, contribution / total, None);
            }
        }
        scratch.give(tmp);
        total.min(Fixed::ONE)
    }
}

/// One character's animation state for a [`Graph`].
///
/// Everything that affects future behaviour is in [`Self::digest`]; the
/// fired-event list and the root-motion delta are outputs of the last
/// update and are left out.
#[derive(Clone, Debug)]
pub struct Animator {
    params: Vec<Fixed>,
    layer_weights: Vec<Fixed>,
    machines: Vec<MachineRuntime>,
    events: Vec<FiredEvent>,
    scratch: Vec<usize>,
    /// Per-update working memory: which machines have advanced, and which
    /// triggers were used.
    visited: Vec<bool>,
    consumed: Vec<u16>,
    root: Transform3,
}

impl Animator {
    /// A fresh instance: parameters at their defaults, every machine at
    /// its entry state.
    #[must_use]
    pub fn new(graph: &Graph) -> Self {
        Self {
            params: graph.params.iter().map(|p| p.default).collect(),
            layer_weights: graph.layers.iter().map(|l| l.weight).collect(),
            machines: graph
                .machines
                .iter()
                .map(MachineRuntime::at_entry)
                .collect(),
            events: Vec::new(),
            scratch: Vec::new(),
            visited: vec![false; graph.machines.len()],
            consumed: Vec::new(),
            root: Transform3::IDENTITY,
        }
    }

    /// Sets a number parameter.
    pub fn set_number(&mut self, id: ParamId, value: Fixed) {
        if let Some(v) = self.params.get_mut(usize::from(id.0)) {
            *v = value;
        }
    }

    /// Sets a flag parameter.
    pub fn set_flag(&mut self, id: ParamId, value: bool) {
        self.set_number(id, if value { Fixed::ONE } else { Fixed::ZERO });
    }

    /// Sets a trigger. It stays set — through any number of updates, and
    /// while the transition that wants it is blocked — until an update in
    /// which a transition uses it, or until [`Self::reset_trigger`]. It is
    /// cleared at the end of that update, so every layer and nested machine
    /// waiting on the same trigger sees it in the same tick.
    pub fn set_trigger(&mut self, id: ParamId) {
        self.set_number(id, Fixed::ONE);
    }

    /// Clears a trigger that has not been consumed.
    pub fn reset_trigger(&mut self, id: ParamId) {
        self.set_number(id, Fixed::ZERO);
    }

    /// A number parameter's value.
    #[must_use]
    pub fn number(&self, id: ParamId) -> Fixed {
        Graph::param_value(&self.params, id)
    }

    /// Whether a flag or trigger is set.
    #[must_use]
    pub fn flag(&self, id: ParamId) -> bool {
        self.number(id) != Fixed::ZERO
    }

    /// Sets a layer's weight; values outside `0..=1` are clamped.
    pub fn set_layer_weight(&mut self, layer: usize, weight: Fixed) {
        if let Some(w) = self.layer_weights.get_mut(layer) {
            *w = weight.clamp(Fixed::ZERO, Fixed::ONE);
        }
    }

    /// A layer's weight.
    #[must_use]
    pub fn layer_weight(&self, layer: usize) -> Fixed {
        self.layer_weights
            .get(layer)
            .copied()
            .unwrap_or(Fixed::ZERO)
    }

    /// Advances every layer by `dt` seconds: moves state time on, takes at
    /// most one transition per machine, and returns the clip events that
    /// fired, in layer order. `graph` and `clips` must be the ones the
    /// animator was created for; with any others nothing happens.
    ///
    /// Time only runs forwards: a negative `dt` is treated as zero (play a
    /// state backwards with a negative speed instead; its clips then run
    /// backwards, while cross-fades, those of a machine nested in it
    /// included, still run forwards). Playback keeps the fraction of a tick
    /// that does not fit the stored time, so any rate, however slow,
    /// advances exactly on average.
    ///
    /// Each update reports the events of the half-open stretch of playback
    /// it covers, so every event fires once per pass however the ticks fall
    /// (a tick longer than a whole pass reports each event once; see
    /// [`Clip::events_over`]).
    pub fn update(&mut self, graph: &Graph, clips: &[Clip], dt: Fixed) -> &[FiredEvent] {
        self.events.clear();
        self.root = Transform3::IDENTITY;
        if !self.fits(graph, clips) {
            return &self.events;
        }
        self.visited.clear();
        self.visited.resize(self.machines.len(), false);
        self.consumed.clear();
        // Seconds at 48 fractional bits from here down.
        let dt = i128::from(dt.max(Fixed::ZERO).to_bits()) << 32;
        for (layer, desc) in graph.layers.iter().enumerate() {
            let weight = if layer == 0 {
                Fixed::ONE
            } else {
                self.layer_weights[layer]
            };
            let mut update = Update {
                graph,
                clips,
                params: &mut self.params,
                machines: &mut self.machines,
                visited: &mut self.visited,
                consumed: &mut self.consumed,
                events: &mut self.events,
                scratch: &mut self.scratch,
                root: &mut self.root,
                layer,
            };
            update.update_machine(usize::from(desc.machine.0), dt, weight);
        }
        for trigger in &self.consumed {
            // Only parameters of this graph are ever consumed.
            self.params[usize::from(*trigger)] = Fixed::ZERO;
        }
        &self.events
    }

    /// The events fired by the last update.
    #[must_use]
    pub fn events(&self) -> &[FiredEvent] {
        &self.events
    }

    /// The base layer's root motion over the last update, expressed in the
    /// character's own frame: multiply it onto the character's transform.
    /// Identity unless the graph enables root motion.
    #[must_use]
    pub fn root_motion(&self) -> Transform3 {
        self.root
    }

    /// Starts a cross-fade to a state of a layer's machine, regardless of
    /// its transitions: the scripted equivalent of a transition. A negative
    /// `fade` is treated as zero.
    pub fn play(&mut self, graph: &Graph, layer: usize, state: StateId, fade: Fixed) {
        let Some(machine) = graph.layer_machine(layer).map(|m| usize::from(m.0)) else {
            return;
        };
        if self.machines.len() != graph.machines.len()
            || state.index() >= graph.machines[machine].states.len()
        {
            return;
        }
        let desc = TransitionDesc {
            duration: fade.max(Fixed::ZERO),
            ..TransitionDesc::default()
        };
        let mut rt = self.machines[machine];
        let mut update = Update {
            graph,
            clips: &[],
            params: &mut self.params,
            machines: &mut self.machines,
            visited: &mut self.visited,
            consumed: &mut self.consumed,
            events: &mut self.events,
            scratch: &mut self.scratch,
            root: &mut self.root,
            layer,
        };
        update.begin(machine, &mut rt, state.0, &desc, true, 0);
        // Reported now, and again by the next update.
        rt.pending = true;
        self.machines[machine] = rt;
    }

    fn layer_runtime(&self, graph: &Graph, layer: usize) -> Option<&MachineRuntime> {
        let machine = graph.layer_machine(layer)?;
        self.machines.get(usize::from(machine.0))
    }

    /// The state a layer's machine is in (the destination, during a
    /// transition).
    #[must_use]
    pub fn current_state(&self, graph: &Graph, layer: usize) -> Option<StateId> {
        self.layer_runtime(graph, layer)
            .map(|rt| StateId(rt.current.state))
    }

    /// The state a nested machine is in.
    #[must_use]
    pub fn machine_state(&self, machine: MachineId) -> Option<StateId> {
        self.machines
            .get(usize::from(machine.0))
            .map(|rt| StateId(rt.current.state))
    }

    /// Normalised time of a layer's current state, unwrapped: 2.25 is a
    /// quarter of the way through the third loop. Rounded to the sixteen
    /// fractional bits of [`Fixed`]; playback itself is kept finer.
    #[must_use]
    pub fn state_time(&self, graph: &Graph, layer: usize) -> Fixed {
        self.layer_runtime(graph, layer)
            .map_or(Fixed::ZERO, |rt| rt.current.phase.to_fixed())
    }

    /// Whether a layer's machine is cross-fading.
    #[must_use]
    pub fn in_transition(&self, graph: &Graph, layer: usize) -> bool {
        self.layer_runtime(graph, layer)
            .is_some_and(|rt| rt.in_transition)
    }

    /// The state a layer's cross-fade is leaving, or `None` when it is not
    /// cross-fading.
    #[must_use]
    pub fn transition_source(&self, graph: &Graph, layer: usize) -> Option<StateId> {
        let rt = self.layer_runtime(graph, layer)?;
        if !rt.in_transition || rt.fading_len == 0 {
            return None;
        }
        Some(StateId(rt.fading[rt.fading_len - 1].instance.state))
    }

    /// How far a layer's cross-fade has got: the weight of the state being
    /// entered, `0..=1`; one when no fade is in flight.
    #[must_use]
    pub fn transition_progress(&self, graph: &Graph, layer: usize) -> Fixed {
        self.layer_runtime(graph, layer)
            .map_or(Fixed::ONE, MachineRuntime::fade_weight)
    }

    /// Whether a transition began on a layer during the last update, or
    /// was scripted with [`Self::play`] since the update before it — true
    /// from the `play` call until the update after the next: the moment to
    /// start an [`crate::Inertializer`] when using zero-length transitions.
    #[must_use]
    pub fn transition_started(&self, graph: &Graph, layer: usize) -> bool {
        self.layer_runtime(graph, layer)
            .is_some_and(|rt| rt.started)
    }

    /// Produces the pose for the current state: every layer evaluated and
    /// combined, root motion removed if the graph extracts it. Reads the
    /// animator and changes nothing.
    ///
    /// On an override layer above the base, a state with nothing to play
    /// ([`Motion::Empty`], or a blend with no weight) contributes nothing:
    /// the layers below show through, and a fade between such a state and
    /// one with a pose fades the layer in or out. On the base layer the
    /// same state is the rest pose.
    pub fn evaluate(
        &self,
        graph: &Graph,
        clips: &[Clip],
        skeleton: &Skeleton,
        out: &mut Pose,
        scratch: &mut EvalScratch,
    ) {
        if !self.fits(graph, clips) {
            return;
        }
        for (layer, desc) in graph.layers.iter().enumerate() {
            let eval = Eval {
                graph,
                clips,
                skeleton,
                params: &self.params,
                machines: &self.machines,
                additive: layer > 0 && desc.mode == LayerMode::Additive,
                pass_through: layer > 0 && desc.mode == LayerMode::Override,
            };
            let machine = usize::from(desc.machine.0);
            if layer == 0 {
                eval.machine(machine, out, scratch);
                continue;
            }
            let weight = self.layer_weights[layer];
            if weight <= Fixed::ZERO {
                continue;
            }
            let mut tmp = scratch.take();
            let presence = eval.machine(machine, &mut tmp, scratch);
            let weight = weight * presence;
            if weight > Fixed::ZERO {
                match desc.mode {
                    LayerMode::Override => blend_in_place(out, &tmp, weight, desc.mask.as_ref()),
                    LayerMode::Additive => add(out, &tmp, weight, desc.mask.as_ref()),
                }
            }
            scratch.give(tmp);
        }
        if let Some(config) = &graph.root_motion {
            config.strip(out);
        }
    }

    /// Feeds every field that affects future behaviour to `sink`, in a
    /// fixed order.
    fn words(&self, sink: &mut dyn FnMut(i64)) {
        let count = |n: usize| i64::try_from(n).unwrap_or(i64::MAX);
        sink(count(self.params.len()));
        for p in &self.params {
            sink(p.to_bits());
        }
        sink(count(self.layer_weights.len()));
        for w in &self.layer_weights {
            sink(w.to_bits());
        }
        sink(count(self.machines.len()));
        let instance = |i: &Instance, sink: &mut dyn FnMut(i64)| {
            sink(i64::from(i.state));
            sink(i.phase.0);
            sink(i.previous.0);
            sink(i.carry);
            sink(i.low.0);
            sink(i.high.0);
            sink(i64::from(i.fresh) | (i64::from(i.first) << 1));
        };
        for m in &self.machines {
            instance(&m.current, sink);
            sink(count(m.fading_len));
            for f in &m.fading[..m.fading_len] {
                instance(&f.instance, sink);
                sink(f.weight.to_bits());
            }
            sink(
                i64::from(m.in_transition)
                    | (i64::from(m.ordered) << 1)
                    | (i64::from(m.from_any) << 2)
                    | (i64::from(m.started) << 3)
                    | (i64::from(m.sync) << 4)
                    | (i64::from(m.pending) << 5),
            );
            sink(m.elapsed);
            sink(m.duration.to_bits());
            sink(match m.curve {
                FadeCurve::Linear => 0,
                FadeCurve::Smooth => 1,
                FadeCurve::EaseIn => 2,
                FadeCurve::EaseOut => 3,
            });
            sink(match m.interruption {
                Interruption::None => 0,
                Interruption::Source => 1,
                Interruption::Destination => 2,
                Interruption::SourceThenDestination => 3,
                Interruption::DestinationThenSource => 4,
            });
            sink(count(m.index));
        }
    }

    /// FNV-1a over the parameters, layer weights and every machine's
    /// state. Two animators with equal digests behave identically from
    /// here on, given the same inputs.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut h = Fnv::new();
        self.words(&mut |w| h.bytes(&w.to_le_bytes()));
        h.finish()
    }

    /// Appends the animator's state to `out`, for rollback or saving.
    pub fn snapshot(&self, out: &mut Vec<u8>) {
        self.words(&mut |w| out.extend_from_slice(&w.to_le_bytes()));
    }

    /// Restores a state written by [`Self::snapshot`] for the same graph.
    /// The outputs of the timeline being left — the fired events and the
    /// root-motion delta — are cleared.
    ///
    /// # Errors
    ///
    /// [`AnimError::Malformed`] if the bytes do not describe a state of
    /// this graph; the animator is left unchanged.
    #[expect(
        clippy::too_many_lines,
        reason = "one pass over the words, each validated where it is read"
    )]
    pub fn restore(&mut self, graph: &Graph, bytes: &[u8]) -> Result<(), AnimError> {
        const BAD: AnimError = AnimError::Malformed("animator snapshot does not fit the graph");
        if !bytes.len().is_multiple_of(8) {
            return Err(BAD);
        }
        let mut words = bytes.as_chunks::<8>().0.iter().map(|c| {
            let mut a = [0u8; 8];
            a.copy_from_slice(c);
            i64::from_le_bytes(a)
        });
        let mut next = || words.next().ok_or(BAD);
        let expect = |value: i64, n: usize| {
            if usize::try_from(value).is_ok_and(|v| v == n) {
                Ok(())
            } else {
                Err(BAD)
            }
        };
        let mut restored = Animator::new(graph);
        expect(next()?, graph.params.len())?;
        for p in &mut restored.params {
            *p = Fixed::from_bits(next()?);
        }
        expect(next()?, graph.layers.len())?;
        for w in &mut restored.layer_weights {
            *w = Fixed::from_bits(next()?);
        }
        expect(next()?, graph.machines.len())?;
        for (m, def) in restored.machines.iter_mut().zip(&graph.machines) {
            let instance = |next: &mut dyn FnMut() -> Result<i64, AnimError>| {
                let state = u16::try_from(next()?).map_err(|_| BAD)?;
                if usize::from(state) >= def.states.len() {
                    return Err(BAD);
                }
                let phase = Phase(next()?);
                let previous = Phase(next()?);
                let carry = next()?;
                let low = Phase(next()?);
                let high = Phase(next()?);
                let flags = next()?;
                if !(0..4).contains(&flags) {
                    return Err(BAD);
                }
                Ok(Instance {
                    state,
                    phase,
                    previous,
                    carry,
                    low,
                    high,
                    fresh: flags & 1 != 0,
                    first: flags & 2 != 0,
                })
            };
            m.current = instance(&mut next)?;
            m.fading_len = usize::try_from(next()?).map_err(|_| BAD)?;
            if m.fading_len > MAX_FADING {
                return Err(BAD);
            }
            for k in 0..m.fading_len {
                m.fading[k].instance = instance(&mut next)?;
                m.fading[k].weight = Fixed::from_bits(next()?);
            }
            let flags = next()?;
            if !(0..64).contains(&flags) {
                return Err(BAD);
            }
            m.in_transition = flags & 1 != 0;
            m.ordered = flags & 2 != 0;
            m.from_any = flags & 4 != 0;
            m.started = flags & 8 != 0;
            m.sync = flags & 16 != 0;
            m.pending = flags & 32 != 0;
            m.elapsed = next()?;
            m.duration = Fixed::from_bits(next()?);
            m.curve = match next()? {
                0 => FadeCurve::Linear,
                1 => FadeCurve::Smooth,
                2 => FadeCurve::EaseIn,
                3 => FadeCurve::EaseOut,
                _ => return Err(BAD),
            };
            m.interruption = match next()? {
                0 => Interruption::None,
                1 => Interruption::Source,
                2 => Interruption::Destination,
                3 => Interruption::SourceThenDestination,
                4 => Interruption::DestinationThenSource,
                _ => return Err(BAD),
            };
            m.index = usize::try_from(next()?).map_err(|_| BAD)?;
            if m.in_transition && (m.fading_len == 0 || m.duration <= Fixed::ZERO) {
                return Err(BAD);
            }
        }
        if next().is_ok() {
            return Err(BAD);
        }
        core::mem::swap(&mut self.params, &mut restored.params);
        core::mem::swap(&mut self.layer_weights, &mut restored.layer_weights);
        core::mem::swap(&mut self.machines, &mut restored.machines);
        self.events.clear();
        self.root = Transform3::IDENTITY;
        Ok(())
    }
}

/// Running weighted sum of a curve over the clips a layer is playing.
struct CurveSum<'a> {
    graph: &'a Graph,
    clips: &'a [Clip],
    params: &'a [Fixed],
    machines: &'a [MachineRuntime],
    name: &'a str,
    sum: Fixed,
    weight: Fixed,
}

impl CurveSum<'_> {
    fn clip(&mut self, clip: usize, time: Fixed, weight: Fixed) {
        let clip = &self.clips[clip];
        if let Some(curve) = clip.find_curve(self.name) {
            self.sum += clip.sample_curve(curve, time) * weight;
            self.weight += weight;
        }
    }

    fn instance(&mut self, machine: usize, instance: &Instance, weight: Fixed) {
        if weight <= Fixed::ZERO {
            return;
        }
        let graph = self.graph;
        let state = &graph.machines[machine].states[usize::from(instance.state)].desc;
        match &state.motion {
            Motion::Empty => {}
            Motion::Machine(sub) => self.machine(usize::from(sub.0), weight),
            Motion::Clip(c) | Motion::Scrub { clip: c, .. } => {
                let d = self.clips[*c].duration();
                self.clip(*c, state.loop_mode.wrap(instance.phase.times(d), d), weight);
            }
            motion @ (Motion::Blend1D { .. }
            | Motion::Blend2D { .. }
            | Motion::BlendDirect { .. }) => {
                let mut weights = [Fixed::ZERO; MAX_BLEND_SAMPLES];
                let (clips, sync) = Graph::blend_weights(motion, self.params, &mut weights);
                for (i, c) in clips.iter().enumerate() {
                    if weights[i] > Fixed::ZERO {
                        let time = blend_sample_time(
                            sync,
                            i,
                            instance.phase,
                            state.loop_mode,
                            self.clips[*c].duration(),
                        );
                        self.clip(*c, time, weight * weights[i]);
                    }
                }
            }
        }
    }

    fn machine(&mut self, machine: usize, weight: Fixed) {
        let rt = self.machines[machine];
        let w = rt.fade_weight();
        self.instance(machine, &rt.current, weight * w);
        for f in &rt.fading[..rt.fading_len] {
            self.instance(machine, &f.instance, weight * (Fixed::ONE - w) * f.weight);
        }
    }
}

impl Animator {
    /// The value of a named clip curve for what a layer is playing now:
    /// the weighted mean over every playing clip that has a curve of that
    /// name, weighted as the clips' poses are. Zero if none has it.
    #[must_use]
    pub fn curve(&self, graph: &Graph, clips: &[Clip], layer: usize, name: &str) -> Fixed {
        let Some(machine) = graph
            .layer_machine(layer)
            .filter(|_| self.fits(graph, clips))
        else {
            return Fixed::ZERO;
        };
        let mut sum = CurveSum {
            graph,
            clips,
            params: &self.params,
            machines: &self.machines,
            name,
            sum: Fixed::ZERO,
            weight: Fixed::ZERO,
        };
        sum.machine(usize::from(machine.0), Fixed::ONE);
        if sum.weight > Fixed::ZERO {
            sum.sum / sum.weight
        } else {
            Fixed::ZERO
        }
    }
}

impl Animator {
    /// Moves a layer's current state to a normalised time (unwrapped: 2.25
    /// is a quarter into the third loop) without firing the events in
    /// between: starting a crowd out of step, or resuming where a saved
    /// game left off.
    pub fn set_state_time(&mut self, graph: &Graph, layer: usize, normalized_time: Fixed) {
        let Some(machine) = graph.layer_machine(layer) else {
            return;
        };
        if self.machines.len() != graph.machines.len() {
            return;
        }
        // A fresh start at the new time: exit times count from here.
        let rt = &mut self.machines[usize::from(machine.0)];
        rt.current = Instance::start(rt.current.state, Phase::from_fixed(normalized_time));
    }
}

impl Animator {
    /// [`Self::evaluate`] with this character's cursors: the same pose,
    /// but each playing clip resumes its key search where it left off last
    /// tick instead of searching afresh. Worth it for clips whose channels
    /// have their own key times (reduced clips); for clips with one shared
    /// time array the plain form is already as cheap.
    pub fn evaluate_cached(
        &self,
        graph: &Graph,
        clips: &[Clip],
        skeleton: &Skeleton,
        out: &mut Pose,
        scratch: &mut EvalScratch,
        cache: &mut EvalCache,
    ) {
        core::mem::swap(&mut scratch.cursors, &mut cache.cursors);
        scratch.cached = true;
        scratch.next = 0;
        self.evaluate(graph, clips, skeleton, out, scratch);
        scratch.cached = false;
        core::mem::swap(&mut scratch.cursors, &mut cache.cursors);
    }
}

impl Animator {
    /// Whether this animator, graph and clip list belong together: the
    /// graph is the one the animator was made for (or has its shape), and
    /// every clip the graph was built against is present. The entry points
    /// do nothing when this fails, rather than index out of range.
    fn fits(&self, graph: &Graph, clips: &[Clip]) -> bool {
        self.machines.len() == graph.machines.len()
            && self.params.len() == graph.params.len()
            && self.layer_weights.len() == graph.layers.len()
            && clips.len() >= graph.clip_count
            && self.machines.iter().zip(&graph.machines).all(|(rt, def)| {
                let states = def.states.len();
                usize::from(rt.current.state) < states
                    && rt.fading[..rt.fading_len]
                        .iter()
                        .all(|f| usize::from(f.instance.state) < states)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_blend_motions_have_clips_and_weights() {
        let mut out = [Fixed::ZERO; MAX_BLEND_SAMPLES];
        for motion in [
            Motion::Empty,
            Motion::Clip(0),
            Motion::Machine(MachineId(0)),
            Motion::Scrub {
                clip: 0,
                param: ParamId(0),
            },
        ] {
            let (clips, sync) = Graph::blend_weights(&motion, &[], &mut out);
            assert!(clips.is_empty() && sync.is_empty());
        }
    }
}
