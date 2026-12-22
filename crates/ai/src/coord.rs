//! Group coordination: attack tokens that cap how many agents engage one target at once, and
//! positional slots that spread attackers around it.
//!
//! # Tokens
//!
//! A [`TokenPool`] holds one target's tokens. Agents that want to attack call
//! [`TokenPool::request`] every tick they want a token; [`TokenPool::update`] then settles all
//! requests at once, so the outcome does not depend on the order agents asked in. Requests are
//! cleared by each update: an agent that stops asking stops competing. A holder keeps its token
//! until it releases it, its lease runs out ([`TokenConfig::max_hold`]), a stronger request takes
//! it ([`TokenConfig::steal`]), or it is removed. An agent that released or lost a token waits
//! [`TokenConfig::cooldown`] ticks before it can hold one again. [`Tokens`] keeps one pool per
//! target.
//!
//! # Slots
//!
//! A [`SlotRing`] places evenly spaced positions on a circle around a target; each agent claims
//! the free one nearest to it and keeps it until it lets go.

use core::cmp::Reverse;

use renew_fixed::{Angle, Digest, Fixed, Vec2};

use crate::{AiError, DebugKind, DebugSnapshot, EntityId};

/// How one target's attack tokens are shared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenConfig {
    /// Tokens available: how many agents may engage at once.
    pub capacity: u8,
    /// Ticks a holder keeps its token before a stronger request may take it.
    pub min_hold: u32,
    /// Lease length in ticks: a holder loses its token this many ticks after it got it. Zero: no
    /// limit.
    pub max_hold: u32,
    /// Ticks after releasing or losing a token before the agent may hold one again.
    pub cooldown: u32,
    /// Whether a request with a higher priority than the weakest holder (among those that have
    /// held for at least `min_hold`) takes that holder's token.
    pub steal: bool,
    /// A holder that has not asked for its token ([`TokenPool::request`]) for this many ticks
    /// loses it at the next update and cools down: holders that want to keep a token ask every
    /// tick, and one that dies without [`TokenPool::remove`] stops blocking the others. Zero:
    /// holders never need to ask again.
    pub idle_release: u32,
}

impl Default for TokenConfig {
    /// Two tokens, held at least 1 s and at most 5 s, a 1 s cooldown, stealing on, holders that
    /// have not asked for 1 s let go (30 Hz tick).
    fn default() -> Self {
        TokenConfig {
            capacity: 2,
            min_hold: 30,
            max_hold: 150,
            cooldown: 30,
            steal: true,
            idle_release: 30,
        }
    }
}

/// An agent holding a token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenHolder {
    /// The agent.
    pub agent: EntityId,
    /// Its priority, refreshed whenever it requests again while holding.
    pub priority: Fixed,
    /// The tick it got the token.
    pub since: u64,
    /// The tick it last asked for the token (or got it).
    pub last_request: u64,
}

/// A request waiting for the next update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Request {
    agent: EntityId,
    priority: Fixed,
    /// The tick of the first request since the previous update.
    tick: u64,
}

impl Request {
    /// Grant order: higher priority, then the earlier request, then the lower id.
    fn order(&self) -> (Reverse<Fixed>, u64, EntityId) {
        (Reverse(self.priority), self.tick, self.agent)
    }
}

/// An agent that may not hold a token before `until`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cooldown {
    agent: EntityId,
    until: u64,
}

/// One target's attack tokens.
#[derive(Clone, Debug)]
pub struct TokenPool {
    config: TokenConfig,
    /// Sorted by agent.
    holders: Vec<TokenHolder>,
    /// Sorted by agent.
    pending: Vec<Request>,
    /// Sorted by agent.
    cooldowns: Vec<Cooldown>,
    /// Scratch: pending requests in grant order. Not state.
    order: Vec<Request>,
}

impl TokenPool {
    /// An empty pool. Storage for the holders is reserved now; request and cooldown lists grow
    /// to the number of agents competing and are then reused.
    #[must_use]
    pub fn new(config: TokenConfig) -> Self {
        let competing = usize::from(config.capacity).max(1) * 4;
        TokenPool {
            config,
            holders: Vec::with_capacity(usize::from(config.capacity)),
            pending: Vec::with_capacity(competing),
            cooldowns: Vec::with_capacity(competing),
            order: Vec::with_capacity(competing),
        }
    }

    /// The pool's rules.
    #[must_use]
    pub fn config(&self) -> TokenConfig {
        self.config
    }

    /// Change the rules. Holders over a lowered capacity lose their tokens at the next update,
    /// weakest first (lowest priority, then the most recent holder, then the higher id).
    pub fn set_config(&mut self, config: TokenConfig) {
        self.config = config;
        let wanted = usize::from(config.capacity);
        if wanted > self.holders.capacity() {
            self.holders.reserve(wanted - self.holders.len());
        }
    }

