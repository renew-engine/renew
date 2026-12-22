//! Utility selection: score every option (and every option-target pair) from considerations
//! shaped by response curves, then pick with momentum against flip-flopping.

use core::num::NonZeroU64;

use renew_fixed::{Digest, Fixed};

use crate::{AiError, Context, Curve, DebugKind, DebugSnapshot, EntityId, TaskId, unit};

/// A game input, answered by [`Inputs::input`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InputId(pub u32);

/// Where a consideration reads its raw value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Input {
    /// A numeric blackboard key (integer, fixed, enumeration, or flag as 0 or 1). An unset or
    /// non-numeric key reads as zero.
    Key(u16),
    /// A game input, asked of [`Inputs::input`] with the candidate target.
    Game(InputId),
    /// A fixed value.
    Constant(Fixed),
    /// Ticks since the last decision that chose this option (a large value if none did). While
    /// the option keeps being chosen this stays at the time between decisions; once something
    /// else is chosen it grows. With a rising curve it keeps an agent from going back to an
    /// action soon after doing it (use commitment for actions that must not be cut short).
    SinceChosen,
}

/// The game's inputs for utility considerations.
pub trait Inputs {
    /// The raw value of `input` for the deciding agent, about `target` for a targeted option.
    fn input(&mut self, input: InputId, target: Option<EntityId>, ctx: &mut Context<'_>) -> Fixed;
}

/// One factor of an option's score: a raw input mapped from `[min, max]` to `[0, 1]`, then
/// through a response curve.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Consideration {
    /// Where the raw value comes from.
    pub input: Input,
    /// The raw value that maps to 0 (may be above `max` to invert the mapping).
    pub min: Fixed,
    /// The raw value that maps to 1.
    pub max: Fixed,
    /// The response curve applied to the normalised value.
    pub curve: Curve,
}

impl Consideration {
    /// A consideration over `[min, max]` with `curve`.
    #[must_use]
    pub fn new(input: Input, min: Fixed, max: Fixed, curve: Curve) -> Self {
        Consideration {
            input,
            min,
            max,
            curve,
        }
    }

    /// Normalise a raw value to `[0, 1]` and apply the curve.
    #[must_use]
    pub fn score(&self, raw: Fixed) -> Fixed {
        if self.min == self.max {
            return self.curve.evaluate(Fixed::ZERO);
        }
        // Clamped into the range first, so the quotient lies in [0, 1] and a raw value far
        // outside saturates at the near end instead of overflowing.
        let (lo, hi) = if self.min < self.max {
            (self.min, self.max)
        } else {
            (self.max, self.min)
        };
        let x = (raw.clamp(lo, hi) - self.min).mul_div(Fixed::ONE, self.max - self.min);
        self.curve.evaluate(unit(x))
    }
}

/// How an option's consideration scores combine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Aggregation {
    /// Plain product: every factor can veto, and more factors mean lower scores.
    Product,
    /// Product with compensation for the number of factors: each factor `s` becomes
    /// `s + (1 - s) * (1 - 1/n) * s`, so options with many considerations are not punished
    /// for it. A zero still vetoes.
    #[default]
    CompensatedProduct,
    /// Mean of the factors.
    Average,
    /// The smallest factor.
    Minimum,
}

/// How the decision is drawn from the scored candidates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Selection {
    /// The highest score. Ties go to the current decision, then the lower option index, then
    /// the lower target id.
    Best,
    /// A random pick weighted by score among at most `count` best candidates whose score is at
    /// least `within` times the best score.
    WeightedTop {
        /// How many of the best candidates may be picked (at least one).
        count: u8,
        /// Fraction of the best score a candidate needs, in `[0, 1]`.
        within: Fixed,
    },
    /// A random pick weighted by `e^((score - best) / temperature)` over every candidate with
    /// a score above zero: low temperatures act like `Best`, high ones like a uniform pick.
    Softmax {
        /// Positive temperature.
        temperature: Fixed,
    },
}

/// Settings shared by every option of a [`UtilitySet`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct UtilityConfig {
    /// How considerations combine.
    pub aggregation: Aggregation,
    /// How the decision is drawn.
    pub selection: Selection,
    /// Bonus for the current decision: its score is multiplied by `1 + momentum`.
    pub momentum: Fixed,
    /// A new decision holds for at least this many ticks unless its score falls to zero.
    pub min_commit_ticks: u32,
    /// Ticks between decisions for [`UtilitySet::update`] (0 or 1 = every tick).
    pub interval: u32,
}

impl Default for UtilityConfig {
    fn default() -> Self {
        UtilityConfig {
            aggregation: Aggregation::CompensatedProduct,
            selection: Selection::Best,
            momentum: Fixed::from_ratio(1, 4),
            min_commit_ticks: 0,
            interval: 0,
        }
    }
}

