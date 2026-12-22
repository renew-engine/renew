//! Codebooks (specification section 3): the entropy code and the vector
//! lookup tables every other part of a packet is read through.

use crate::bits::{BitReader, ilog};
use crate::error::VorbisError;

/// Codewords up to this long decode with one table lookup.
const FAST_BITS: u32 = 10;

/// Marks a fast-table slot whose codeword is longer than [`FAST_BITS`].
const LONG: u32 = u32::MAX;

/// Lattice (lookup type 1) tables are expanded in memory while the setup
/// header's expansions total at most this many values; past that, a
/// lattice computes each vector as it is read.
pub(crate) const MAX_EXPANDED_VALUES: u64 = 1 << 21;

/// The most explicitly listed vector values (lookup type 2) one setup
/// header may hold over all its codebooks.
pub(crate) const MAX_TABLE_VALUES: u64 = 1 << 21;

/// What the codebooks of one setup header may still use.
pub(crate) struct Budget {
    /// Entries all codebooks may still declare.
    pub(crate) entries: u64,
    /// Values lattice expansions may still use.
    pub(crate) values: u64,
    /// Explicit (type 2) values all codebooks may still list.
    pub(crate) tables: u64,
}

/// How the vector of an entry is produced.
#[derive(Debug, Clone)]
enum Lookup {
    /// Scalar-only codebook (lookup type 0).
    None,
    /// Every entry's vector, `dimensions` values each (type 2, or type 1
    /// expanded).
    Table(Vec<f32>),
    /// A lattice (type 1) too large to expand: vectors are computed from
    /// the multiplicands when read.
    Lattice {
        multiplicands: Vec<u32>,
        minimum: f32,
        delta: f32,
        sequence: bool,
    },
}

/// One codebook of the setup header.
#[derive(Debug, Clone)]
pub(crate) struct Codebook {
    pub(crate) dimensions: usize,
    pub(crate) entries: u32,
    /// Entries with a codeword.
    used: u32,
    /// The entry of the one used codeword of a single-entry codebook.
    single: Option<u32>,
    /// `2^FAST_BITS` slots indexed by the next bits of the stream:
    /// `entry << 8 | length`, or [`LONG`].
    fast: Vec<u32>,
    /// Codewords longer than [`FAST_BITS`], sorted, as (codeword
    /// left-aligned in 32 bits read most significant bit first, entry,
    /// length).
    long: Vec<(u32, u32, u8)>,
    lookup: Lookup,
}

fn invalid(book: u16, reason: &'static str) -> VorbisError {
    VorbisError::InvalidCodebook { book, reason }
}

/// `lookup1_values` (section 9.2.3): the largest `r` with
/// `r^dimensions <= entries`.
pub(crate) fn lookup1_values(entries: u32, dimensions: u32) -> u32 {
    if dimensions == 0 {
        return 0;
    }
    // A first guess from floating point, then corrected exactly.
    let estimate = f64::from(entries).powf(1.0 / f64::from(dimensions)).floor() as u64;
    exact_root(entries, dimensions, estimate)
}

fn exact_root(entries: u32, dimensions: u32, mut r: u64) -> u32 {
    let fits = |r: u64| -> bool {
        let mut product: u64 = 1;
        for _ in 0..dimensions {
            product = match product.checked_mul(r) {
                Some(p) if p <= u64::from(entries) => p,
                _ => return false,
            };
        }
        true
    };
    while r > 0 && !fits(r) {
        r -= 1;
    }
    while fits(r + 1) {
        r += 1;
    }
    r as u32
}

/// `float32_unpack` (section 9.2.2).
pub(crate) fn float32_unpack(x: u32) -> f32 {
    let mantissa = f64::from(x & 0x1f_ffff);
    let exponent = ((x & 0x7fe0_0000) >> 21) as i32;
    let value = mantissa * 2.0_f64.powi(exponent - 788);
    let value = if x & 0x8000_0000 != 0 { -value } else { value };
    value as f32
}