    /// Ask for a token on behalf of `agent` at `tick`; settled by the next [`TokenPool::update`].
    /// Asking again before then replaces the priority and keeps the first request's tick. A
    /// holder's request only refreshes its priority.
    pub fn request(&mut self, agent: EntityId, priority: Fixed, tick: u64) {
        if let Ok(i) = self.holder(agent) {
            self.holders[i].priority = priority;
            self.holders[i].last_request = self.holders[i].last_request.max(tick);
            return;
        }
        match self.pending.binary_search_by_key(&agent, |r| r.agent) {
            Ok(i) => self.pending[i].priority = priority,
            Err(i) => self.pending.insert(
                i,
                Request {
                    agent,
                    priority,
                    tick,
                },
            ),
        }
    }

    /// Settle the tokens at `tick`, then clear every request.
    ///
    /// In order: holders past their lease lose their tokens (and cool down); holders over the
    /// capacity lose theirs, weakest first; cooldowns that have run out end; free tokens go to
    /// requests from agents not cooling down, by higher priority, then earlier request, then
    /// lower id; then, with stealing on, each remaining request in that order takes the token of
    /// the weakest holder that has held for at least `min_hold` (lowest priority, then the longest
    /// held, then the higher id) if its priority is strictly higher.
    pub fn update(&mut self, tick: u64) {
        let cfg = self.config;
        if cfg.max_hold > 0 {
            let lease = u64::from(cfg.max_hold);
            let cooldowns = &mut self.cooldowns;
            self.holders.retain(|h| {
                let expired = tick.saturating_sub(h.since) >= lease;
                if expired {
                    start_cooldown(cooldowns, h.agent, tick, cfg.cooldown);
                }
                !expired
            });
        }
        if cfg.idle_release > 0 {
            let idle = u64::from(cfg.idle_release);
            let cooldowns = &mut self.cooldowns;
            self.holders.retain(|h| {
                let gone = tick.saturating_sub(h.last_request) >= idle;
                if gone {
                    start_cooldown(cooldowns, h.agent, tick, cfg.cooldown);
                }
                !gone
            });
        }
        while self.holders.len() > usize::from(cfg.capacity) {
            let Some(i) = self.weakest(tick, false) else {
                break;
            };
            let h = self.holders.remove(i);
            start_cooldown(&mut self.cooldowns, h.agent, tick, cfg.cooldown);
        }
        self.cooldowns.retain(|c| c.until > tick);

        self.order.clear();
        for r in &self.pending {
            let cooling = self
                .cooldowns
                .binary_search_by_key(&r.agent, |c| c.agent)
                .is_ok();
            if !cooling {
                self.order.push(*r);
            }
        }
        self.pending.clear();
        self.order.sort_unstable_by_key(Request::order);

        let mut next = 0;
        while self.holders.len() < usize::from(cfg.capacity) && next < self.order.len() {
            let r = self.order[next];
            self.grant(r, tick);
            next += 1;
        }
        if cfg.steal {
            while next < self.order.len() {
                let r = self.order[next];
                let Some(i) = self.weakest(tick, true) else {
                    break;
                };
                if r.priority <= self.holders[i].priority {
                    break;
                }
                let robbed = self.holders.remove(i);
                start_cooldown(&mut self.cooldowns, robbed.agent, tick, cfg.cooldown);
                self.grant(r, tick);
                next += 1;
            }
        }
        self.order.clear();
    }

    /// Whether `agent` holds a token.
    #[must_use]
    pub fn holds(&self, agent: EntityId) -> bool {
        self.holder(agent).is_ok()
    }

    /// The holders, sorted by agent id.
    #[must_use]
    pub fn holders(&self) -> &[TokenHolder] {
        &self.holders
    }

    /// Tokens nobody holds.
    #[must_use]
    pub fn free(&self) -> u8 {
        let held = u8::try_from(self.holders.len()).unwrap_or(u8::MAX);
        self.config.capacity.saturating_sub(held)
    }

    /// Whether `agent` is waiting out a cooldown at `tick`.
    #[must_use]
    pub fn cooling(&self, agent: EntityId, tick: u64) -> bool {
        self.cooldowns
            .binary_search_by_key(&agent, |c| c.agent)
            .is_ok_and(|i| self.cooldowns[i].until > tick)
    }