/// One thing an agent may decide to do.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct UtilityOption {
    /// Shown by the inspector.
    pub name: String,
    /// What to run when chosen.
    pub task: TaskId,
    /// Multiplies the aggregated score: priority classes (1, 2, 3) or fine bias.
    pub weight: Fixed,
    /// Scored once per candidate target rather than once in all.
    pub targeted: bool,
    first: u32,
    count: u32,
}

/// The decision a [`UtilitySet`] made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Decision {
    /// The chosen option's index.
    pub option: u16,
    /// The target, for a targeted option.
    pub target: Option<EntityId>,
    /// The score it won with (momentum included).
    pub score: Fixed,
}

/// Builds a [`UtilitySet`].
#[derive(Clone, Debug, Default)]
pub struct UtilitySetBuilder {
    config: UtilityConfig,
    options: Vec<UtilityOption>,
    considerations: Vec<(u16, Consideration)>,
    error: Option<AiError>,
}

impl UtilitySetBuilder {
    /// An empty set with `config`.
    #[must_use]
    pub fn new(config: UtilityConfig) -> Self {
        UtilitySetBuilder {
            config,
            ..UtilitySetBuilder::default()
        }
    }

    /// Add an option; returns its index.
    pub fn option(&mut self, name: &str, task: TaskId, weight: Fixed, targeted: bool) -> u16 {
        if weight < Fixed::ZERO {
            self.error.get_or_insert(AiError::InvalidParameter);
        }
        if self.options.len() >= usize::from(u16::MAX) {
            self.error.get_or_insert(AiError::TooLarge);
            return u16::MAX;
        }
        self.options.push(UtilityOption {
            name: name.to_owned(),
            task,
            weight,
            targeted,
            first: 0,
            count: 0,
        });
        (self.options.len() - 1) as u16
    }

    /// Add a consideration to option `option`.
    pub fn consider(&mut self, option: u16, consideration: Consideration) -> &mut Self {
        if usize::from(option) >= self.options.len() {
            self.error.get_or_insert(AiError::InvalidHandle);
        } else if consideration.min == consideration.max {
            self.error.get_or_insert(AiError::InvalidParameter);
        } else if let Err(e) = consideration.curve.validate() {
            self.error.get_or_insert(e);
        } else {
            self.considerations.push((option, consideration));
        }
        self
    }

    /// Check and freeze the set.
    ///
    /// # Errors
    /// The first error met while adding, or [`AiError::InvalidParameter`] for a selection whose
    /// parameters are out of range (`count` zero, `within` outside `[0, 1]`, a temperature not
    /// above zero) or a negative momentum.
    pub fn build(&self) -> Result<UtilitySet, AiError> {
        if let Some(e) = self.error {
            return Err(e);
        }
        let bad_selection = match self.config.selection {
            Selection::Best => false,
            Selection::WeightedTop { count, within } => {
                count == 0 || within < Fixed::ZERO || within > Fixed::ONE
            }
            Selection::Softmax { temperature } => temperature <= Fixed::ZERO,
        };
        if bad_selection || self.config.momentum < Fixed::ZERO {
            return Err(AiError::InvalidParameter);
        }
        let mut sorted: Vec<(u16, Consideration)> = self.considerations.clone();
        sorted.sort_by_key(|(o, _)| *o);
        let mut options = self.options.clone();
        let mut at = 0usize;
        for (i, o) in options.iter_mut().enumerate() {
            o.first = at as u32;
            while at < sorted.len() && usize::from(sorted[at].0) == i {
                at += 1;
            }
            o.count = at as u32 - o.first;
        }
        Ok(UtilitySet {
            config: self.config,
            options,
            considerations: sorted.into_iter().map(|(_, c)| c).collect(),
        })
    }
}

/// An immutable set of options with their considerations, shared by every agent using it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UtilitySet {
    config: UtilityConfig,
    options: Vec<UtilityOption>,
    considerations: Vec<Consideration>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Candidate {
    option: u16,
    target: Option<EntityId>,
    score: Fixed,
}

/// One agent's utility state: the current decision, when it was made, and scratch space.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UtilityState {
    current: Option<Decision>,
    since: u64,
    last_decided: Option<u64>,
    phase: u32,
    scores: Vec<Fixed>,
    last_chosen: Vec<Option<u64>>,
    candidates: Vec<Candidate>,
}

impl UtilityState {
    /// The decision in force.
    #[must_use]
    pub fn current(&self) -> Option<Decision> {
        self.current
    }

    /// The tick the current decision was made.
    #[must_use]
    pub fn since(&self) -> u64 {
        self.since
    }

    /// `option`'s best score at the last decision (over its targets; zero if vetoed).
    #[must_use]
    pub fn score(&self, option: u16) -> Fixed {
        self.scores
            .get(usize::from(option))
            .copied()
            .unwrap_or(Fixed::ZERO)
    }

