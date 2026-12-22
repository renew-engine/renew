//! The server half: one [`SnapshotSender`] per client, writing each tick's
//! world as a delta against what that client is known to hold.

use core::cmp::Reverse;
use core::fmt;
use std::collections::BinaryHeap;

use renew_fixed::Digest;

use crate::codec::{BitWriter, EncodeError};

use super::bits::{exp_golomb_len, put_exp_golomb};
use super::schema::{EntityRef, Schema, World};
use super::{Limits, ReplicateConfigError, wire};

/// Who should hear about an entity, and how urgently.
///
/// Called once per entity per encoded snapshot. `None` means the entity
/// is not relevant to this client: if the client holds it, it is told to
/// remove it. `Some(priority)` is added to the entity's accumulated
/// priority every snapshot it has something to send and is not written;
/// the highest accumulated priorities are written first. A priority of
/// zero counts as one, so every relevant entity is eventually sent.
pub trait Interest {
    /// The entity's priority for `client` this tick, or `None` when the
    /// client should not hold it.
    fn relevance(&self, client: u32, entity: EntityRef<'_>) -> Option<u32>;
}

impl<F> Interest for F
where
    F: Fn(u32, EntityRef<'_>) -> Option<u32>,
{
    fn relevance(&self, client: u32, entity: EntityRef<'_>) -> Option<u32> {
        self(client, entity)
    }
}

/// Every entity relevant to every client at priority one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Everything;

impl Interest for Everything {
    fn relevance(&self, _client: u32, _entity: EntityRef<'_>) -> Option<u32> {
        Some(1)
    }
}

/// How a [`SnapshotSender`] remembers and when it gives up on a baseline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SenderConfig {
    /// How many sent snapshots are remembered, which bounds how old an
    /// acknowledgement may be and still be used. At least two.
    pub history: u32,
    /// The oldest acknowledged snapshot, in snapshots behind the one being
    /// written, still used as a baseline. Past it the sender writes a full
    /// snapshot, which is what heals a client that stopped acknowledging.
    /// Must be below `history`.
    pub max_baseline_age: u32,
    /// Ceilings on one snapshot; the client's receiver must allow at
    /// least these.
    pub limits: Limits,
    /// The stream this sender writes, carried in every snapshot. A new
    /// sender for a client whose receiver is kept (after a level change,
    /// say) takes a newer epoch: the receiver then starts over on its
    /// first full snapshot and refuses anything from older epochs. Epochs
    /// compare in serial-number order, so "newer" means ahead by 1 to 127
    /// modulo 256.
    pub epoch: u8,
}

impl SenderConfig {
    /// Thirty-two snapshots of history, baselines up to thirty behind (half
    /// a second at 60 Hz), the default limits, and epoch zero.
    pub const DEFAULT: Self = Self {
        history: 32,
        max_baseline_age: 30,
        limits: Limits::DEFAULT,
        epoch: 0,
    };

    fn validate(&self) -> Result<(), ReplicateConfigError> {
        if !(2..=super::MAX_HISTORY).contains(&self.history) {
            return Err(ReplicateConfigError {
                field: "history",
                reason: "must lie in 2..=1024",
            });
        }
        if self.max_baseline_age == 0 || self.max_baseline_age >= self.history {
            return Err(ReplicateConfigError {
                field: "max_baseline_age",
                reason: "must be at least one and below the history length",
            });
        }
        self.limits.validate()
    }
}

impl Default for SenderConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Why a snapshot could not be written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapshotSendError {
    /// The world was built against a different schema.
    SchemaMismatch,
    /// The header alone does not fit the byte budget.
    Budget {
        /// Bytes the header needs.
        needed: usize,
        /// Bytes the budget, the output and the ceiling allow.
        available: usize,
    },
    /// The world's tick is older than the baseline's, so it cannot be
    /// written against it.
    TickBackwards {
        /// The world's tick.
        tick: u64,
        /// The baseline's tick.
        baseline: u64,
    },
    /// Every sequence number has been used; reset the sender.
    SequenceExhausted,
    /// The output buffer ran out; the accounting is meant to make this
    /// impossible.
    Encode(EncodeError),
}

impl fmt::Display for SnapshotSendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::SchemaMismatch => f.write_str("the world follows a different schema"),
            Self::Budget { needed, available } => write!(
                f,
                "a snapshot header needs {needed} bytes and the budget allows {available}"
            ),
            Self::TickBackwards { tick, baseline } => {
                write!(
                    f,
                    "tick {tick} is older than the baseline's tick {baseline}"
                )
            }
            Self::SequenceExhausted => f.write_str("the snapshot sequence space is exhausted"),
            Self::Encode(err) => err.fmt(f),
        }
    }
}

