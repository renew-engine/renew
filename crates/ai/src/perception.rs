//! Senses and memory: what an agent has seen, heard and felt, how sure it is, and whom it
//! should fight.
//!
//! An observer owns a [`Perception`]: a fixed-capacity memory of [`Percept`]s sorted by entity
//! id. Each tick the game feeds it what its senses could reach:
//!
//! 1. [`Perception::update_sight`] with the candidates the game's spatial index found near the
//!    observer and a [`RayQuery`] for line checks;
//! 2. [`Perception::hear`] with the noises made this tick;
//! 3. [`Perception::touch`] for every hit or bump;
//! 4. [`Perception::update`] once, which decays awareness, strength and damage and forgets what
//!    has gone stale.
//!
//! Then [`Perception::select_target`] scores the hostile entries.
//!
//! # Awareness
//!
//! Awareness is a detection meter in `[0, 1]`. Sight fills it while a target stays visible (faster
//! near, slower far, slower in the peripheral cone, scaled by how much of the target the line
//! checks reach and by the target's own visibility); a noise adds a step; a touch fills it at once.
//! It drains in [`Perception::update`] on every tick no sense registered the target. A target is
//! *detected* once awareness reaches [`PerceptionConfig::detect_threshold`] and stays detected
//! until awareness falls to [`PerceptionConfig::release_threshold`] or below.
//!
//! # Time
//!
//! Every call takes the caller's tick, which must never decrease. A line check credits a target
//! with the sight gain of every tick since its previous line check (or, for a target new to the
//! view, since the previous [`Perception::update_sight`]), so an observer whose sight runs every
//! fourth tick, or whose ray budget reaches a target only every few updates, fills its meter as
//! fast as one that checks every target every tick. Call [`Perception::update`] once per tick,
//! after the senses.

use core::cmp::{Ordering, Reverse};

use renew_fixed::{Angle, Digest, Fixed, Vec3, Wide};

use crate::{AiError, DebugKind, DebugSnapshot, EntityId, unit};

/// A mask with every team bit set (see [`team_bit`]).
pub const ALL_TEAMS: u64 = u64::MAX;

/// The bit for `team` in a team mask ([`PerceptionConfig::perceive_teams`],
/// [`ThreatWeights::hostile_teams`]). Teams 63 and above share bit 63.
#[must_use]
pub const fn team_bit(team: u8) -> u64 {
    1u64 << if team > 63 { 63 } else { team }
}

/// The game's line-of-sight test. The game owns the collision world; perception only asks.
pub trait RayQuery {
    /// True when nothing blocks the segment from `from` to `to`. `observer` is the entity looking
    /// or listening and `target` the one it senses, so the game can skip both their colliders.
    fn clear(&mut self, from: Vec3, to: Vec3, observer: EntityId, target: EntityId) -> bool;
}

impl<F: FnMut(Vec3, Vec3, EntityId, EntityId) -> bool> RayQuery for F {
    fn clear(&mut self, from: Vec3, to: Vec3, observer: EntityId, target: EntityId) -> bool {
        self(from, to, observer, target)
    }
}

/// The entity doing the sensing, as it stands this tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Observer {
    /// The observer's own entity; it never perceives itself.
    pub id: EntityId,
    /// Where it looks and listens from (metres, world space).
    pub eye: Vec3,
    /// The direction it faces. Need not be horizontal; it is normalised on use, and a zero vector
    /// reads as +Z.
    pub forward: Vec3,
    /// Its team index, for [`HearingConfig::ignore_own_team`].
    pub team: u8,
}

/// A sense, for [`Percept::senses`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Sense {
    /// Seen by [`Perception::update_sight`].
    Sight,
    /// Heard by [`Perception::hear`].
    Hearing,
    /// Felt by [`Perception::touch`] (a hit, a bump, damage).
    Touch,
}

impl Sense {
    /// The sense's bit in [`Percept::senses`].
    #[must_use]
    pub const fn bit(self) -> u8 {
        match self {
            Sense::Sight => 1,
            Sense::Hearing => 2,
            Sense::Touch => 4,
        }
    }
}

/// How sight reaches: a main cone, a wider and shorter peripheral cone, and an all-round radius.
///
/// Distances are metres from the observer's eye to the middle of the target. Gains are awareness
/// per tick.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SightConfig {
    /// Reach of the main cone for a target that was not visible on the previous update.
    pub range: Fixed,
    /// Reach of the main cone for a target that was visible on the previous update (at least
    /// `range`): a seen target stays seen a little further out than it is first noticed.
    pub lose_range: Fixed,
    /// Half the main cone's opening, at most half a turn.
    pub half_angle: Angle,
    /// Half the peripheral cone's opening, at most half a turn.
    pub peripheral_half_angle: Angle,
    /// Reach of the peripheral cone.
    pub peripheral_range: Fixed,
    /// Gain multiplier for a target seen only in the peripheral cone.
    pub peripheral_gain: Fixed,
    /// All-round awareness radius: a target this close is in view whatever the facing (line
    /// checks still apply). At most `range`.
    pub near_range: Fixed,
    /// A target within this distance (feet to feet) of where a line check last confirmed it
    /// counts as visible without a line check, while it is still inside the cones or the near
    /// radius. Such a sighting keeps the target visible and tracked but adds no awareness and
    /// does not renew the confirmation.
    pub auto_success_range: Fixed,
    /// How recently a line check must have confirmed the target for `auto_success_range` to
    /// apply, in ticks. Zero turns the shortcut off.
    pub auto_success_ticks: u32,
    /// Line checks per target, 1 to 3: middle; top and middle; top, middle and feet. The share
    /// that are clear scales the gain.
    pub samples: u8,
    /// Line checks per update, zero for no limit. The targets in view whose last line check is
    /// oldest go first (never checked before all others), then nearer before farther, so every
    /// target in view is checked in turn; a target the budget does not reach keeps its visible
    /// flag and awareness for this update.
    pub max_rays: u16,
    /// Gain per tick at `near_range` and closer.
    pub gain_near: Fixed,
    /// Gain per tick at `range` and beyond; linear in distance in between.
    pub gain_far: Fixed,
    /// The most ticks the game lets pass between sight updates (1 = every tick, at least 1).
    /// [`Perception::update`] clears the visible flag of every entry once the last sight update
    /// is this many ticks old, so an observer whose sight stops (blinded, asleep, culled) stops
    /// seeing and starts to forget.
    pub sight_interval: u32,
}

impl Default for SightConfig {
    /// 20 m main range (24 m to lose), a 90 degree main cone, a 160 degree peripheral cone out to
    /// 10 m at half gain, a 1.5 m all-round radius, two line checks, and gains that detect in
    /// a fifth of a second up close and in three seconds at range on a 30 Hz tick.
    fn default() -> Self {
        SightConfig {
            range: Fixed::from_int(20),
            lose_range: Fixed::from_int(24),
            half_angle: Angle::from_degrees(45),
            peripheral_half_angle: Angle::from_degrees(80),
            peripheral_range: Fixed::from_int(10),
            peripheral_gain: Fixed::HALF,
            near_range: Fixed::from_ratio(3, 2),
            auto_success_range: Fixed::from_ratio(1, 2),
            auto_success_ticks: 0,
            samples: 2,
            max_rays: 0,
            gain_near: Fixed::from_ratio(1, 6),
            gain_far: Fixed::from_ratio(1, 90),
            sight_interval: 1,
        }
    }
}

/// How a noise's strength falls with distance (`d`) inside its audible radius (`r`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Falloff {
    /// `1 - d/r`.
    #[default]
    Linear,
    /// `(1 - d/r)^2`: loud up close, faint over most of the radius.
    Quadratic,
}

/// How hearing turns a [`NoiseEvent`] into awareness.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HearingConfig {
    /// Multiplies every event's loudness (its audible radius).
    pub sensitivity: Fixed,
    /// How strength falls with distance.
    pub falloff: Falloff,
    /// Strength multiplier when a line check from the eye to the noise is blocked, in `[0, 1]`.
    /// Zero means walls stop sound; one means walls are ignored and no line check is made.
    pub occlusion: Fixed,
    /// Awareness added per heard event: strength times this.
    pub awareness_gain: Fixed,
    /// Ignore noises made by the observer's own team.
    pub ignore_own_team: bool,
    /// Position error, in metres, for a noise heard at zero strength: the remembered position is
    /// offset by `blur * (1 - strength)` in a horizontal direction derived from the observer, the
    /// source and the tick (no randomness drawn). Zero keeps positions exact.
    pub blur: Fixed,
}

impl Default for HearingConfig {
    /// Loudness as given, linear falloff, walls halve a noise, a full-strength noise adds half
    /// awareness, own team ignored, up to 2 m of position error.
    fn default() -> Self {
        HearingConfig {
            sensitivity: Fixed::ONE,
            falloff: Falloff::Linear,
            occlusion: Fixed::HALF,
            awareness_gain: Fixed::HALF,
            ignore_own_team: true,
            blur: Fixed::TWO,
        }
    }
}

/// How long and how many things an observer remembers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MemoryConfig {
    /// Entries kept; fixed when the [`Perception`] is made. When a new entity is sensed with the
    /// memory full, the weakest entry goes: entries sensed this tick or visible outrank the rest,
    /// then higher strength, then higher awareness, then the lower id. A sighting or noise weaker
    /// than every entry is not remembered; a touch always is.
    pub capacity: u16,
    /// Forget an entry this many ticks after any sense last registered it. Zero: no age limit.
    pub max_age: u32,
    /// Awareness lost per tick in which no sense registered the entry.
    pub awareness_decay: Fixed,
    /// Strength (confidence in the remembered position) lost per tick in which no sense registered
    /// the entry. An entry whose strength reaches zero is forgotten.
    pub strength_decay: Fixed,
    /// Recent damage forgiven per tick.
    pub damage_decay: Fixed,
}

