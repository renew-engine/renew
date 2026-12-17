//! Checksums: CRC-32 for small pieces, a 64-bit hash for whole files.
//!
//! Both are for catching damage — a truncated write, a flipped bit, a
//! file edited by hand — not for security. Neither resists someone who
//! wants a collision.

/// The reflected CRC-32 polynomial of IEEE 802.3 (zlib, PNG).
const POLYNOMIAL: u32 = 0xEDB8_8320;

/// Eight tables, so the loop can take eight bytes per step.
const TABLES: [[u32; 256]; 8] = make_tables();

const fn make_tables() -> [[u32; 256]; 8] {
    let mut tables = [[0_u32; 256]; 8];
    let mut index = 0;
    while index < 256 {
        #[expect(clippy::cast_possible_truncation, reason = "index is below 256")]
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 == 1 {
                (value >> 1) ^ POLYNOMIAL
            } else {
                value >> 1
            };
            bit += 1;
        }
        tables[0][index] = value;
        index += 1;
    }
    let mut table = 1;
    while table < 8 {
        let mut index = 0;
        while index < 256 {
            let previous = tables[table - 1][index];
            tables[table][index] = (previous >> 8) ^ tables[0][(previous & 0xFF) as usize];
            index += 1;
        }
        table += 1;
    }
    tables
}

/// One table lookup; the index is masked to a byte.
#[inline]
const fn lookup(table: usize, index: u32) -> u32 {
    TABLES[table][(index & 0xFF) as usize]
}

/// A CRC-32 computed over data that arrives in pieces.
#[derive(Clone, Copy, Debug)]
pub struct Crc32 {
    state: u32,
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    /// A checksum over nothing yet.
    #[must_use]
    pub const fn new() -> Self {
        Self { state: !0 }
    }

    /// Feed more bytes.
    pub fn update(&mut self, bytes: &[u8]) {
        let mut state = self.state;
        let (chunks, rest) = bytes.as_chunks::<8>();
        for chunk in chunks {
            let [b0, b1, b2, b3, b4, b5, b6, b7] = *chunk;
            let low = u32::from_le_bytes([b0, b1, b2, b3]) ^ state;
            let high = u32::from_le_bytes([b4, b5, b6, b7]);
            state = lookup(7, low)
                ^ lookup(6, low >> 8)
                ^ lookup(5, low >> 16)
                ^ lookup(4, low >> 24)
                ^ lookup(3, high)
                ^ lookup(2, high >> 8)
                ^ lookup(1, high >> 16)
                ^ lookup(0, high >> 24);
        }
        for &byte in rest {
            state = lookup(0, state ^ u32::from(byte)) ^ (state >> 8);
        }
        self.state = state;
    }

    /// The checksum of everything fed so far.
    #[must_use]
    pub const fn finish(&self) -> u32 {
        !self.state
    }
}

/// The CRC-32 (IEEE 802.3, as zlib and PNG compute it) of `bytes`.
#[must_use]
pub fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = Crc32::new();
    crc.update(bytes);
    crc.finish()
}

const PRIME_1: u64 = 0x9E37_79B1_85EB_CA87;
const PRIME_2: u64 = 0xC2B2_AE3D_27D4_EB4F;
const PRIME_3: u64 = 0x1656_67B1_9E37_79F9;
const PRIME_4: u64 = 0x85EB_CA77_C2B2_AE63;
const PRIME_5: u64 = 0x27D4_EB2F_1656_67C5;

#[inline]
const fn round(accumulator: u64, input: u64) -> u64 {
    accumulator
        .wrapping_add(input.wrapping_mul(PRIME_2))
        .rotate_left(31)
        .wrapping_mul(PRIME_1)
}

#[inline]
const fn merge(hash: u64, lane: u64) -> u64 {
    (hash ^ round(0, lane))
        .wrapping_mul(PRIME_1)
        .wrapping_add(PRIME_4)
}

fn read_u32(bytes: &[u8]) -> u32 {
    u32::from_le_bytes(
        bytes
            .get(..4)
            .and_then(|head| head.try_into().ok())
            .unwrap_or([0; 4]),
    )
}