impl core::error::Error for SnapshotSendError {}

impl From<EncodeError> for SnapshotSendError {
    fn from(err: EncodeError) -> Self {
        Self::Encode(err)
    }
}

/// What one call to [`SnapshotSender::encode`] wrote.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SendReport {
    /// The snapshot's sequence number: what the client acknowledges.
    pub sequence: u32,
    /// The sequence it was written against, or `None` for a full snapshot.
    pub baseline: Option<u32>,
    /// The world tick it carries.
    pub tick: u64,
    /// Bytes written to the output.
    pub bytes: usize,
    /// Entity records written (creations, updates and removals).
    pub written: u32,
    /// Entities with something to send that did not fit and wait for a
    /// later snapshot.
    pub deferred: u32,
    /// Entities the client holds once it decodes this snapshot.
    pub entities: u32,
}

/// What an acknowledgement did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AckOutcome {
    /// The client's baseline moved forward to this snapshot.
    Advanced,
    /// The snapshot is no newer than one already acknowledged.
    Stale,
    /// The sequence was never sent or has left the history.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Create,
    Update,
    Recreate,
    Remove,
}

#[derive(Clone, Copy, Debug)]
struct Candidate {
    id: u32,
    op: Op,
    /// Position in the world being written, for creations and updates.
    current: usize,
    /// Position in the baseline, for updates and removals.
    base: usize,
    priority: u64,
    bits: u32,
    /// Whether the record changes the entity's values (a touch does not).
    changes: bool,
    /// Selection order before priority: [`TIER_IN_FLIGHT`],
    /// [`TIER_NEW_REMOVAL`] or [`TIER_ORDINARY`].
    tier: u8,
    selected: bool,
}

/// A creation or removal the client may already have decoded, resent
/// before anything new so it never comes undone.
const TIER_IN_FLIGHT: u8 = 0;
/// A removal not yet sent.
const TIER_NEW_REMOVAL: u8 = 1;
/// Everything else, by accumulated priority.
const TIER_ORDINARY: u8 = 2;

/// Bits held back from the room new creations and removals may claim,
/// for the header and record count to grow by before the next snapshot
/// resends them.
const EXISTENCE_MARGIN_BITS: i64 = 32;

impl Candidate {
    /// Whether the record creates or removes an entity on the client.
    fn is_existence(&self) -> bool {
        matches!(self.op, Op::Create | Op::Recreate | Op::Remove)
    }
}

/// The newest write of one entity this sender made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Written {
    id: u32,
    /// The snapshot that wrote it.
    sequence: u32,
    /// That snapshot's tick, which is the entity's stamp there.
    tick: u64,
    /// A removal rather than a creation or a value change.
    removal: bool,
}

#[derive(Clone, Debug)]
struct Sent {
    sequence: u32,
    valid: bool,
    view: World,
}