    /// `agent` gives its token back at `tick` and cools down; any pending request of its is
    /// dropped. Returns whether it held one.
    pub fn release(&mut self, agent: EntityId, tick: u64) -> bool {
        if let Ok(i) = self.pending.binary_search_by_key(&agent, |r| r.agent) {
            self.pending.remove(i);
        }
        match self.holder(agent) {
            Ok(i) => {
                self.holders.remove(i);
                start_cooldown(&mut self.cooldowns, agent, tick, self.config.cooldown);
                true
            }
            Err(_) => false,
        }
    }

    /// Forget `agent` entirely (it died or left): its token, request and cooldown. Returns
    /// whether it held a token.
    pub fn remove(&mut self, agent: EntityId) -> bool {
        if let Ok(i) = self.pending.binary_search_by_key(&agent, |r| r.agent) {
            self.pending.remove(i);
        }
        if let Ok(i) = self.cooldowns.binary_search_by_key(&agent, |c| c.agent) {
            self.cooldowns.remove(i);
        }
        match self.holder(agent) {
            Ok(i) => {
                self.holders.remove(i);
                true
            }
            Err(_) => false,
        }
    }

    /// [`DebugKind::Token`] lines, one per holder (active, priority as the value), pending
    /// request (priority) and cooldown, each group in agent order.
    pub fn inspect(&self, out: &mut DebugSnapshot) {
        self.write_lines(0, out);
    }

    /// FNV-1a over the rules, holders, pending requests and cooldowns, each in agent order.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        self.write(&mut d);
        d.finish()
    }

    fn write(&self, d: &mut Digest) {
        let c = self.config;
        d.write_u8(c.capacity);
        d.write_u32(c.min_hold);
        d.write_u32(c.max_hold);
        d.write_u32(c.cooldown);
        d.write_bool(c.steal);
        d.write_u32(c.idle_release);
        d.write_len(self.holders.len());
        for h in &self.holders {
            d.write_u64(h.agent.0);
            d.write_fixed(h.priority);
            d.write_u64(h.since);
            d.write_u64(h.last_request);
        }
        d.write_len(self.pending.len());
        for r in &self.pending {
            d.write_u64(r.agent.0);
            d.write_fixed(r.priority);
            d.write_u64(r.tick);
        }
        d.write_len(self.cooldowns.len());
        for c in &self.cooldowns {
            d.write_u64(c.agent.0);
            d.write_u64(c.until);
        }
    }

    fn write_lines(&self, depth: u16, out: &mut DebugSnapshot) {
        for h in &self.holders {
            out.push(
                depth,
                DebugKind::Token,
                h.agent.0,
                true,
                None,
                h.priority,
                "holder",
            );
        }
        for r in &self.pending {
            out.push(
                depth,
                DebugKind::Token,
                r.agent.0,
                false,
                None,
                r.priority,
                "pending",
            );
        }
        for c in &self.cooldowns {
            out.push(
                depth,
                DebugKind::Token,
                c.agent.0,
                false,
                None,
                Fixed::ZERO,
                "cooldown",
            );
        }
    }

    fn holder(&self, agent: EntityId) -> Result<usize, usize> {
        self.holders.binary_search_by_key(&agent, |h| h.agent)
    }

    fn grant(&mut self, r: Request, tick: u64) {
        if let Err(i) = self.holder(r.agent) {
            self.holders.insert(
                i,
                TokenHolder {
                    agent: r.agent,
                    priority: r.priority,
                    since: tick,
                    last_request: tick,
                },
            );
        }
    }

    /// The holder to give up a token: lowest priority, then (for stealing) the longest held or
    /// (for a shrunk capacity) the most recent, then the higher id. With `robbable`, only holders
    /// past `min_hold` count.
    fn weakest(&self, tick: u64, robbable: bool) -> Option<usize> {
        let min_hold = u64::from(self.config.min_hold);
        self.holders
            .iter()
            .enumerate()
            .filter(|(_, h)| !robbable || tick.saturating_sub(h.since) >= min_hold)
            .min_by_key(|(_, h)| {
                let since = if robbable {
                    h.since
                } else {
                    u64::MAX - h.since
                };
                (h.priority, since, Reverse(h.agent))
            })
            .map(|(i, _)| i)
    }
}

/// Put `agent` on cooldown until `tick + ticks` (nothing for zero ticks).
fn start_cooldown(list: &mut Vec<Cooldown>, agent: EntityId, tick: u64, ticks: u32) {
    if ticks == 0 {
        return;
    }
    let until = tick.saturating_add(u64::from(ticks));
    match list.binary_search_by_key(&agent, |c| c.agent) {
        Ok(i) => list[i].until = list[i].until.max(until),
        Err(i) => list.insert(i, Cooldown { agent, until }),
    }
}

/// Token pools for many targets, sorted by target id.
#[derive(Clone, Debug, Default)]
pub struct Tokens {
    pools: Vec<(EntityId, TokenPool)>,
}