impl Default for MemoryConfig {
    /// 16 entries, forgotten after 20 s unsensed, awareness drains in 5 s, confidence would
    /// drain in 30 s (so the age limit is what forgets), 10 damage forgiven per second (30 Hz
    /// tick).
    fn default() -> Self {
        MemoryConfig {
            capacity: 16,
            max_age: 600,
            awareness_decay: Fixed::from_ratio(1, 150),
            strength_decay: Fixed::from_ratio(1, 900),
            damage_decay: Fixed::from_ratio(1, 3),
        }
    }
}

/// Everything perception needs, shared by every observer of a kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PerceptionConfig {
    /// Sight.
    pub sight: SightConfig,
    /// Hearing.
    pub hearing: HearingConfig,
    /// Memory.
    pub memory: MemoryConfig,
    /// Teams sight and hearing register, one bit per team ([`team_bit`]). Touch registers
    /// every team.
    pub perceive_teams: u64,
    /// Awareness at which an entry becomes detected.
    pub detect_threshold: Fixed,
    /// Awareness at or below which a detected entry stops being detected (at most
    /// `detect_threshold`).
    pub release_threshold: Fixed,
}

impl Default for PerceptionConfig {
    /// Default senses and memory, every team perceived, detected at full awareness and released
    /// once awareness drains to zero.
    fn default() -> Self {
        PerceptionConfig {
            sight: SightConfig::default(),
            hearing: HearingConfig::default(),
            memory: MemoryConfig::default(),
            perceive_teams: ALL_TEAMS,
            detect_threshold: Fixed::ONE,
            release_threshold: Fixed::ZERO,
        }
    }
}

impl PerceptionConfig {
    /// Check every field is in range.
    ///
    /// # Errors
    ///
    /// [`AiError::InvalidParameter`] for a negative distance, gain, decay or sensitivity,
    /// `lose_range < range`, `near_range > range`, a half angle past half a turn, `samples`
    /// outside 1 to 3, a zero `sight_interval`, `occlusion` or a threshold outside `[0, 1]`,
    /// `release_threshold > detect_threshold`, or a zero memory capacity.
    pub fn validate(&self) -> Result<(), AiError> {
        let s = &self.sight;
        let h = &self.hearing;
        let m = &self.memory;
        let z = Fixed::ZERO;
        let in_unit = |x: Fixed| x >= z && x <= Fixed::ONE;
        let ok = s.range >= z
            && s.lose_range >= s.range
            && s.peripheral_range >= z
            && s.peripheral_gain >= z
            && s.near_range >= z
            && s.near_range <= s.range
            && s.auto_success_range >= z
            && s.half_angle <= Angle::HALF
            && s.peripheral_half_angle <= Angle::HALF
            && (1..=3).contains(&s.samples)
            && s.sight_interval >= 1
            && s.gain_near >= z
            && s.gain_far >= z
            && h.sensitivity >= z
            && in_unit(h.occlusion)
            && h.awareness_gain >= z
            && h.blur >= z
            && m.capacity > 0
            && m.awareness_decay >= z
            && m.strength_decay >= z
            && m.damage_decay >= z
            && in_unit(self.detect_threshold)
            && in_unit(self.release_threshold)
            && self.release_threshold <= self.detect_threshold;
        if ok {
            Ok(())
        } else {
            Err(AiError::InvalidParameter)
        }
    }
}

/// A candidate for sight, supplied by the game's spatial query.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SightTarget {
    /// The entity.
    pub id: EntityId,
    /// Its feet (metres, world space).
    pub position: Vec3,
    /// Its height above `position`; line checks aim along it.
    pub height: Fixed,
    /// How easy it is to see, in `[0, 1]`: light, camouflage, stance. Zero is invisible.
    pub visibility: Fixed,
    /// Its team index.
    pub team: u8,
    /// How dangerous it is (weapon, rank), in `[0, 1]` for [`ThreatWeights`].
    pub threat: Fixed,
}

/// A noise made this tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct NoiseEvent {
    /// The entity that made it.
    pub source: EntityId,
    /// Where it was made.
    pub position: Vec3,
    /// The radius, in metres, at which it is just audible.
    pub loudness: Fixed,
    /// The source's team index.
    pub team: u8,
    /// A game-defined kind (footstep, gunshot, voice), kept as [`Percept::noise_kind`].
    pub kind: u16,
    /// How dangerous the noise says the source is, in `[0, 1]`.
    pub threat: Fixed,
}

/// What an observer remembers about one entity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Percept {
    /// The entity.
    pub id: EntityId,
    /// Its team, as last sensed.
    pub team: u8,
    /// Best estimate of where it is: where it was last seen, heard (possibly blurred) or felt.
    pub position: Vec3,
    /// Where a line check last confirmed it (feet); meaningful when `last_confirmed` is set.
    pub seen_position: Vec3,
    /// Movement between the last two consecutive sightings, in metres per tick; zero otherwise.
    pub velocity: Vec3,
    /// The tick it was last seen (by a line check or by the auto-success shortcut).
    pub last_seen: Option<u64>,
    /// The tick a clear line check last saw it.
    pub last_confirmed: Option<u64>,
    /// The tick it was last heard.
    pub last_heard: Option<u64>,
    /// The tick it last touched or hurt the observer.
    pub last_touched: Option<u64>,
    /// The tick it last hurt the observer (a touch with damage above zero).
    pub last_damaged: Option<u64>,
    /// The tick any sense last registered it.
    pub last_sensed: u64,
    /// The detection meter, in `[0, 1]`.
    pub awareness: Fixed,
    /// Confidence in `position`, in `[0, 1]`: one at a sighting or touch, a noise's strength when
    /// heard, decaying while unsensed.
    pub strength: Fixed,
    /// Base threat, from the last sighting (or the last noise while unseen).
    pub threat: Fixed,
    /// Recent damage it dealt the observer, decaying.
    pub damage: Fixed,
    /// Seen by the most recent [`Perception::update_sight`].
    pub visible: bool,
    /// Awareness reached the detect threshold and has not since fallen to the release threshold.
    pub detected: bool,
    /// The [`Sense`] bits that registered it at `last_sensed`.
    pub senses: u8,
    /// The kind of the last noise heard from it.
    pub noise_kind: u16,
}

impl Percept {
    fn new(id: EntityId) -> Self {
        Percept {
            id,
            team: 0,
            position: Vec3::ZERO,
            seen_position: Vec3::ZERO,
            velocity: Vec3::ZERO,
            last_seen: None,
            last_confirmed: None,
            last_heard: None,
            last_touched: None,
            last_damaged: None,
            last_sensed: 0,
            awareness: Fixed::ZERO,
            strength: Fixed::ZERO,
            threat: Fixed::ZERO,
            damage: Fixed::ZERO,
            visible: false,
            detected: false,
            senses: 0,
            noise_kind: 0,
        }
    }

    /// Whether `sense` registered it at [`Percept::last_sensed`].
    #[must_use]
    pub const fn sensed_by(&self, sense: Sense) -> bool {
        self.senses & sense.bit() != 0
    }

    /// Where it probably is at `tick`: the last seen position moved on by the velocity estimate
    /// for at most `horizon` ticks since it was last seen. Falls back to `position` when it was
    /// never seen or when a later sense placed it elsewhere.
    #[must_use]
    pub fn predicted(&self, tick: u64, horizon: u32) -> Vec3 {
        match self.last_seen {
            Some(seen) if seen == self.last_sensed => {
                let ahead = tick.saturating_sub(seen).min(u64::from(horizon));
                self.position + self.velocity * ticks_fixed(ahead)
            }
            _ => self.position,
        }
    }

    /// Record that `sense` registered it at `tick`.
    fn mark(&mut self, sense: Sense, tick: u64) {
        if self.last_sensed != tick {
            self.senses = 0;
        }
        self.last_sensed = tick;
        self.senses |= sense.bit();
    }

    /// Move `detected` across the thresholds.
    fn refresh_detected(&mut self, cfg: &PerceptionConfig) {
        if self.awareness >= cfg.detect_threshold {
            self.detected = true;
        } else if self.awareness <= cfg.release_threshold {
            self.detected = false;
        }
    }

    /// Order of keeping when memory is full: the smallest key is forgotten first.
    fn retention(&self, now: u64) -> (bool, Fixed, Fixed, Reverse<EntityId>) {
        (
            self.visible || self.last_sensed == now,
            self.strength,
            self.awareness,
            Reverse(self.id),
        )
    }

    fn write(&self, d: &mut Digest) {
        d.write_u64(self.id.0);
        d.write_u8(self.team);
        d.write_vec3(self.position);
        d.write_vec3(self.seen_position);
        d.write_vec3(self.velocity);
        write_tick(d, self.last_seen);
        write_tick(d, self.last_confirmed);
        write_tick(d, self.last_heard);
        write_tick(d, self.last_touched);
        write_tick(d, self.last_damaged);
        d.write_u64(self.last_sensed);
        d.write_fixed(self.awareness);
        d.write_fixed(self.strength);
        d.write_fixed(self.threat);
        d.write_fixed(self.damage);
        d.write_bool(self.visible);
        d.write_bool(self.detected);
        d.write_u8(self.senses);
        d.write_u16(self.noise_kind);
    }
}

