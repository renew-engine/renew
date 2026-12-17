//! Typed event channels.
//!
//! A channel is double-buffered: an event stays readable through the tick it
//! was sent in and the one after, so every system sees it exactly once
//! whatever order the systems run in. Events are read in the order they were
//! sent. Nothing ages except at the end of a tick ([`World::end_tick`]).

use core::any::Any;
use core::cell::{Ref, RefCell};
use core::cmp::Ordering;
use core::marker::PhantomData;
use std::collections::BinaryHeap;

use crate::codec::{Component, DecodeError, Encode, Reader, Writer, reserve_for};
use crate::world::{ChannelOps, PARKED_SCHEDULES, RegisterError, ResourceOps, World};

/// An event waiting for its tick. Ordered so that the soonest — and among
/// those due on the same tick, the first scheduled — is the heap's greatest.
#[derive(Clone)]
struct Delayed<E> {
    due: u64,
    /// Order of scheduling, unique per channel.
    sequence: u64,
    event: E,
}

impl<E> Delayed<E> {
    const fn key(&self) -> (u64, u64) {
        (self.due, self.sequence)
    }
}

impl<E> PartialEq for Delayed<E> {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl<E> Eq for Delayed<E> {}

impl<E> PartialOrd for Delayed<E> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<E> Ord for Delayed<E> {
    fn cmp(&self, other: &Self) -> Ordering {
        other.key().cmp(&self.key())
    }
}

/// The buffers behind one event type. Stored as a resource; games reach it
/// through [`World::send`], [`World::events`] and [`EventReader`].
pub struct Events<E> {
    /// Events from the tick before the current one.
    previous: Vec<E>,
    current: Vec<E>,
    /// The sequence number of `previous[0]`. Every event has one: its place
    /// in the order the channel has ever been sent to.
    first_id: u64,
    /// Sent through `&World` and not yet folded into `current`.
    incoming: RefCell<Vec<E>>,
    /// Events scheduled for a later tick, soonest on top. A heap, so a
    /// channel with many thousands waiting pays only for the ones that are
    /// due.
    delayed: BinaryHeap<Delayed<E>>,
    /// The sequence number the next scheduled event will take.
    next_sequence: u64,
    /// `(due tick, event)` scheduled through `&World`, not yet in the heap.
    incoming_delayed: RefCell<Vec<(u64, E)>>,
    /// Per scheduled system, by its position in the schedule: the sequence
    /// number of the first event it has not been given. Sorted by system.
    readers: RefCell<Vec<(u32, u64)>>,
    /// The read positions of schedules the world ran before the current
    /// one, by schedule signature, the most recently left first; at most
    /// [`PARKED_SCHEDULES`]. Taken back when that schedule runs again.
    parked: Vec<(u64, Vec<(u32, u64)>)>,
}

impl<E> Default for Events<E> {
    fn default() -> Self {
        Self {
            previous: Vec::new(),
            current: Vec::new(),
            first_id: 0,
            incoming: RefCell::new(Vec::new()),
            delayed: BinaryHeap::new(),
            next_sequence: 0,
            incoming_delayed: RefCell::new(Vec::new()),
            readers: RefCell::new(Vec::new()),
            parked: Vec::new(),
        }
    }
}

impl<E> Events<E> {
    /// Empty the channel, keeping its buffers: what a fresh channel holds.
    fn clear(&mut self) {
        self.previous.clear();
        self.current.clear();
        self.first_id = 0;
        self.incoming.get_mut().clear();
        self.delayed.clear();
        self.next_sequence = 0;
        self.incoming_delayed.get_mut().clear();
        self.readers.get_mut().clear();
        self.parked.clear();
    }

    /// The world moved from the schedule `leaving` to `joining`: park the
    /// current read positions under `leaving` and take back `joining`'s, or
    /// start from none.
    fn switch_readers(&mut self, leaving: u64, joining: u64) {
        let current = core::mem::take(self.readers.get_mut());
        let resumed = self
            .parked
            .iter()
            .position(|(signature, _)| *signature == joining)
            .map(|at| self.parked.remove(at).1);
        if leaving != 0 {
            self.parked.insert(0, (leaving, current));
            self.parked.truncate(PARKED_SCHEDULES);
        }
        *self.readers.get_mut() = resumed.unwrap_or_default();
    }