impl Codebook {
    /// Read one codebook from the setup header, drawing on `budget`.
    pub(crate) fn read(
        reader: &mut BitReader<'_>,
        book: u16,
        budget: &mut Budget,
    ) -> Result<Self, VorbisError> {
        let truncated = VorbisError::HeaderTruncated {
            header: crate::Header::Setup,
        };
        if reader.read(24).ok_or(truncated)? != 0x56_4342 {
            return Err(VorbisError::CodebookSync { book });
        }
        let dimensions = reader.read(16).ok_or(truncated)?;
        let entries = reader.read(24).ok_or(truncated)?;
        if u64::from(entries) > budget.entries {
            return Err(VorbisError::SetupTooLarge);
        }
        budget.entries -= u64::from(entries);
        let entry_count = entries as usize;
        let mut lengths = vec![0_u8; entry_count];
        let ordered = reader.flag().ok_or(truncated)?;
        if ordered {
            let mut current = 0_usize;
            let mut length = reader.read(5).ok_or(truncated)? + 1;
            while current < entry_count {
                if length > 32 {
                    return Err(invalid(book, "an ordered length list runs past 32 bits"));
                }
                let bits = ilog((entry_count - current) as u32);
                let number = reader.read(bits).ok_or(truncated)? as usize;
                if number > entry_count - current {
                    return Err(invalid(book, "an ordered length list overruns the entries"));
                }
                lengths[current..current + number].fill(length as u8);
                current += number;
                length += 1;
            }
        } else {
            let sparse = reader.flag().ok_or(truncated)?;
            for length in &mut lengths {
                if sparse && !reader.flag().ok_or(truncated)? {
                    continue;
                }
                *length = reader.read(5).ok_or(truncated)? as u8 + 1;
            }
        }
        let lookup_type = reader.read(4).ok_or(truncated)?;
        let lookup = match lookup_type {
            0 => Lookup::None,
            1 | 2 => Self::read_lookup(reader, book, lookup_type, entries, dimensions, budget)?,
            _ => return Err(invalid(book, "a lookup type above 2 is reserved")),
        };
        let mut codebook = Self {
            dimensions: dimensions as usize,
            entries,
            used: 0,
            single: None,
            fast: Vec::new(),
            long: Vec::new(),
            lookup,
        };
        codebook.build_decoder(&lengths, book)?;
        Ok(codebook)
    }

    fn read_lookup(
        reader: &mut BitReader<'_>,
        book: u16,
        lookup_type: u32,
        entries: u32,
        dimensions: u32,
        budget: &mut Budget,
    ) -> Result<Lookup, VorbisError> {
        let truncated = VorbisError::HeaderTruncated {
            header: crate::Header::Setup,
        };
        if dimensions == 0 {
            return Err(invalid(book, "a vector codebook with no dimensions"));
        }
        let minimum = float32_unpack(reader.read(32).ok_or(truncated)?);
        let delta = float32_unpack(reader.read(32).ok_or(truncated)?);
        let value_bits = reader.read(4).ok_or(truncated)? + 1;
        let sequence = reader.flag().ok_or(truncated)?;
        let count = if lookup_type == 1 {
            u64::from(lookup1_values(entries, dimensions))
        } else {
            u64::from(entries) * u64::from(dimensions)
        };
        // An explicit table is held whole; it draws on its own budget.
        if lookup_type == 2 {
            if count > budget.tables {
                return Err(VorbisError::SetupTooLarge);
            }
            budget.tables -= count;
        }
        // Every multiplicand is read from the packet, so the packet's
        // length bounds what may be allocated for them.
        if count * u64::from(value_bits) > reader.remaining() {
            return Err(truncated);
        }
        let mut multiplicands = Vec::with_capacity(count as usize);
        for _ in 0..count {
            multiplicands.push(reader.read(value_bits).ok_or(truncated)?);
        }
        let dims = dimensions as usize;
        if lookup_type == 2 {
            let mut values = Vec::with_capacity(multiplicands.len());
            for vector in multiplicands.chunks_exact(dims) {
                let mut last = 0.0_f32;
                for &m in vector {
                    let value = m as f32 * delta + minimum + last;
                    values.push(value);
                    if sequence {
                        last = value;
                    }
                }
            }
            return Ok(Lookup::Table(values));
        }
        let expanded = u64::from(entries) * u64::from(dimensions);
        if expanded > budget.values || multiplicands.is_empty() {
            return Ok(Lookup::Lattice {
                multiplicands,
                minimum,
                delta,
                sequence,
            });
        }
        budget.values -= expanded;
        let mut values = vec![0.0_f32; expanded as usize];
        for (entry, vector) in values.chunks_exact_mut(dims).enumerate() {
            lattice_vector(
                &multiplicands,
                minimum,
                delta,
                sequence,
                entry as u32,
                vector,
            );
        }
        Ok(Lookup::Table(values))
    }