    /// Forget the current decision (the next decision starts without momentum).
    pub fn clear(&mut self) {
        self.current = None;
    }

    /// FNV-1a over the decision, its timing, per-option history and the last scores.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        match self.current {
            Some(c) => {
                d.write_u8(1);
                d.write_u16(c.option);
                d.write_u64(c.target.map_or(u64::MAX, |t| t.0));
                d.write_bool(c.target.is_some());
                d.write_fixed(c.score);
            }
            None => d.write_u8(0),
        }
        d.write_u64(self.since);
        d.write_u64(self.last_decided.unwrap_or(u64::MAX));
        d.write_u32(self.phase);
        d.write_len(self.scores.len());
        for s in &self.scores {
            d.write_fixed(*s);
        }
        for t in &self.last_chosen {
            d.write_u64(t.unwrap_or(u64::MAX));
        }
        d.finish()
    }
}

impl UtilitySet {
    /// The settings.
    #[must_use]
    pub fn config(&self) -> &UtilityConfig {
        &self.config
    }

    /// The options, by index.
    #[must_use]
    pub fn options(&self) -> &[UtilityOption] {
        &self.options
    }

    /// The considerations of `option`.
    #[must_use]
    pub fn considerations(&self, option: u16) -> &[Consideration] {
        self.options.get(usize::from(option)).map_or(&[], |o| {
            &self.considerations[o.first as usize..(o.first + o.count) as usize]
        })
    }

    /// A fresh state for one agent.
    #[must_use]
    pub fn state(&self) -> UtilityState {
        self.state_staggered(0)
    }

    /// A fresh state whose decision ticks are shifted by `phase`: it decides where
    /// `(tick + phase)` is a multiple of the interval, so a crowd using one set does not decide
    /// all on the same tick.
    #[must_use]
    pub fn state_staggered(&self, phase: u32) -> UtilityState {
        UtilityState {
            current: None,
            since: 0,
            last_decided: None,
            phase,
            scores: vec![Fixed::ZERO; self.options.len()],
            last_chosen: vec![None; self.options.len()],
            candidates: Vec::with_capacity(self.options.len()),
        }
    }

    /// Whether [`UtilitySet::update`] would decide at `tick`: always before the first decision,
    /// then on ticks where `(tick + phase)` is a multiple of the interval.
    #[must_use]
    pub fn due(&self, st: &UtilityState, tick: u64) -> bool {
        let interval = u64::from(self.config.interval.max(1));
        st.last_decided.is_none() || (tick + u64::from(st.phase)).is_multiple_of(interval)
    }

    /// Decide when due ([`UtilitySet::due`]), otherwise keep the current decision.
    pub fn update<I: Inputs + ?Sized>(
        &self,
        st: &mut UtilityState,
        targets: &[EntityId],
        inputs: &mut I,
        ctx: &mut Context<'_>,
    ) -> Option<Decision> {
        if self.due(st, ctx.tick) {
            self.decide(st, targets, inputs, ctx)
        } else {
            st.current
        }
    }

    /// The score of one option for one target, without momentum (zero for an option index
    /// out of range).
    pub fn score<I: Inputs + ?Sized>(
        &self,
        st: &UtilityState,
        option: u16,
        target: Option<EntityId>,
        inputs: &mut I,
        ctx: &mut Context<'_>,
    ) -> Fixed {
        let Some(o) = self.options.get(usize::from(option)) else {
            return Fixed::ZERO;
        };
        let list = &self.considerations[o.first as usize..(o.first + o.count) as usize];
        if list.is_empty() {
            return o.weight;
        }
        if o.weight == Fixed::ZERO {
            return Fixed::ZERO;
        }
        let n = Fixed::from_int(i32::try_from(list.len()).unwrap_or(i32::MAX));
        let modification = Fixed::ONE - Fixed::ONE.checked_div(n).unwrap_or(Fixed::ONE);
        let mut acc = match self.config.aggregation {
            Aggregation::Product | Aggregation::CompensatedProduct | Aggregation::Minimum => {
                Fixed::ONE
            }
            Aggregation::Average => Fixed::ZERO,
        };
        for c in list {
            let raw = match c.input {
                Input::Key(slot) => ctx
                    .boards
                    .value(ctx.agent, slot)
                    .as_fixed()
                    .unwrap_or(Fixed::ZERO),
                Input::Game(id) => inputs.input(id, target, ctx),
                Input::Constant(v) => v,
                Input::SinceChosen => {
                    match st.last_chosen.get(usize::from(option)).copied().flatten() {
                        Some(t) => Fixed::from_int(
                            i32::try_from(ctx.tick.saturating_sub(t)).unwrap_or(i32::MAX),
                        ),
                        None => Fixed::MAX,
                    }
                }
            };
            let s = c.score(raw);
            match self.config.aggregation {
                Aggregation::Product => acc *= s,
                Aggregation::CompensatedProduct => {
                    let make_up = (Fixed::ONE - s) * modification;
                    acc *= s + make_up * s;
                }
                Aggregation::Average => acc += s,
                Aggregation::Minimum => acc = acc.min(s),
            }
            if acc == Fixed::ZERO && self.config.aggregation != Aggregation::Average {
                // A veto: nothing later can raise it.
                return Fixed::ZERO;
            }
        }
        if self.config.aggregation == Aggregation::Average {
            acc = acc.checked_div(n).unwrap_or(Fixed::ZERO);
        }
        acc * o.weight
    }