/// How [`Perception::select_target`] scores a hostile entry. Each term is in `[0, 1]` before
/// its weight; the weighted terms are summed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreatWeights {
    /// Weight of closeness: `1 - d / range` from the observer to the remembered position.
    pub distance: Fixed,
    /// The distance at which closeness reaches zero. Zero or less: closeness is always zero.
    pub range: Fixed,
    /// Weight of awareness.
    pub awareness: Fixed,
    /// Weight of recency: `1 - age / max_age`, where age is the ticks since any sense registered
    /// the entry (zero while visible).
    pub recency: Fixed,
    /// The age at which recency reaches zero. Zero: recency is one only for entries sensed this
    /// tick.
    pub max_age: u32,
    /// Weight of recent damage: `damage / damage_scale`, capped at one.
    pub damage: Fixed,
    /// The recent damage that counts as full. Zero or less: any damage counts as full.
    pub damage_scale: Fixed,
    /// Weight of the entry's base threat (clamped to `[0, 1]`).
    pub threat: Fixed,
    /// Added to the current target's score, so a close rival does not flip the choice every tick.
    pub current_bonus: Fixed,
    /// Consider only detected entries ([`Percept::detected`], which has hysteresis between the
    /// detect and release thresholds).
    pub detected_only: bool,
    /// Entries below this awareness are not considered.
    pub min_awareness: Fixed,
    /// Teams to consider, one bit per team ([`team_bit`]).
    pub hostile_teams: u64,
}

impl ThreatWeights {
    /// The default weights for an observer of `team`: every other team hostile, its own not.
    #[must_use]
    pub fn for_team(team: u8) -> Self {
        ThreatWeights {
            hostile_teams: ALL_TEAMS & !team_bit(team),
            ..ThreatWeights::default()
        }
    }
}

impl Default for ThreatWeights {
    /// Equal quarter weights for closeness (30 m), awareness, recency (10 s at 30 Hz) and threat,
    /// a half weight for damage (50 counts as full), a quarter bonus for the current target,
    /// detected entries only (no awareness floor besides), every team hostile. Prefer
    /// [`ThreatWeights::for_team`], which leaves the observer's own team out.
    fn default() -> Self {
        let quarter = Fixed::from_ratio(1, 4);
        ThreatWeights {
            distance: quarter,
            range: Fixed::from_int(30),
            awareness: quarter,
            recency: quarter,
            max_age: 300,
            damage: Fixed::HALF,
            damage_scale: Fixed::from_int(50),
            threat: quarter,
            current_bonus: quarter,
            detected_only: true,
            min_awareness: Fixed::ZERO,
            hostile_teams: ALL_TEAMS,
        }
    }
}

/// Where a sight candidate sits relative to the observer's view.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Region {
    Main,
    Near,
    Peripheral,
}

/// What sight remembers about a target in view between updates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SightTrack {
    id: EntityId,
    /// The tick through which its sight gain has been credited.
    since: u64,
    /// A line check has reached it while it stayed in view.
    checked: bool,
}

/// A target inside the view, waiting for its line checks.
#[derive(Clone, Copy, Debug)]
struct Candidate {
    /// Index into the caller's target slice.
    index: u32,
    id: EntityId,
    /// Visible on the previous sight update.
    was_visible: bool,
    /// Its credit and check history.
    track: SightTrack,
    dist_sq: Wide,
    region: Region,
}

impl Candidate {
    /// Never checked first, then the longest uncredited, then the nearest.
    fn order(&self) -> (bool, u64, Wide, EntityId, u32) {
        (
            self.track.checked,
            self.track.since,
            self.dist_sq,
            self.id,
            self.index,
        )
    }
}

/// One observer's senses and memory. Make one per agent with [`Perception::new`]; every call
/// takes the shared [`PerceptionConfig`].
#[derive(Clone, Debug)]
pub struct Perception {
    /// Sorted by id; capacity reserved at construction.
    percepts: Vec<Percept>,
    capacity: usize,
    /// The latest tick any call saw.
    now: u64,
    sight_tick: Option<u64>,
    update_tick: Option<u64>,
    last_hurt: Option<u64>,
    /// Each target in view at the last sight update, sorted by id: the tick through which its
    /// sight gain has been credited, and whether a line check has reached it. It decides which
    /// targets the ray budget reaches first and how many ticks a line check credits.
    checked: Vec<SightTrack>,
    /// Scratch for [`Perception::update_sight`]; reused, never part of the state.
    candidates: Vec<Candidate>,
    /// Scratch: the next `checked` list.
    next_checked: Vec<SightTrack>,
}

impl Perception {
    /// An empty memory holding up to `cfg.memory.capacity` entries.
    ///
    /// # Errors
    ///
    /// [`AiError::InvalidParameter`] when `cfg` does not validate ([`PerceptionConfig::validate`]).
    pub fn new(cfg: &PerceptionConfig) -> Result<Self, AiError> {
        cfg.validate()?;
        let capacity = usize::from(cfg.memory.capacity);
        Ok(Perception {
            percepts: Vec::with_capacity(capacity),
            capacity,
            now: 0,
            sight_tick: None,
            update_tick: None,
            last_hurt: None,
            checked: Vec::with_capacity(capacity * 2),
            candidates: Vec::with_capacity(capacity * 2),
            next_checked: Vec::with_capacity(capacity * 2),
        })
    }

    /// Everything remembered, sorted by id.
    #[must_use]
    pub fn known(&self) -> &[Percept] {
        &self.percepts
    }

    /// The entry for `id`.
    #[must_use]
    pub fn get(&self, id: EntityId) -> Option<&Percept> {
        self.find(id).ok().map(|i| &self.percepts[i])
    }

    /// The most entries this memory holds.
    #[must_use]
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// The tick the observer last took damage from a touch, for fear and flinch reactions.
    #[must_use]
    pub fn last_hurt(&self) -> Option<u64> {
        self.last_hurt
    }

    /// Recent damage from every remembered source, summed (decaying with
    /// [`MemoryConfig::damage_decay`]).
    #[must_use]
    pub fn recent_damage(&self) -> Fixed {
        self.percepts.iter().map(|p| p.damage).sum()
    }

    /// Forget `id`. Returns whether it was remembered.
    pub fn forget(&mut self, id: EntityId) -> bool {
        match self.find(id) {
            Ok(i) => {
                self.percepts.remove(i);
                true
            }
            Err(_) => false,
        }
    }

    /// Forget everything, keeping the storage and the clock.
    pub fn clear(&mut self) {
        self.percepts.clear();
        self.checked.clear();
        self.last_hurt = None;
    }

    /// Look at `targets` (the game's candidates near the observer) at `tick`.
    ///
    /// A target is in view inside the main cone (out to `range`, or `lose_range` if it was
    /// visible on the previous update), inside the near radius, or inside the peripheral cone;
    /// then it is visible when at least one line check reaches it (or the auto-success shortcut
    /// applies) and its visibility is above zero. A visible target's position, team, threat and
    /// last-seen tick are refreshed; after a line check its awareness rises by the gain for its
    /// distance, times the peripheral factor, the clear share of line checks, its visibility and
    /// the ticks since the previous sight update. Every remembered entry not seen here
    /// (including those not passed at all) is no longer visible, except targets in view that the
    /// ray budget did not reach, which keep their flag. The observer itself and targets of teams
    /// outside [`PerceptionConfig::perceive_teams`] are skipped; of repeated ids, the first copy
    /// in view counts.
    pub fn update_sight<R: RayQuery>(
        &mut self,
        cfg: &PerceptionConfig,
        observer: &Observer,
        targets: &[SightTarget],
        rays: &mut R,
        tick: u64,
    ) {
        let s = &cfg.sight;
        let dt = self.sight_tick.map_or(1, |t| tick.saturating_sub(t));
        self.sight_tick = Some(tick);
        self.advance(tick);

        let view = View::new(s, observer);
        self.candidates.clear();
        for (index, t) in (0..=u32::MAX).zip(targets) {
            if t.id == observer.id
                || cfg.perceive_teams & team_bit(t.team) == 0
                || t.visibility <= Fixed::ZERO
            {
                continue;
            }
            let previous = self.get(t.id);
            let was_visible = previous.is_some_and(|p| p.visible);
            let to = centre(t) - observer.eye;
            let Some((region, dist_sq)) = view.classify(to, was_visible) else {
                continue;
            };
            // A target new to the view is credited from the previous sight update on.
            let track = self.checked.binary_search_by_key(&t.id, |c| c.id).map_or(
                SightTrack {
                    id: t.id,
                    since: tick.saturating_sub(dt),
                    checked: false,
                },
                |i| self.checked[i],
            );
            self.candidates.push(Candidate {
                index,
                id: t.id,
                was_visible,
                track,
                dist_sq,
                region,
            });
        }
        // One candidate per id (the first passed), then in budget order.
        self.candidates.sort_unstable_by_key(|c| (c.id, c.index));
        self.candidates.dedup_by_key(|c| c.id);
        self.candidates.sort_unstable_by_key(Candidate::order);

        for p in &mut self.percepts {
            p.visible = false;
        }

        let samples = s.samples.clamp(1, 3);
        let mut budget = if s.max_rays == 0 {
            u32::MAX
        } else {
            u32::from(s.max_rays)
        };
        self.next_checked.clear();
        for k in 0..self.candidates.len() {
            let c = self.candidates[k];
            // Each candidate was built from this same immutable target slice.
            let t = &targets[c.index as usize];
            let (fraction, confirmed) = if self.auto_success(s, t, tick) {
                self.next_checked.push(c.track);
                (Fixed::ONE, false)
            } else if budget < u32::from(samples) {
                // Out of line checks: the target keeps what it had, and its credit waits.
                self.next_checked.push(c.track);
                if let Ok(i) = self.find(t.id) {
                    self.percepts[i].visible = c.was_visible;
                }
                continue;
            } else {
                budget -= u32::from(samples);
                self.next_checked.push(SightTrack {
                    id: c.id,
                    since: tick,
                    checked: true,
                });
                let mut clear = 0;
                for n in 0..samples {
                    if rays.clear(observer.eye, sample_point(t, samples, n), observer.id, t.id) {
                        clear += 1;
                    }
                }
                (Fixed::from_ratio(clear, i32::from(samples)), true)
            };
            if fraction == Fixed::ZERO {
                continue;
            }
            let visibility = unit(t.visibility);
            let distance = c.dist_sq.sqrt();
            let along = (distance - s.near_range).div_or_zero(s.range - s.near_range);
            let mut gain = s.gain_near.lerp(s.gain_far, along) * fraction * visibility;
            if c.region == Region::Peripheral {
                gain *= s.peripheral_gain;
            }
            // Every tick since this target was last credited: a target the ray budget reaches
            // every few updates gains as fast as one checked at every update.
            gain *= ticks_fixed(tick.saturating_sub(c.track.since));
            if !confirmed {
                // The shortcut keeps a target tracked; only a line check raises awareness.
                gain = Fixed::ZERO;
            }
            self.record_sight(cfg, t, &c, gain, confirmed, tick);
        }
        self.next_checked.sort_unstable_by_key(|c| c.id);
        core::mem::swap(&mut self.checked, &mut self.next_checked);
    }