/// The per-client server half of snapshot replication.
///
/// It remembers, for each snapshot it wrote, the *sent view*: the entity
/// set the client holds if that snapshot arrives. An acknowledgement makes
/// that view the client's baseline, and every later snapshot is written as
/// a delta against the newest acknowledged view still in the history and
/// within [`SenderConfig::max_baseline_age`] (a full snapshot otherwise).
///
/// Each snapshot lists only what differs from the baseline: removed
/// entities, created ones (type and every field) and updated ones (a
/// changed bit per field, then a short delta or the whole value).
/// Unchanged entities cost nothing. Entities are chosen by accumulated
/// priority until the byte budget is spent; one that does not fit keeps
/// its baseline state in the sent view, so the client loses nothing and
/// the entity goes out in a later snapshot.
///
/// Every entity in a sent view carries the tick its values are the state
/// as of ([`EntityRef::since`]): the snapshot's tick when it was written,
/// the baseline's stamp otherwise. A client may already hold a newer write
/// of a deferred entity from a snapshot still in flight; keeping the state
/// with the newest stamp per entity is what stops it moving backwards. The
/// one case that stamp alone cannot settle, an entity whose value returned
/// to the baseline's after a write in flight, is settled by a *touch*: an
/// update that changes no field and restamps the entity, sent until the
/// client acknowledges a view that includes the write.
///
/// Creations and removals the client may already have decoded are resent
/// before anything else, and a new one starts only while all of them still
/// fit the next snapshot, so a client never sees an entity appear and
/// vanish again (or the reverse) while the server's own state stands still.
///
/// # Cost
///
/// Per client and tick, one merge of the world with the baseline and one
/// copy into the new sent view, both linear in the entities held, plus a
/// heap over the entities with something to send from which only the ones
/// tried are drawn. Measured in release with 64 clients and 4096 entities:
/// about 5.5 ms per server tick with nothing changing and 8.6 ms with a
/// tenth of the entities changing. The per-client copy of the sent view is
/// the scaling limit; sharing unchanged storage between the world and the
/// views, or dormancy for entities that rarely change, is what would lift
/// it.
#[derive(Clone, Debug)]
pub struct SnapshotSender {
    client: u32,
    schema: Schema,
    config: SenderConfig,
    history: Vec<Sent>,
    next_sequence: u32,
    acked: Option<u32>,
    /// Accumulated priority of entities waiting to be written, by id.
    accum: Vec<(u32, u64)>,
    accum_next: Vec<(u32, u64)>,
    /// The newest snapshot that created, changed or removed each entity,
    /// by id: a write the client may hold while its baseline does not.
    written: Vec<Written>,
    written_next: Vec<Written>,
    /// Candidate indices of the creations and removals chosen, ascending.
    existence: Vec<usize>,
    candidates: Vec<Candidate>,
    /// `(tier, u64::MAX - priority, candidate index)`, a min-heap's
    /// storage: the least is chosen first.
    order: Vec<Reverse<(u8, u64, usize)>>,
    /// Selected candidate indices, ascending (which is id order).
    selected: Vec<usize>,
    /// The view being built; swapped into the history once written.
    spare: World,
    empty: World,
}

impl SnapshotSender {
    /// A sender for `client`, which is passed to the [`Interest`] hook.
    ///
    /// # Errors
    /// [`ReplicateConfigError`] when the configuration is out of range.
    pub fn new(
        client: u32,
        schema: &Schema,
        config: SenderConfig,
    ) -> Result<Self, ReplicateConfigError> {
        config.validate()?;
        let history = (0..config.history)
            .map(|_| Sent {
                sequence: 0,
                valid: false,
                view: World::new(schema),
            })
            .collect();
        Ok(Self {
            client,
            schema: schema.clone(),
            config,
            history,
            next_sequence: 0,
            acked: None,
            accum: Vec::new(),
            accum_next: Vec::new(),
            written: Vec::new(),
            written_next: Vec::new(),
            existence: Vec::new(),
            candidates: Vec::new(),
            order: Vec::new(),
            selected: Vec::new(),
            spare: World::new(schema),
            empty: World::new(schema),
        })
    }

    /// The client this sender writes for.
    #[must_use]
    pub const fn client(&self) -> u32 {
        self.client
    }

    /// The sequence number the next snapshot will carry.
    #[must_use]
    pub const fn next_sequence(&self) -> u32 {
        self.next_sequence
    }

    /// The newest snapshot the client has acknowledged.
    #[must_use]
    pub const fn acked(&self) -> Option<u32> {
        self.acked
    }

    /// The sent view of a remembered snapshot: what the client holds once
    /// it decodes that snapshot.
    #[must_use]
    pub fn sent_view(&self, sequence: u32) -> Option<&World> {
        let sent = self.history.get(self.slot(sequence))?;
        (sent.valid && sent.sequence == sequence).then_some(&sent.view)
    }

    /// Forgets every acknowledgement and accumulated priority, so the
    /// next snapshot is full. Sequence numbers keep counting up, so a
    /// receiver that was kept accepts what follows.
    ///
    /// A sender *recreated* instead restarts its sequence at zero, which a
    /// kept receiver would refuse as stale: give the new sender a newer
    /// [`SenderConfig::epoch`] (or reset the receiver).
    pub fn reset(&mut self) {
        for sent in &mut self.history {
            sent.valid = false;
        }
        self.acked = None;
        self.accum.clear();
        self.written.clear();
    }

    /// Records the client's acknowledgement of a snapshot.
    pub fn ack(&mut self, sequence: u32) -> AckOutcome {
        if sequence >= self.next_sequence || self.sent_view(sequence).is_none() {
            return AckOutcome::Unknown;
        }
        if self.acked.is_some_and(|acked| acked >= sequence) {
            return AckOutcome::Stale;
        }
        self.acked = Some(sequence);
        AckOutcome::Advanced
    }

    fn slot(&self, sequence: u32) -> usize {
        let len = u32::try_from(self.history.len()).unwrap_or(u32::MAX).max(1);
        usize::try_from(sequence.checked_rem(len).unwrap_or(0)).unwrap_or(0)
    }