    /// Assign codewords (section 3.2.1) and build the decoding tables.
    fn build_decoder(&mut self, lengths: &[u8], book: u16) -> Result<(), VorbisError> {
        // `free[d]` is the lowest unassigned subtree at depth `d`, as a
        // codeword left-aligned in 33 bits. Assigning in entry order the
        // lowest available codeword always takes the deepest free subtree
        // no deeper than the codeword, so the free subtrees are the right
        // siblings along the path of the last assignment.
        let mut free: [Option<u64>; 33] = [None; 33];
        free[0] = Some(0);
        let mut assigned: Vec<(u32, u32, u8)> = Vec::new();
        for (entry, &length) in lengths.iter().enumerate() {
            if length == 0 {
                continue;
            }
            let length = usize::from(length);
            let Some((depth, start)) = (0..=length)
                .rev()
                .find_map(|d| free[d].take().map(|start| (d, start)))
            else {
                return Err(invalid(book, "the codeword lengths overfill the code tree"));
            };
            for (d, slot) in free.iter_mut().enumerate().take(length + 1).skip(depth + 1) {
                *slot = Some(start + (1_u64 << (32 - d)));
            }
            // `start` fits 32 bits: it is below 2^32 by construction.
            assigned.push((start as u32, entry as u32, length as u8));
        }
        self.used = assigned.len() as u32;
        let incomplete = free.iter().any(Option::is_some);
        if assigned.len() == 1 {
            let (_, entry, length) = assigned[0];
            if length != 1 {
                return Err(invalid(
                    book,
                    "a single-entry codebook whose length is not 1",
                ));
            }
            self.single = Some(entry);
            return Ok(());
        }
        if incomplete && !assigned.is_empty() {
            return Err(invalid(
                book,
                "the codeword lengths leave the code tree unfinished",
            ));
        }
        if assigned.is_empty() {
            return Ok(());
        }
        let mut fast = vec![LONG; 1 << FAST_BITS];
        let mut long = Vec::new();
        for &(code, entry, length) in &assigned {
            if u32::from(length) <= FAST_BITS {
                // The stream delivers the codeword's first bit first, which
                // the reader puts in bit 0: index by the reversed codeword.
                let reversed = code.reverse_bits() as usize;
                let step = 1_usize << length;
                let mut index = reversed;
                while index < fast.len() {
                    fast[index] = (entry << 8) | u32::from(length);
                    index += step;
                }
            } else {
                long.push((code, entry, length));
            }
        }
        long.sort_unstable_by_key(|&(code, _, _)| code);
        self.fast = fast;
        self.long = long;
        Ok(())
    }

    /// Whether the codebook carries vectors (lookup type 1 or 2).
    pub(crate) fn has_lookup(&self) -> bool {
        !matches!(self.lookup, Lookup::None)
    }

    /// Read one codeword and return its entry; `None` at end-of-packet or
    /// for a codebook with no codewords.
    #[inline]
    pub(crate) fn decode_scalar(&self, reader: &mut BitReader<'_>) -> Option<u32> {
        if let Some(entry) = self.single {
            return reader.consume(1).then_some(entry);
        }
        if self.used == 0 {
            return None;
        }
        let peeked = reader.peek(FAST_BITS) as usize;
        let slot = *self.fast.get(peeked)?;
        if slot != LONG {
            return reader.consume(slot & 0xff).then_some(slot >> 8);
        }
        let window = reader.peek(32).reverse_bits();
        let index = self.long.partition_point(|&(code, _, _)| code <= window);
        let &(code, entry, length) = self.long.get(index.checked_sub(1)?)?;
        let span = 1_u64 << (32 - u32::from(length));
        if u64::from(window) >= u64::from(code) + span {
            return None;
        }
        reader.consume(u32::from(length)).then_some(entry)
    }

