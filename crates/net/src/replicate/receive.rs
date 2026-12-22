//! The client half: decodes snapshots against the baselines it holds.

use core::fmt;

use renew_fixed::Digest;

use crate::codec::{BitReader, DecodeError, DecodeErrorKind};

use super::bits::read_exp_golomb;
use super::schema::{EntityRef, EntityType, FieldSpec, MAX_FIELDS, Schema, World};
use super::{Limits, ReplicateConfigError, wire};

/// Why a snapshot was not applied.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReceiveError {
    /// The bytes are not a valid snapshot.
    Decode(DecodeError),
    /// The snapshot is no newer than one already applied (a duplicate or a
    /// late arrival); it is dropped and must not be acknowledged.
    Stale {
        /// The snapshot's sequence.
        sequence: u32,
        /// The newest sequence already applied.
        newest: u32,
    },
    /// The snapshot is a delta against a baseline this receiver no longer
    /// holds (or never decoded). Not acknowledging it is what makes the
    /// sender fall back to an older baseline or a full snapshot.
    MissingBaseline {
        /// The snapshot's sequence.
        sequence: u32,
        /// The baseline it names.
        baseline: u32,
    },
}

impl fmt::Display for ReceiveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Decode(err) => err.fmt(f),
            Self::Stale { sequence, newest } => {
                write!(f, "snapshot {sequence} is not newer than {newest}")
            }
            Self::MissingBaseline { sequence, baseline } => write!(
                f,
                "snapshot {sequence} is a delta against {baseline}, which is not held"
            ),
        }
    }
}

impl core::error::Error for ReceiveError {}

impl From<DecodeError> for ReceiveError {
    fn from(err: DecodeError) -> Self {
        Self::Decode(err)
    }
}

/// What an applied snapshot did. The counts are of records on the wire,
/// relative to the baseline; for what changed in the client's view, see
/// [`SnapshotReceiver::created_ids`] and [`SnapshotReceiver::removed_ids`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Received {
    /// The snapshot's sequence: the number to acknowledge.
    pub sequence: u32,
    /// The baseline it was decoded against, or `None` for a full snapshot.
    pub baseline: Option<u32>,
    /// The world tick it carries.
    pub tick: u64,
    /// Whether the sender wrote everything it had to send: every entity
    /// in the view is then the server's state as of `tick`.
    pub complete: bool,
    /// Entities created (including ones re-created with a new type).
    pub created: u32,
    /// Entities updated.
    pub updated: u32,
    /// Entities removed.
    pub removed: u32,
}

impl Received {
    /// The sequence to send back to the server as an acknowledgement.
    #[must_use]
    pub const fn ack(&self) -> u32 {
        self.sequence
    }
}

#[derive(Clone, Debug)]
struct Held {
    sequence: u32,
    valid: bool,
    world: World,
}

/// The client half of snapshot replication.
///
/// Holds a small ring of decoded snapshots by sequence. Each packet names
/// its baseline; the receiver decodes it against that snapshot if it still
/// holds it and refuses precisely otherwise. The newest decoded snapshot
/// is the client's view of the world. Everything is validated: unknown
/// types, field values above their maximum, ids that overflow, counts over
/// the ceilings, deltas that land outside their field, a second spelling
/// of anything, and trailing bits. A refused packet changes nothing.
#[derive(Clone, Debug)]
pub struct SnapshotReceiver {
    schema: Schema,
    limits: Limits,
    ring: Vec<Held>,
    scratch: World,
    newest: Option<u32>,
    /// The epoch of the sender being followed.
    epoch: Option<u8>,
    /// Ids the last applied snapshot added to the client's view.
    created_ids: Vec<u32>,
    /// Ids the last applied snapshot took out of the client's view.
    removed_ids: Vec<u32>,
}

impl SnapshotReceiver {
    /// A receiver remembering `history` decoded snapshots. It should be
    /// larger than the sender's maximum baseline age.
    ///
    /// # Errors
    /// [`ReplicateConfigError`] when `history` is outside `2..=1024` or the limits
    /// are out of range.
    pub fn new(
        schema: &Schema,
        history: u32,
        limits: Limits,
    ) -> Result<Self, ReplicateConfigError> {
        if !(2..=super::MAX_HISTORY).contains(&history) {
            return Err(ReplicateConfigError {
                field: "history",
                reason: "must lie in 2..=1024",
            });
        }
        limits.validate()?;
        let ring = (0..history)
            .map(|_| Held {
                sequence: 0,
                valid: false,
                world: World::new(schema),
            })
            .collect();
        Ok(Self {
            schema: schema.clone(),
            limits,
            ring,
            scratch: World::new(schema),
            newest: None,
            epoch: None,
            created_ids: Vec::new(),
            removed_ids: Vec::new(),
        })
    }

