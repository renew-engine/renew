//! The two queues that join the game thread to the audio thread: one for
//! owned values (commands, events, things to free) and one for samples.
//!
//! Both are single-producer single-consumer rings whose positions are
//! atomics, so neither side ever waits for the other. The value queue
//! stores each element behind its own mutex — not for exclusion, which
//! the positions already give (the producer only touches the slot at the
//! tail, the consumer only slots before it), but because a `try_lock`
//! that cannot fail is the safe-Rust spelling of an `UnsafeCell`. Nothing
//! here ever calls a blocking `lock`.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, TryLockError};

struct Queue<T> {
    slots: Box<[Mutex<Option<T>>]>,
    /// Elements taken so far; written only by the receiver.
    head: AtomicUsize,
    /// Elements pushed so far; written only by the sender.
    tail: AtomicUsize,
}

/// The producing half of a bounded queue.
pub(crate) struct Sender<T> {
    queue: Arc<Queue<T>>,
}

/// The consuming half of a bounded queue.
pub(crate) struct Receiver<T> {
    queue: Arc<Queue<T>>,
}

/// A bounded queue holding at most `capacity` values (at least one).
pub(crate) fn queue<T>(capacity: usize) -> (Sender<T>, Receiver<T>) {
    let capacity = capacity.max(1);
    let slots: Vec<Mutex<Option<T>>> = (0..capacity).map(|_| Mutex::new(None)).collect();
    // Where the standard mutex is a pthread mutex (macOS), it is boxed
    // lazily, on its first lock: a slot first reached on the audio thread
    // would allocate there. Every slot is locked once here, while the
    // queue is built, so that cost is paid at construction everywhere.
    for slot in &slots {
        drop(slot.try_lock());
    }
    let queue = Arc::new(Queue {
        slots: slots.into_boxed_slice(),
        head: AtomicUsize::new(0),
        tail: AtomicUsize::new(0),
    });
    (
        Sender {
            queue: Arc::clone(&queue),
        },
        Receiver { queue },
    )
}

impl<T> Sender<T> {
    /// Append `value`, or hand it back when the queue is full.
    pub(crate) fn push(&mut self, value: T) -> Result<(), T> {
        let queue = &*self.queue;
        let tail = queue.tail.load(Ordering::Relaxed);
        let head = queue.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) >= queue.slots.len() {
            return Err(value);
        }
        let slot = &queue.slots[tail % queue.slots.len()];
        match slot.try_lock() {
            Ok(mut guard) => *guard = Some(value),
            Err(TryLockError::Poisoned(poisoned)) => *poisoned.into_inner() = Some(value),
            Err(TryLockError::WouldBlock) => return Err(value),
        }
        queue.tail.store(tail.wrapping_add(1), Ordering::Release);
        Ok(())
    }

    /// Whether a [`push`](Self::push) now would be refused for want of
    /// room. Only the receiver frees room, so `false` stays true until the
    /// next push from this side.
    pub(crate) fn is_full(&self) -> bool {
        let queue = &*self.queue;
        let tail = queue.tail.load(Ordering::Relaxed);
        let head = queue.head.load(Ordering::Acquire);
        tail.wrapping_sub(head) >= queue.slots.len()
    }
}

impl<T> Receiver<T> {
    /// Take the oldest value, if any.
    pub(crate) fn pop(&mut self) -> Option<T> {
        let queue = &*self.queue;
        let head = queue.head.load(Ordering::Relaxed);
        let tail = queue.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }
        let slot = &queue.slots[head % queue.slots.len()];
        let value = match slot.try_lock() {
            Ok(mut guard) => guard.take(),
            Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner().take(),
            Err(TryLockError::WouldBlock) => return None,
        };
        queue.head.store(head.wrapping_add(1), Ordering::Release);
        value
    }
}

struct Ring {
    data: Box<[AtomicU32]>,
    /// Samples written so far; written only by the writer.
    written: AtomicU64,
    /// Samples read so far; written only by the reader.
    read: AtomicU64,
    /// Set by the writer when no more samples will ever arrive.
    ended: AtomicBool,
}

/// The decoding side of a sample ring.
pub(crate) struct RingWriter {
    ring: Arc<Ring>,
}

/// The mixing side of a sample ring.
pub(crate) struct RingReader {
    ring: Arc<Ring>,
}

/// A ring carrying `capacity` samples of `f32`, stored as their bits.
pub(crate) fn sample_ring(capacity: usize) -> (RingWriter, RingReader) {
    let data: Vec<AtomicU32> = (0..capacity.max(2)).map(|_| AtomicU32::new(0)).collect();
    let ring = Arc::new(Ring {
        data: data.into_boxed_slice(),
        written: AtomicU64::new(0),
        read: AtomicU64::new(0),
        ended: AtomicBool::new(false),
    });
    (
        RingWriter {
            ring: Arc::clone(&ring),
        },
        RingReader { ring },
    )
}

impl RingWriter {
    /// Samples that can be written without overtaking the reader.
    pub(crate) fn free(&self) -> usize {
        let used = self
            .ring
            .written
            .load(Ordering::Relaxed)
            .saturating_sub(self.ring.read.load(Ordering::Acquire));
        self.ring.data.len().saturating_sub(used as usize)
    }