impl Tokens {
    /// No pools.
    #[must_use]
    pub fn new() -> Self {
        Tokens::default()
    }

    /// The pool for `target`.
    #[must_use]
    pub fn pool(&self, target: EntityId) -> Option<&TokenPool> {
        self.find(target).ok().map(|i| &self.pools[i].1)
    }

    /// The pool for `target`, to change.
    pub fn pool_mut(&mut self, target: EntityId) -> Option<&mut TokenPool> {
        self.find(target).ok().map(|i| &mut self.pools[i].1)
    }

    /// The pool for `target`, made with `config` if there is none (an existing pool keeps its
    /// own rules).
    pub fn pool_mut_or_insert(&mut self, target: EntityId, config: TokenConfig) -> &mut TokenPool {
        let i = match self.find(target) {
            Ok(i) => i,
            Err(i) => {
                self.pools.insert(i, (target, TokenPool::new(config)));
                i
            }
        };
        &mut self.pools[i].1
    }

    /// The targets with a pool, in id order.
    pub fn targets(&self) -> impl Iterator<Item = EntityId> + '_ {
        self.pools.iter().map(|(t, _)| *t)
    }

    /// Ask for one of `target`'s tokens (see [`TokenPool::request`]).
    ///
    /// # Errors
    ///
    /// [`AiError::InvalidHandle`] when `target` has no pool.
    pub fn request(
        &mut self,
        target: EntityId,
        agent: EntityId,
        priority: Fixed,
        tick: u64,
    ) -> Result<(), AiError> {
        let pool = self.pool_mut(target).ok_or(AiError::InvalidHandle)?;
        pool.request(agent, priority, tick);
        Ok(())
    }

    /// Settle every pool at `tick`, in target id order.
    pub fn update(&mut self, tick: u64) {
        for (_, pool) in &mut self.pools {
            pool.update(tick);
        }
    }

    /// Whether `agent` holds one of `target`'s tokens.
    #[must_use]
    pub fn holds(&self, target: EntityId, agent: EntityId) -> bool {
        self.pool(target).is_some_and(|p| p.holds(agent))
    }

    /// `agent` gives back its token for `target` (see [`TokenPool::release`]).
    pub fn release(&mut self, target: EntityId, agent: EntityId, tick: u64) -> bool {
        self.pool_mut(target)
            .is_some_and(|p| p.release(agent, tick))
    }

    /// `agent` gives back every token it holds, cooling down in each pool. Returns how many it
    /// held.
    pub fn release_all(&mut self, agent: EntityId, tick: u64) -> usize {
        let mut released = 0;
        for (_, pool) in &mut self.pools {
            if pool.release(agent, tick) {
                released += 1;
            }
        }
        released
    }

    /// Forget `agent` in every pool (see [`TokenPool::remove`]).
    pub fn remove_agent(&mut self, agent: EntityId) {
        for (_, pool) in &mut self.pools {
            pool.remove(agent);
        }
    }

    /// Drop `target`'s pool (it died or left). Returns whether it had one.
    pub fn remove_target(&mut self, target: EntityId) -> bool {
        match self.find(target) {
            Ok(i) => {
                self.pools.remove(i);
                true
            }
            Err(_) => false,
        }
    }

    /// Per target, a [`DebugKind::Token`] line (active when anyone holds a token, free tokens as
    /// the value) followed by its pool's lines one level deeper.
    pub fn inspect(&self, out: &mut DebugSnapshot) {
        for (target, pool) in &self.pools {
            let free = Fixed::from_int(i32::from(pool.free()));
            out.push(
                0,
                DebugKind::Token,
                target.0,
                !pool.holders.is_empty(),
                None,
                free,
                "target",
            );
            pool.write_lines(1, out);
        }
    }

    /// FNV-1a over every pool in target id order.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_len(self.pools.len());
        for (target, pool) in &self.pools {
            d.write_u64(target.0);
            pool.write(&mut d);
        }
        d.finish()
    }

    fn find(&self, target: EntityId) -> Result<usize, usize> {
        self.pools.binary_search_by_key(&target, |(t, _)| *t)
    }
}

/// Evenly spaced positions on a circle around a target, each held by at most one agent.
///
/// Positions are on the ground plane ([`Vec2`]; use `Vec3::xz` and `Vec2::to_xz` to convert).
/// Slot `i` sits at `start + i / count` of a turn, counter-clockwise from +x.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlotRing {
    radius: Fixed,
    start: Angle,
    owners: Vec<Option<EntityId>>,
    /// The tick each slot's owner last claimed it.
    claimed: Vec<u64>,
    /// Ticks without a claim after which a slot is freed (0 = never).
    idle_release: u32,
}