    /// The newest decoded world, if any snapshot has been applied.
    #[must_use]
    pub fn world(&self) -> Option<&World> {
        self.snapshot(self.newest?)
    }

    /// The sequence of the newest applied snapshot.
    #[must_use]
    pub const fn newest_sequence(&self) -> Option<u32> {
        self.newest
    }

    /// A held decoded snapshot by sequence.
    #[must_use]
    pub fn snapshot(&self, sequence: u32) -> Option<&World> {
        let held = self.ring.get(self.slot(sequence))?;
        (held.valid && held.sequence == sequence).then_some(&held.world)
    }

    /// Forgets every held snapshot and the sender's epoch, so the next
    /// full snapshot of any epoch is accepted. Not needed when a new
    /// sender takes a newer epoch: that switch happens on its own.
    pub fn reset(&mut self) {
        for held in &mut self.ring {
            held.valid = false;
        }
        self.newest = None;
        self.epoch = None;
        self.created_ids.clear();
        self.removed_ids.clear();
    }

    /// The ids the last applied snapshot added to the client's view,
    /// ascending: what a client spawns. Relative to the newest view before
    /// it, not to the snapshot's baseline, so a creation resent while in
    /// flight is reported once. An entity whose type changed is in both
    /// this list and [`SnapshotReceiver::removed_ids`].
    #[must_use]
    pub fn created_ids(&self) -> &[u32] {
        &self.created_ids
    }

    /// The ids the last applied snapshot took out of the client's view,
    /// ascending: what a client destroys.
    #[must_use]
    pub fn removed_ids(&self) -> &[u32] {
        &self.removed_ids
    }

    /// The epoch of the sender being followed, once a snapshot is applied.
    #[must_use]
    pub const fn epoch(&self) -> Option<u8> {
        self.epoch
    }

    fn slot(&self, sequence: u32) -> usize {
        let len = u32::try_from(self.ring.len()).unwrap_or(u32::MAX).max(1);
        usize::try_from(sequence.checked_rem(len).unwrap_or(0)).unwrap_or(0)
    }

    /// Decodes and applies one snapshot.
    ///
    /// # Errors
    /// [`ReceiveError`]: a malformed packet, a stale one, or one whose
    /// baseline is not held. The receiver is unchanged on error.
    pub fn receive(&mut self, bytes: &[u8]) -> Result<Received, ReceiveError> {
        let mut r = BitReader::new(bytes, 0);
        let Opening {
            sequence,
            epoch,
            complete,
            switching,
        } = self.open(bytes.len(), &mut r)?;
        let (baseline, base, tick) = self.read_baseline(&mut r, sequence, switching)?;
        if !switching
            && let Some(newest) = self.world()
            && tick < newest.tick()
        {
            return Err(r
                .error(
                    "snapshot.tick",
                    DecodeErrorKind::Malformed {
                        reason: "the tick runs backwards from the newest snapshot",
                    },
                )
                .into());
        }
        let count = read_exp_golomb(
            &mut r,
            wire::COUNT_ORDER,
            u64::from(self.limits.max_entities),
            "snapshot.count",
        )?;
        let base_world = base
            .and_then(|slot| self.ring.get(slot))
            .map(|held| &held.world);
        let mut decoder = Decoder {
            schema: &self.schema,
            tick,
            complete,
            max_entities: usize::try_from(self.limits.max_entities).unwrap_or(usize::MAX),
            created: 0,
            updated: 0,
            removed: 0,
        };
        self.scratch.begin(tick);
        decoder.decode(&mut r, base_world, count, &mut self.scratch)?;
        r.finish("snapshot.end")?;
        let before_slot = self.newest.map(|newest| self.slot(newest));
        let before = before_slot
            .and_then(|slot| self.ring.get(slot))
            .filter(|held| held.valid)
            .map(|held| &held.world);
        diff_views(
            before,
            &self.scratch,
            &mut self.created_ids,
            &mut self.removed_ids,
        );
        if switching {
            for held in &mut self.ring {
                held.valid = false;
            }
        }
        let slot = self.slot(sequence);
        if let Some(held) = self.ring.get_mut(slot) {
            core::mem::swap(&mut held.world, &mut self.scratch);
            held.sequence = sequence;
            held.valid = true;
        }
        self.newest = Some(sequence);
        self.epoch = Some(epoch);
        Ok(Received {
            sequence,
            baseline,
            tick,
            complete,
            created: decoder.created,
            updated: decoder.updated,
            removed: decoder.removed,
        })
    }