    /// Score every option (targeted ones once per entry of `targets`) and choose. Returns the
    /// decision in force afterwards; `None` when every candidate scored zero.
    pub fn decide<I: Inputs + ?Sized>(
        &self,
        st: &mut UtilityState,
        targets: &[EntityId],
        inputs: &mut I,
        ctx: &mut Context<'_>,
    ) -> Option<Decision> {
        if st.scores.len() != self.options.len() {
            *st = self.state_staggered(st.phase);
        }
        st.last_decided = Some(ctx.tick);
        let mut candidates = core::mem::take(&mut st.candidates);
        candidates.clear();
        let current = st.current;
        let bonus = Fixed::ONE + self.config.momentum;
        let mut current_raw: Option<Fixed> = None;
        for (i, o) in self.options.iter().enumerate() {
            let option = i as u16;
            let mut best = Fixed::ZERO;
            let mut push = |target: Option<EntityId>, raw: Fixed, best: &mut Fixed| {
                *best = (*best).max(raw);
                let is_current = current.is_some_and(|c| c.option == option && c.target == target);
                if is_current {
                    current_raw = Some(raw);
                }
                let score = if is_current { raw * bonus } else { raw };
                if score > Fixed::ZERO {
                    candidates.push(Candidate {
                        option,
                        target,
                        score,
                    });
                }
            };
            if o.targeted {
                for &t in targets {
                    let raw = self.score(st, option, Some(t), inputs, ctx);
                    push(Some(t), raw, &mut best);
                }
            } else {
                let raw = self.score(st, option, None, inputs, ctx);
                push(None, raw, &mut best);
            }
            st.scores[i] = best;
        }
        // Commitment: a fresh decision holds while it is not vetoed.
        let committed = current.filter(|_| {
            ctx.tick
                < st.since
                    .saturating_add(u64::from(self.config.min_commit_ticks))
                && current_raw.is_some_and(|r| r > Fixed::ZERO)
        });
        let chosen = if let Some(c) = committed {
            Some(Decision {
                score: current_raw.map_or(c.score, |r| r * bonus),
                ..c
            })
        } else {
            self.select(&mut candidates, current, ctx)
        };
        st.candidates = candidates;
        if let Some(c) = chosen {
            if current.is_none_or(|p| p.option != c.option || p.target != c.target) {
                st.since = ctx.tick;
            }
            st.last_chosen[usize::from(c.option)] = Some(ctx.tick);
        }
        st.current = chosen;
        chosen
    }

    fn select(
        &self,
        candidates: &mut [Candidate],
        current: Option<Decision>,
        ctx: &mut Context<'_>,
    ) -> Option<Decision> {
        if candidates.is_empty() {
            return None;
        }
        let is_current =
            |c: &Candidate| current.is_some_and(|d| d.option == c.option && d.target == c.target);
        // Best first; ties to the current decision, the lower option, the lower target.
        // The order is total (no two candidates share option and target), so an unstable sort
        // gives the same result as a stable one and needs no scratch.
        candidates.sort_unstable_by(|a, b| {
            b.score
                .cmp(&a.score)
                .then_with(|| is_current(b).cmp(&is_current(a)))
                .then_with(|| a.option.cmp(&b.option))
                .then_with(|| a.target.cmp(&b.target))
        });
        let best = candidates[0].score;
        let pick = match self.config.selection {
            Selection::Best => 0,
            Selection::WeightedTop { count, within } => {
                let floor = best * within;
                let n = candidates
                    .iter()
                    .take(usize::from(count))
                    .take_while(|c| c.score >= floor)
                    .count()
                    .max(1);
                weighted_pick(candidates[..n].iter().map(|c| c.score), ctx)
            }
            Selection::Softmax { temperature } => weighted_pick(
                candidates.iter().map(|c| {
                    let z = (c.score - best)
                        .checked_div(temperature)
                        .unwrap_or(Fixed::MIN);
                    // Keep a floor so a far-behind candidate is rare, not impossible by rounding.
                    z.exp().max(Fixed::EPSILON)
                }),
                ctx,
            ),
        };
        let c = candidates[pick];
        Some(Decision {
            option: c.option,
            target: c.target,
            score: c.score,
        })
    }