impl SlotRing {
    /// A ring of `count` free slots at `radius` metres, the first at `start`.
    ///
    /// # Errors
    ///
    /// [`AiError::InvalidParameter`] for zero slots or a negative radius.
    pub fn new(count: u8, radius: Fixed, start: Angle) -> Result<Self, AiError> {
        if count == 0 || radius < Fixed::ZERO {
            return Err(AiError::InvalidParameter);
        }
        Ok(SlotRing {
            radius,
            start,
            owners: vec![None; usize::from(count)],
            claimed: vec![0; usize::from(count)],
            idle_release: 0,
        })
    }

    /// Free a slot whose owner has not claimed it for `ticks` ticks (0, the default: never), so
    /// an agent that dies without [`SlotRing::release`] does not keep its slot. Owners that
    /// want to keep a slot claim it every tick.
    pub fn set_idle_release(&mut self, ticks: u32) {
        self.idle_release = ticks;
    }

    /// Free every slot whose owner has not claimed it for the idle limit as of `tick`; returns
    /// how many were freed. [`SlotRing::claim`] does this first.
    pub fn expire(&mut self, tick: u64) -> usize {
        if self.idle_release == 0 {
            return 0;
        }
        let idle = u64::from(self.idle_release);
        let mut freed = 0;
        for (owner, &at) in self.owners.iter_mut().zip(&self.claimed) {
            if owner.is_some() && tick.saturating_sub(at) >= idle {
                *owner = None;
                freed += 1;
            }
        }
        freed
    }

    /// The number of slots.
    #[must_use]
    pub fn count(&self) -> u8 {
        u8::try_from(self.owners.len()).unwrap_or(u8::MAX)
    }

    /// The ring's radius in metres.
    #[must_use]
    pub fn radius(&self) -> Fixed {
        self.radius
    }

    /// Where `slot` is when the target stands at `centre`; `None` past the last slot.
    #[must_use]
    pub fn position(&self, slot: u8, centre: Vec2) -> Option<Vec2> {
        if usize::from(slot) >= self.owners.len() {
            return None;
        }
        let turn = Angle::from_turn_ratio(i32::from(slot), i32::from(self.count()));
        Some(centre + Vec2::from_angle(self.start + turn) * self.radius)
    }

    /// A slot for `agent`, standing at `from`, around a target at `centre`, at `tick`: the
    /// slot it already holds, otherwise the free slot nearest to it (ties to the lower slot).
    /// `None` when every slot is taken. Slots idle past the limit are freed first
    /// ([`SlotRing::expire`]); the claimed slot is stamped with `tick`.
    pub fn claim(&mut self, agent: EntityId, from: Vec2, centre: Vec2, tick: u64) -> Option<u8> {
        self.expire(tick);
        if let Some(slot) = self.slot_of(agent) {
            self.claimed[usize::from(slot)] = tick;
            return Some(slot);
        }
        let mut best: Option<(renew_fixed::Wide, u8)> = None;
        for slot in 0..self.count() {
            if self.owners[usize::from(slot)].is_some() {
                continue;
            }
            let at = self.position(slot, centre)?;
            let dist = (at - from).length_squared_wide();
            if best.is_none_or(|(d, _)| dist < d) {
                best = Some((dist, slot));
            }
        }
        let (_, slot) = best?;
        self.owners[usize::from(slot)] = Some(agent);
        self.claimed[usize::from(slot)] = tick;
        Some(slot)
    }

    /// Free the slot `agent` holds; returns it.
    pub fn release(&mut self, agent: EntityId) -> Option<u8> {
        let slot = self.slot_of(agent)?;
        self.owners[usize::from(slot)] = None;
        Some(slot)
    }

    /// Who holds `slot`.
    #[must_use]
    pub fn owner(&self, slot: u8) -> Option<EntityId> {
        self.owners.get(usize::from(slot)).copied().flatten()
    }

    /// The slot `agent` holds.
    #[must_use]
    pub fn slot_of(&self, agent: EntityId) -> Option<u8> {
        self.owners
            .iter()
            .position(|o| *o == Some(agent))
            .and_then(|i| u8::try_from(i).ok())
    }

    /// Free every slot.
    pub fn clear(&mut self) {
        self.owners.fill(None);
    }

    /// One [`DebugKind::Token`] line per slot: the slot index as the id, active when held,
    /// named `slot`.
    pub fn inspect(&self, out: &mut DebugSnapshot) {
        for (i, owner) in self.owners.iter().enumerate() {
            out.push(
                0,
                DebugKind::Token,
                i as u64,
                owner.is_some(),
                None,
                Fixed::ZERO,
                "slot",
            );
        }
    }