    /// The history slot of the baseline the next snapshot is written
    /// against, if any.
    fn baseline_slot(&self, sequence: u32) -> Option<usize> {
        let acked = self.acked?;
        let age = sequence.checked_sub(acked)?;
        if age == 0 || age > self.config.max_baseline_age {
            return None;
        }
        self.sent_view(acked).map(|_| self.slot(acked))
    }

    /// Writes the next snapshot of `world` for this client into `out`,
    /// spending at most `budget_bytes` (and never more than the output or
    /// [`Limits::max_bytes`]).
    ///
    /// # Errors
    /// [`SnapshotSendError`] when the world follows another schema, the header
    /// does not fit, the tick runs backwards from the baseline, or the
    /// sequence space is spent. Nothing is remembered on error.
    pub fn encode<I: Interest + ?Sized>(
        &mut self,
        world: &World,
        interest: &I,
        budget_bytes: usize,
        out: &mut [u8],
    ) -> Result<SendReport, SnapshotSendError> {
        if world.schema().digest() != self.schema.digest() {
            return Err(SnapshotSendError::SchemaMismatch);
        }
        let sequence = self.next_sequence;
        let following = sequence
            .checked_add(1)
            .ok_or(SnapshotSendError::SequenceExhausted)?;
        let budget = budget_bytes
            .min(out.len())
            .min(usize::try_from(self.config.limits.max_bytes).unwrap_or(usize::MAX));
        let base_slot = self.baseline_slot(sequence);
        let base = base_slot
            .and_then(|slot| self.history.get(slot))
            .map_or(&self.empty, |sent| &sent.view);
        let baseline = base_slot.map(|_| self.acked.unwrap_or(0));
        let mut header = Header {
            sequence,
            epoch: self.config.epoch,
            complete: false,
            baseline: baseline.map(|seq| (seq, base.tick())),
            tick: world.tick(),
        };
        if let Some((_, base_tick)) = header.baseline
            && world.tick() < base_tick
        {
            return Err(SnapshotSendError::TickBackwards {
                tick: world.tick(),
                baseline: base_tick,
            });
        }

        let mut plan = Planner {
            client: self.client,
            schema: &self.schema,
            accum: &self.accum,
            written: &self.written,
            base_sequence: baseline,
            candidates: &mut self.candidates,
        };
        plan.gather(world, base, interest);
        let count_bits = exp_golomb_len(self.candidates.len() as u64, wire::COUNT_ORDER);
        let header_bits = header.bits().saturating_add(count_bits as usize);
        let budget_bits = budget.saturating_mul(8);
        let Some(room) = budget_bits.checked_sub(header_bits) else {
            return Err(SnapshotSendError::Budget {
                needed: header_bits.div_ceil(8),
                available: budget,
            });
        };
        select(
            &mut self.candidates,
            &mut self.order,
            &mut Selection {
                selected: &mut self.selected,
                existence: &mut self.existence,
            },
            room,
            base.len(),
            self.config.limits.max_entities as usize,
        );
        header.complete = self.selected.len() == self.candidates.len();

        let region = out.get_mut(..budget).unwrap_or_default();
        let mut w = BitWriter::new(region);
        header.write(&mut w)?;
        put_exp_golomb(&mut w, self.selected.len() as u64, wire::COUNT_ORDER)?;
        write_records(
            &mut w,
            &self.schema,
            world,
            base,
            &self.candidates,
            &self.selected,
        )?;
        let bytes = w.finish();

        build_view(
            &mut self.spare,
            world,
            base,
            &self.candidates,
            header.complete,
        );
        self.carry_over(sequence, world);

        let report = SendReport {
            sequence,
            baseline,
            tick: world.tick(),
            bytes,
            written: u32::try_from(self.selected.len()).unwrap_or(u32::MAX),
            deferred: u32::try_from(self.candidates.len().saturating_sub(self.selected.len()))
                .unwrap_or(u32::MAX),
            entities: u32::try_from(self.spare.len()).unwrap_or(u32::MAX),
        };
        let slot = self.slot(sequence);
        if let Some(sent) = self.history.get_mut(slot) {
            core::mem::swap(&mut sent.view, &mut self.spare);
            sent.sequence = sequence;
            sent.valid = true;
        }
        self.next_sequence = following;
        Ok(report)
    }