    /// Write as many of `samples` as fit; returns how many were taken.
    pub(crate) fn write(&mut self, samples: &[f32]) -> usize {
        let count = samples.len().min(self.free());
        let written = self.ring.written.load(Ordering::Relaxed);
        let len = self.ring.data.len() as u64;
        for (offset, sample) in samples.iter().take(count).enumerate() {
            let index = ((written + offset as u64) % len) as usize;
            self.ring.data[index].store(sample.to_bits(), Ordering::Relaxed);
        }
        self.ring
            .written
            .store(written + count as u64, Ordering::Release);
        count
    }

    /// Total samples written since the ring was made.
    pub(crate) fn written(&self) -> u64 {
        self.ring.written.load(Ordering::Relaxed)
    }

    /// Mark (or unmark) the stream as complete: nothing more will be written.
    pub(crate) fn set_ended(&mut self, ended: bool) {
        self.ring.ended.store(ended, Ordering::Release);
    }
}

impl RingReader {
    /// Samples waiting to be read.
    pub(crate) fn available(&self) -> usize {
        self.ring
            .written
            .load(Ordering::Acquire)
            .saturating_sub(self.ring.read.load(Ordering::Relaxed)) as usize
    }

    /// Read up to `out.len()` samples; returns how many were read.
    pub(crate) fn read(&mut self, out: &mut [f32]) -> usize {
        let count = out.len().min(self.available());
        let read = self.ring.read.load(Ordering::Relaxed);
        let len = self.ring.data.len() as u64;
        for (offset, sample) in out.iter_mut().take(count).enumerate() {
            let index = ((read + offset as u64) % len) as usize;
            *sample = f32::from_bits(self.ring.data[index].load(Ordering::Relaxed));
        }
        self.ring.read.store(read + count as u64, Ordering::Release);
        count
    }

    /// Total samples read (or skipped) since the ring was made.
    pub(crate) fn read_total(&self) -> u64 {
        self.ring.read.load(Ordering::Relaxed)
    }

    /// Drop samples without reading them; returns how many were dropped.
    pub(crate) fn skip(&mut self, samples: usize) -> usize {
        let count = samples.min(self.available());
        let read = self.ring.read.load(Ordering::Relaxed);
        self.ring.read.store(read + count as u64, Ordering::Release);
        count
    }

    /// Drop everything written before the absolute sample count `position`.
    pub(crate) fn skip_to(&mut self, position: u64) {
        let read = self.ring.read.load(Ordering::Relaxed);
        let written = self.ring.written.load(Ordering::Acquire);
        let target = position.min(written);
        if target > read {
            self.ring.read.store(target, Ordering::Release);
        }
    }

    /// Whether the writer has said nothing more will arrive.
    pub(crate) fn ended(&self) -> bool {
        self.ring.ended.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_cross_in_order_and_a_full_queue_hands_the_value_back() {
        let (mut tx, mut rx) = queue::<u32>(4);
        for value in 0..4 {
            assert!(tx.push(value).is_ok());
        }
        assert_eq!(tx.push(9), Err(9));
        assert_eq!(rx.pop(), Some(0));
        assert!(tx.push(4).is_ok());
        let rest: Vec<u32> = std::iter::from_fn(|| rx.pop()).collect();
        assert_eq!(rest, [1, 2, 3, 4]);
    }

    /// Leave `slot` poisoned, as a thread that panicked while holding it would.
    fn poison(slot: &Mutex<Option<u32>>) {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = slot.lock();
            std::panic::resume_unwind(Box::new(()));
        }));
        assert!(outcome.is_err());
        assert!(slot.is_poisoned());
    }

    #[test]
    fn a_poisoned_slot_still_carries_its_value_across() {
        let (mut tx, mut rx) = queue::<u32>(2);
        let shared = Arc::clone(&tx.queue);
        poison(&shared.slots[0]);
        poison(&shared.slots[1]);
        assert!(tx.push(7).is_ok());
        assert!(tx.push(8).is_ok());
        assert_eq!(rx.pop(), Some(7));
        assert_eq!(rx.pop(), Some(8));
        assert_eq!(rx.pop(), None);
    }

    #[test]
    fn a_slot_held_elsewhere_refuses_without_waiting_and_loses_nothing() {
        let (mut tx, mut rx) = queue::<u32>(2);
        let shared = Arc::clone(&tx.queue);
        // The sender's slot is busy: the value comes back and the queue
        // does not advance.
        let held = shared.slots[0].try_lock();
        assert!(held.is_ok());
        assert_eq!(tx.push(1), Err(1));
        drop(held);
        assert_eq!(rx.pop(), None);
        assert!(tx.push(1).is_ok());
        // The receiver's slot is busy: nothing is taken, and the value is
        // still there once the slot is free.
        let held = shared.slots[0].try_lock();
        assert!(held.is_ok());
        assert_eq!(rx.pop(), None);
        drop(held);
        assert_eq!(rx.pop(), Some(1));
        assert_eq!(rx.pop(), None);
    }

    #[test]
    fn samples_wrap_around_the_ring_and_skip_to_discards() {
        let (mut writer, mut reader) = sample_ring(8);
        assert_eq!(writer.write(&[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]), 6);
        let mut out = [0.0; 4];
        assert_eq!(reader.read(&mut out), 4);
        assert_eq!(out, [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(writer.write(&[7.0, 8.0, 9.0, 10.0, 11.0, 12.0, 13.0]), 6);
        reader.skip_to(8);
        assert_eq!(reader.read(&mut out), 4);
        assert_eq!(out, [9.0, 10.0, 11.0, 12.0]);
        assert!(!reader.ended());
        writer.set_ended(true);
        assert!(reader.ended());
    }
}
