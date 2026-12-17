//! The instrumented global allocator: wraps the system allocator and
//! counts. A binary opts in with `#[global_allocator]`; the engine
//! libraries never install it themselves.

use std::alloc::{GlobalAlloc, Layout, System};

use crate::counters;

/// A counting wrapper over [`System`]. Install in a binary:
///
/// `no_run` rather than `ignore`: the snippet cannot execute, because a
/// doctest harness has already installed its own global allocator — but
/// it does compile, so a rename of this type breaks the build instead of
/// silently leaving the example wrong. `ignore` would not even compile
/// it.
///
/// ```no_run
/// #[global_allocator]
/// static ALLOCATOR: renew_memory::CountingAllocator =
///     renew_memory::CountingAllocator;
/// ```
///
/// Every allocation and deallocation in the process is counted; read the
/// counters through [`counters::snapshot`]. Wrapping [`System`]
/// specifically — never the global dispatch — because the dispatch *is*
/// this type once installed.
pub struct CountingAllocator;

// SAFETY: every method delegates directly to `System`, which upholds the
// `GlobalAlloc` contract (layout fidelity, uniqueness of live blocks);
// the counter updates are relaxed atomic side effects that do not touch
// the returned memory.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded under the caller's own contract.
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            counters::record_alloc(layout.size());
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: forwarded under the caller's own contract.
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if !pointer.is_null() {
            counters::record_alloc(layout.size());
        }
        pointer
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: forwarded under the caller's own contract.
        let grown = unsafe { System.realloc(pointer, layout, new_size) };
        if !grown.is_null() {
            counters::record_dealloc(layout.size());
            counters::record_alloc(new_size);
        }
        grown
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        counters::record_dealloc(layout.size());
        // SAFETY: forwarded under the caller's own contract.
        unsafe { System.dealloc(pointer, layout) }
    }
}

#[cfg(test)]
mod tests {
    use core::hint::black_box;

    use super::*;

    /// A layout the system allocator refuses on every platform: one block
    /// spanning almost the whole of `isize`, far past any address space a
    /// process is given. Asking for it is not faking the world — it is a
    /// request the world turns down.
    fn refused() -> Layout {
        Layout::from_size_align(isize::MAX as usize - 15, 16).expect("a legal layout")
    }

    /// The counters are written only by the counting allocator, and this
    /// test binary never installs it, so this one test is their only writer
    /// and its snapshots are exact. That is also why every refusal is
    /// checked in one test rather than three that could interleave.
    #[test]
    #[cfg_attr(
        feature = "sanitized",
        ignore = "an instrumented allocator reports an impossible request instead of refusing it"
    )]
    fn a_refused_request_is_not_counted_and_leaves_the_block_it_would_replace() {
        let start = counters::snapshot();

        // SAFETY: a non-zero-sized layout; the null result is checked.
        // Each answer goes through `black_box`: an optimiser may assume an
        // allocation whose pointer is only compared with null succeeded,
        // and remove the request, so the answer must be seen to be used.
        let none = black_box(unsafe { CountingAllocator.alloc(refused()) });
        assert!(none.is_null(), "the system granted an impossible block");
        // SAFETY: as above.
        let none = black_box(unsafe { CountingAllocator.alloc_zeroed(refused()) });
        assert!(none.is_null(), "the system granted an impossible block");
        assert_eq!(
            counters::snapshot(),
            start,
            "a refused allocation must move no counter"
        );

        let small = Layout::from_size_align(64, 16).expect("a legal layout");
        // SAFETY: a non-zero-sized layout; the null result is checked.
        let block = unsafe { CountingAllocator.alloc(small) };
        assert!(!block.is_null(), "sixty-four bytes must be granted");
        // SAFETY: `block` is a live allocation of `small.size()` bytes.
        unsafe { block.write_bytes(0xa5, small.size()) };
        let held = counters::snapshot();
        assert_eq!(held.allocations, start.allocations + 1);
        assert_eq!(held.bytes_in_use, start.bytes_in_use + 64);

        // SAFETY: `block` was allocated above with `small`, and the new
        // size rounded up to the alignment does not overflow `isize`.
        let grown = black_box(unsafe { CountingAllocator.realloc(block, small, refused().size()) });
        assert!(grown.is_null(), "the system granted an impossible growth");
        assert_eq!(
            counters::snapshot(),
            held,
            "a refused growth is neither a release nor an allocation"
        );
        // SAFETY: a refused realloc leaves `block` live and untouched.
        let kept = unsafe { core::slice::from_raw_parts(block, small.size()) };
        assert!(
            kept.iter().all(|&byte| byte == 0xa5),
            "a refused growth must leave the original block as it was"
        );

        // SAFETY: `block` is still the live allocation made with `small`.
        unsafe { CountingAllocator.dealloc(block, small) };
        let released = counters::snapshot();
        assert_eq!(released.deallocations, start.deallocations + 1);
        assert_eq!(released.bytes_in_use, start.bytes_in_use);
    }
}