/// The 64-bit XXH64 hash of `bytes` with `seed`.
///
/// The standard XXH64 function (the tests hold it to published values
/// for short and long inputs), so a file's hash can be checked with any
/// tool that computes XXH64.
#[must_use]
pub fn hash64(bytes: &[u8], seed: u64) -> u64 {
    let mut rest = bytes;
    let mut hash = if bytes.len() >= 32 {
        let mut lanes = [
            seed.wrapping_add(PRIME_1).wrapping_add(PRIME_2),
            seed.wrapping_add(PRIME_2),
            seed,
            seed.wrapping_sub(PRIME_1),
        ];
        let (stripes, tail) = bytes.as_chunks::<32>();
        for stripe in stripes {
            let (words, _) = stripe.as_chunks::<8>();
            for (lane, word) in lanes.iter_mut().zip(words) {
                *lane = round(*lane, u64::from_le_bytes(*word));
            }
        }
        rest = tail;
        let mut hash = lanes[0]
            .rotate_left(1)
            .wrapping_add(lanes[1].rotate_left(7))
            .wrapping_add(lanes[2].rotate_left(12))
            .wrapping_add(lanes[3].rotate_left(18));
        for lane in lanes {
            hash = merge(hash, lane);
        }
        hash
    } else {
        seed.wrapping_add(PRIME_5)
    };
    hash = hash.wrapping_add(bytes.len() as u64);

    let (words, tail) = rest.as_chunks::<8>();
    for word in words {
        hash ^= round(0, u64::from_le_bytes(*word));
        hash = hash
            .rotate_left(27)
            .wrapping_mul(PRIME_1)
            .wrapping_add(PRIME_4);
    }
    rest = tail;
    if rest.len() >= 4 {
        hash ^= u64::from(read_u32(rest)).wrapping_mul(PRIME_1);
        hash = hash
            .rotate_left(23)
            .wrapping_mul(PRIME_2)
            .wrapping_add(PRIME_3);
        rest = rest.get(4..).unwrap_or(&[]);
    }
    for &byte in rest {
        hash ^= u64::from(byte).wrapping_mul(PRIME_5);
        hash = hash.rotate_left(11).wrapping_mul(PRIME_1);
    }

    hash ^= hash >> 33;
    hash = hash.wrapping_mul(PRIME_2);
    hash ^= hash >> 29;
    hash = hash.wrapping_mul(PRIME_3);
    hash ^ (hash >> 32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc32_matches_the_standard_check_value_however_it_is_fed() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        assert_eq!(
            crc32(b"The quick brown fox jumps over the lazy dog"),
            0x414F_A339
        );
        // Split anywhere, the answer is the same: the eight-byte path
        // and the byte path agree.
        let data: Vec<u8> = (0..1000_u32)
            .map(|i| (i * 7 + 3).to_le_bytes()[0])
            .collect();
        let whole = crc32(&data);
        for split in [0, 1, 7, 8, 9, 500, 999, 1000] {
            let mut crc = Crc32::new();
            crc.update(&data[..split]);
            crc.update(&data[split..]);
            assert_eq!(crc.finish(), whole, "split at {split}");
        }
    }

    #[test]
    fn hash64_matches_published_xxh64_values() {
        assert_eq!(hash64(b"", 0), 0xEF46_DB37_51D8_E999);
        assert_eq!(hash64(b"a", 0), 0xD24E_C4F1_A98C_6E5B);
        assert_eq!(hash64(b"abc", 0), 0x44BC_2CF5_AD77_0999);
        // Longer than one 32-byte stripe.
        assert_eq!(
            hash64(b"Nobody inspects the spammish repetition", 0),
            0xFBCE_A83C_8A37_8BF1
        );
        assert_ne!(hash64(b"abc", 0), hash64(b"abc", 1));
    }

    #[test]
    fn default_crc_starts_like_a_new_one() {
        let mut crc = Crc32::default();
        crc.update(b"123456789");
        assert_eq!(crc.finish(), 0xCBF4_3926);
    }

    #[test]
    fn the_table_builder_gives_the_same_tables_at_run_time() {
        let built = std::hint::black_box(make_tables());
        assert_eq!(built, TABLES);
        assert_eq!(built[0][0], 0);
        assert_eq!(built[0][1], 0x7707_3096);
        assert_eq!(built[0][255], 0x2D02_EF8D);
        assert_eq!(
            built[1][1],
            (built[0][1] >> 8) ^ built[0][(built[0][1] & 0xFF) as usize]
        );
    }
}