    /// Carries the waiting priorities and the write records over to the
    /// next snapshot.
    fn carry_over(&mut self, sequence: u32, world: &World) {
        self.accum_next.clear();
        self.accum_next.extend(
            self.candidates
                .iter()
                .filter(|c| !c.selected && c.op != Op::Remove)
                .map(|c| (c.id, c.priority)),
        );
        core::mem::swap(&mut self.accum, &mut self.accum_next);
        record_writes(
            &mut self.written_next,
            &self.written,
            (sequence, world),
            &self.candidates,
        );
        core::mem::swap(&mut self.written, &mut self.written_next);
    }

    /// A fingerprint of everything that shapes future snapshots: the
    /// sequence, the acknowledgement, the waiting priorities and every
    /// remembered sent view.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut digest = Digest::new();
        digest.write_u32(self.client);
        digest.write_u64(self.schema.digest());
        digest.write_u32(self.next_sequence);
        digest.write_bool(self.acked.is_some());
        digest.write_u32(self.acked.unwrap_or(0));
        digest.write_len(self.accum.len());
        for &(id, priority) in &self.accum {
            digest.write_u32(id);
            digest.write_u64(priority);
        }
        digest.write_len(self.written.len());
        for written in &self.written {
            digest.write_u32(written.id);
            digest.write_u32(written.sequence);
            digest.write_u64(written.tick);
            digest.write_bool(written.removal);
        }
        for sent in &self.history {
            digest.write_bool(sent.valid);
            if sent.valid {
                digest.write_u32(sent.sequence);
                sent.view.write_digest(&mut digest);
            }
        }
        digest.finish()
    }
}

/// The fixed part of a snapshot.
struct Header {
    sequence: u32,
    epoch: u8,
    /// Whether every entity with something to send was written.
    complete: bool,
    /// The baseline's sequence and tick.
    baseline: Option<(u32, u64)>,
    tick: u64,
}

impl Header {
    fn bits(&self) -> usize {
        let tail = match self.baseline {
            Some((seq, tick)) => exp_golomb_len(
                u64::from(self.sequence.saturating_sub(seq).saturating_sub(1)),
                wire::AGE_ORDER,
            )
            .saturating_add(exp_golomb_len(
                self.tick.saturating_sub(tick),
                wire::TICK_ORDER,
            )),
            None => 64,
        };
        42usize.saturating_add(tail as usize)
    }

    fn write(&self, w: &mut BitWriter<'_>) -> Result<(), EncodeError> {
        w.put_bits(u64::from(self.sequence), 32)?;
        w.put_bits(u64::from(self.epoch), 8)?;
        w.put_bool(self.complete)?;
        w.put_bool(self.baseline.is_some())?;
        match self.baseline {
            Some((seq, tick)) => {
                let age = self.sequence.saturating_sub(seq).saturating_sub(1);
                put_exp_golomb(w, u64::from(age), wire::AGE_ORDER)?;
                put_exp_golomb(w, self.tick.saturating_sub(tick), wire::TICK_ORDER)
            }
            None => w.put_bits(self.tick, 64),
        }
    }
}

/// Where one id sits in the world and the baseline.
#[derive(Clone, Copy)]
struct Position {
    current: usize,
    base: usize,
    /// The baseline's sequence; `None` for a full snapshot, against which
    /// every earlier write is still in flight.
    base_sequence: Option<u32>,
}

/// Builds the candidate list: every entity with something to send, in id
/// order, with its record cost and accumulated priority.
struct Planner<'a> {
    client: u32,
    schema: &'a Schema,
    accum: &'a [(u32, u64)],
    written: &'a [Written],
    /// The baseline's sequence, if the snapshot has one.
    base_sequence: Option<u32>,
    candidates: &'a mut Vec<Candidate>,
}