    /// One line per option: name, best score at the last decision, active when chosen.
    pub fn inspect(&self, st: &UtilityState, out: &mut DebugSnapshot) {
        for (i, o) in self.options.iter().enumerate() {
            let active = st.current.is_some_and(|c| usize::from(c.option) == i);
            out.push(
                0,
                DebugKind::Option,
                i as u64,
                active,
                None,
                st.score(i as u16),
                &o.name,
            );
            if active && let Some(t) = st.current.and_then(|c| c.target) {
                out.push(1, DebugKind::Option, t.0, true, None, Fixed::ZERO, "target");
            }
        }
    }
}

/// Index drawn with probability proportional to each (non-negative) weight; 0 when all are zero.
fn weighted_pick(weights: impl Iterator<Item = Fixed> + Clone, ctx: &mut Context<'_>) -> usize {
    let total: u64 = weights
        .clone()
        .map(|w| w.to_bits().max(0) as u64)
        .fold(0u64, u64::saturating_add);
    let Some(total) = NonZeroU64::new(total) else {
        return 0;
    };
    let mut r = ctx.rng.below_u64(total);
    let mut last = 0;
    for (i, w) in weights.enumerate() {
        let w = w.to_bits().max(0) as u64;
        if r < w {
            return i;
        }
        r -= w;
        last = i;
    }
    last
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default, clippy::many_single_char_names)]
mod tests {
    use renew_rng::{Rng, Seed, StreamId};

    use super::*;
    use crate::{BlackboardSchema, Blackboards, BoardId, Key, Scope};

    struct Game {
        values: Vec<(u32, Option<EntityId>, Fixed)>,
    }

    impl Inputs for Game {
        fn input(&mut self, id: InputId, target: Option<EntityId>, _: &mut Context<'_>) -> Fixed {
            self.values
                .iter()
                .find(|v| v.0 == id.0 && v.1 == target)
                .map_or(Fixed::ZERO, |v| v.2)
        }
    }

    fn f(milli: i32) -> Fixed {
        Fixed::from_milli(milli)
    }

    fn env() -> (Blackboards, BoardId, Key<Fixed>, Rng) {
        let mut schema = BlackboardSchema::new();
        let hp = schema.add::<Fixed>("hp", Scope::Agent).unwrap();
        let mut boards = Blackboards::new(schema);
        let a = boards.add_agent();
        (
            boards,
            a,
            hp,
            Rng::new(Seed::from_u64(3), StreamId::from_name("utility")),
        )
    }

    fn linear(input: Input) -> Consideration {
        Consideration::new(input, Fixed::ZERO, Fixed::ONE, Curve::linear())
    }

    #[test]
    fn compensation_lifts_many_factor_options() {
        let mut b = UtilitySetBuilder::new(UtilityConfig::default());
        let one = b.option("one", TaskId(0), Fixed::ONE, false);
        let three = b.option("three", TaskId(1), Fixed::ONE, false);
        b.consider(one, linear(Input::Constant(f(700))));
        for _ in 0..3 {
            b.consider(three, linear(Input::Constant(f(900))));
        }
        let set = b.build().unwrap();
        let (mut boards, a, _, mut rng) = env();
        let mut ctx = Context::new(&mut boards, a, &mut rng, 1);
        let st = set.state();
        let mut g = Game { values: vec![] };
        // Plain product would give 0.729 against 0.7; compensated: each 0.9 becomes 0.96.
        let s = set.score(&st, three, None, &mut g, &mut ctx);
        assert!((s - f(885)).abs() < f(3), "{s:?}");
        assert_eq!(set.score(&st, one, None, &mut g, &mut ctx), f(700));
    }

    #[test]
    fn zero_vetoes_and_keys_feed_considerations() {
        let (mut boards, a, hp, mut rng) = env();
        let mut b = UtilitySetBuilder::new(UtilityConfig::default());
        let heal = b.option("heal", TaskId(0), Fixed::ONE, false);
        // Low health -> high score: map hp 100..0 onto 0..1.
        b.consider(
            heal,
            Consideration::new(
                Input::Key(hp.slot()),
                Fixed::from_int(100),
                Fixed::ZERO,
                Curve::quadratic(),
            ),
        );
        b.consider(heal, linear(Input::Constant(Fixed::ZERO)));
        let idle = b.option("idle", TaskId(1), f(100), false);
        let set = b.build().unwrap();
        boards.set(a, hp, Fixed::from_int(20));
        let mut st = set.state();
        let mut g = Game { values: vec![] };
        let mut ctx = Context::new(&mut boards, a, &mut rng, 1);
        let d = set.decide(&mut st, &[], &mut g, &mut ctx).unwrap();
        assert_eq!(d.option, idle, "the second factor vetoes healing");
        assert_eq!(st.score(heal), Fixed::ZERO);
    }