    fn schedule(&mut self, due: u64, event: E) {
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        self.delayed.push(Delayed {
            due,
            sequence,
            event,
        });
    }

    /// Fold events sent through `&World` into the readable buffers.
    fn flush(&mut self) {
        self.current.append(self.incoming.get_mut());
        let mut scheduled = core::mem::take(self.incoming_delayed.get_mut());
        for (due, event) in scheduled.drain(..) {
            self.schedule(due, event);
        }
        // Hand the buffer back so its allocation is reused.
        *self.incoming_delayed.get_mut() = scheduled;
    }

    /// End a tick: retire the older buffer, then deliver every delayed event
    /// due by `tick` — by due tick, then in the order scheduled.
    fn update(&mut self, tick: u64) {
        self.flush();
        self.first_id = self.first_id.saturating_add(self.previous.len() as u64);
        self.previous.clear();
        core::mem::swap(&mut self.previous, &mut self.current);
        while self.delayed.peek().is_some_and(|next| next.due <= tick) {
            self.current
                .extend(self.delayed.pop().map(|next| next.event));
        }
    }

    /// One past the sequence number of the newest readable event.
    fn end_id(&self) -> u64 {
        self.first_id
            .saturating_add((self.previous.len() + self.current.len()) as u64)
    }

    /// The sequence number of the first event a scheduled system has not
    /// been given; when `advance`, the system is then counted as having been
    /// given everything readable now.
    fn position(&self, system: u32, advance: bool) -> u64 {
        let Ok(mut readers) = self.readers.try_borrow_mut() else {
            return 0;
        };
        let end = self.end_id();
        match readers.binary_search_by_key(&system, |reader| reader.0) {
            Ok(found) => readers.get_mut(found).map_or(0, |reader| {
                let from = reader.1;
                if advance {
                    reader.1 = end;
                }
                from
            }),
            Err(at) => {
                if advance {
                    readers.insert(at, (system, end));
                }
                0
            }
        }
    }

    /// The readable events from sequence number `from_id` on, oldest first.
    fn since(&self, from_id: u64) -> impl Iterator<Item = &E> + '_ {
        let skip = usize::try_from(from_id.saturating_sub(self.first_id)).unwrap_or(usize::MAX);
        self.previous.iter().chain(&self.current).skip(skip)
    }

    /// How many events are readable.
    #[must_use]
    pub fn len(&self) -> usize {
        self.previous.len() + self.current.len()
    }

    /// Whether no event is readable.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// How many delayed events are waiting for their tick.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.delayed.len()
            + self
                .incoming_delayed
                .try_borrow()
                .map_or(0, |incoming| incoming.len())
    }
}

/// A copy with everything sent through `&World` already folded into the
/// readable buffers.
impl<E: Clone> Clone for Events<E> {
    fn clone(&self) -> Self {
        let mut copy = Self {
            previous: self.previous.clone(),
            current: self.current.clone(),
            first_id: self.first_id,
            incoming: RefCell::new(Vec::new()),
            delayed: self.delayed.clone(),
            next_sequence: self.next_sequence,
            incoming_delayed: RefCell::new(Vec::new()),
            readers: RefCell::new(
                self.readers
                    .try_borrow()
                    .map(|readers| readers.clone())
                    .unwrap_or_default(),
            ),
            parked: self.parked.clone(),
        };
        if let Ok(incoming) = self.incoming.try_borrow() {
            copy.current.extend(incoming.iter().cloned());
        }
        if let Ok(incoming) = self.incoming_delayed.try_borrow() {
            for (due, event) in incoming.iter() {
                copy.schedule(*due, event.clone());
            }
        }
        copy
    }