    /// Read one codeword in vector context and hand the first `limit`
    /// values of its vector (all of them when the vector is shorter) to
    /// `visit`, one at a time. Values past `limit` are not computed, so a
    /// codebook of many dimensions costs no more than the values its
    /// caller has room for. Returns `false` at end-of-packet or for a
    /// codebook without vectors.
    #[inline]
    pub(crate) fn decode_vector(
        &self,
        reader: &mut BitReader<'_>,
        limit: usize,
        mut visit: impl FnMut(usize, f32),
    ) -> bool {
        let Some(entry) = self.decode_scalar(reader) else {
            return false;
        };
        let wanted = self.dimensions.min(limit);
        match &self.lookup {
            Lookup::None => false,
            Lookup::Table(values) => {
                let start = entry as usize * self.dimensions;
                let Some(vector) = values.get(start..start + wanted) else {
                    return false;
                };
                for (i, &value) in vector.iter().enumerate() {
                    visit(i, value);
                }
                true
            }
            Lookup::Lattice {
                multiplicands,
                minimum,
                delta,
                sequence,
            } => {
                let count = multiplicands.len() as u64;
                if count == 0 {
                    return false;
                }
                let mut divisor: u64 = 1;
                let mut last = 0.0_f32;
                for i in 0..wanted {
                    let offset = (u64::from(entry) / divisor) % count;
                    let value = multiplicands[offset as usize] as f32 * delta + minimum + last;
                    visit(i, value);
                    if *sequence {
                        last = value;
                    }
                    divisor = divisor.saturating_mul(count);
                }
                true
            }
        }
    }
}