    #[test]
    fn ties_go_to_current_then_lower_index_then_lower_target() {
        let mut cfg = UtilityConfig::default();
        cfg.momentum = Fixed::ZERO;
        let mut b = UtilitySetBuilder::new(cfg);
        let attack = b.option("attack", TaskId(0), Fixed::ONE, true);
        b.consider(attack, linear(Input::Game(InputId(0))));
        let set = b.build().unwrap();
        let (mut boards, a, _, mut rng) = env();
        let mut st = set.state();
        let mut g = Game {
            values: vec![
                (0, Some(EntityId(9)), f(500)),
                (0, Some(EntityId(4)), f(500)),
            ],
        };
        let targets = [EntityId(9), EntityId(4)];
        let mut ctx = Context::new(&mut boards, a, &mut rng, 1);
        let d = set.decide(&mut st, &targets, &mut g, &mut ctx).unwrap();
        assert_eq!(d.target, Some(EntityId(4)), "lower target id wins a tie");
        // Now the current decision wins the tie even against a lower id.
        st.current = Some(Decision {
            option: attack,
            target: Some(EntityId(9)),
            score: f(500),
        });
        let d = set.decide(&mut st, &targets, &mut g, &mut ctx).unwrap();
        assert_eq!(d.target, Some(EntityId(9)));

        // Two untargeted options with equal scores: the lower index.
        let mut b = UtilitySetBuilder::new(cfg);
        let x = b.option("x", TaskId(0), f(500), false);
        let _y = b.option("y", TaskId(1), f(500), false);
        let set = b.build().unwrap();
        let mut st = set.state();
        assert_eq!(
            set.decide(&mut st, &[], &mut g, &mut ctx).unwrap().option,
            x
        );
    }

    #[test]
    fn momentum_and_commitment_stop_flip_flopping() {
        let mut cfg = UtilityConfig::default();
        cfg.momentum = f(200);
        let mut b = UtilitySetBuilder::new(cfg);
        let a_opt = b.option("a", TaskId(0), Fixed::ONE, false);
        let b_opt = b.option("b", TaskId(1), Fixed::ONE, false);
        b.consider(a_opt, linear(Input::Game(InputId(0))));
        b.consider(b_opt, linear(Input::Game(InputId(1))));
        let set = b.build().unwrap();
        let (mut boards, agent, _, mut rng) = env();
        let mut st = set.state();
        let mut g = Game {
            values: vec![(0, None, f(500)), (1, None, f(450))],
        };
        let mut ctx = Context::new(&mut boards, agent, &mut rng, 1);
        assert_eq!(
            set.decide(&mut st, &[], &mut g, &mut ctx).unwrap().option,
            a_opt
        );
        // b edges ahead, but not by the 20 % momentum.
        g.values[1].2 = f(580);
        assert_eq!(
            set.decide(&mut st, &[], &mut g, &mut ctx).unwrap().option,
            a_opt
        );
        g.values[1].2 = f(620);
        let d = set.decide(&mut st, &[], &mut g, &mut ctx).unwrap();
        assert_eq!(d.option, b_opt);
        assert_eq!(st.since(), 1);

        // Commitment: no switch for 5 ticks unless vetoed.
        cfg.momentum = Fixed::ZERO;
        cfg.min_commit_ticks = 5;
        let mut bb = UtilitySetBuilder::new(cfg);
        let a_opt = bb.option("a", TaskId(0), Fixed::ONE, false);
        let b_opt = bb.option("b", TaskId(1), Fixed::ONE, false);
        bb.consider(a_opt, linear(Input::Game(InputId(0))));
        bb.consider(b_opt, linear(Input::Game(InputId(1))));
        let set = bb.build().unwrap();
        let mut st = set.state();
        g.values = vec![(0, None, f(500)), (1, None, f(100))];
        let mut ctx = Context::new(&mut boards, agent, &mut rng, 10);
        set.decide(&mut st, &[], &mut g, &mut ctx);
        g.values[1].2 = f(900);
        ctx.tick = 14;
        assert_eq!(
            set.decide(&mut st, &[], &mut g, &mut ctx).unwrap().option,
            a_opt
        );
        ctx.tick = 15;
        assert_eq!(
            set.decide(&mut st, &[], &mut g, &mut ctx).unwrap().option,
            b_opt
        );
        // A veto breaks commitment at once.
        g.values[1].2 = Fixed::ZERO;
        ctx.tick = 16;
        assert_eq!(
            set.decide(&mut st, &[], &mut g, &mut ctx).unwrap().option,
            a_opt
        );
    }