impl Planner<'_> {
    fn gather<I: Interest + ?Sized>(&mut self, world: &World, base: &World, interest: &I) {
        self.candidates.clear();
        let (mut a, mut b, mut acc, mut wrote) = (0usize, 0usize, 0usize, 0usize);
        loop {
            let (current, previous) = (world.entry(a), base.entry(b));
            let (current, previous) = match (current, previous) {
                (None, None) => break,
                (Some(e), Some(f)) if e.id < f.id => (Some(e), None),
                (Some(e), Some(f)) if e.id > f.id => (None, Some(f)),
                pair => pair,
            };
            if current.is_some() {
                a = a.saturating_add(1);
            }
            if previous.is_some() {
                b = b.saturating_add(1);
            }
            let id = current.or(previous).map_or(0, |e| e.id);
            while self.accum.get(acc).is_some_and(|&(other, _)| other < id) {
                acc = acc.saturating_add(1);
            }
            let waited = self
                .accum
                .get(acc)
                .filter(|&&(other, _)| other == id)
                .map_or(0, |&(_, priority)| priority);
            while self.written.get(wrote).is_some_and(|w| w.id < id) {
                wrote = wrote.saturating_add(1);
            }
            let last_write = self.written.get(wrote).filter(|w| w.id == id).copied();
            let relevance = current.and_then(|e| interest.relevance(self.client, e));
            self.consider(
                current.zip(relevance),
                previous,
                Position {
                    current: a.saturating_sub(1),
                    base: b.saturating_sub(1),
                    base_sequence: self.base_sequence,
                },
                waited,
                last_write,
            );
        }
    }

    /// Adds the candidate for one id: `current` is the entity now with its
    /// priority when it is relevant, `previous` the baseline's, and
    /// `last_write` the newest snapshot that created, changed or removed it.
    fn consider(
        &mut self,
        current: Option<(EntityRef<'_>, u32)>,
        previous: Option<EntityRef<'_>>,
        at: Position,
        waited: u64,
        last_write: Option<Written>,
    ) {
        let type_bits = self.schema.type_bits();
        // A write newer than the baseline may already be on the client.
        let in_flight = |removal: bool| {
            last_write.is_some_and(|w| {
                w.removal == removal && at.base_sequence.is_none_or(|base| w.sequence > base)
            })
        };
        let value_write = last_write.filter(|w| !w.removal).map(|w| w.tick);
        let candidate = match (current, previous) {
            (None, None) => return,
            (None, Some(f)) => Candidate {
                id: f.id,
                op: Op::Remove,
                current: at.current,
                base: at.base,
                priority: u64::MAX,
                bits: 2,
                changes: true,
                tier: if in_flight(true) {
                    TIER_IN_FLIGHT
                } else {
                    TIER_NEW_REMOVAL
                },
                selected: false,
            },
            (Some((e, priority)), previous) => {
                let priority = waited.saturating_add(u64::from(priority.max(1)));
                let full = || type_bits.saturating_add(self.schema.full_bits(e.ty));
                let (op, bits, changes) = match previous {
                    None => (Op::Create, full(), true),
                    Some(f) if f.ty != e.ty => (Op::Recreate, full().saturating_add(2), true),
                    Some(f) if f.values == e.values => {
                        if value_write.is_none_or(|tick| tick <= f.since) {
                            return;
                        }
                        (Op::Update, self.update_bits(e, f), false)
                    }
                    Some(f) => (Op::Update, self.update_bits(e, f), true),
                };
                let tier = if op != Op::Update && in_flight(false) {
                    TIER_IN_FLIGHT
                } else {
                    TIER_ORDINARY
                };
                Candidate {
                    id: e.id,
                    op,
                    current: at.current,
                    base: at.base,
                    priority,
                    bits,
                    changes,
                    tier,
                    selected: false,
                }
            }
        };
        self.candidates.push(candidate);
    }

    fn update_bits(&self, now: EntityRef<'_>, then: EntityRef<'_>) -> u32 {
        let fields = self.schema.fields(now.ty).unwrap_or_default();
        fields
            .iter()
            .zip(then.values.iter().zip(now.values))
            .map(|(spec, (&old, &new))| spec.update_bits(old, new))
            .fold(1u32, u32::saturating_add)
    }
}

/// Bits of the id gap from `previous` to `id`.
fn gap_bits(previous: Option<u32>, id: u32) -> i64 {
    i64::from(exp_golomb_len(
        u64::from(wire::id_gap(previous, id)),
        wire::ID_ORDER,
    ))
}

/// The sets a selection fills, each ascending by candidate index (which
/// is id order).
struct Selection<'a> {
    /// Every record chosen.
    selected: &'a mut Vec<usize>,
    /// The creations and removals among them.
    existence: &'a mut Vec<usize>,
}

/// Bits inserting candidate `index` into the ascending `set` adds: its
/// record and the change it makes to its neighbours' id gaps. Returns the
/// insertion point too.
fn insertion_cost(candidates: &[Candidate], set: &[usize], index: usize) -> (usize, i64) {
    let at = set.partition_point(|&s| s < index);
    let id_of = |position: Option<usize>| {
        position
            .and_then(|p| set.get(p))
            .and_then(|&s| candidates.get(s))
            .map(|c| c.id)
    };
    let Some(candidate) = candidates.get(index) else {
        return (at, 0);
    };
    let previous = id_of(at.checked_sub(1));
    let mut cost = i64::from(candidate.bits).saturating_add(gap_bits(previous, candidate.id));
    if let Some(next) = id_of(Some(at)) {
        cost = cost
            .saturating_add(gap_bits(Some(candidate.id), next))
            .saturating_sub(gap_bits(previous, next));
    }
    (at, cost)
}