    /// Reads the fixed start of the header and decides, from the epoch and
    /// the sequence, whether the snapshot can be applied at all.
    fn open(&self, length: usize, r: &mut BitReader<'_>) -> Result<Opening, ReceiveError> {
        let max_bytes = usize::try_from(self.limits.max_bytes).unwrap_or(usize::MAX);
        if length > max_bytes {
            return Err(DecodeError::new(
                0,
                "snapshot.length",
                DecodeErrorKind::OutOfRange {
                    value: length as u64,
                    min: 0,
                    max: u64::from(self.limits.max_bytes),
                },
            )
            .into());
        }
        let field_seq = r.bits(32, "snapshot.sequence")?;
        let sequence = u32::try_from(field_seq).unwrap_or(u32::MAX);
        let epoch = u8::try_from(r.bits(8, "snapshot.epoch")?).unwrap_or(u8::MAX);
        let complete = r.bool("snapshot.complete")?;
        // A newer epoch is a new sender: it starts over with a full
        // snapshot, and its sequence numbers start over with it.
        let switching = match self.epoch {
            None => true,
            Some(current) if current == epoch => false,
            Some(current) if epoch_is_newer(epoch, current) => true,
            Some(_) => {
                return Err(ReceiveError::Stale {
                    sequence,
                    newest: self.newest.unwrap_or(0),
                });
            }
        };
        if !switching
            && let Some(newest) = self.newest
            && sequence <= newest
        {
            return Err(ReceiveError::Stale { sequence, newest });
        }
        Ok(Opening {
            sequence,
            epoch,
            complete,
            switching,
        })
    }

    /// Reads the baseline part of the header: the baseline's sequence (if
    /// any), its ring slot, and the snapshot's tick.
    fn read_baseline(
        &self,
        r: &mut BitReader<'_>,
        sequence: u32,
        switching: bool,
    ) -> Result<(Option<u32>, Option<usize>, u64), ReceiveError> {
        if !r.bool("snapshot.has_baseline")? {
            let tick = r.bits(64, "snapshot.tick")?;
            return Ok((None, None, tick));
        }
        // The age is at least one, so a baseline is always older than the
        // snapshot written against it, and never before sequence zero.
        let age = read_exp_golomb(
            r,
            wire::AGE_ORDER,
            u64::from(sequence.saturating_sub(1)),
            "snapshot.baseline_age",
        )?;
        if sequence == 0 {
            return Err(r
                .error(
                    "snapshot.baseline_age",
                    DecodeErrorKind::Malformed {
                        reason: "the first sequence cannot have a baseline",
                    },
                )
                .into());
        }
        let age = u32::try_from(age).unwrap_or(u32::MAX).saturating_add(1);
        let baseline = sequence.saturating_sub(age);
        let slot = self.slot(baseline);
        let base_tick = match self.ring.get(slot) {
            Some(held) if !switching && held.valid && held.sequence == baseline => {
                held.world.tick()
            }
            _ => return Err(ReceiveError::MissingBaseline { sequence, baseline }),
        };
        let at = r
            .error("snapshot.tick", DecodeErrorKind::NonZeroPadding)
            .offset;
        let delta = read_exp_golomb(r, wire::TICK_ORDER, u64::MAX, "snapshot.tick")?;
        let tick = base_tick.checked_add(delta).ok_or(DecodeError::new(
            at,
            "snapshot.tick",
            DecodeErrorKind::OutOfRange {
                value: delta,
                min: 0,
                max: u64::MAX.saturating_sub(base_tick),
            },
        ))?;
        Ok((Some(baseline), Some(slot), tick))
    }

    /// A fingerprint of every held snapshot and the newest sequence.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut digest = Digest::new();
        digest.write_u64(self.schema.digest());
        digest.write_bool(self.newest.is_some());
        digest.write_u32(self.newest.unwrap_or(0));
        digest.write_bool(self.epoch.is_some());
        digest.write_u8(self.epoch.unwrap_or(0));
        for held in &self.ring {
            digest.write_bool(held.valid);
            if held.valid {
                digest.write_u32(held.sequence);
                held.world.write_digest(&mut digest);
            }
        }
        digest.finish()
    }
}