/// The vector of `entry` in a lattice codebook (section 3.2.1, lookup
/// type 1).
fn lattice_vector(
    multiplicands: &[u32],
    minimum: f32,
    delta: f32,
    sequence: bool,
    entry: u32,
    out: &mut [f32],
) {
    let count = multiplicands.len() as u64;
    let mut divisor: u64 = 1;
    let mut last = 0.0_f32;
    for value in out {
        let offset = (u64::from(entry) / divisor) % count;
        *value = multiplicands[offset as usize] as f32 * delta + minimum + last;
        if sequence {
            last = *value;
        }
        divisor = divisor.saturating_mul(count);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::testutil::BitWriter;

    fn budget() -> Budget {
        Budget {
            entries: 1 << 20,
            values: MAX_EXPANDED_VALUES,
            tables: MAX_TABLE_VALUES,
        }
    }

    fn book_header(w: &mut BitWriter, dimensions: u32, lengths: &[u32]) {
        w.write(0x56_4342, 24);
        w.write(dimensions, 16);
        w.write(lengths.len() as u32, 24);
        w.write(0, 1); // not ordered
        w.write(1, 1); // sparse
        for &length in lengths {
            if length == 0 {
                w.write(0, 1);
            } else {
                w.write(1, 1);
                w.write(length - 1, 5);
            }
        }
    }

    /// Write `codeword` (given most significant bit first) to the stream.
    fn write_code(w: &mut BitWriter, codeword: &str) {
        for c in codeword.chars() {
            w.write(u32::from(c == '1'), 1);
        }
    }

    #[test]
    fn the_specification_example_assigns_the_documented_codewords() {
        // Section 3.2.1: lengths 2 4 4 4 4 2 3 3 give
        // 00 0100 0101 0110 0111 10 110 111.
        let mut w = BitWriter::new();
        book_header(&mut w, 1, &[2, 4, 4, 4, 4, 2, 3, 3]);
        w.write(0, 4); // no lookup
        let mut budget = budget();
        let book = Codebook::read(&mut BitReader::new(&w.bytes), 0, &mut budget).unwrap();
        let codes = ["00", "0100", "0101", "0110", "0111", "10", "110", "111"];
        let mut stream = BitWriter::new();
        for entry in [7, 0, 5, 3, 6, 1, 2, 4, 0] {
            write_code(&mut stream, codes[entry]);
        }
        let mut reader = BitReader::new(&stream.bytes);
        let decoded: Vec<u32> = (0..9)
            .map(|_| book.decode_scalar(&mut reader).unwrap())
            .collect();
        assert_eq!(decoded, vec![7, 0, 5, 3, 6, 1, 2, 4, 0]);
    }

    #[test]
    fn long_codewords_decode_through_the_sorted_list() {
        // Lengths 1, 2, .., 15, 15: a complete code with codewords far
        // beyond the fast table.
        let mut lengths: Vec<u32> = (1..=15).collect();
        lengths.push(15);
        let mut w = BitWriter::new();
        book_header(&mut w, 1, &lengths);
        w.write(0, 4);
        let mut budget = budget();
        let book = Codebook::read(&mut BitReader::new(&w.bytes), 0, &mut budget).unwrap();
        let mut stream = BitWriter::new();
        // Entry k (k < 15) is k ones then a zero; entry 15 is fifteen ones.
        for entry in [14_usize, 15, 0, 12, 3] {
            let code: String = if entry == 15 {
                "1".repeat(15)
            } else {
                format!("{}0", "1".repeat(entry))
            };
            write_code(&mut stream, &code);
        }
        let mut reader = BitReader::new(&stream.bytes);
        let decoded: Vec<u32> = (0..5)
            .map(|_| book.decode_scalar(&mut reader).unwrap())
            .collect();
        assert_eq!(decoded, vec![14, 15, 0, 12, 3]);
    }

    #[test]
    fn overfull_and_unfinished_trees_are_refused_but_single_entries_are_not() {
        let mut budget = budget();
        for (lengths, ok) in [
            (vec![1, 1, 1], false),
            (vec![1, 2], false),
            (vec![0, 1, 0], true),
            (vec![2], false),
        ] {
            let mut w = BitWriter::new();
            book_header(&mut w, 1, &lengths);
            w.write(0, 4);
            let result = Codebook::read(&mut BitReader::new(&w.bytes), 3, &mut budget);
            assert_eq!(result.is_ok(), ok, "lengths {lengths:?}");
        }
        // A single-entry codebook sinks one bit, whatever its value.
        let mut w = BitWriter::new();
        book_header(&mut w, 1, &[0, 1]);
        w.write(0, 4);
        let book = Codebook::read(&mut BitReader::new(&w.bytes), 0, &mut budget).unwrap();
        let mut reader = BitReader::new(&[0b10]);
        assert_eq!(book.decode_scalar(&mut reader), Some(1));
        assert_eq!(book.decode_scalar(&mut reader), Some(1));
        assert_eq!(reader.remaining(), 6);
    }

    #[test]
    fn lattice_and_table_vectors_follow_the_unpacking_rules() {
        assert_eq!(lookup1_values(16, 2), 4);
        assert_eq!(lookup1_values(17, 2), 4);
        assert_eq!(lookup1_values(15, 2), 3);
        assert_eq!(lookup1_values(81, 4), 3);
        assert_eq!(lookup1_values(1, 65_535), 1);
        assert_eq!(lookup1_values(0, 3), 0);
        // minimum -1, delta 1: float32_unpack of mantissa 1 at exponent 788.
        let one = (788_u32 << 21) | 1;
        assert_eq!(float32_unpack(one), 1.0);
        assert_eq!(float32_unpack(one | 0x8000_0000), -1.0);
        let mut w = BitWriter::new();
        book_header(&mut w, 2, &[2, 2, 2, 2]);
        w.write(1, 4); // lattice
        w.write(one | 0x8000_0000, 32); // minimum -1
        w.write(one, 32); // delta 1
        w.write(1, 4); // two bits per value
        w.write(0, 1); // no sequence
        // lookup1_values(4, 2) = 2 multiplicands: 0 and 3.
        w.write(0, 2);
        w.write(3, 2);
        let mut budget = budget();
        let book = Codebook::read(&mut BitReader::new(&w.bytes), 0, &mut budget).unwrap();
        // Entry 2 = (2 % 2, 2 / 2 % 2) = (0, 1) -> (-1, 2).
        let mut stream = BitWriter::new();
        write_code(&mut stream, "10");
        let mut reader = BitReader::new(&stream.bytes);
        let mut got = [0.0; 2];
        assert!(book.decode_vector(&mut reader, 2, |i, v| got[i] = v));
        assert_eq!(got, [-1.0, 2.0]);
    }

    #[test]
    fn the_entry_budget_bounds_memory() {
        let mut w = BitWriter::new();
        w.write(0x56_4342, 24);
        w.write(1, 16);
        w.write(1 << 23, 24);
        let mut budget = Budget {
            entries: 1000,
            values: 0,
            tables: 0,
        };
        assert_eq!(
            Codebook::read(&mut BitReader::new(&w.bytes), 0, &mut budget).unwrap_err(),
            VorbisError::SetupTooLarge
        );
    }

    #[test]
    fn ordered_runs_must_fit_the_length_limit_and_entry_count() {
        for (len, count, reason) in [(32, 0, "past 32"), (1, 3, "overruns")] {
            let mut w = BitWriter::new();
            w.write(0x56_4342, 24);
            w.write(1, 16);
            w.write(2, 24);
            w.write(1, 1);
            w.write(len - 1, 5);
            w.write(count, 2);
            let err = Codebook::read(&mut BitReader::new(&w.bytes), 9, &mut budget()).unwrap_err();
            assert!(
                matches!(err,VorbisError::InvalidCodebook{book:9,reason:msg} if msg.contains(reason))
            );
        }
    }

    #[test]
    fn scalar_only_and_unused_books_do_not_supply_vectors() {
        for len in [0, 1] {
            let mut w = BitWriter::new();
            book_header(&mut w, 1, &[len]);
            w.write(0, 4);
            let book = Codebook::read(&mut BitReader::new(&w.bytes), 0, &mut budget()).unwrap();
            let mut r = BitReader::new(&[0]);
            let mut emitted = 0;
            assert!(!book.decode_vector(&mut r, 1, |_, _| emitted += 1));
            assert_eq!(emitted, 0);
            assert_eq!(r.remaining(), 8 - u64::from(len));
        }
    }

    #[test]
    fn vectors_need_dimensions_and_enough_data_for_all_multiplicands() {
        for dims in [0, 10] {
            let mut w = BitWriter::new();
            book_header(&mut w, dims, &[1]);
            w.write(2, 4);
            w.write(0, 32);
            w.write(0, 32);
            w.write(0, 5);
            let err = Codebook::read(&mut BitReader::new(&w.bytes), 0, &mut budget()).unwrap_err();
            if dims == 0 {
                assert!(matches!(err, VorbisError::InvalidCodebook { book: 0, .. }));
            } else {
                assert_eq!(
                    err,
                    VorbisError::HeaderTruncated {
                        header: crate::Header::Setup
                    }
                );
            }
        }
    }

    #[test]
    fn lattice_size_is_exact_even_when_the_estimate_rounds_past_a_power() {
        assert_eq!(lookup1_values(27, 0), 0);
        assert_eq!(exact_root(26, 3, 3), 2);
        assert_eq!(exact_root(27, 3, 2), 3);
    }

    #[test]
    fn a_lattice_expanded_on_demand_matches_the_cached_table_including_prefixes() {
        for (values, sequence) in [(0, true), (8, true), (0, false), (8, false)] {
            let mut w = BitWriter::new();
            book_header(&mut w, 2, &[2; 4]);
            w.write(1, 4);
            w.write(0, 32);
            w.write((788 << 21) | 1, 32);
            w.write(1, 4);
            w.write(u32::from(sequence), 1);
            w.write(1, 2);
            w.write(3, 2);
            let mut budget = budget();
            budget.values = values;
            let book = Codebook::read(&mut BitReader::new(&w.bytes), 0, &mut budget).unwrap();
            for limit in 0..=2 {
                let mut r = BitReader::new(&[0b11_01_10_00]);
                for expected in [[1., 2.], [3., 4.], [1., 4.], [3., 6.]] {
                    let mut got = Vec::new();
                    assert!(book.decode_vector(&mut r, limit, |_, v| got.push(v)));
                    let expected = if sequence {
                        expected
                    } else {
                        [expected[0], expected[1] - expected[0]]
                    };
                    assert_eq!(got, &expected[..limit]);
                }
            }
        }
    }
}