    /// The same copy, made in place: the buffers this channel already has
    /// are reused, so a rollback into a channel of working size allocates
    /// nothing (beyond what cloning an event itself allocates).
    fn clone_from(&mut self, source: &Self) {
        self.previous.clone_from(&source.previous);
        self.current.clone_from(&source.current);
        self.first_id = source.first_id;
        self.incoming.get_mut().clear();
        if let Ok(incoming) = source.incoming.try_borrow() {
            self.current.extend(incoming.iter().cloned());
        }
        self.delayed.clone_from(&source.delayed);
        self.next_sequence = source.next_sequence;
        self.incoming_delayed.get_mut().clear();
        if let Ok(incoming) = source.incoming_delayed.try_borrow() {
            for (due, event) in incoming.iter() {
                self.schedule(*due, event.clone());
            }
        }
        match source.readers.try_borrow() {
            Ok(readers) => self.readers.get_mut().clone_from(&readers),
            Err(_) => self.readers.get_mut().clear(),
        }
        self.parked.clone_from(&source.parked);
    }
}

fn encode_list<E: Component>(first: &[E], second: &[E], out: &mut Writer) {
    out.len_prefix(first.len() + second.len());
    for event in first.iter().chain(second) {
        event.encode(out);
    }
}

fn decode_list<E: Component>(input: &mut Reader<'_>, revision: u32) -> Result<Vec<E>, DecodeError> {
    let count = input.u32()? as usize;
    let mut list = Vec::with_capacity(reserve_for(count));
    for _ in 0..count {
        let before = input.remaining();
        list.push(E::decode_revision(input, revision)?);
        crate::codec::refuse_endless_empties(before, input.remaining(), count)?;
    }
    Ok(list)
}

/// The stored form of a channel: what is unread, what is still to come, and
/// where each scheduled system has read up to. Events sent but not yet
/// folded in are written exactly as a flush would fold them — readable ones
/// after the current buffer, delayed ones merged into the waiting list under
/// the sequence numbers they would take — and the waiting ones in delivery
/// order, so the bytes are a function of the channel's logical state alone:
/// not of when it was last flushed, nor of how the heap is laid out.
fn encode_channel<E: Component>(events: &Events<E>, out: &mut Writer) {
    out.u32(E::REVISION);
    out.u64(events.first_id);
    encode_list(&events.previous, &[], out);
    match events.incoming.try_borrow() {
        Ok(incoming) => encode_list(&events.current, &incoming, out),
        Err(_) => encode_list(&events.current, &[], out),
    }
    let incoming = events.incoming_delayed.try_borrow().ok();
    let unscheduled = incoming.as_deref().map_or(&[][..], Vec::as_slice);
    // A flush schedules the unflushed ones in send order from
    // `next_sequence` on; give them those keys here and merge.
    let mut waiting: Vec<((u64, u64), &E)> = events
        .delayed
        .iter()
        .map(|delayed| (delayed.key(), &delayed.event))
        .chain(
            unscheduled
                .iter()
                .zip(0_u64..)
                .map(|((due, event), offset)| {
                    ((*due, events.next_sequence.saturating_add(offset)), event)
                }),
        )
        .collect();
    waiting.sort_unstable_by_key(|(key, _)| *key);
    out.len_prefix(waiting.len());
    for ((due, _), event) in waiting {
        out.u64(due);
        event.encode(out);
    }
    out.len_prefix(events.parked.len());
    for (signature, readers) in &events.parked {
        out.u64(*signature);
        encode_readers(readers, out);
    }
    let readers = events.readers.try_borrow().ok();
    encode_readers(readers.as_deref().map_or(&[][..], Vec::as_slice), out);
}

fn encode_readers(readers: &[(u32, u64)], out: &mut Writer) {
    out.len_prefix(readers.len());
    for (system, next) in readers {
        out.u32(*system);
        out.u64(*next);
    }
}

/// One table of read positions, each checked against `end`, the sequence
/// number one past the newest readable event.
fn decode_readers(input: &mut Reader<'_>, end: u64) -> Result<Vec<(u32, u64)>, DecodeError> {
    let count = input.count(12)?;
    let mut readers: Vec<(u32, u64)> = Vec::with_capacity(reserve_for(count));
    for _ in 0..count {
        let reader = (input.u32()?, input.u64()?);
        // A position past the end would hide events yet to be sent; out of
        // order, the lookup would miss it.
        if reader.1 > end || readers.last().is_some_and(|last| last.0 >= reader.0) {
            return Err(DecodeError::Invalid(
                "event read positions that cannot occur",
            ));
        }
        readers.push(reader);
    }
    Ok(readers)
}