/// The ids `after` holds and `before` does not (or holds with another
/// type), and the reverse.
fn diff_views(
    before: Option<&World>,
    after: &World,
    created: &mut Vec<u32>,
    removed: &mut Vec<u32>,
) {
    created.clear();
    removed.clear();
    let entry = |index: usize| before.and_then(|world| world.entry(index));
    let (mut a, mut b) = (0usize, 0usize);
    loop {
        match (entry(a), after.entry(b)) {
            (None, None) => break,
            (Some(old), Some(new)) if old.id == new.id => {
                if old.ty != new.ty {
                    removed.push(old.id);
                    created.push(new.id);
                }
                a = a.saturating_add(1);
                b = b.saturating_add(1);
            }
            (Some(old), Some(new)) if old.id < new.id => {
                removed.push(old.id);
                a = a.saturating_add(1);
            }
            (Some(old), None) => {
                removed.push(old.id);
                a = a.saturating_add(1);
            }
            (_, Some(new)) => {
                created.push(new.id);
                b = b.saturating_add(1);
            }
        }
    }
}

/// The fixed start of a snapshot header, read.
struct Opening {
    sequence: u32,
    epoch: u8,
    complete: bool,
    /// Whether the snapshot starts a newer epoch.
    switching: bool,
}

/// Whether epoch `candidate` is ahead of `current` in serial-number order.
const fn epoch_is_newer(candidate: u8, current: u8) -> bool {
    let ahead = candidate.wrapping_sub(current);
    ahead >= 1 && ahead <= 127
}

/// The body decoder: merges the baseline with the records.
struct Decoder<'a> {
    schema: &'a Schema,
    /// The snapshot's tick: the stamp of every entity it writes.
    tick: u64,
    /// Whether nothing was deferred, so every entity is stamped `tick`.
    complete: bool,
    max_entities: usize,
    created: u32,
    updated: u32,
    removed: u32,
}

impl Decoder<'_> {
    fn decode(
        &mut self,
        r: &mut BitReader<'_>,
        base: Option<&World>,
        count: u64,
        out: &mut World,
    ) -> Result<(), DecodeError> {
        let mut b = 0usize;
        let mut previous: Option<u32> = None;
        let entry = |index: usize| base.and_then(|world| world.entry(index));
        for _ in 0..count {
            let at = r.error("entity.id", DecodeErrorKind::NonZeroPadding).offset;
            let gap = read_exp_golomb(r, wire::ID_ORDER, u64::from(u32::MAX), "entity.id")?;
            let id = wire::id_after(previous, gap).ok_or(DecodeError::new(
                at,
                "entity.id",
                DecodeErrorKind::OutOfRange {
                    value: gap,
                    min: 0,
                    max: u64::from(wire::id_gap(previous, u32::MAX)),
                },
            ))?;
            previous = Some(id);
            while let Some(e) = entry(b).filter(|e| e.id < id) {
                self.keep(r, out, e)?;
                b = b.saturating_add(1);
            }
            if let Some(e) = entry(b).filter(|e| e.id == id) {
                b = b.saturating_add(1);
                self.change(r, out, e)?;
            } else {
                let ty = self.read_type(r)?;
                self.read_whole(r, out, id, ty)?;
                self.created = self.created.saturating_add(1);
            }
        }
        while let Some(e) = entry(b) {
            self.keep(r, out, e)?;
            b = b.saturating_add(1);
        }
        Ok(())
    }

    /// Copies a baseline entity the snapshot leaves alone.
    fn keep(
        &self,
        r: &BitReader<'_>,
        out: &mut World,
        e: EntityRef<'_>,
    ) -> Result<(), DecodeError> {
        self.room(r, out)?;
        let since = if self.complete { self.tick } else { e.since };
        out.push_trusted(e.id, e.ty, since, e.values);
        Ok(())
    }

    fn room(&self, r: &BitReader<'_>, out: &World) -> Result<(), DecodeError> {
        if out.len() >= self.max_entities {
            return Err(r.error(
                "snapshot.entities",
                DecodeErrorKind::OutOfRange {
                    value: out.len().saturating_add(1) as u64,
                    min: 0,
                    max: self.max_entities as u64,
                },
            ));
        }
        Ok(())
    }

    /// An update, removal or re-creation of a baseline entity.
    fn change(
        &mut self,
        r: &mut BitReader<'_>,
        out: &mut World,
        e: EntityRef<'_>,
    ) -> Result<(), DecodeError> {
        if !r.bool("entity.op")? {
            self.update(r, out, e)?;
            self.updated = self.updated.saturating_add(1);
            return Ok(());
        }
        if !r.bool("entity.op")? {
            self.removed = self.removed.saturating_add(1);
            return Ok(());
        }
        let at = r
            .error("entity.type", DecodeErrorKind::NonZeroPadding)
            .offset;
        let ty = self.read_type(r)?;
        if ty == e.ty {
            return Err(DecodeError::new(
                at,
                "entity.type",
                DecodeErrorKind::Malformed {
                    reason: "a re-creation keeps the type it replaces",
                },
            ));
        }
        self.read_whole(r, out, e.id, ty)?;
        self.created = self.created.saturating_add(1);
        Ok(())
    }

    fn read_type(&self, r: &mut BitReader<'_>) -> Result<EntityType, DecodeError> {
        let at = r
            .error("entity.type", DecodeErrorKind::NonZeroPadding)
            .offset;
        let raw = r.bits(self.schema.type_bits(), "entity.type")?;
        u16::try_from(raw)
            .ok()
            .map(EntityType::new)
            .filter(|ty| self.schema.fields(*ty).is_some())
            .ok_or(DecodeError::new(
                at,
                "entity.type",
                DecodeErrorKind::UnknownTag { value: raw },
            ))
    }

    /// A created entity: every field whole.
    fn read_whole(
        &self,
        r: &mut BitReader<'_>,
        out: &mut World,
        id: u32,
        ty: EntityType,
    ) -> Result<(), DecodeError> {
        let fields = self.schema.fields(ty).unwrap_or_default();
        let mut values = [0u64; MAX_FIELDS];
        for (spec, value) in fields.iter().zip(values.iter_mut()) {
            *value = read_value(r, spec, "field.value")?;
        }
        self.room(r, out)?;
        out.push_trusted(
            id,
            ty,
            self.tick,
            values.get(..fields.len()).unwrap_or_default(),
        );
        Ok(())
    }

    /// An updated entity: a changed bit per field, then a delta or a value.
    /// An update that changes no field is a touch: the baseline's values,
    /// restamped with this snapshot's tick.
    fn update(
        &self,
        r: &mut BitReader<'_>,
        out: &mut World,
        e: EntityRef<'_>,
    ) -> Result<(), DecodeError> {
        let fields = self.schema.fields(e.ty).unwrap_or_default();
        let mut values = [0u64; MAX_FIELDS];
        for (spec, (value, &old)) in fields.iter().zip(values.iter_mut().zip(e.values)) {
            *value = old;
            if r.bool("field.changed")? {
                *value = read_change(r, spec, old)?;
            }
        }
        self.room(r, out)?;
        out.push_trusted(
            e.id,
            e.ty,
            self.tick,
            values.get(..fields.len()).unwrap_or_default(),
        );
        Ok(())
    }
}