    #[test]
    fn weighted_top_only_picks_close_candidates() {
        let mut cfg = UtilityConfig::default();
        cfg.momentum = Fixed::ZERO;
        cfg.selection = Selection::WeightedTop {
            count: 2,
            within: f(800),
        };
        let mut b = UtilitySetBuilder::new(cfg);
        let opts: Vec<u16> = [1000, 900, 850, 300]
            .iter()
            .enumerate()
            .map(|(i, &w)| b.option("o", TaskId(i as u32), f(w), false))
            .collect();
        let set = b.build().unwrap();
        let (mut boards, agent, _, mut rng) = env();
        let mut g = Game { values: vec![] };
        let mut seen = [0u32; 4];
        for t in 0..2000 {
            let mut st = set.state();
            let mut ctx = Context::new(&mut boards, agent, &mut rng, t);
            seen[usize::from(set.decide(&mut st, &[], &mut g, &mut ctx).unwrap().option)] += 1;
        }
        assert_eq!(seen[usize::from(opts[2])], 0, "only the top two");
        assert_eq!(seen[usize::from(opts[3])], 0);
        // 1000 : 900 split.
        assert!((950..1150).contains(&seen[0]), "{seen:?}");
    }

    #[test]
    fn softmax_temperature_controls_spread() {
        let pick_counts = |temperature: Fixed| {
            let mut cfg = UtilityConfig::default();
            cfg.momentum = Fixed::ZERO;
            cfg.selection = Selection::Softmax { temperature };
            let mut b = UtilitySetBuilder::new(cfg);
            b.option("hi", TaskId(0), f(900), false);
            b.option("lo", TaskId(1), f(600), false);
            let set = b.build().unwrap();
            let (mut boards, agent, _, mut rng) = env();
            let mut g = Game { values: vec![] };
            let mut lo = 0;
            for t in 0..1000 {
                let mut st = set.state();
                let mut ctx = Context::new(&mut boards, agent, &mut rng, t);
                lo += u32::from(set.decide(&mut st, &[], &mut g, &mut ctx).unwrap().option);
            }
            lo
        };
        let cold = pick_counts(f(30));
        let warm = pick_counts(f(1000));
        assert!(cold < 5, "{cold}");
        // e^-0.3 / (1 + e^-0.3) = 0.426
        assert!((376..476).contains(&warm), "{warm}");
    }

    #[test]
    fn since_chosen_and_interval() {
        let mut cfg = UtilityConfig::default();
        cfg.interval = 4;
        cfg.momentum = Fixed::ZERO;
        let mut b = UtilitySetBuilder::new(cfg);
        let emote = b.option("emote", TaskId(0), Fixed::ONE, false);
        // Rises from 0 to 1 over 10 ticks since last chosen.
        b.consider(
            emote,
            Consideration::new(
                Input::SinceChosen,
                Fixed::ZERO,
                Fixed::from_int(10),
                Curve::linear(),
            ),
        );
        let idle = b.option("idle", TaskId(1), f(500), false);
        let set = b.build().unwrap();
        let (mut boards, agent, _, mut rng) = env();
        let mut g = Game { values: vec![] };
        let mut st = set.state_staggered(1);
        let mut decisions = Vec::new();
        for t in 0..16u64 {
            let mut ctx = Context::new(&mut boards, agent, &mut rng, t);
            let due = set.due(&st, t);
            let d = set.update(&mut st, &[], &mut g, &mut ctx).unwrap();
            if due {
                decisions.push((t, d.option));
            }
        }
        // Decides at 0, then at ticks where (t + 1) % 4 == 0.
        assert_eq!(
            decisions,
            vec![(0, emote), (3, idle), (7, emote), (11, idle), (15, emote)]
        );
    }

    /// Review m3: a raw value far beyond the range saturates to the range's end instead of
    /// wrapping to the other end when the quotient overflows.
    #[test]
    fn raw_values_beyond_the_range_saturate() {
        let c = Consideration::new(
            Input::Constant(Fixed::ZERO),
            Fixed::ZERO,
            f(250),
            Curve::linear(),
        );
        assert_eq!(c.score(Fixed::MAX), Fixed::ONE);
        assert_eq!(c.score(Fixed::from_int(1000)), Fixed::ONE);
        assert_eq!(c.score(Fixed::MIN), Fixed::ZERO);
        let inverted = Consideration::new(
            Input::Constant(Fixed::ZERO),
            f(250),
            Fixed::ZERO,
            Curve::linear(),
        );
        assert_eq!(inverted.score(Fixed::MAX), Fixed::ZERO);
        assert_eq!(inverted.score(Fixed::MIN), Fixed::ONE);
        assert_eq!(inverted.score(f(125)), f(500));
    }

