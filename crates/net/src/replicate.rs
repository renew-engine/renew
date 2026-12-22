//! State replication: quantised, schema-driven entity snapshots, delta
//! coded per client against what that client has acknowledged, and
//! smoothed on arrival.
//!
//! Where lockstep sends inputs and trusts every peer to simulate, this
//! module sends *state* from an authoritative server to clients that only
//! display it (or predict against it). The pieces, in the order data flows:
//!
//! - **Quantisation** ([`RangeQuantizer`], [`SignedQuantizer`],
//!   [`Vec3Quantizer`], [`UnitVec3Quantizer`], [`QuatQuantizer`]): fixed
//!   point values to small unsigned codes and back, by integer arithmetic
//!   with a documented worst-case error.
//! - **Schema and world** ([`Schema`], [`FieldSpec`], [`World`]): an
//!   entity type is an ordered list of fields, each a width in bits with
//!   an optional short delta width; a world is the entities of one tick,
//!   sorted by id, with their quantised values.
//! - **Sending** ([`SnapshotSender`], one per client): writes each tick's
//!   world as a delta against the newest snapshot the client acknowledged
//!   (a full snapshot when there is none or it is too old), choosing
//!   entities by accumulated priority under a byte budget and dropping
//!   entities the [`Interest`] hook calls irrelevant.
//! - **Receiving** ([`SnapshotReceiver`]): decodes against the baseline a
//!   packet names, refusing precisely when it is not held, and yields the
//!   client's view of the world and the sequence to acknowledge.
//! - **Playback** ([`PlaybackClock`], [`SampleTrack`]): one clock per
//!   connection, fed by every snapshot's arrival, trails the newest
//!   snapshot by a delay adapted to measured jitter; one track per entity
//!   holds its samples by tick and is read on that shared clock, so all
//!   entities are drawn at the same instant. [`InterpolationBuffer`] is
//!   the two together, for a single value with a stream of its own.
//!
//! # Wire format
//!
//! A snapshot is one bit-packed record, least significant bit first,
//! with exactly one spelling for anything it carries:
//!
//! | Field | Width |
//! |---|---|
//! | sequence | 32 bits |
//! | epoch | 8 bits |
//! | complete (nothing deferred) | 1 bit |
//! | has baseline | 1 bit |
//! | baseline age − 1 | exp-Golomb order 0 (with a baseline) |
//! | tick − baseline tick | exp-Golomb order 2 (with a baseline) |
//! | tick | 64 bits (without one) |
//! | record count | exp-Golomb order 2 |
//! | records | ascending id |
//! | padding | zero bits to the byte |
//!
//! Each record starts with the gap from the previous record's id (order
//! 0). An id the baseline holds is followed by `0` (update), `10`
//! (remove) or `11` (re-create with a new type, then the type and every
//! field); an id it does not hold is a creation (the type and every
//! field). An update carries a changed bit per field; a changed field with
//! a delta width carries `1` and the signed difference when it fits, `0`
//! and the whole value when it does not. An update that changes no field
//! is a *touch*. Entities the baseline holds and the record list skips
//! are unchanged.
//!
//! # Freshness
//!
//! Under a tight budget some entities are deferred and keep their
//! baseline state, which can be older than a write the client already
//! decoded from a snapshot still in flight. So every entity carries
//! [`EntityRef::since`], the tick its values are the server's state as
//! of: written entities take the snapshot's tick, everything else keeps
//! its baseline's stamp, unless the snapshot deferred nothing (its
//! complete bit), when every entity takes its tick. Both ends compute it
//! the same way. A client that
//! keeps, per entity, the state with the newest stamp (a [`SampleTrack`]
//! keyed by `since` does exactly that) never moves an entity backwards, and
//! a stopped entity keeps getting fresh samples, so it is drawn where it
//! stopped rather than extrapolated past it. A touch restamps an entity whose value went back
//! to its baseline's after a write in flight, and is resent until the
//! client acknowledges a view that includes it.
//!
//! The caller moves the bytes: this module never sees a socket, and the
//! acknowledgement (a sequence number) travels however the caller likes.

mod bits;
mod interpolate;
mod quantize;
mod receive;
mod schema;
mod send;

use core::fmt;

pub use interpolate::{
    Interpolate, InterpolationBuffer, InterpolationConfig, PlaybackClock, Pushed, Sample,
    SampleKind, SampleTrack,
};
pub use quantize::{
    QuantizeError, QuatQuantizer, RangeQuantizer, SignedQuantizer, UnitVec3Quantizer,
    Vec3Quantizer, field_to_signed, signed_to_field,
};
pub use receive::{ReceiveError, Received, SnapshotReceiver};
pub use schema::{
    EntityRef, EntityType, FieldSpec, MAX_FIELDS, MAX_TYPES, Schema, SchemaError, World, WorldError,
};
pub use send::{
    AckOutcome, Everything, Interest, SendReport, SenderConfig, SnapshotSendError, SnapshotSender,
};

/// The most snapshots a sender or receiver may remember.
pub const MAX_HISTORY: u32 = 1024;

/// A configuration value out of range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReplicateConfigError {
    /// The field at fault.
    pub field: &'static str,
    /// What it must satisfy.
    pub reason: &'static str,
}

impl fmt::Display for ReplicateConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.field, self.reason)
    }
}

impl core::error::Error for ReplicateConfigError {}

/// Hard ceilings on one snapshot, enforced by the sender when it writes and
/// by the receiver when it reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most entities a client may hold, and so the most records one
    /// snapshot may carry.
    pub max_entities: u32,
    /// The most bytes one snapshot may take.
    pub max_bytes: u32,
}

impl Limits {
    /// Four thousand entities and the 1200-byte path floor.
    pub const DEFAULT: Self = Self {
        max_entities: 4096,
        max_bytes: 1200,
    };

    fn validate(self) -> Result<(), ReplicateConfigError> {
        if self.max_entities == 0 || self.max_entities > 1 << 20 {
            return Err(ReplicateConfigError {
                field: "max_entities",
                reason: "must lie in 1..=1048576",
            });
        }
        if self.max_bytes < 16 || self.max_bytes > 1 << 20 {
            return Err(ReplicateConfigError {
                field: "max_bytes",
                reason: "must lie in 16..=1048576",
            });
        }
        Ok(())
    }
}

impl Default for Limits {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Constants and id arithmetic shared by the writer and the reader.
mod wire {
    /// Exp-Golomb order of the record count.
    pub(super) const COUNT_ORDER: u32 = 2;
    /// Exp-Golomb order of the baseline age.
    pub(super) const AGE_ORDER: u32 = 0;
    /// Exp-Golomb order of the tick delta.
    pub(super) const TICK_ORDER: u32 = 2;
    /// Exp-Golomb order of an entity id gap.
    pub(super) const ID_ORDER: u32 = 0;
    /// The cheapest record: a one-bit gap and a two-bit removal.
    pub(super) const MIN_RECORD_BITS: i64 = 3;

    /// The gap written before `id`: ids strictly ascend, so the gap counts
    /// the ids skipped.
    pub(super) const fn id_gap(previous: Option<u32>, id: u32) -> u32 {
        match previous {
            None => id,
            Some(previous) => id.saturating_sub(previous).saturating_sub(1),
        }
    }

    /// The id a gap names, or `None` past `u32::MAX`.
    pub(super) fn id_after(previous: Option<u32>, gap: u64) -> Option<u32> {
        let gap = u32::try_from(gap).ok()?;
        match previous {
            None => Some(gap),
            Some(previous) => previous.checked_add(1)?.checked_add(gap),
        }
    }
}