/// A whole field value, refused above the field's maximum.
fn read_value(
    r: &mut BitReader<'_>,
    spec: &FieldSpec,
    field: &'static str,
) -> Result<u64, DecodeError> {
    r.bits_in(spec.bits(), field, 0, spec.max())
}

/// A changed field: a delta when the field has one and the sender chose
/// it, the whole value otherwise. Only the shortest spelling is accepted.
fn read_change(r: &mut BitReader<'_>, spec: &FieldSpec, old: u64) -> Result<u64, DecodeError> {
    let malformed =
        |r: &BitReader<'_>, field, reason| r.error(field, DecodeErrorKind::Malformed { reason });
    if let Some(delta_bits) = spec.delta_bits()
        && r.bool("field.coding")?
    {
        let at = r
            .error("field.delta", DecodeErrorKind::NonZeroPadding)
            .offset;
        let delta = r.signed(delta_bits, "field.delta")?;
        if delta == 0 {
            return Err(malformed(
                r,
                "field.delta",
                "a zero delta on a changed field",
            ));
        }
        let value = spec.apply_delta(old, delta);
        if value > spec.max() {
            return Err(DecodeError::new(
                at,
                "field.delta",
                DecodeErrorKind::OutOfRange {
                    value,
                    min: 0,
                    max: spec.max(),
                },
            ));
        }
        return Ok(value);
    }
    let value = read_value(r, spec, "field.value")?;
    if value == old {
        return Err(malformed(
            r,
            "field.value",
            "an unchanged field marked changed",
        ));
    }
    if spec.delta(old, value).is_some() {
        return Err(malformed(
            r,
            "field.value",
            "a whole value where a delta fits",
        ));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_delta_cannot_exceed_a_fields_declared_maximum() {
        let field = FieldSpec::new(4)
            .unwrap()
            .with_delta(2)
            .unwrap()
            .with_max(9)
            .unwrap();
        // Delta coding, then +1 as a two-bit signed value.
        let mut r = BitReader::new(&[3], 8);
        let err = read_change(&mut r, &field, 9).unwrap_err();
        assert_eq!(err.field, "field.delta");
        assert_eq!(err.offset, 8);
        assert!(matches!(
            err.kind,
            DecodeErrorKind::OutOfRange {
                value: 10,
                max: 9,
                ..
            }
        ));
    }
}