    /// FNV-1a over the radius, the start angle and every slot's owner in slot order.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_fixed(self.radius);
        d.write_angle(self.start);
        d.write_u32(self.idle_release);
        d.write_len(self.owners.len());
        for (o, &at) in self.owners.iter().zip(&self.claimed) {
            d.write_bool(o.is_some());
            d.write_u64(o.map_or(0, |e| e.0));
            d.write_u64(at);
        }
        d.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(n: u64) -> EntityId {
        EntityId(n)
    }

    fn f(n: i32) -> Fixed {
        Fixed::from_int(n)
    }

    fn cfg(capacity: u8) -> TokenConfig {
        TokenConfig {
            capacity,
            min_hold: 0,
            max_hold: 0,
            cooldown: 0,
            steal: false,
            idle_release: 0,
        }
    }

    fn agents(pool: &TokenPool) -> Vec<u64> {
        pool.holders().iter().map(|h| h.agent.0).collect()
    }

    #[test]
    fn capacity_and_priority_order() {
        let mut pool = TokenPool::new(cfg(2));
        for (agent, priority) in [(5, 1), (4, 3), (3, 2), (2, 3), (1, 0)] {
            pool.request(e(agent), f(priority), 1);
        }
        pool.update(1);
        // Priority 3 twice (agents 2 and 4); the rest wait.
        assert_eq!(agents(&pool), [2, 4]);
        assert_eq!(pool.free(), 0);
        // Requests do not carry over: with a token free and nobody asking, nobody gets it.
        pool.release(e(4), 2);
        pool.update(2);
        assert_eq!(agents(&pool), [2]);
    }

    #[test]
    fn ties_go_to_the_earlier_request_then_the_lower_id() {
        let mut pool = TokenPool::new(cfg(1));
        pool.request(e(9), Fixed::ONE, 1);
        pool.request(e(3), Fixed::ONE, 2);
        pool.update(2);
        assert_eq!(agents(&pool), [9]);
        let mut pool = TokenPool::new(cfg(1));
        pool.request(e(9), Fixed::ONE, 1);
        pool.request(e(3), Fixed::ONE, 1);
        // Re-requesting replaces the priority but keeps the first tick.
        pool.request(e(9), Fixed::ONE, 2);
        pool.update(2);
        assert_eq!(agents(&pool), [3]);
    }

    #[test]
    fn lease_expiry_and_cooldown() {
        let mut c = cfg(1);
        c.max_hold = 10;
        c.cooldown = 5;
        let mut pool = TokenPool::new(c);
        pool.request(e(1), Fixed::ONE, 0);
        pool.update(0);
        assert!(pool.holds(e(1)));
        pool.request(e(1), Fixed::ONE, 9);
        pool.update(9);
        assert!(pool.holds(e(1)));
        // The lease runs out at tick 10 and the agent cools down until 15.
        pool.request(e(1), Fixed::ONE, 10);
        pool.update(10);
        assert!(!pool.holds(e(1)));
        assert!(pool.cooling(e(1), 14));
        pool.request(e(1), Fixed::ONE, 14);
        pool.update(14);
        assert!(!pool.holds(e(1)));
        pool.request(e(1), Fixed::ONE, 15);
        pool.update(15);
        assert!(pool.holds(e(1)));
        // A removed agent does not cool down.
        assert!(pool.remove(e(1)));
        assert!(!pool.cooling(e(1), 15));
    }

    #[test]
    fn stealing_waits_for_min_hold() {
        let mut c = cfg(1);
        c.steal = true;
        c.min_hold = 5;
        c.cooldown = 3;
        let mut pool = TokenPool::new(c);
        pool.request(e(1), Fixed::ONE, 0);
        pool.update(0);
        pool.request(e(2), f(2), 4);
        pool.update(4);
        assert_eq!(agents(&pool), [1]);
        // Equal priority never steals.
        pool.request(e(3), Fixed::ONE, 5);
        pool.update(5);
        assert_eq!(agents(&pool), [1]);
        pool.request(e(2), f(2), 5);
        pool.update(5);
        assert_eq!(agents(&pool), [2]);
        assert!(pool.cooling(e(1), 7));
        assert!(!pool.cooling(e(1), 8));
    }

    #[test]
    fn steal_takes_from_the_weakest_holder() {
        let mut c = cfg(2);
        c.steal = true;
        let mut pool = TokenPool::new(c);
        pool.request(e(1), f(3), 0);
        pool.request(e(2), f(1), 0);
        pool.update(0);
        pool.request(e(7), f(2), 1);
        pool.request(e(8), f(1), 1);
        pool.update(1);
        assert_eq!(agents(&pool), [1, 7]);
        // A holder's request refreshes its priority.
        pool.request(e(7), Fixed::ZERO, 2);
        pool.request(e(2), Fixed::ONE, 2);
        pool.update(2);
        assert_eq!(agents(&pool), [1, 2]);
    }