fn decode_channel<E: Component>(input: &mut Reader<'_>) -> Result<Events<E>, DecodeError> {
    let revision = input.u32()?;
    let mut events = Events {
        first_id: input.u64()?,
        previous: decode_list(input, revision)?,
        current: decode_list(input, revision)?,
        ..Events::default()
    };
    let readable = (events.previous.len() + events.current.len()) as u64;
    let end = events
        .first_id
        .checked_add(readable)
        .ok_or(DecodeError::Invalid("event sequence numbers that overflow"))?;
    // Stored in delivery order, so scheduling them again in that order
    // reproduces it.
    let waiting = input.count(8)?;
    for _ in 0..waiting {
        let due = input.u64()?;
        events.schedule(due, E::decode_revision(input, revision)?);
    }
    let parked = input.count(12)?;
    if parked > PARKED_SCHEDULES {
        return Err(DecodeError::Invalid("more parked schedules than are kept"));
    }
    for _ in 0..parked {
        let signature = input.u64()?;
        let readers = decode_readers(input, end)?;
        if signature == 0 || events.parked.iter().any(|(other, _)| *other == signature) {
            return Err(DecodeError::Invalid("a parked schedule that cannot occur"));
        }
        events.parked.push((signature, readers));
    }
    *events.readers.get_mut() = decode_readers(input, end)?;
    Ok(events)
}

/// A set of events borrowed from a channel. Iterate it with
/// [`EventBatch::iter`].
///
/// While a batch is alive, events of the same type sent through the world are
/// held back: they become readable once the batch is dropped.
pub struct EventBatch<'w, E> {
    events: Option<Ref<'w, Events<E>>>,
    /// Only events with at least this sequence number.
    from_id: u64,
}

impl<E> EventBatch<'_, E> {
    /// The events, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &E> + '_ {
        let from_id = self.from_id;
        self.events
            .as_deref()
            .into_iter()
            .flat_map(move |events| events.since(from_id))
    }

    /// How many events are in the batch.
    #[must_use]
    pub fn len(&self) -> usize {
        self.iter().count()
    }

    /// Whether the batch holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.iter().next().is_none()
    }
}

/// A position in an event channel: reads each event once, however often it is
/// asked.
///
/// For code that is not a scheduled system (a scheduled system has a
/// position of its own behind [`World::events`]). A reader is plain data:
/// keep one that the simulation depends on inside a described resource, so a
/// rollback or a restore takes it back with the world. One kept anywhere
/// else — captured by a closure, say — stays where it was while the world
/// goes back, and misses whatever the world then sends again.
pub struct EventReader<E> {
    next_id: u64,
    marker: PhantomData<fn() -> E>,
}

impl<E> Default for EventReader<E> {
    fn default() -> Self {
        Self::new()
    }
}

impl<E> Clone for EventReader<E> {
    fn clone(&self) -> Self {
        Self {
            next_id: self.next_id,
            marker: PhantomData,
        }
    }
}

impl<E> core::fmt::Debug for EventReader<E> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("EventReader")
            .field("next_id", &self.next_id)
            .finish()
    }
}

impl<E> EventReader<E> {
    /// A reader that has read nothing: its first read yields everything still
    /// buffered.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next_id: 0,
            marker: PhantomData,
        }
    }
}

impl<E: 'static> EventReader<E> {
    /// The events sent since this reader last read, oldest first. The reader
    /// moves past them.
    pub fn read<'w>(&mut self, world: &'w World) -> EventBatch<'w, E> {
        world.flush_channel::<E>();
        let events = world.resource::<Events<E>>();
        // A position past the end means the world was rolled back under
        // this reader; start from the end rather than skip what comes next.
        let end_id = events
            .as_ref()
            .map_or(self.next_id, |events| events.end_id());
        let from_id = self.next_id.min(end_id);
        self.next_id = end_id;
        EventBatch { events, from_id }
    }

    /// Move past everything sent so far without reading it.
    pub fn skip(&mut self, world: &World) {
        let _ = self.read(world);
    }
}

impl<E> Encode for EventReader<E> {
    fn encode(&self, out: &mut Writer) {
        out.u64(self.next_id);
    }

    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self {
            next_id: input.u64()?,
            marker: PhantomData,
        })
    }
}