/// Chooses which candidates go out, each taken when its record and the
/// change it makes to its neighbours' id gaps still fit `room` bits.
///
/// Creations and removals the client may already hold go first, then new
/// removals, then everything else by accumulated priority. A *new*
/// creation or removal starts only while every creation and removal
/// chosen, written on its own, still fits the room less a margin: those
/// are exactly the records the next snapshot resends first, so a client
/// never sees an entity appear and then vanish again (or the reverse)
/// while the server's own state has not changed.
fn select(
    candidates: &mut [Candidate],
    order: &mut Vec<Reverse<(u8, u64, usize)>>,
    sets: &mut Selection<'_>,
    room: usize,
    held: usize,
    max_entities: usize,
) {
    order.clear();
    order.extend(
        candidates
            .iter()
            .enumerate()
            .map(|(index, c)| Reverse((c.tier, u64::MAX.saturating_sub(c.priority), index))),
    );
    // A heap built in place (linear time, no allocation): only the records
    // that are tried pay to come out of it, not every candidate.
    let mut heap = BinaryHeap::from(core::mem::take(order));
    // No record costs less than its own bits less one: inserting between
    // two neighbours can shorten their gaps by at most one bit in total.
    let cheapest = candidates
        .iter()
        .map(|c| i64::from(c.bits).saturating_sub(1))
        .min()
        .unwrap_or(0)
        .max(wire::MIN_RECORD_BITS);
    sets.selected.clear();
    sets.existence.clear();
    let mut room = i64::try_from(room).unwrap_or(i64::MAX);
    let existence_cap = room.saturating_sub(EXISTENCE_MARGIN_BITS);
    let mut existence_bits = 0i64;
    let mut held = held;
    while let Some(Reverse((tier, _, index))) = heap.pop() {
        if sets.selected.len() >= max_entities || room < cheapest {
            break;
        }
        let Some(candidate) = candidates.get(index) else {
            continue;
        };
        if candidate.op == Op::Create && held >= max_entities {
            continue;
        }
        let existence_at = if candidate.is_existence() {
            let (at, extra) = insertion_cost(candidates, sets.existence, index);
            let starts = tier != TIER_IN_FLIGHT;
            if starts && existence_bits.saturating_add(extra) > existence_cap {
                continue;
            }
            Some((at, extra))
        } else {
            None
        };
        let (at, cost) = insertion_cost(candidates, sets.selected, index);
        if cost > room {
            continue;
        }
        room = room.saturating_sub(cost);
        if let Some((existence_at, extra)) = existence_at {
            existence_bits = existence_bits.saturating_add(extra);
            sets.existence.insert(existence_at, index);
        }
        match candidate.op {
            Op::Create => held = held.saturating_add(1),
            Op::Remove => held = held.saturating_sub(1),
            Op::Update | Op::Recreate => {}
        }
        sets.selected.insert(at, index);
    }
    *order = heap.into_vec();
    for &index in sets.selected.iter() {
        if let Some(candidate) = candidates.get_mut(index) {
            candidate.selected = true;
        }
    }
}

/// Writes the selected records in id order.
fn write_records(
    w: &mut BitWriter<'_>,
    schema: &Schema,
    world: &World,
    base: &World,
    candidates: &[Candidate],
    selected: &[usize],
) -> Result<(), EncodeError> {
    let mut previous = None;
    for candidate in selected.iter().filter_map(|&index| candidates.get(index)) {
        put_exp_golomb(
            w,
            u64::from(wire::id_gap(previous, candidate.id)),
            wire::ID_ORDER,
        )?;
        previous = Some(candidate.id);
        let now = world.entry(candidate.current);
        let then = base.entry(candidate.base);
        match (candidate.op, now, then) {
            (Op::Create, Some(e), _) => write_whole(w, schema, e)?,
            (Op::Recreate, Some(e), _) => {
                w.put_bool(true)?;
                w.put_bool(true)?;
                write_whole(w, schema, e)?;
            }
            (Op::Remove, _, _) => {
                w.put_bool(true)?;
                w.put_bool(false)?;
            }
            (Op::Update, Some(e), Some(f)) => {
                w.put_bool(false)?;
                let fields = schema.fields(e.ty).unwrap_or_default();
                for (spec, (&old, &new)) in fields.iter().zip(f.values.iter().zip(e.values)) {
                    w.put_bool(old != new)?;
                    if old == new {
                        continue;
                    }
                    if spec.delta_bits().is_some() {
                        let delta = spec.delta(old, new);
                        w.put_bool(delta.is_some())?;
                        if let (Some(delta), Some(delta_bits)) = (delta, spec.delta_bits()) {
                            w.put_signed(delta, delta_bits)?;
                            continue;
                        }
                    }
                    w.put_bits(new, spec.bits())?;
                }
            }
            // Positions come from the same merge that made the candidate.
            (Op::Create | Op::Recreate | Op::Update, _, _) => {}
        }
    }
    Ok(())
}