    #[test]
    fn shrinking_capacity_drops_the_weakest() {
        let mut pool = TokenPool::new(cfg(3));
        for (agent, priority) in [(1, 3), (2, 1), (3, 2)] {
            pool.request(e(agent), f(priority), 0);
        }
        pool.update(0);
        pool.set_config(cfg(2));
        pool.update(1);
        assert_eq!(agents(&pool), [1, 3]);
    }

    #[test]
    fn tokens_by_target() {
        let mut tokens = Tokens::new();
        assert_eq!(
            tokens.request(e(100), e(1), Fixed::ONE, 0),
            Err(AiError::InvalidHandle)
        );
        tokens.pool_mut_or_insert(e(200), cfg(1));
        tokens.pool_mut_or_insert(e(100), cfg(1));
        tokens.request(e(100), e(1), Fixed::ONE, 0).unwrap();
        tokens.request(e(200), e(1), Fixed::ONE, 0).unwrap();
        tokens.request(e(200), e(2), Fixed::TWO, 0).unwrap();
        tokens.update(0);
        assert!(tokens.holds(e(100), e(1)));
        assert!(tokens.holds(e(200), e(2)));
        assert_eq!(
            tokens.targets().map(|t| t.0).collect::<Vec<_>>(),
            [100, 200]
        );
        let mut snap = DebugSnapshot::new();
        tokens.inspect(&mut snap);
        let lines: Vec<(u16, u64, &str)> = snap.iter().map(|(l, n)| (l.depth, l.id, n)).collect();
        assert_eq!(
            lines,
            [
                (0, 100, "target"),
                (1, 1, "holder"),
                (0, 200, "target"),
                (1, 2, "holder")
            ]
        );
        let before = tokens.digest();
        assert_eq!(tokens.release_all(e(1), 1), 1);
        assert_ne!(tokens.digest(), before);
        tokens.remove_agent(e(2));
        assert!(!tokens.holds(e(200), e(2)));
        assert!(tokens.remove_target(e(100)));
        assert!(tokens.pool(e(100)).is_none());
    }

    #[test]
    fn same_inputs_same_digest() {
        let run = || {
            let mut tokens = Tokens::new();
            for target in [3, 1, 2] {
                tokens.pool_mut_or_insert(e(target), TokenConfig::default());
            }
            for tick in 0..200u64 {
                for agent in 10..16u64 {
                    let target = e(1 + (agent + tick / 40) % 3);
                    let priority =
                        Fixed::from_ratio(i32::try_from((agent * 7 + tick) % 5).unwrap(), 4);
                    tokens.request(target, e(agent), priority, tick).unwrap();
                }
                tokens.update(tick);
                if tick % 17 == 0 {
                    tokens.release_all(e(10 + tick % 6), tick);
                }
            }
            tokens.digest()
        };
        assert_eq!(run(), run());
    }

    #[test]
    fn ring_claims_nearest_and_keeps_it() {
        let mut ring = SlotRing::new(4, Fixed::TWO, Angle::ZERO).unwrap();
        let centre = Vec2::new(f(10), f(10));
        // Slot 1 is at +y of the centre.
        assert_eq!(ring.position(1, centre), Some(Vec2::new(f(10), f(12))));
        assert_eq!(ring.position(4, centre), None);
        assert_eq!(
            ring.claim(e(1), Vec2::new(f(10), f(20)), centre, 0),
            Some(1)
        );
        // Same spot, slot taken: the nearest free one; equidistant 0 and 2 tie to 0.
        assert_eq!(
            ring.claim(e(2), Vec2::new(f(10), f(20)), centre, 0),
            Some(0)
        );
        // Agent 1 keeps its slot even standing next to another.
        assert_eq!(
            ring.claim(e(1), Vec2::new(f(13), f(10)), centre, 0),
            Some(1)
        );
        // From the origin slots 2 and 3 are equally far: the lower one first.
        assert_eq!(ring.claim(e(3), Vec2::ZERO, centre, 0), Some(2));
        assert_eq!(ring.claim(e(4), Vec2::ZERO, centre, 0), Some(3));
        assert_eq!(ring.claim(e(5), Vec2::ZERO, centre, 0), None);
        assert_eq!(ring.release(e(3)), Some(2));
        assert_eq!(ring.owner(2), None);
        assert_eq!(ring.owner(3), Some(e(4)));
        assert_eq!(ring.slot_of(e(2)), Some(0));
        assert_eq!(ring.claim(e(5), Vec2::ZERO, centre, 0), Some(2));
        let mut snap = DebugSnapshot::new();
        ring.inspect(&mut snap);
        assert!(snap.lines().iter().all(|l| l.active));
        let before = ring.digest();
        ring.clear();
        assert_ne!(ring.digest(), before);
        assert_eq!(
            SlotRing::new(0, Fixed::ONE, Angle::ZERO),
            Err(AiError::InvalidParameter)
        );
    }

