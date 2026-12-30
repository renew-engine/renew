//! Check that a warmed store can be read, edited and recycled without
//! allocating. The counting allocator is process-wide, so all measured
//! windows run in one test.

use renew_ecs::{Entities, Store};
use renew_memory::{CountingAllocator, counters};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Enough slots that the sparse array is grown well before any window
/// opens, and small enough that the test stays instant.
const SLOTS: u32 = 64;

#[test]
#[cfg_attr(
    feature = "sanitized",
    ignore = "allocation counting is invalid under instrumented allocators"
)]
fn steady_state_storage_operations_do_not_allocate() {
    // Everything allowed to allocate happens out here: the allocator
    // grows both containers to their high-water mark, and nothing below
    // exceeds it.
    let mut entities = Entities::new();
    let mut store: Store<u32> = Store::new();
    let mut live: Vec<_> = Vec::with_capacity(SLOTS as usize);
    for value in 0..SLOTS {
        let entity = entities.spawn();
        store.insert(entity.index(), value);
        live.push(entity);
    }
    assert_eq!(store.len(), SLOTS as usize, "the fixture really filled");

    // --- Reading, in order and out of it, and by slot.
    let mut seen = 0u64;
    let verdict = counters::quiet_window(5, || {
        for _ in 0..8 {
            for (slot, value) in store.iter() {
                seen = seen
                    .wrapping_add(u64::from(slot))
                    .wrapping_add(u64::from(*value));
            }
            for value in store.iter_unordered() {
                seen = seen.wrapping_add(u64::from(*value));
            }
            for entity in &live {
                if let Some(value) = store.get(entity.index()) {
                    seen = seen.wrapping_add(u64::from(*value));
                }
            }
        }
    });
    verdict.expect("reading storage stays heap-silent");
    assert!(seen > 0, "the windowed reads really visited components");

    // --- Mutating in place, which is the other half of a system's work.
    let verdict = counters::quiet_window(5, || {
        for round in 0..8u32 {
            for entity in &live {
                if let Some(value) = store.get_mut(entity.index()) {
                    *value = value.wrapping_add(round);
                }
            }
        }
    });
    verdict.expect("mutating components in place stays heap-silent");

    // --- Churn within the high-water mark: a slot freed and refilled is
    // the shape a spawner and a despawner make between them, and it must
    // not reach for the allocator to do it.
    let verdict = counters::quiet_window(5, || {
        for _ in 0..8 {
            let doomed = live.pop().expect("the fixture is not empty");
            store.remove(doomed.index());
            assert!(entities.despawn(doomed));
            let reborn = entities.spawn();
            store.insert(reborn.index(), 7);
            live.push(reborn);
        }
    });
    verdict.expect("churn inside the high-water mark stays heap-silent");
    assert_eq!(
        store.len(),
        SLOTS as usize,
        "churn left the population where it was"
    );

    check_ordered_mutation(&mut store, 1);
    // Removing odd slots leaves gaps and swaps the dense values around.
    for slot in (1..SLOTS).step_by(2) {
        store.remove(slot);
    }
    check_ordered_mutation(&mut store, 2);
}

fn check_ordered_mutation(store: &mut Store<u32>, stride: u32) {
    let verdict = counters::quiet_window(5, || {
        let mut expected = 0;
        store.for_each_mut(|slot, value| {
            assert_eq!(slot, expected);
            expected += stride;
            *value = value.wrapping_add(1);
        });
        assert_eq!(expected, SLOTS);
    });
    assert_eq!(verdict, Ok(()), "ordered mutation at stride {stride}");
}