    /// Listen to this tick's `events`.
    ///
    /// An event is audible within `loudness * sensitivity` of the observer's eye; its strength
    /// falls off with distance ([`Falloff`]) and, when [`HearingConfig::occlusion`] is below one
    /// and the line check to it is blocked, is multiplied by the occlusion. A heard event marks
    /// its source heard at `tick`, keeps the noise kind, adds `strength * awareness_gain` to
    /// awareness and raises strength to the event's strength. It moves the remembered position
    /// (blurred, see [`HearingConfig::blur`]) and takes the event's threat only while the source
    /// is not visible, and the position only when the noise is at least as strong as the current
    /// confidence. The observer's own noises, teams outside
    /// [`PerceptionConfig::perceive_teams`] and, with [`HearingConfig::ignore_own_team`], the
    /// observer's team are not heard.
    pub fn hear<R: RayQuery>(
        &mut self,
        cfg: &PerceptionConfig,
        observer: &Observer,
        events: &[NoiseEvent],
        rays: &mut R,
        tick: u64,
    ) {
        let h = &cfg.hearing;
        self.advance(tick);
        for (index, e) in events.iter().enumerate() {
            if e.source == observer.id
                || cfg.perceive_teams & team_bit(e.team) == 0
                || (h.ignore_own_team && e.team == observer.team)
            {
                continue;
            }
            let radius = e.loudness * h.sensitivity;
            let to = e.position - observer.eye;
            let dist_sq = to.length_squared_wide();
            if radius <= Fixed::ZERO || dist_sq >= radius.wide_mul(radius) {
                continue;
            }
            let linear = unit(Fixed::ONE - dist_sq.sqrt().div_or_zero(radius));
            let mut strength = match h.falloff {
                Falloff::Linear => linear,
                Falloff::Quadratic => linear * linear,
            };
            if h.occlusion < Fixed::ONE
                && strength > Fixed::ZERO
                && !rays.clear(observer.eye, e.position, observer.id, e.source)
            {
                strength *= h.occlusion;
            }
            if strength <= Fixed::ZERO {
                continue;
            }
            let gain = strength * h.awareness_gain;
            let Some(i) = self.slot_for(e.source, strength, gain, false) else {
                continue;
            };
            let estimate = e.position + blur_offset(h.blur, strength, observer.id, e, tick, index);
            let p = &mut self.percepts[i];
            if !p.visible {
                if strength >= p.strength {
                    p.position = estimate;
                }
                p.threat = e.threat;
            }
            p.team = e.team;
            p.noise_kind = e.kind;
            p.last_heard = Some(tick);
            p.strength = p.strength.max(strength);
            p.awareness = unit(p.awareness + gain);
            p.mark(Sense::Hearing, tick);
            p.refresh_detected(cfg);
        }
    }

    /// The observer was touched or hurt by `source`, standing at `position`, at `tick`.
    ///
    /// Awareness and strength go to one at once, the position is exact, and positive `damage`
    /// adds to the entry's recent damage and sets [`Percept::last_damaged`] and
    /// [`Perception::last_hurt`]. Always remembered, whatever the team: if memory is full the
    /// weakest entry makes room. A touch whose `source` is the `observer` itself is ignored.
    #[allow(clippy::too_many_arguments)]
    pub fn touch(
        &mut self,
        cfg: &PerceptionConfig,
        observer: EntityId,
        source: EntityId,
        position: Vec3,
        team: u8,
        damage: Fixed,
        tick: u64,
    ) {
        self.advance(tick);
        if source == observer {
            return;
        }
        let Some(i) = self.slot_for(source, Fixed::ONE, Fixed::ONE, true) else {
            return;
        };
        let p = &mut self.percepts[i];
        p.team = team;
        p.position = position;
        p.awareness = Fixed::ONE;
        p.strength = Fixed::ONE;
        p.last_touched = Some(tick);
        if damage > Fixed::ZERO {
            p.damage += damage;
            p.last_damaged = Some(tick);
            self.last_hurt = Some(tick);
        }
        p.mark(Sense::Touch, tick);
        p.refresh_detected(cfg);
    }

    /// Decay and forget, once per tick after the senses.
    ///
    /// For each tick since the previous update in which no sense registered an entry (and it was
    /// not visible), awareness drops by [`MemoryConfig::awareness_decay`] and strength by
    /// [`MemoryConfig::strength_decay`]; recent damage drops by [`MemoryConfig::damage_decay`]
    /// for each tick since it was dealt. An entry that is not visible is then forgotten when its
    /// strength is zero or it has gone unsensed for more than [`MemoryConfig::max_age`] ticks.
    /// When the last sight update is [`SightConfig::sight_interval`] ticks old or older (or there
    /// has been none), nothing is visible any more.
    pub fn update(&mut self, cfg: &PerceptionConfig, tick: u64) {
        let m = &cfg.memory;
        self.advance(tick);
        let interval = u64::from(cfg.sight.sight_interval.max(1));
        if self
            .sight_tick
            .is_none_or(|t| tick.saturating_sub(t) >= interval)
        {
            for p in &mut self.percepts {
                p.visible = false;
            }
        }
        let previous = self.update_tick.unwrap_or(0);
        self.update_tick = Some(tick);
        self.percepts.retain_mut(|p| {
            if !p.visible {
                let idle = ticks_fixed(tick.saturating_sub(p.last_sensed.max(previous)));
                p.awareness = unit(p.awareness - m.awareness_decay * idle);
                p.strength = unit(p.strength - m.strength_decay * idle);
            }
            let hurt = p.last_damaged.unwrap_or(0).max(previous);
            let idle = ticks_fixed(tick.saturating_sub(hurt));
            p.damage = (p.damage - m.damage_decay * idle).max(Fixed::ZERO);
            p.refresh_detected(cfg);
            let age = tick.saturating_sub(p.last_sensed);
            p.visible
                || (p.strength > Fixed::ZERO && (m.max_age == 0 || age <= u64::from(m.max_age)))
        });
    }

    /// The hostile entry to engage: the highest score from [`ThreatWeights`] among entries whose
    /// team is in `hostile_teams` and whose awareness is at least `min_awareness`, with
    /// `current_bonus` added for `current`. Ties go to the lower id. Returns the id and score.
    #[must_use]
    pub fn select_target(
        &self,
        observer_position: Vec3,
        weights: &ThreatWeights,
        current: Option<EntityId>,
        tick: u64,
    ) -> Option<(EntityId, Fixed)> {
        let mut best: Option<(EntityId, Fixed)> = None;
        for p in &self.percepts {
            let Some(score) = score(p, observer_position, weights, current, tick) else {
                continue;
            };
            if best.is_none_or(|(_, top)| score > top) {
                best = Some((p.id, score));
            }
        }
        best
    }

    /// The score [`Perception::select_target`] gives `id`, or `None` when it is unknown, not
    /// hostile, or below `min_awareness`.
    #[must_use]
    pub fn threat_of(
        &self,
        id: EntityId,
        observer_position: Vec3,
        weights: &ThreatWeights,
        current: Option<EntityId>,
        tick: u64,
    ) -> Option<Fixed> {
        let p = self.get(id)?;
        score(p, observer_position, weights, current, tick)
    }

    /// One [`DebugKind::Percept`] line per entry, in id order: active while visible, awareness as
    /// the value, named `seen`, `touched` or `heard` by what registered it on the latest tick,
    /// otherwise `remembered`.
    pub fn inspect(&self, out: &mut DebugSnapshot) {
        for p in &self.percepts {
            let name = if p.visible {
                "seen"
            } else if p.last_sensed == self.now && p.sensed_by(Sense::Touch) {
                "touched"
            } else if p.last_sensed == self.now && p.sensed_by(Sense::Hearing) {
                "heard"
            } else {
                "remembered"
            };
            out.push(
                0,
                DebugKind::Percept,
                p.id.0,
                p.visible,
                None,
                p.awareness,
                name,
            );
        }
    }