/// A type id and every field, whole.
fn write_whole(
    w: &mut BitWriter<'_>,
    schema: &Schema,
    e: EntityRef<'_>,
) -> Result<(), EncodeError> {
    w.put_bits(u64::from(e.ty.index()), schema.type_bits())?;
    let fields = schema.fields(e.ty).unwrap_or_default();
    for (spec, &value) in fields.iter().zip(e.values) {
        w.put_bits(value, spec.bits())?;
    }
    Ok(())
}

/// Builds the sent view: the baseline with the selected records applied.
fn build_view(
    view: &mut World,
    world: &World,
    base: &World,
    candidates: &[Candidate],
    complete: bool,
) {
    view.begin(world.tick());
    let (mut at_world, mut at_base, mut at_candidate) = (0usize, 0usize, 0usize);
    loop {
        let (current, previous) = match (world.entry(at_world), base.entry(at_base)) {
            (None, None) => break,
            (Some(e), Some(f)) if e.id < f.id => (Some(e), None),
            (Some(e), Some(f)) if e.id > f.id => (None, Some(f)),
            pair => pair,
        };
        if current.is_some() {
            at_world = at_world.saturating_add(1);
        }
        if previous.is_some() {
            at_base = at_base.saturating_add(1);
        }
        let id = current.or(previous).map_or(0, |e| e.id);
        let candidate = candidates.get(at_candidate).filter(|cand| cand.id == id);
        if candidate.is_some() {
            at_candidate = at_candidate.saturating_add(1);
        }
        // A written entity is the state as of this tick; anything else keeps
        // its baseline state, and its baseline stamp unless nothing at all
        // was deferred, when the whole view is the state as of this tick.
        let keep = match candidate {
            // Unchanged and relevant, or not relevant and never sent.
            None => previous.filter(|_| current.is_some()).map(|f| EntityRef {
                since: if complete { world.tick() } else { f.since },
                ..f
            }),
            Some(cand) if cand.selected => match cand.op {
                Op::Remove => None,
                Op::Create | Op::Update | Op::Recreate => current.map(|e| EntityRef {
                    since: world.tick(),
                    ..e
                }),
            },
            Some(_) => previous,
        };
        if let Some(e) = keep {
            view.push_trusted(e.id, e.ty, e.since, e.values);
        }
    }
}

/// The newest write of every entity the client may still hear about:
/// this snapshot's for those it created, changed or removed, the previous
/// record otherwise. An id neither in the world nor among the candidates
/// is settled on the client and is forgotten.
fn record_writes(
    next: &mut Vec<Written>,
    previous: &[Written],
    (sequence, world): (u32, &World),
    candidates: &[Candidate],
) {
    next.clear();
    let tick = world.tick();
    let (mut at_world, mut at_previous, mut at_candidate) = (0usize, 0usize, 0usize);
    loop {
        let in_world = world.entry(at_world).map(|e| e.id);
        let candidate = candidates.get(at_candidate);
        let id = match (in_world, candidate.map(|c| c.id)) {
            (None, None) => break,
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) => a,
            (None, Some(b)) => b,
        };
        if in_world == Some(id) {
            at_world = at_world.saturating_add(1);
        }
        let candidate = candidate.filter(|c| c.id == id);
        if candidate.is_some() {
            at_candidate = at_candidate.saturating_add(1);
        }
        while previous.get(at_previous).is_some_and(|w| w.id < id) {
            at_previous = at_previous.saturating_add(1);
        }
        let wrote_now = candidate
            .filter(|c| c.selected && c.changes)
            .map(|c| Written {
                id,
                sequence,
                tick,
                removal: c.op == Op::Remove,
            });
        let kept = previous.get(at_previous).filter(|w| w.id == id).copied();
        if let Some(written) = wrote_now.or(kept) {
            next.push(written);
        }
    }
}