fn flush_any<E: 'static>(any: &mut dyn Any) {
    if let Some(events) = any.downcast_mut::<Events<E>>() {
        events.flush();
    }
}

fn update_any<E: 'static>(any: &mut dyn Any, tick: u64) {
    if let Some(events) = any.downcast_mut::<Events<E>>() {
        events.update(tick);
    }
}

fn switch_readers_any<E: 'static>(any: &mut dyn Any, leaving: u64, joining: u64) {
    if let Some(events) = any.downcast_mut::<Events<E>>() {
        events.switch_readers(leaving, joining);
    }
}

fn clear_any<E: 'static>(any: &mut dyn Any) {
    if let Some(events) = any.downcast_mut::<Events<E>>() {
        events.clear();
    }
}

fn copy_channel<E: Clone + 'static>(source: &dyn Any, target: &mut dyn Any) -> bool {
    match (
        source.downcast_ref::<Events<E>>(),
        target.downcast_mut::<Events<E>>(),
    ) {
        (Some(source), Some(target)) => {
            target.clone_from(source);
            true
        }
        _ => false,
    }
}

impl World {
    /// Open a channel for events of type `E`. Events sent before a channel
    /// exists are dropped, so open channels during setup.
    pub fn add_event<E: 'static>(&mut self) {
        if !self.has_resource::<Events<E>>() {
            self.insert_resource(Events::<E>::default());
        }
        self.resource_entry_mut::<Events<E>>().channel = Some(ChannelOps {
            flush: flush_any::<E>,
            update: update_any::<E>,
            switch_readers: switch_readers_any::<E>,
            empty: || Box::new(Events::<E>::default()),
            clear: clear_any::<E>,
        });
    }

    /// Open a channel whose contents are part of snapshots, digests and
    /// clones, under the name `events:` followed by `E::NAME`.
    ///
    /// # Errors
    ///
    /// [`RegisterError::NameTaken`] when another event type (or a resource)
    /// already holds that name; no channel is opened.
    pub fn register_event<E: Component>(&mut self) -> Result<(), RegisterError> {
        let name = format!("events:{}", E::NAME);
        self.claim_name::<Events<E>>(&name)?;
        self.add_event::<E>();
        self.describe_resource::<Events<E>>(
            &name,
            ResourceOps {
                clone: |any| {
                    let events = any.downcast_ref::<Events<E>>()?;
                    Some(Box::new(events.clone()))
                },
                copy: copy_channel::<E>,
                encode: |any, out| {
                    if let Some(events) = any.downcast_ref::<Events<E>>() {
                        encode_channel(events, out);
                    }
                },
                decode: |input| Ok(Box::new(decode_channel::<E>(input)?)),
            },
        );
        Ok(())
    }

    /// Fold events sent through `&World` into the readable buffers, unless a
    /// batch of this type is being read right now.
    pub(crate) fn flush_channel<E: 'static>(&self) {
        if let Some(cell) = self.resource_cell::<Events<E>>()
            && let Ok(mut any) = cell.try_borrow_mut()
            && let Some(events) = any.downcast_mut::<Events<E>>()
        {
            events.flush();
        }
    }

    /// Send an event. Readers see it in send order.
    pub fn send<E: 'static>(&self, event: E) {
        let sent = self.push_event(event, None);
        debug_assert!(sent, "no channel for {}", core::any::type_name::<E>());
    }

    /// Send an event that becomes readable `ticks` ticks from now: sent
    /// during tick `t`, it is delivered at the end of tick `t + ticks - 1`
    /// and read during tick `t + ticks`. Events due on the same tick arrive
    /// in the order they were scheduled. The soonest an event can arrive is
    /// the next tick, so `0` behaves as `1`.
    pub fn send_in<E: 'static>(&self, ticks: u32, event: E) {
        let due = self.tick.saturating_add(u64::from(ticks));
        let sent = self.push_event(event, Some(due));
        debug_assert!(sent, "no channel for {}", core::any::type_name::<E>());
    }

    fn push_event<E: 'static>(&self, event: E, due: Option<u64>) -> bool {
        let Some(cell) = self.resource_cell::<Events<E>>() else {
            return false;
        };
        // A shared borrow coexists with any batch being read; only the inner
        // list is borrowed exclusively, and only for this push.
        let Ok(any) = cell.try_borrow() else {
            return false;
        };
        let pushed = any
            .downcast_ref::<Events<E>>()
            .and_then(|events| match due {
                Some(due) => events
                    .incoming_delayed
                    .try_borrow_mut()
                    .map(|mut list| list.push((due, event)))
                    .ok(),
                None => events
                    .incoming
                    .try_borrow_mut()
                    .map(|mut list| list.push(event))
                    .ok(),
            });
        pushed.is_some()
    }

    /// The events of type `E` the running system has not been given yet,
    /// oldest first — including ones it sent itself on an earlier run. Each
    /// scheduled system has its own position in each channel, kept with the
    /// world; asking moves it past what is returned.
    ///
    /// Outside a scheduled system there is no position to keep, and this is
    /// every event still buffered. An observer, and a command an observer
    /// queued, count as outside: they run on behalf of a change, not of the
    /// system that made it, so what they read never moves that system's
    /// position.
    #[must_use]
    pub fn events<E: 'static>(&self) -> EventBatch<'_, E> {
        self.event_batch(true)
    }

    fn event_batch<E: 'static>(&self, advance: bool) -> EventBatch<'_, E> {
        self.flush_channel::<E>();
        let events = self.resource::<Events<E>>();
        let from_id = match (&events, self.reading_system()) {
            (Some(events), Some(system)) => events.position(system, advance),
            _ => 0,
        };
        EventBatch { events, from_id }
    }

    /// Whether [`World::events`] would return anything, without moving the
    /// running system's position.
    #[must_use]
    pub fn has_events<E: 'static>(&self) -> bool {
        !self.event_batch::<E>(false).is_empty()
    }

    /// Make every event sent so far readable. The schedule calls this after
    /// each system.
    pub fn flush_events(&mut self) {
        for entry in &mut self.resources {
            if let (Some(channel), Some(value)) = (entry.channel, entry.value.as_mut()) {
                (channel.flush)(&mut **value.get_mut());
            }
        }
    }

    /// Age every channel by one tick: retire the events that have now been
    /// readable for two, and deliver the delayed events due by the current
    /// tick count. [`World::end_tick`] calls this; nothing else in the world
    /// does, so a world that is not ticking keeps what it is sent.
    pub fn update_events(&mut self) {
        let tick = self.tick;
        for entry in &mut self.resources {
            if let (Some(channel), Some(value)) = (entry.channel, entry.value.as_mut()) {
                (channel.update)(&mut **value.get_mut(), tick);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    crate::component! { #[derive(Debug, PartialEq)] struct Ping(u8); }

    fn channel() -> Events<Ping> {
        let events = Events::<Ping>::default();
        events.incoming.borrow_mut().push(Ping(1));
        events.incoming_delayed.borrow_mut().push((5, Ping(2)));
        events
    }

    #[test]
    fn a_copy_made_while_a_list_is_borrowed_leaves_that_list_out() {
        let events = channel();
        let held = events.incoming.borrow_mut();
        let held_delayed = events.incoming_delayed.borrow_mut();
        let held_readers = events.readers.borrow_mut();
        let copy = events.clone();
        assert_eq!((copy.len(), copy.pending()), (0, 0));
        let mut target = channel();
        target.clone_from(&events);
        assert_eq!((target.len(), target.pending()), (0, 0));
        let mut out = Writer::new();
        encode_channel(&events, &mut out);
        let mut input = Reader::new(out.as_bytes());
        let decoded = decode_channel::<Ping>(&mut input);
        assert!(decoded.is_ok_and(|events| events.is_empty() && events.pending() == 0));
        drop((held, held_delayed, held_readers));
    }

    #[test]
    fn a_borrowed_position_table_reads_as_nothing_given_yet() {
        let events = Events::<Ping>::default();
        let held = events.readers.borrow_mut();
        assert_eq!(events.position(3, true), 0);
        drop(held);
        assert_eq!(events.position(3, true), 0);
        assert_eq!(events.position(3, false), 0);
    }

    #[test]
    fn events_due_on_one_tick_are_delivered_in_the_order_scheduled() {
        let mut events = Events::<Ping>::default();
        events.schedule(2, Ping(1));
        events.schedule(1, Ping(2));
        events.schedule(2, Ping(3));
        events.update(2);
        let order: Vec<u8> = events.since(0).map(|ping| ping.0).collect();
        assert_eq!(order, vec![2, 1, 3]);
        assert_eq!(events.pending(), 0);
    }

    fn channel_bytes(parked: u32, padding: &[u8]) -> Vec<u8> {
        let mut out = Writer::new();
        out.u32(0);
        out.u64(0);
        out.u32(0);
        out.u32(0);
        out.u32(0);
        out.u32(parked);
        out.raw(padding);
        out.into_bytes()
    }

    #[test]
    fn a_stored_channel_may_not_park_more_schedules_than_are_kept() {
        let bytes = channel_bytes(
            u32::try_from(PARKED_SCHEDULES + 1).unwrap_or(u32::MAX),
            &[0; 120],
        );
        assert_eq!(
            decode_channel::<Ping>(&mut Reader::new(&bytes)).err(),
            Some(DecodeError::Invalid("more parked schedules than are kept"))
        );
    }

    #[test]
    fn a_stored_parked_schedule_is_never_the_zero_signature() {
        let mut padding = Writer::new();
        padding.u64(0);
        padding.u32(0);
        let bytes = channel_bytes(1, padding.as_bytes());
        assert_eq!(
            decode_channel::<Ping>(&mut Reader::new(&bytes)).err(),
            Some(DecodeError::Invalid("a parked schedule that cannot occur"))
        );
    }

    #[test]
    fn a_channel_of_another_type_is_left_alone_by_every_erased_operation() {
        let mut other: Box<dyn Any> = Box::new(5_u32);
        flush_any::<Ping>(&mut *other);
        update_any::<Ping>(&mut *other, 3);
        switch_readers_any::<Ping>(&mut *other, 1, 2);
        clear_any::<Ping>(&mut *other);
        assert_eq!(other.downcast_ref::<u32>(), Some(&5));
        let mut target: Box<dyn Any> = Box::new(Events::<Ping>::default());
        assert!(!copy_channel::<Ping>(&*other, &mut *target));
        assert!(!copy_channel::<Ping>(&*target, &mut *other));
        assert!(copy_channel::<Ping>(
            &*target,
            &mut Events::<Ping>::default()
        ));
    }

    #[test]
    fn a_channel_that_is_being_read_refuses_a_send_instead_of_losing_the_reader() {
        let mut world = World::new();
        world.add_event::<Ping>();
        assert!(world.push_event(Ping(1), None));
        {
            let _held = world.resource_mut::<Events<Ping>>();
            assert!(!world.push_event(Ping(2), None));
            assert!(!world.push_event(Ping(2), Some(4)));
        }
        assert!(!world.push_event(1_u64, None), "no channel for that type");
        assert_eq!(world.events::<Ping>().len(), 1);
    }

    #[test]
    fn the_stored_forms_of_a_channel_ignore_values_of_another_type() {
        let mut world = World::new();
        assert!(world.register_event::<Ping>().is_ok());
        let ops = world
            .resource_names
            .get("events:Ping")
            .and_then(|id| world.resources.get(*id as usize))
            .and_then(|entry| entry.ops);
        assert!(ops.is_some(), "the channel is described");
        let _ = ops.map(|ops| {
            let mut out = Writer::new();
            (ops.encode)(&5_u32, &mut out);
            assert!(out.is_empty());
            assert!((ops.clone)(&5_u32).is_none());
            assert!((ops.clone)(&Events::<Ping>::default()).is_some());
        });
    }

    #[test]
    fn two_scheduled_events_are_equal_when_due_together_in_the_same_order() {
        let first = Delayed {
            due: 3,
            sequence: 1,
            event: Ping(1),
        };
        let same_key = Delayed {
            due: 3,
            sequence: 1,
            event: Ping(9),
        };
        let later = Delayed {
            due: 3,
            sequence: 2,
            event: Ping(1),
        };
        assert!(first == same_key);
        assert!(first != later);
        assert!(first > later, "the soonest is the heap's greatest");
    }
}