    /// FNV-1a over the clock, the hurt tick and every entry in id order.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_len(self.capacity);
        d.write_u64(self.now);
        write_tick(&mut d, self.sight_tick);
        write_tick(&mut d, self.update_tick);
        write_tick(&mut d, self.last_hurt);
        d.write_len(self.checked.len());
        for c in &self.checked {
            d.write_u64(c.id.0);
            d.write_u64(c.since);
            d.write_bool(c.checked);
        }
        d.write_len(self.percepts.len());
        for p in &self.percepts {
            p.write(&mut d);
        }
        d.finish()
    }

    fn find(&self, id: EntityId) -> Result<usize, usize> {
        self.percepts.binary_search_by_key(&id, |p| p.id)
    }

    fn advance(&mut self, tick: u64) {
        debug_assert!(tick >= self.now, "perception tick went backwards");
        self.now = self.now.max(tick);
    }

    /// The index of `id`'s entry, making one when it is new. With the memory full, the weakest
    /// entry ([`Percept::retention`]) makes room if the fresh entry (sensed now, with `strength`
    /// and `awareness`) outranks it or `force` is set; otherwise `None`.
    fn slot_for(
        &mut self,
        id: EntityId,
        strength: Fixed,
        awareness: Fixed,
        force: bool,
    ) -> Option<usize> {
        let mut at = match self.find(id) {
            Ok(i) => return Some(i),
            Err(at) => at,
        };
        if self.percepts.len() >= self.capacity {
            let now = self.now;
            let (weakest, key) = self
                .percepts
                .iter()
                .enumerate()
                .map(|(i, p)| (i, p.retention(now)))
                .min_by(|a, b| a.1.cmp(&b.1))?;
            let fresh = (true, strength, awareness, Reverse(id));
            if !force && fresh.cmp(&key) != Ordering::Greater {
                return None;
            }
            self.percepts.remove(weakest);
            if weakest < at {
                at -= 1;
            }
        }
        self.percepts.insert(at, Percept::new(id));
        Some(at)
    }

    /// Visible without a line check: a line check confirmed it within `auto_success_ticks` and
    /// it is still within `auto_success_range` of where it was then.
    fn auto_success(&self, s: &SightConfig, t: &SightTarget, tick: u64) -> bool {
        if s.auto_success_ticks == 0 {
            return false;
        }
        self.get(t.id).is_some_and(|p| {
            p.last_confirmed.is_some_and(|seen| {
                tick.saturating_sub(seen) <= u64::from(s.auto_success_ticks)
                    && (t.position - p.seen_position).length_squared_wide()
                        <= s.auto_success_range.wide_mul(s.auto_success_range)
            })
        })
    }

    fn record_sight(
        &mut self,
        cfg: &PerceptionConfig,
        t: &SightTarget,
        c: &Candidate,
        gain: Fixed,
        confirmed: bool,
        tick: u64,
    ) {
        let fresh = self.get(t.id).map_or(gain, |p| p.awareness + gain);
        let Some(i) = self.slot_for(t.id, Fixed::ONE, unit(fresh), false) else {
            return;
        };
        let p = &mut self.percepts[i];
        // While it stays visible, `position` is where it was last seen.
        p.velocity = match p.last_seen {
            Some(seen) if c.was_visible && seen < tick => {
                (t.position - p.position) / ticks_fixed(tick - seen)
            }
            Some(seen) if c.was_visible && seen == tick => p.velocity,
            _ => Vec3::ZERO,
        };
        p.team = t.team;
        p.threat = t.threat;
        p.position = t.position;
        p.last_seen = Some(tick);
        if confirmed {
            p.seen_position = t.position;
            p.last_confirmed = Some(tick);
        }
        p.visible = true;
        p.strength = Fixed::ONE;
        p.awareness = unit(p.awareness + gain);
        p.mark(Sense::Sight, tick);
        p.refresh_detected(cfg);
    }
}

/// The cones and radii of one sight update, with the cosines worked out once.
struct View {
    forward: Vec3,
    range_sq: Wide,
    lose_sq: Wide,
    near_sq: Wide,
    peripheral_sq: Wide,
    main: Cone,
    peripheral: Cone,
}

/// A cone around the facing, as the cosine of its half angle and that cosine squared.
#[derive(Clone, Copy)]
struct Cone {
    cos: Fixed,
    cos_sq: Fixed,
}

impl Cone {
    fn new(half: Angle) -> Self {
        let cos = half.cos();
        Cone {
            cos,
            cos_sq: cos.squared(),
        }
    }

    /// Whether a vector whose projection on the facing is `dot` and whose squared length is
    /// `len_sq` lies inside: `dot >= cos * |v|`, compared squared so no root is taken.
    fn contains(self, dot: Fixed, len_sq: Fixed) -> bool {
        let lhs = dot.wide_mul(dot);
        let rhs = self.cos_sq.wide_mul(len_sq);
        if self.cos >= Fixed::ZERO {
            dot >= Fixed::ZERO && lhs >= rhs
        } else {
            dot >= Fixed::ZERO || lhs <= rhs
        }
    }
}

impl View {
    fn new(s: &SightConfig, observer: &Observer) -> Self {
        View {
            forward: observer.forward.unit_or(Vec3::Z),
            range_sq: s.range.wide_mul(s.range),
            lose_sq: s.lose_range.wide_mul(s.lose_range),
            near_sq: s.near_range.wide_mul(s.near_range),
            peripheral_sq: s.peripheral_range.wide_mul(s.peripheral_range),
            main: Cone::new(s.half_angle),
            peripheral: Cone::new(s.peripheral_half_angle),
        }
    }

    /// The region `to` (eye to target middle) falls in, with its squared length; `None` when
    /// out of view. The main cone reaches `lose_range` for a target visible last update.
    fn classify(&self, to: Vec3, was_visible: bool) -> Option<(Region, Wide)> {
        let dist_sq = to.length_squared_wide();
        let len_sq = dist_sq.saturating_narrow();
        let dot = self.forward.dot_fused(to);
        let reach = if was_visible {
            self.lose_sq
        } else {
            self.range_sq
        };
        let region = if dist_sq <= reach && self.main.contains(dot, len_sq) {
            Region::Main
        } else if dist_sq <= self.near_sq {
            Region::Near
        } else if dist_sq <= self.peripheral_sq && self.peripheral.contains(dot, len_sq) {
            Region::Peripheral
        } else {
            return None;
        };
        Some((region, dist_sq))
    }
}

/// The middle of a target: where cones and distances are measured to.
fn centre(t: &SightTarget) -> Vec3 {
    t.position + Vec3::Y * (t.height * Fixed::HALF)
}

/// The `n`th line check point of `samples` along the target: top (7/8 of the height), middle,
/// feet (1/8).
fn sample_point(t: &SightTarget, samples: u8, n: u8) -> Vec3 {
    let eighths = match (samples, n) {
        (1, _) | (_, 1) => 4,
        (_, 0) => 7,
        _ => 1,
    };
    t.position + Vec3::Y * (t.height * Fixed::from_ratio(eighths, 8))
}

/// The horizontal position error for a noise heard at `strength`.
fn blur_offset(
    blur: Fixed,
    strength: Fixed,
    observer: EntityId,
    e: &NoiseEvent,
    tick: u64,
    index: usize,
) -> Vec3 {
    let radius = blur * unit(Fixed::ONE - strength);
    if radius == Fixed::ZERO {
        return Vec3::ZERO;
    }
    let mut d = Digest::new();
    d.write_u64(observer.0);
    d.write_u64(e.source.0);
    d.write_u64(tick);
    d.write_len(index);
    let bits = (d.finish() >> 32) as u32;
    let dir = renew_fixed::Vec2::from_angle(Angle::from_bits(bits));
    (dir * radius).to_xz(Fixed::ZERO)
}

/// The selection score of one entry, or `None` when it is not a candidate.
fn score(
    p: &Percept,
    from: Vec3,
    w: &ThreatWeights,
    current: Option<EntityId>,
    tick: u64,
) -> Option<Fixed> {
    if w.hostile_teams & team_bit(p.team) == 0
        || p.awareness < w.min_awareness
        || (w.detected_only && !p.detected)
    {
        return None;
    }
    let closeness = if w.range > Fixed::ZERO {
        unit(Fixed::ONE - (p.position - from).length().div_or_zero(w.range))
    } else {
        Fixed::ZERO
    };
    let age = if p.visible {
        0
    } else {
        tick.saturating_sub(p.last_sensed)
    };
    let recency = if w.max_age == 0 {
        if age == 0 { Fixed::ONE } else { Fixed::ZERO }
    } else {
        unit(Fixed::ONE - ticks_fixed(age).div_or_zero(ticks_fixed(u64::from(w.max_age))))
    };
    let damage = if w.damage_scale > Fixed::ZERO {
        unit(p.damage.div_or_zero(w.damage_scale))
    } else if p.damage > Fixed::ZERO {
        Fixed::ONE
    } else {
        Fixed::ZERO
    };
    let bonus = if current == Some(p.id) {
        w.current_bonus
    } else {
        Fixed::ZERO
    };
    Some(
        w.distance * closeness
            + w.awareness * p.awareness
            + w.recency * recency
            + w.damage * damage
            + w.threat * unit(p.threat)
            + bonus,
    )
}