    /// Review m7: a holder that stops asking (it died without `remove`) loses its token after
    /// `idle_release` ticks, and an agent that stops claiming loses its slot.
    #[test]
    fn idle_holders_lose_tokens_and_slots() {
        let mut pool = TokenPool::new(TokenConfig {
            idle_release: 5,
            ..cfg(1)
        });
        pool.request(e(1), f(1), 0);
        pool.update(0);
        assert!(pool.holds(e(1)));
        // Agent 1 keeps asking until tick 3, then stops; agent 2 asks every tick.
        let mut got = None;
        for tick in 1..=20 {
            if tick <= 3 {
                pool.request(e(1), f(1), tick);
            }
            pool.request(e(2), f(1), tick);
            pool.update(tick);
            if got.is_none() && pool.holds(e(2)) {
                got = Some(tick);
            }
        }
        assert_eq!(
            got,
            Some(8),
            "freed five ticks after the last request at tick 3"
        );
        assert!(!pool.holds(e(1)));

        let mut ring = SlotRing::new(2, f(2), Angle::ZERO).unwrap();
        ring.set_idle_release(4);
        let centre = Vec2::ZERO;
        assert_eq!(ring.claim(e(1), Vec2::new(f(5), f(0)), centre, 0), Some(0));
        assert_eq!(ring.claim(e(2), Vec2::new(f(5), f(0)), centre, 1), Some(1));
        // Agent 1 claims again at tick 2 and then goes quiet; agent 2 keeps claiming.
        assert_eq!(ring.claim(e(1), Vec2::ZERO, centre, 2), Some(0));
        assert_eq!(ring.claim(e(2), Vec2::ZERO, centre, 3), Some(1));
        assert_eq!(ring.claim(e(3), Vec2::new(f(5), f(0)), centre, 5), None);
        assert_eq!(ring.claim(e(2), Vec2::ZERO, centre, 5), Some(1));
        assert_eq!(ring.claim(e(3), Vec2::new(f(5), f(0)), centre, 6), Some(0));
        assert_eq!(ring.owner(0), Some(e(3)));
    }

    #[test]
    fn expanding_capacity_and_canceling_requests_preserve_exclusivity() {
        let config = TokenConfig {
            cooldown: 5,
            ..cfg(1)
        };
        let mut pool = TokenPool::new(config);
        pool.request(e(1), f(1), 0);
        pool.update(0);
        assert!(pool.release(e(1), 1));
        let before = pool.digest();
        pool.request(e(2), f(2), 1);
        assert_ne!(before, pool.digest());
        let mut out = DebugSnapshot::new();
        pool.inspect(&mut out);
        assert!(out.to_string().contains("pending"));
        assert!(out.to_string().contains("cooldown"));
        assert!(!pool.release(e(2), 1));
        assert_eq!(before, pool.digest());
        pool.request(e(3), f(3), 1);
        assert!(!pool.remove(e(3)));
        assert!(!pool.remove(e(1)));
        assert_eq!(pool.cooldowns.len(), 0);
        pool.set_config(cfg(8));
        assert_eq!(pool.config().capacity, 8);
        pool.request(e(1), f(1), 2);
        pool.update(2);
        assert_eq!(agents(&pool), vec![1]);
        assert!(!Tokens::new().remove_target(e(0)));
        assert_eq!(SlotRing::new(4, f(5), Angle::ZERO).unwrap().radius(), f(5));
    }
    #[test]
    fn renewing_a_cooldown_does_not_shorten_it() {
        let mut blocked = Vec::new();
        start_cooldown(&mut blocked, e(1), 1, 10);
        start_cooldown(&mut blocked, e(1), 2, 1);
        assert_eq!(blocked.len(), 1);
        assert_eq!(blocked[0].until, 11);
    }

    #[test]
    fn regranting_a_held_token_does_not_restart_the_lease() {
        let mut pool = TokenPool::new(cfg(1));
        let req = Request {
            agent: e(1),
            priority: f(1),
            tick: 1,
        };
        pool.grant(req, 1);
        pool.grant(req, 2);
        assert_eq!(pool.holders().len(), 1);
        assert_eq!(pool.holders()[0].since, 1);
    }
}
