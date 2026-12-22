//! Sort keys and a stable radix sort over them.
//!
//! A sprite's key packs its sort layer, its order in the layer and its
//! sort value into one `u64`, so ordering is one integer compare and the
//! sort is a least-significant-digit radix sort: linear time, stable (so
//! push order breaks every tie without being stored), and free of
//! allocation once its scratch has grown to the largest frame.

/// The 64-bit sort key: layer in the top 16 bits, order in the next 16,
/// the sort value's order-preserving bits in the low 32. Signed fields
/// are biased so that unsigned order is signed order.
pub(crate) fn key(layer: i16, order: i16, value: f32) -> u64 {
    let layer = u64::from(layer.cast_unsigned() ^ 0x8000);
    let order = u64::from(order.cast_unsigned() ^ 0x8000);
    (layer << 48) | (order << 32) | u64::from(float_bits(value))
}

/// An `f32` as a `u32` whose unsigned order is the float's order:
/// negatives reversed below positives. `-0.0` sorts just below `+0.0`,
/// and a NaN sorts past the infinity of its sign.
pub(crate) fn float_bits(value: f32) -> u32 {
    let bits = value.to_bits();
    if bits & 0x8000_0000 == 0 {
        bits | 0x8000_0000
    } else {
        !bits
    }
}

/// A reusable least-significant-digit radix sort of `u64` keys carrying
/// `u32` payloads.
#[derive(Debug, Default)]
pub(crate) struct RadixSort {
    keys: Vec<u64>,
    items: Vec<u32>,
}

impl RadixSort {
    /// Sort `keys` ascending, permuting `items` alongside; equal keys
    /// keep their relative order. Byte positions where every key agrees
    /// are skipped, so a frame of one layer and one order sorts only on
    /// the bytes that differ.
    pub(crate) fn sort(&mut self, keys: &mut Vec<u64>, items: &mut Vec<u32>) {
        let n = keys.len();
        debug_assert_eq!(n, items.len());
        if n < 2 {
            return;
        }
        self.keys.clear();
        self.keys.resize(n, 0);
        self.items.clear();
        self.items.resize(n, 0);
        for pass in 0..8 {
            let shift = pass * 8;
            let mut counts = [0usize; 256];
            for &k in keys.iter() {
                counts[((k >> shift) & 0xFF) as usize] += 1;
            }
            if counts.contains(&n) {
                continue;
            }
            let mut offsets = [0usize; 256];
            let mut total = 0;
            for (offset, count) in offsets.iter_mut().zip(counts) {
                *offset = total;
                total += count;
            }
            for (&k, &item) in keys.iter().zip(items.iter()) {
                let bucket = ((k >> shift) & 0xFF) as usize;
                let at = offsets[bucket];
                offsets[bucket] = at + 1;
                self.keys[at] = k;
                self.items[at] = item;
            }
            core::mem::swap(keys, &mut self.keys);
            core::mem::swap(items, &mut self.items);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_order_by_layer_then_order_then_value() {
        assert!(key(-1, 100, 9.0) < key(0, -100, -9.0));
        assert!(key(0, -1, 9.0) < key(0, 0, -9.0));
        assert!(key(0, 0, -1.0) < key(0, 0, -0.5));
        assert!(key(0, 0, -0.5) < key(0, 0, 0.0));
        assert!(key(0, 0, 0.0) < key(0, 0, 0.25));
        assert!(key(0, 0, 1.0) < key(0, 0, f32::INFINITY));
        assert!(key(i16::MIN, 0, 0.0) < key(i16::MAX, 0, 0.0));
    }

    #[test]
    #[allow(clippy::cast_precision_loss, reason = "small fixture values")]
    fn the_sort_is_stable_and_matches_a_reference() {
        let mut state = 0x1234_5678_u32;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        let mut keys: Vec<u64> = (0..5000)
            .map(|_| {
                let r = next();
                key(
                    (r % 3) as i16 - 1,
                    ((r >> 8) % 4) as i16,
                    ((r >> 16) % 50) as f32,
                )
            })
            .collect();
        let mut items: Vec<u32> = (0..5000).collect();
        let mut reference: Vec<(u64, u32)> = keys.iter().copied().zip(items.clone()).collect();
        reference.sort_by_key(|&(k, _)| k);
        let mut sorter = RadixSort::default();
        sorter.sort(&mut keys, &mut items);
        let got: Vec<(u64, u32)> = keys.into_iter().zip(items).collect();
        assert_eq!(got, reference, "stable order differs from the reference");
    }
}