/// A tick count as a `Fixed`, saturating past `i32::MAX`.
fn ticks_fixed(ticks: u64) -> Fixed {
    Fixed::from_int(i32::try_from(ticks).unwrap_or(i32::MAX))
}

fn write_tick(d: &mut Digest, tick: Option<u64>) {
    d.write_bool(tick.is_some());
    d.write_u64(tick.unwrap_or(0));
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: EntityId = EntityId(1);

    fn f(n: i32) -> Fixed {
        Fixed::from_int(n)
    }

    fn observer() -> Observer {
        Observer {
            id: ME,
            eye: Vec3::new(Fixed::ZERO, Fixed::from_ratio(17, 10), Fixed::ZERO),
            forward: Vec3::Z,
            team: 0,
        }
    }

    /// A target whose middle sits at the observer's eye height, `ahead` metres forward and
    /// `side` metres to the side.
    fn target(id: u64, side: Fixed, ahead: Fixed) -> SightTarget {
        SightTarget {
            id: EntityId(id),
            position: Vec3::new(side, Fixed::from_ratio(7, 10), ahead),
            height: Fixed::TWO,
            visibility: Fixed::ONE,
            team: 1,
            threat: Fixed::HALF,
        }
    }

    /// A target `distance` metres away at `degrees` off the facing, at eye height.
    fn at_angle(id: u64, degrees: i32, distance: Fixed) -> SightTarget {
        let (sin, cos) = Angle::from_degrees(degrees).sin_cos();
        target(id, sin * distance, cos * distance)
    }

    fn open(_: Vec3, _: Vec3, _: EntityId, _: EntityId) -> bool {
        true
    }

    fn cfg() -> PerceptionConfig {
        let mut c = PerceptionConfig::default();
        c.sight.near_range = Fixed::ZERO;
        c.sight.peripheral_range = Fixed::ZERO;
        c
    }

    #[test]
    fn validate_rejects_bad_parameters() {
        assert!(PerceptionConfig::default().validate().is_ok());
        let mut c = cfg();
        c.sight.lose_range = f(5);
        assert_eq!(Perception::new(&c).err(), Some(AiError::InvalidParameter));
        let mut c = cfg();
        c.sight.samples = 4;
        assert_eq!(c.validate(), Err(AiError::InvalidParameter));
        let mut c = cfg();
        c.sight.half_angle = Angle::from_degrees(-30);
        assert_eq!(c.validate(), Err(AiError::InvalidParameter));
        let mut c = cfg();
        c.release_threshold = Fixed::from_ratio(3, 2);
        assert_eq!(c.validate(), Err(AiError::InvalidParameter));
    }

    #[test]
    fn cone_edges() {
        let c = cfg();
        let mut p = Perception::new(&c).unwrap();
        // Half angle 45: 44 degrees off is in view, 46 is not.
        let targets = [
            at_angle(10, 44, f(10)),
            at_angle(11, 46, f(10)),
            at_angle(12, -44, f(10)),
        ];
        p.update_sight(&c, &observer(), &targets, &mut open, 1);
        assert!(p.get(EntityId(10)).unwrap().visible);
        assert!(p.get(EntityId(11)).is_none());
        assert!(p.get(EntityId(12)).unwrap().visible);
        // Behind, close: only the near radius sees it.
        let behind = [target(13, Fixed::ZERO, -f(1))];
        p.update_sight(&c, &observer(), &behind, &mut open, 2);
        assert!(p.get(EntityId(13)).is_none());
        let mut near = c;
        near.sight.near_range = Fixed::TWO;
        p.update_sight(&near, &observer(), &behind, &mut open, 3);
        assert!(p.get(EntityId(13)).unwrap().visible);
        // Those not passed this update are no longer visible.
        assert!(!p.get(EntityId(10)).unwrap().visible);
    }

    #[test]
    fn peripheral_cone_gains_slower() {
        let mut c = cfg();
        c.sight.peripheral_range = f(15);
        c.sight.peripheral_half_angle = Angle::from_degrees(80);
        let mut p = Perception::new(&c).unwrap();
        let targets = [
            at_angle(10, 30, f(10)),
            at_angle(11, 70, f(10)),
            at_angle(12, 85, f(10)),
        ];
        p.update_sight(&c, &observer(), &targets, &mut open, 1);
        let main = p.get(EntityId(10)).unwrap().awareness;
        let side = p.get(EntityId(11)).unwrap().awareness;
        assert!(p.get(EntityId(12)).is_none());
        assert!((side - main * c.sight.peripheral_gain).abs() <= Fixed::from_bits(2));
    }

    #[test]
    fn lose_range_hysteresis() {
        let c = cfg();
        let mut p = Perception::new(&c).unwrap();
        let obs = observer();
        // 22 m: beyond range (20), inside lose_range (24).
        p.update_sight(&c, &obs, &[target(10, Fixed::ZERO, f(22))], &mut open, 1);
        assert!(p.get(EntityId(10)).is_none());
        p.update_sight(&c, &obs, &[target(10, Fixed::ZERO, f(19))], &mut open, 2);
        assert!(p.get(EntityId(10)).unwrap().visible);
        p.update_sight(&c, &obs, &[target(10, Fixed::ZERO, f(22))], &mut open, 3);
        assert!(p.get(EntityId(10)).unwrap().visible);
        p.update_sight(&c, &obs, &[target(10, Fixed::ZERO, f(25))], &mut open, 4);
        assert!(!p.get(EntityId(10)).unwrap().visible);
        p.update_sight(&c, &obs, &[target(10, Fixed::ZERO, f(22))], &mut open, 5);
        assert!(!p.get(EntityId(10)).unwrap().visible);
    }

    #[test]
    fn blocked_rays_hide_and_partial_cover_scales_gain() {
        let mut c = cfg();
        c.sight.samples = 3;
        let mut p = Perception::new(&c).unwrap();
        let obs = observer();
        let t = [target(10, Fixed::ZERO, f(10))];
        let mut wall = |_: Vec3, _: Vec3, _: EntityId, _: EntityId| false;
        p.update_sight(&c, &obs, &t, &mut wall, 1);
        assert!(p.get(EntityId(10)).is_none());
        // A low wall: only the top check gets over it.
        let top = t[0].position.y + Fixed::from_ratio(3, 2);
        let mut low_wall = |_: Vec3, to: Vec3, _: EntityId, _: EntityId| to.y > top;
        p.update_sight(&c, &obs, &t, &mut low_wall, 2);
        let partial = p.get(EntityId(10)).unwrap().awareness;
        let mut q = Perception::new(&c).unwrap();
        q.update_sight(&c, &obs, &t, &mut open, 2);
        let full = q.get(EntityId(10)).unwrap().awareness;
        assert!(partial > Fixed::ZERO);
        assert!((partial * f(3) - full).abs() <= Fixed::from_bits(4));
    }

    #[test]
    fn awareness_rises_to_detection_then_decays() {
        let c = cfg();
        let mut p = Perception::new(&c).unwrap();
        let obs = observer();
        let t = [target(10, Fixed::ZERO, f(10))];
        let mut tick = 0;
        while !p.get(EntityId(10)).is_some_and(|q| q.detected) {
            tick += 1;
            assert!(tick < 200, "never detected");
            p.update_sight(&c, &obs, &t, &mut open, tick);
            p.update(&c, tick);
        }
        assert_eq!(p.get(EntityId(10)).unwrap().awareness, Fixed::ONE);
        // Near targets fill faster than far ones.
        let mut q = Perception::new(&c).unwrap();
        q.update_sight(
            &c,
            &obs,
            &[
                target(11, Fixed::ZERO, f(2)),
                target(12, Fixed::ZERO, f(18)),
            ],
            &mut open,
            1,
        );
        assert!(q.get(EntityId(11)).unwrap().awareness > q.get(EntityId(12)).unwrap().awareness);
        // Out of sight: drains, stays detected until it reaches the release threshold.
        p.update_sight(&c, &obs, &[], &mut open, tick + 1);
        p.update(&c, tick + 1);
        let after = p.get(EntityId(10)).unwrap();
        assert_eq!(after.awareness, Fixed::ONE - c.memory.awareness_decay);
        assert!(after.detected && !after.visible);
        p.update(&c, tick + 151);
        let drained = p.get(EntityId(10)).unwrap();
        assert_eq!(drained.awareness, Fixed::ZERO);
        assert!(!drained.detected);
    }

    #[test]
    fn sparse_sight_updates_gain_per_tick() {
        let c = cfg();
        let obs = observer();
        let t = [target(10, Fixed::ZERO, f(10))];
        let mut every = Perception::new(&c).unwrap();
        let mut fourth = Perception::new(&c).unwrap();
        for tick in 1..=9 {
            every.update_sight(&c, &obs, &t, &mut open, tick);
            if tick % 4 == 1 {
                fourth.update_sight(&c, &obs, &t, &mut open, tick);
            }
        }
        assert_eq!(
            every.get(EntityId(10)).unwrap().awareness,
            fourth.get(EntityId(10)).unwrap().awareness
        );
    }

    #[test]
    fn ray_budget_checks_the_longest_unchecked_then_the_nearest() {
        let mut c = cfg();
        c.sight.samples = 1;
        c.sight.max_rays = 1;
        let mut p = Perception::new(&c).unwrap();
        let obs = observer();
        let far = target(10, Fixed::ZERO, f(15));
        let near = target(11, Fixed::ZERO, f(5));
        p.update_sight(&c, &obs, &[far, near], &mut open, 1);
        assert!(p.get(EntityId(10)).is_none());
        assert!(p.get(EntityId(11)).unwrap().visible);
        // A never-checked target goes before one checked last update; the skipped one keeps
        // its visible flag.
        let nearer = target(12, Fixed::ZERO, f(3));
        p.update_sight(&c, &obs, &[nearer, near], &mut open, 2);
        assert!(p.get(EntityId(12)).unwrap().visible);
        assert!(p.get(EntityId(11)).unwrap().visible);
        assert_eq!(p.get(EntityId(11)).unwrap().last_seen, Some(1));
        // Then they take turns.
        p.update_sight(&c, &obs, &[nearer, near], &mut open, 3);
        assert_eq!(p.get(EntityId(11)).unwrap().last_seen, Some(3));
        assert_eq!(p.get(EntityId(12)).unwrap().last_seen, Some(2));
    }

    #[test]
    fn a_new_target_is_not_starved_by_visible_ones() {
        let mut c = cfg();
        c.sight.samples = 2;
        c.sight.max_rays = 4;
        let mut p = Perception::new(&c).unwrap();
        let obs = observer();
        let a = target(10, Fixed::ONE, f(8));
        let b = target(11, -Fixed::ONE, f(9));
        for tick in 1..=3 {
            p.update_sight(&c, &obs, &[a, b], &mut open, tick);
        }
        let new = target(12, Fixed::ZERO, f(3));
        p.update_sight(&c, &obs, &[a, b, new], &mut open, 4);
        assert!(p.get(EntityId(12)).unwrap().visible);
    }

    #[test]
    fn auto_success_skips_line_checks() {
        let mut c = cfg();
        c.sight.auto_success_ticks = 10;
        let mut p = Perception::new(&c).unwrap();
        let obs = observer();
        let t = target(10, Fixed::ZERO, f(10));
        p.update_sight(&c, &obs, &[t], &mut open, 1);
        let mut wall = |_: Vec3, _: Vec3, _: EntityId, _: EntityId| false;
        let mut moved = t;
        moved.position.x = Fixed::from_ratio(1, 4);
        p.update_sight(&c, &obs, &[moved], &mut wall, 2);
        assert!(p.get(EntityId(10)).unwrap().visible);
        moved.position.x = Fixed::TWO;
        p.update_sight(&c, &obs, &[moved], &mut wall, 3);
        assert!(!p.get(EntityId(10)).unwrap().visible);

        // The shortcut does not renew itself: a target that stays put behind a wall stays
        // tracked only until `auto_success_ticks` after the last real sighting, and gains no
        // awareness meanwhile.
        let mut p = Perception::new(&c).unwrap();
        p.update_sight(&c, &obs, &[t], &mut open, 1);
        let seen = p.get(EntityId(10)).unwrap().awareness;
        for tick in 2..=11 {
            p.update_sight(&c, &obs, &[t], &mut wall, tick);
            assert!(p.get(EntityId(10)).unwrap().visible, "tick {tick}");
        }
        assert_eq!(p.get(EntityId(10)).unwrap().awareness, seen);
        p.update_sight(&c, &obs, &[t], &mut wall, 12);
        assert!(!p.get(EntityId(10)).unwrap().visible);
    }

    #[test]
    fn velocity_from_consecutive_sightings() {
        let c = cfg();
        let mut p = Perception::new(&c).unwrap();
        let obs = observer();
        p.update_sight(&c, &obs, &[target(10, Fixed::ZERO, f(10))], &mut open, 1);
        p.update_sight(&c, &obs, &[target(10, Fixed::ONE, f(10))], &mut open, 3);
        let q = p.get(EntityId(10)).unwrap();
        assert_eq!(q.velocity, Vec3::new(Fixed::HALF, Fixed::ZERO, Fixed::ZERO));
        assert_eq!(q.predicted(7, 2).x, Fixed::TWO);
    }

    #[test]
    fn hearing_falloff_and_occlusion() {
        let mut c = cfg();
        c.hearing.blur = Fixed::ZERO;
        let obs = observer();
        let noise = |id: u64, z: i32| NoiseEvent {
            source: EntityId(id),
            position: Vec3::new(Fixed::ZERO, obs.eye.y, f(z)),
            loudness: f(10),
            team: 1,
            kind: 7,
            threat: Fixed::ONE,
        };
        let mut wall = |_: Vec3, _: Vec3, _: EntityId, _: EntityId| false;
        let mut p = Perception::new(&c).unwrap();
        p.hear(&c, &obs, &[noise(10, -5), noise(11, 12)], &mut open, 1);
        let heard = p.get(EntityId(10)).unwrap();
        assert_eq!(heard.strength, Fixed::HALF);
        assert_eq!(heard.awareness, Fixed::HALF * c.hearing.awareness_gain);
        assert_eq!(heard.last_heard, Some(1));
        assert_eq!(heard.predicted(2, 10), heard.position);
        let mut out = DebugSnapshot::new();
        p.inspect(&mut out);
        assert!(out.to_string().contains("heard"));
        assert_eq!(heard.noise_kind, 7);
        assert_eq!(heard.position.z, -f(5));
        assert!(heard.sensed_by(Sense::Hearing) && !heard.sensed_by(Sense::Sight));
        assert!(p.get(EntityId(11)).is_none());

        c.hearing.falloff = Falloff::Quadratic;
        let mut q = Perception::new(&c).unwrap();
        q.hear(&c, &obs, &[noise(10, -5)], &mut wall, 1);
        assert_eq!(
            q.get(EntityId(10)).unwrap().strength,
            Fixed::from_ratio(1, 8)
        );
        c.hearing.occlusion = Fixed::ZERO;
        let mut r = Perception::new(&c).unwrap();
        r.hear(&c, &obs, &[noise(10, -5)], &mut wall, 1);
        assert!(r.get(EntityId(10)).is_none());
        // Own team ignored.
        let mut own = noise(12, 1);
        own.team = 0;
        r.hear(&c, &obs, &[own], &mut open, 2);
        assert!(r.get(EntityId(12)).is_none());
    }

    #[test]
    fn hearing_blur_is_deterministic_and_bounded() {
        let c = cfg();
        let obs = observer();
        let noise = NoiseEvent {
            source: EntityId(10),
            position: Vec3::new(Fixed::ZERO, Fixed::ZERO, f(5)),
            loudness: f(10),
            team: 1,
            kind: 0,
            threat: Fixed::ZERO,
        };
        let mut a = Perception::new(&c).unwrap();
        let mut b = Perception::new(&c).unwrap();
        a.hear(&c, &obs, &[noise], &mut open, 4);
        b.hear(&c, &obs, &[noise], &mut open, 4);
        assert_eq!(a.digest(), b.digest());
        let p = a.get(EntityId(10)).unwrap();
        let error = (p.position - noise.position).length();
        assert!(error > Fixed::ZERO && error <= c.hearing.blur);
    }

    #[test]
    fn touch_feeds_damage_and_threat() {
        let mut c = cfg();
        c.memory.damage_decay = Fixed::ONE;
        let mut p = Perception::new(&c).unwrap();
        p.touch(&c, ME, EntityId(20), Vec3::ZERO, 1, f(9), 5);
        let q = p.get(EntityId(20)).unwrap();
        assert!(q.detected && q.sensed_by(Sense::Touch));
        assert_eq!(q.damage, f(9));
        assert_eq!(p.last_hurt(), Some(5));
        p.update(&c, 8);
        assert_eq!(p.get(EntityId(20)).unwrap().damage, f(6));
        assert_eq!(p.recent_damage(), f(6));
        // Harmless bumps do not hold the damage up.
        for tick in 9..=11 {
            p.touch(&c, ME, EntityId(20), Vec3::ZERO, 1, Fixed::ZERO, tick);
            p.update(&c, tick);
        }
        assert_eq!(p.get(EntityId(20)).unwrap().damage, f(3));
        // The observer never remembers itself.
        p.touch(&c, ME, ME, Vec3::ZERO, 0, f(5), 12);
        assert!(p.get(ME).is_none());
    }

    #[test]
    fn a_detected_target_stays_selectable_while_out_of_view() {
        let c = cfg();
        let mut p = Perception::new(&c).unwrap();
        let obs = observer();
        let t = target(10, Fixed::ZERO, f(2));
        let mut tick = 1;
        while !p.get(EntityId(10)).is_some_and(|q| q.detected) {
            p.update_sight(&c, &obs, &[t], &mut open, tick);
            p.update(&c, tick);
            tick += 1;
        }
        // Gone from view for a tick: awareness dips below one but it is still detected.
        p.update_sight(&c, &obs, &[], &mut open, tick);
        p.update(&c, tick);
        let q = p.get(EntityId(10)).unwrap();
        assert!(q.detected && q.awareness < Fixed::ONE);
        let picked = p.select_target(obs.eye, &ThreatWeights::default(), None, tick);
        assert_eq!(picked.map(|x| x.0), Some(EntityId(10)));
    }

    #[test]
    fn memory_forgets_by_age_and_capacity() {
        let mut c = cfg();
        c.memory.capacity = 2;
        c.memory.max_age = 10;
        c.memory.strength_decay = Fixed::ZERO;
        let obs = observer();
        let mut p = Perception::new(&c).unwrap();
        p.update_sight(
            &c,
            &obs,
            &[target(10, Fixed::ZERO, f(5)), target(11, Fixed::ZERO, f(6))],
            &mut open,
            1,
        );
        p.update_sight(&c, &obs, &[], &mut open, 2);
        p.update(&c, 2);
        // Full: a newcomer evicts the weaker (lower awareness: 11, the farther one).
        p.update_sight(&c, &obs, &[target(12, Fixed::ZERO, f(5))], &mut open, 3);
        let ids: Vec<u64> = p.known().iter().map(|q| q.id.0).collect();
        assert_eq!(ids, [10, 12]);
        assert_eq!(p.known().len(), p.capacity());
        // While both are in sight, a third is not remembered.
        p.update_sight(
            &c,
            &obs,
            &[
                target(10, Fixed::ZERO, f(5)),
                target(12, Fixed::ZERO, f(5)),
                target(13, Fixed::ZERO, f(19)),
            ],
            &mut open,
            4,
        );
        assert!(p.get(EntityId(13)).is_none());
        // Age: 10 seen last at 4 is kept at 14 and forgotten at 15.
        p.update_sight(&c, &obs, &[], &mut open, 5);
        p.update(&c, 14);
        assert!(p.get(EntityId(10)).is_some());
        p.update(&c, 15);
        assert_eq!(p.known(), []);
    }

    #[test]
    fn strength_decay_forgets() {
        let mut c = cfg();
        c.memory.strength_decay = Fixed::from_ratio(1, 4);
        c.memory.max_age = 0;
        let mut p = Perception::new(&c).unwrap();
        p.touch(&c, ME, EntityId(5), Vec3::ZERO, 1, Fixed::ZERO, 0);
        p.update(&c, 3);
        assert_eq!(
            p.get(EntityId(5)).unwrap().strength,
            Fixed::from_ratio(1, 4)
        );
        p.update(&c, 4);
        assert!(p.get(EntityId(5)).is_none());
        assert!(!p.forget(EntityId(5)));
    }

    #[test]
    fn target_selection_hysteresis_and_ties() {
        let c = cfg();
        let mut p = Perception::new(&c).unwrap();
        for id in [30, 31] {
            p.touch(
                &c,
                ME,
                EntityId(id),
                Vec3::new(Fixed::ZERO, Fixed::ZERO, f(10)),
                1,
                Fixed::ZERO,
                1,
            );
        }
        let w = ThreatWeights::default();
        let here = Vec3::ZERO;
        // Identical: the lower id wins.
        assert_eq!(
            p.select_target(here, &w, None, 1).map(|t| t.0),
            Some(EntityId(30))
        );
        // The current target keeps its place against an equal rival.
        assert_eq!(
            p.select_target(here, &w, Some(EntityId(31)), 1)
                .map(|t| t.0),
            Some(EntityId(31))
        );
        // A rival clearly better (much closer and hurting us) takes over despite the bonus.
        p.touch(
            &c,
            ME,
            EntityId(30),
            Vec3::new(Fixed::ZERO, Fixed::ZERO, f(1)),
            1,
            f(50),
            2,
        );
        assert_eq!(
            p.select_target(here, &w, Some(EntityId(31)), 2)
                .map(|t| t.0),
            Some(EntityId(30))
        );
        // Friendly teams and low awareness are not candidates.
        let mut friendly = w;
        friendly.hostile_teams = ALL_TEAMS & !team_bit(1);
        assert_eq!(p.select_target(here, &friendly, None, 2), None);
        let s = p.threat_of(EntityId(30), here, &w, None, 2).unwrap();
        assert_eq!(p.select_target(here, &w, None, 2), Some((EntityId(30), s)));
    }

    #[test]
    fn inspect_and_digest_follow_state() {
        let c = cfg();
        let obs = observer();
        let run = || {
            let mut p = Perception::new(&c).unwrap();
            for tick in 1..20 {
                let t = target(10, Fixed::from_ratio(i32::try_from(tick).unwrap(), 4), f(8));
                p.update_sight(&c, &obs, &[t], &mut open, tick);
                if tick == 5 {
                    p.touch(&c, ME, EntityId(11), Vec3::ZERO, 2, f(3), tick);
                }
                p.update(&c, tick);
            }
            p
        };
        let (a, b) = (run(), run());
        assert_eq!(a.digest(), b.digest());
        let mut snap = DebugSnapshot::new();
        a.inspect(&mut snap);
        let names: Vec<&str> = snap.iter().map(|(_, n)| n).collect();
        assert_eq!(names, ["seen", "remembered"]);
        let mut c2 = a.clone();
        c2.forget(EntityId(11));
        assert_ne!(a.digest(), c2.digest());
    }

    /// Review M2: under a ray budget, a target credited at its next line check for every tick
    /// since its previous one reaches the same awareness as without a budget (within one tick's
    /// gain), whatever else is in view.
    #[test]
    fn awareness_gain_does_not_depend_on_the_ray_budget() {
        let run = |max_rays: u16| {
            let mut c = cfg();
            c.sight.samples = 1;
            c.sight.max_rays = max_rays;
            c.memory.awareness_decay = Fixed::ZERO;
            let mut p = Perception::new(&c).unwrap();
            let obs = observer();
            let targets: Vec<SightTarget> = (0..4)
                .map(|k| target(10 + k, f(k as i32 - 2), f(10)))
                .collect();
            for t in 1..=6 {
                p.update_sight(&c, &obs, &targets, &mut open, t);
                p.update(&c, t);
            }
            p.known().iter().map(|q| q.awareness).collect::<Vec<_>>()
        };
        let free = run(0);
        let budget = run(2);
        assert_eq!(free.len(), 4);
        assert_eq!(budget.len(), 4);
        for (a, b) in free.iter().zip(&budget) {
            // At most the one tick not yet credited to the targets checked on alternate ticks.
            let per_tick = *a / f(6);
            assert!(
                *b + per_tick + Fixed::from_bits(8) >= *a,
                "{free:?} vs {budget:?}"
            );
            assert!(*b <= *a);
        }
    }

    /// Review m5: with the default memory settings an entry is forgotten by its age limit
    /// (20 s at 30 Hz), as documented, not earlier by confidence running out.
    #[test]
    fn default_memory_keeps_an_entry_until_its_age_limit() {
        let c = PerceptionConfig::default();
        let mut p = Perception::new(&c).unwrap();
        p.touch(&c, ME, EntityId(9), Vec3::ZERO, 1, Fixed::ZERO, 1);
        p.update(&c, 1);
        p.update(&c, 1 + 450);
        assert!(p.get(EntityId(9)).is_some(), "still remembered after 15 s");
        p.update(&c, 1 + u64::from(c.memory.max_age) + 1);
        assert!(p.get(EntityId(9)).is_none());
    }

    /// Review m6: an entry does not stay visible when sight stops being updated.
    #[test]
    fn visibility_lapses_when_sight_stops() {
        let c = cfg();
        let mut p = Perception::new(&c).unwrap();
        let obs = observer();
        p.update_sight(&c, &obs, &[target(10, Fixed::ZERO, f(5))], &mut open, 1);
        p.update(&c, 1);
        assert!(p.get(EntityId(10)).unwrap().visible);
        for t in 2..=10 {
            p.update(&c, t);
        }
        let q = p.get(EntityId(10)).unwrap();
        assert!(!q.visible, "sight stopped at tick 1");
        assert!(q.strength < Fixed::ONE, "an unseen entry decays");
    }

    /// Review m10: weights for a team treat every other team as hostile and its own as not.
    #[test]
    fn threat_weights_for_a_team_exclude_it() {
        let w = ThreatWeights::for_team(3);
        assert_eq!(w.hostile_teams & team_bit(3), 0);
        assert_ne!(w.hostile_teams & team_bit(2), 0);
        let c = cfg();
        let mut p = Perception::new(&c).unwrap();
        p.touch(&c, ME, EntityId(5), Vec3::ZERO, 3, Fixed::ZERO, 1);
        p.touch(&c, ME, EntityId(6), Vec3::ZERO, 2, Fixed::ZERO, 1);
        let picked = p.select_target(Vec3::ZERO, &w, None, 1);
        assert_eq!(picked.map(|x| x.0), Some(EntityId(6)));
    }

    #[test]
    fn touch_with_zero_scales_and_wide_cones() {
        let c = cfg();
        let mut p = Perception::new(&c).unwrap();
        p.touch(&c, ME, EntityId(2), Vec3::X, 1, Fixed::ONE, 1);
        p.touch(&c, ME, EntityId(3), Vec3::Z, 1, Fixed::ZERO, 1);
        let weights = ThreatWeights {
            range: Fixed::ZERO,
            max_age: 0,
            damage_scale: Fixed::ZERO,
            ..ThreatWeights::default()
        };
        let hurt = p
            .threat_of(EntityId(2), Vec3::ZERO, &weights, None, 1)
            .unwrap();
        let older = p
            .threat_of(EntityId(3), Vec3::ZERO, &weights, None, 2)
            .unwrap();
        assert!(hurt > older);
        let mut out = DebugSnapshot::new();
        p.inspect(&mut out);
        assert!(out.to_string().contains("touched"));
        p.clear();
        assert!(p.last_hurt().is_none());
        assert!(p.get(EntityId(2)).is_none());
        let cone = Cone::new(Angle::from_degrees(135));
        assert!(cone.contains(-Fixed::HALF, Fixed::ONE));
        assert!(!cone.contains(-Fixed::ONE, Fixed::ONE));
    }
}