    /// Review m4: `Input::SinceChosen` counts from the last decision that chose the option, so
    /// an option held by commitment does not keep raising its own "since chosen" value and
    /// lock itself in.
    #[test]
    fn since_chosen_counts_from_the_last_decision_that_held_it() {
        let mut cfg = UtilityConfig::default();
        cfg.momentum = Fixed::ZERO;
        cfg.min_commit_ticks = 5;
        let mut b = UtilitySetBuilder::new(cfg);
        let a = b.option("a", TaskId(0), Fixed::ONE, false);
        b.consider(
            a,
            Consideration::new(
                Input::SinceChosen,
                Fixed::ZERO,
                Fixed::from_int(10),
                Curve::linear(),
            ),
        );
        let other = b.option("other", TaskId(1), f(500), false);
        let set = b.build().unwrap();
        let (mut boards, agent, _, mut rng) = env();
        let mut st = set.state();
        let mut g = Game { values: vec![] };
        let mut chosen = Vec::new();
        for t in 0..12u64 {
            let mut ctx = Context::new(&mut boards, agent, &mut rng, t);
            chosen.push(set.decide(&mut st, &[], &mut g, &mut ctx).unwrap().option);
        }
        // Held by commitment for ticks 0..=4; at 5 it was last chosen one tick ago (0.1), so the
        // other option (0.5) wins and holds to tick 9; at 10, six ticks after `a` was last
        // chosen, `a` (0.6) wins again.
        assert_eq!(
            chosen,
            vec![a, a, a, a, a, other, other, other, other, other, a, a]
        );
    }

    #[test]
    fn aggregation_is_observable_and_a_different_set_replaces_old_state() {
        let (mut boards, a, _, mut rng) = env();
        let mut ctx = Context::new(&mut boards, a, &mut rng, 0);
        let mut game = Game { values: vec![] };
        assert_eq!(
            weighted_pick([Fixed::ZERO, Fixed::ZERO].into_iter(), &mut ctx),
            0
        );
        for (aggregation, expected) in [
            (Aggregation::Product, f(125)),
            (Aggregation::Minimum, f(250)),
            (Aggregation::Average, f(375)),
        ] {
            let mut b = UtilitySetBuilder::new(UtilityConfig {
                aggregation,
                ..Default::default()
            });
            let mut st = b.build().unwrap().state();
            let seek = b.option("seek", TaskId(1), Fixed::ONE, true);
            let off = b.option("off", TaskId(2), Fixed::ZERO, false);
            b.consider(seek, linear(Input::Constant(Fixed::HALF)));
            b.consider(seek, linear(Input::Constant(f(250))));
            b.consider(off, linear(Input::Constant(Fixed::ONE)));
            let set = b.build().unwrap();
            assert_eq!(set.config().aggregation, aggregation);
            assert_eq!(set.options().len(), 2);
            assert_eq!(set.considerations(seek).len(), 2);
            assert_eq!(set.score(&st, 99, None, &mut game, &mut ctx), Fixed::ZERO);
            assert_eq!(set.score(&st, off, None, &mut game, &mut ctx), Fixed::ZERO);
            let choice = set
                .decide(&mut st, &[EntityId(5)], &mut game, &mut ctx)
                .unwrap();
            assert_eq!(st.current(), Some(choice));
            assert_eq!(st.score(seek), expected);
            let mut out = DebugSnapshot::new();
            set.inspect(&st, &mut out);
            assert_eq!(out.len(), 3);
            assert_eq!(out.lines()[1].id, 5);
            st.clear();
            assert!(st.current().is_none());
        }
    }

    #[test]
    fn utility_builder_rejects_bad_options_and_inputs() {
        let setup = || UtilitySetBuilder::new(UtilityConfig::default());
        let input = Input::Constant(Fixed::ZERO);
        let mut b = setup();
        b.option("negative", TaskId(1), -Fixed::ONE, false);
        assert_eq!(b.build().unwrap_err(), AiError::InvalidParameter);
        let mut b = setup();
        b.consider(0, linear(input));
        assert_eq!(b.build().unwrap_err(), AiError::InvalidHandle);
        let mut b = setup();
        let key = b.option("flat", TaskId(1), Fixed::ONE, false);
        let flat = Consideration::new(input, Fixed::ONE, Fixed::ONE, Curve::linear());
        assert_eq!(flat.score(Fixed::ONE), Fixed::ZERO);
        b.consider(key, flat);
        assert_eq!(b.build().unwrap_err(), AiError::InvalidParameter);
        let mut b = setup();
        let key = b.option("bell", TaskId(1), Fixed::ONE, false);
        b.consider(
            key,
            Consideration::new(
                input,
                Fixed::ZERO,
                Fixed::ONE,
                Curve::Bell {
                    mean: Fixed::ZERO,
                    width: Fixed::ZERO,
                },
            ),
        );
        assert_eq!(b.build().unwrap_err(), AiError::InvalidCurve);
        let b = UtilitySetBuilder::new(UtilityConfig {
            momentum: -Fixed::ONE,
            ..Default::default()
        });
        assert_eq!(b.build().unwrap_err(), AiError::InvalidParameter);
        let mut b = setup();
        for _ in 0..u16::MAX {
            b.option("", TaskId(1), Fixed::ONE, false);
        }
        assert_eq!(b.option("excess", TaskId(1), Fixed::ONE, false), u16::MAX);
        assert_eq!(b.build().unwrap_err(), AiError::TooLarge);
    }
}
