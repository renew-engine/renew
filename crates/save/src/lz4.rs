//! The LZ4 block format: a fast compressor and a decompressor that
//! treats its input as hostile.
//!
//! A block is a run of sequences. Each sequence is a token byte (high
//! nibble: literal count, low nibble: match length minus four), optional
//! extra length bytes, the literals, a two-byte little-endian offset
//! back into the output, and optional extra match-length bytes. The last
//! sequence stops after its literals. That is the whole format, and the
//! code here follows it, including its end-of-block rules, on both
//! sides: the compressor writes them, and the decompressor refuses a
//! block that breaks them (a match within the last five bytes, or a
//! sequence after literals that reach into the last twelve), as the
//! reference decoder does — so a block this decoder accepts is one other
//! LZ4 block decoders accept too. Blocks have been exchanged with the
//! reference implementation in both directions.
//!
//! # Contract
//!
//! - [`decompress`] produces exactly the length it was told to expect or
//!   refuses. It never reads outside its input, never copies from before
//!   the start of its output, never writes more than the expected
//!   length, and leaves `out` as it found it on refusal.
//! - [`compress`] accepts any input and always produces a valid block.

use core::fmt;

/// Shortest match the format can express.
const MIN_MATCH: usize = 4;
/// A block's last five bytes are always literals.
const LAST_LITERALS: usize = 5;
/// No match may start within the last twelve bytes of a block.
const MATCH_FREE_TAIL: usize = 12;
/// Farthest back an offset can reach.
const MAX_OFFSET: usize = 65_535;
/// Positions are remembered as 32-bit values; input past this is stored
/// as literals.
const MAX_SEARCHED: usize = 0x7E00_0000;
/// The table holds 2^14 positions: 64 KiB, small enough to stay in a
/// CPU cache and large enough to find most repeats in save data.
const HASH_BITS: u32 = 14;
/// How many earlier positions the high-compression search examines for
/// each match. More finds slightly longer matches for much more time.
const CHAIN_ATTEMPTS: usize = 64;

/// Why a block was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Lz4Error {
    /// The block ends in the middle of a sequence.
    TruncatedInput,
    /// A match offset of zero, which names no earlier byte.
    ZeroOffset {
        /// Offset of the bad value in the compressed block.
        at: usize,
    },
    /// A match reaches back before the start of the output.
    OffsetOutOfRange {
        /// Offset of the bad value in the compressed block.
        at: usize,
    },
    /// The block decodes to more bytes than it was declared to hold.
    OutputOverrun,
    /// The block decodes to fewer bytes than it was declared to hold.
    OutputShort {
        /// Bytes declared.
        wanted: usize,
        /// Bytes the block actually holds.
        got: usize,
    },
    /// The block breaks the format's end-of-block rules: a match ends
    /// within the last five bytes of the output, or a sequence follows
    /// literals that reach into the last twelve (or leave too little
    /// input for another sequence).
    EndOfBlock {
        /// Offset in the compressed block where the rule is broken.
        at: usize,
    },
}

impl fmt::Display for Lz4Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TruncatedInput => f.write_str("the block ends inside a sequence"),
            Self::ZeroOffset { at } => write!(f, "a match offset of zero at byte {at}"),
            Self::OffsetOutOfRange { at } => {
                write!(
                    f,
                    "the match at byte {at} reaches before the start of the output"
                )
            }
            Self::OutputOverrun => f.write_str("the block holds more than its declared length"),
            Self::OutputShort { wanted, got } => {
                write!(f, "the block holds {got} bytes and declares {wanted}")
            }
            Self::EndOfBlock { at } => {
                write!(f, "the sequence at byte {at} breaks the end-of-block rules")
            }
        }
    }
}

impl core::error::Error for Lz4Error {}

/// The most bytes a block compressed from `src_len` bytes can occupy
/// (incompressible input grows by one byte in 255, plus a constant).
#[must_use]
pub const fn max_compressed_len(src_len: usize) -> usize {
    src_len.saturating_add(src_len / 255).saturating_add(16)
}

/// The largest number of bytes `stored_len` compressed bytes can expand
/// to. A declared length beyond it cannot be true, which lets a reader
/// refuse it before allocating anything.
#[must_use]
pub const fn max_decompressed_len(stored_len: usize) -> usize {
    stored_len.saturating_mul(255)
}

fn read_u32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(
        bytes
            .get(at..at.wrapping_add(4))
            .and_then(|four| four.try_into().ok())
            .unwrap_or([0; 4]),
    )
}

fn read_u64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(
        bytes
            .get(at..at.wrapping_add(8))
            .and_then(|eight| eight.try_into().ok())
            .unwrap_or([0; 8]),
    )
}

/// Multiplicative hash of four bytes into a table index.
#[inline]
const fn hash(sequence: u32) -> usize {
    (sequence.wrapping_mul(2_654_435_761) >> (32 - HASH_BITS)) as usize
}

/// How many bytes `src[earlier..]` and `src[later..limit]` share.
fn match_length(src: &[u8], earlier: usize, later: usize, limit: usize) -> usize {
    let mut len = 0;
    while later + len + 8 <= limit {
        let difference = read_u64(src, earlier + len) ^ read_u64(src, later + len);
        if difference != 0 {
            return len + (difference.trailing_zeros() / 8) as usize;
        }
        len += 8;
    }
    while later + len < limit && src.get(earlier + len) == src.get(later + len) {
        len += 1;
    }
    len
}

/// The extra length bytes that follow a nibble of 15.
fn push_length(out: &mut Vec<u8>, mut rest: usize) {
    while rest >= 255 {
        out.push(255);
        rest -= 255;
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "the loop left less than 255"
    )]
    out.push(rest as u8);
}

/// Low four bits of a length, saturated at 15.
fn nibble(len: usize) -> u8 {
    #[expect(clippy::cast_possible_truncation, reason = "clamped to 15")]
    let low = len.min(15) as u8;
    low
}

/// One sequence: literals, then a match of `match_len` bytes found
/// `offset` bytes back.
fn push_sequence(out: &mut Vec<u8>, literals: &[u8], offset: usize, match_len: usize) {
    let extra_match = match_len - MIN_MATCH;
    out.push((nibble(literals.len()) << 4) | nibble(extra_match));
    if literals.len() >= 15 {
        push_length(out, literals.len() - 15);
    }
    out.extend_from_slice(literals);
    #[expect(clippy::cast_possible_truncation, reason = "offsets are at most 65535")]
    out.extend_from_slice(&(offset as u16).to_le_bytes());
    if extra_match >= 15 {
        push_length(out, extra_match - 15);
    }
}

/// The final sequence: literals only.
fn push_last_literals(out: &mut Vec<u8>, literals: &[u8]) {
    out.push(nibble(literals.len()) << 4);
    if literals.len() >= 15 {
        push_length(out, literals.len() - 15);
    }
    out.extend_from_slice(literals);
}

/// A compressor that keeps its match table between calls, so
/// compressing many sections allocates once.
#[derive(Clone, Debug)]
pub struct Compressor {
    /// For each hash, the position after the most recent occurrence
    /// (zero: none yet).
    table: Vec<u32>,
    /// For the high-compression search: for each position (modulo the
    /// window), the distance back to the previous position with the same
    /// hash (zero: none). Empty until that search is first used.
    chain: Vec<u16>,
}

impl Default for Compressor {
    fn default() -> Self {
        Self::new()
    }
}

impl Compressor {
    /// A compressor with an empty table.
    #[must_use]
    pub fn new() -> Self {
        Self {
            table: vec![0; 1 << HASH_BITS],
            chain: Vec::new(),
        }
    }

    /// Append `src`, compressed as one block, to `out`.
    ///
    /// Greedy matching: at each position the four bytes there are looked
    /// up in a table of where the same four bytes were last seen; a hit
    /// within 64 KiB becomes a match, extended as far as it goes in both
    /// directions. Through data with no repeats the search speeds up, so
    /// incompressible input costs little.
    pub fn compress(&mut self, src: &[u8], out: &mut Vec<u8>) {
        self.table.fill(0);
        out.reserve(max_compressed_len(src.len()).min(src.len() / 2 + 64));
        let len = src.len();
        let searched = len.min(MAX_SEARCHED);
        // A block shorter than this is all literals by the format's own
        // end-of-block rules.
        if searched <= MATCH_FREE_TAIL {
            push_last_literals(out, src);
            return;
        }
        let search_end = searched - MATCH_FREE_TAIL;
        let match_limit = searched - LAST_LITERALS;
        let mut anchor = 0;
        let mut at = 0;
        while at < search_end {
            let sequence = read_u32(src, at);
            let slot = hash(sequence);
            let candidate = self.table.get(slot).copied().unwrap_or(0) as usize;
            #[expect(clippy::cast_possible_truncation, reason = "at is below MAX_SEARCHED")]
            let stored = (at + 1) as u32;
            self.table
                .get_mut(slot)
                .into_iter()
                .for_each(|entry| *entry = stored);
            let found = candidate.checked_sub(1).filter(|&earlier| {
                at - earlier <= MAX_OFFSET && read_u32(src, earlier) == sequence
            });
            let Some(mut earlier) = found else {
                // Step faster the longer nothing has matched.
                at += 1 + ((at - anchor) >> 6);
                continue;
            };
            let mut start = at;
            while start > anchor && earlier > 0 && src.get(start - 1) == src.get(earlier - 1) {
                start -= 1;
                earlier -= 1;
            }
            let match_len =
                MIN_MATCH + match_length(src, earlier + MIN_MATCH, start + MIN_MATCH, match_limit);
            push_sequence(
                out,
                src.get(anchor..start).unwrap_or(&[]),
                start - earlier,
                match_len,
            );
            at = start + match_len;
            anchor = at;
            // Remember a position inside the match too, so a repeat that
            // begins there is still found.
            if at >= 2 && at < search_end {
                let inside = at - 2;
                #[expect(clippy::cast_possible_truncation, reason = "below MAX_SEARCHED")]
                let stored = (inside + 1) as u32;
                self.table
                    .get_mut(hash(read_u32(src, inside)))
                    .into_iter()
                    .for_each(|entry| *entry = stored);
            }
        }
        push_last_literals(out, src.get(anchor..).unwrap_or(&[]));
    }

    /// Enter every position in `*inserted..upto` into the hash chains.
    fn insert_until(&mut self, src: &[u8], inserted: &mut usize, upto: usize) {
        while *inserted < upto {
            let position = *inserted;
            let slot = hash(read_u32(src, position));
            let previous = self.table.get(slot).copied().unwrap_or(0) as usize;
            // Distance to the previous position with this hash; a link
            // longer than the window is no link.
            let distance = match previous.checked_sub(1) {
                Some(earlier) if position - earlier <= MAX_OFFSET => position - earlier,
                _ => 0,
            };
            self.chain
                .get_mut(position & MAX_OFFSET)
                .into_iter()
                .for_each(|link| *link = u16::try_from(distance).unwrap_or(0));
            self.table
                .get_mut(slot)
                .into_iter()
                .for_each(|entry| *entry = u32::try_from(position + 1).unwrap_or(0));
            *inserted += 1;
        }
    }

    /// The longest match for the bytes at `at` among up to
    /// [`CHAIN_ATTEMPTS`] earlier positions with the same hash:
    /// `(earlier position, length)`.
    fn longest_match(&self, src: &[u8], at: usize, match_limit: usize) -> Option<(usize, usize)> {
        let sequence = read_u32(src, at);
        let mut candidate = self.table.get(hash(sequence)).copied().unwrap_or(0) as usize;
        let mut best: Option<(usize, usize)> = None;
        for _ in 0..CHAIN_ATTEMPTS {
            let Some(earlier) = candidate.checked_sub(1).filter(|&earlier| earlier < at) else {
                break;
            };
            if at - earlier > MAX_OFFSET {
                break;
            }
            let best_len = best.map_or(MIN_MATCH - 1, |(_, len)| len);
            // A candidate can only win if it also matches at the byte
            // where the best so far stopped; checking that first skips
            // most of the losers cheaply.
            if read_u32(src, earlier) == sequence
                && src.get(earlier + best_len) == src.get(at + best_len)
            {
                let len =
                    MIN_MATCH + match_length(src, earlier + MIN_MATCH, at + MIN_MATCH, match_limit);
                if len > best_len {
                    best = Some((earlier, len));
                }
                // A match that runs to the end of the block cannot be
                // beaten. Stopping here is also what keeps a long run of
                // one byte from being compared against itself once per
                // candidate.
                if at + len >= match_limit {
                    break;
                }
            }
            let distance = usize::from(self.chain.get(earlier & MAX_OFFSET).copied().unwrap_or(0));
            if distance == 0 {
                break;
            }
            candidate = candidate.saturating_sub(distance);
        }
        best
    }

    /// Append `src`, compressed as one block, to `out`, searching harder
    /// than [`compress`](Self::compress).
    ///
    /// Every position is remembered, in chains of positions that share a
    /// hash; each search walks its chain for the longest match rather
    /// than taking the most recent one; and a match is only taken if the
    /// next position does not offer a longer one. The block is the same
    /// format and is read by the same decompressor. It is smaller
    /// wherever the data repeats at more than one distance (the tests
    /// here hold it to a tenth smaller on word-like text) and costs more
    /// time to produce, up to the search depth per position. Use it for
    /// data written once and read often.
    pub fn compress_high(&mut self, src: &[u8], out: &mut Vec<u8>) {
        self.table.fill(0);
        self.chain.clear();
        self.chain.resize(MAX_OFFSET + 1, 0);
        out.reserve(max_compressed_len(src.len()).min(src.len() / 2 + 64));
        let searched = src.len().min(MAX_SEARCHED);
        if searched <= MATCH_FREE_TAIL {
            push_last_literals(out, src);
            return;
        }
        let search_end = searched - MATCH_FREE_TAIL;
        let match_limit = searched - LAST_LITERALS;
        let mut anchor = 0;
        let mut at = 0;
        let mut inserted = 0;
        while at < search_end {
            self.insert_until(src, &mut inserted, at);
            let Some((mut earlier, mut match_len)) = self.longest_match(src, at, match_limit)
            else {
                at += 1;
                continue;
            };
            // Lazy matching: give up this match for a longer one that
            // starts one byte later, as often as that keeps paying.
            while at + 1 < search_end {
                self.insert_until(src, &mut inserted, at + 1);
                match self.longest_match(src, at + 1, match_limit) {
                    Some((later_earlier, later_len)) if later_len > match_len => {
                        at += 1;
                        earlier = later_earlier;
                        match_len = later_len;
                    }
                    _ => break,
                }
            }
            let mut start = at;
            while start > anchor && earlier > 0 && src.get(start - 1) == src.get(earlier - 1) {
                start -= 1;
                earlier -= 1;
                match_len += 1;
            }
            push_sequence(
                out,
                src.get(anchor..start).unwrap_or(&[]),
                start - earlier,
                match_len,
            );
            at = start + match_len;
            anchor = at;
        }
        push_last_literals(out, src.get(anchor..).unwrap_or(&[]));
    }
}

/// Append `src`, compressed as one LZ4 block, to `out`.
///
/// Allocates a fresh match table; use a [`Compressor`] to compress many
/// buffers.
pub fn compress(src: &[u8], out: &mut Vec<u8>) {
    Compressor::new().compress(src, out);
}

/// Append `src`, compressed as one LZ4 block with the slower, more
/// thorough search of [`Compressor::compress_high`], to `out`.
pub fn compress_high(src: &[u8], out: &mut Vec<u8>) {
    Compressor::new().compress_high(src, out);
}

/// A length nibble of 15 is continued by bytes that are summed until one
/// is below 255.
fn read_length(src: &[u8], at: &mut usize, nibble: u8) -> Result<usize, Lz4Error> {
    let mut len = usize::from(nibble);
    if nibble == 15 {
        loop {
            let byte = *src.get(*at).ok_or(Lz4Error::TruncatedInput)?;
            *at += 1;
            // Each byte adds at most 255, so the sum is bounded by the
            // input's length; the check is for 32-bit targets.
            len = len
                .checked_add(usize::from(byte))
                .ok_or(Lz4Error::OutputOverrun)?;
            if byte != 255 {
                break;
            }
        }
    }
    Ok(len)
}

fn decompress_into(
    src: &[u8],
    raw_len: usize,
    out: &mut Vec<u8>,
    base: usize,
) -> Result<(), Lz4Error> {
    let mut at = 0;
    loop {
        let token = *src.get(at).ok_or(Lz4Error::TruncatedInput)?;
        at += 1;

        let literal_len = read_length(src, &mut at, token >> 4)?;
        let literal_end = at
            .checked_add(literal_len)
            .ok_or(Lz4Error::TruncatedInput)?;
        let literals = src.get(at..literal_end).ok_or(Lz4Error::TruncatedInput)?;
        let produced = out.len() - base;
        if literal_len > raw_len - produced {
            return Err(Lz4Error::OutputOverrun);
        }
        out.extend_from_slice(literals);
        at = literal_end;
        if at == src.len() {
            // The last sequence stops after its literals.
            break;
        }
        // Literals that reach into the match-free tail, or leave less
        // input than an offset, a token and the last five literals
        // need, can only belong to the last sequence.
        if produced + literal_len + MATCH_FREE_TAIL > raw_len
            || src.len() - at < 2 + 1 + LAST_LITERALS
        {
            return Err(Lz4Error::EndOfBlock { at });
        }

        let offset_at = at;
        let offset_bytes = src.get(at..at + 2).ok_or(Lz4Error::TruncatedInput)?;
        let offset = usize::from(u16::from_le_bytes(
            offset_bytes.try_into().unwrap_or([0; 2]),
        ));
        at += 2;
        if offset == 0 {
            return Err(Lz4Error::ZeroOffset { at: offset_at });
        }
        let produced = out.len() - base;
        if offset > produced {
            return Err(Lz4Error::OffsetOutOfRange { at: offset_at });
        }
        let match_len = read_length(src, &mut at, token & 0x0F)?
            .checked_add(MIN_MATCH)
            .ok_or(Lz4Error::OutputOverrun)?;
        if match_len > raw_len - produced {
            return Err(Lz4Error::OutputOverrun);
        }
        if match_len + LAST_LITERALS > raw_len - produced {
            // The last five bytes of a block are always literals.
            return Err(Lz4Error::EndOfBlock { at: offset_at });
        }
        // A match may overlap its own output (offset 1 repeats one
        // byte). Copying what exists and doubling handles that without a
        // byte-at-a-time loop.
        let start = out.len() - offset;
        let mut remaining = match_len;
        while remaining > 0 {
            let available = (out.len() - start).min(remaining);
            out.extend_from_within(start..start + available);
            remaining -= available;
        }
    }
    let got = out.len() - base;
    if got == raw_len {
        Ok(())
    } else {
        Err(Lz4Error::OutputShort {
            wanted: raw_len,
            got,
        })
    }
}

/// Append the `raw_len` bytes that block `src` decompresses to onto
/// `out`.
///
/// `raw_len` is a promise the caller makes on the block's behalf, and it
/// is enforced: the block must decode to exactly that many bytes. Memory
/// grows with what is actually decoded, never with `raw_len` itself, so
/// a small block declaring a huge length costs only its own contents
/// before it is refused.
///
/// # Errors
///
/// An [`Lz4Error`] naming what is wrong with the block; `out` is left as
/// it was.
pub fn decompress(src: &[u8], raw_len: usize, out: &mut Vec<u8>) -> Result<(), Lz4Error> {
    let base = out.len();
    out.reserve(raw_len.min(max_decompressed_len(src.len())).min(1 << 26));
    let result = decompress_into(src, raw_len, out, base);
    if result.is_err() {
        out.truncate(base);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A small deterministic generator, so the tests need no clock and
    /// no dependency.
    struct Xorshift(u64);

    impl Xorshift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn bytes(&mut self, len: usize) -> Vec<u8> {
            (0..len).map(|_| self.next().to_le_bytes()[3]).collect()
        }
    }

    fn round_trip(data: &[u8]) -> usize {
        // The thorough search must give a valid block too, never a
        // larger one than the fast search by more than a token or two.
        let mut dense = Vec::new();
        compress_high(data, &mut dense);
        let mut unpacked = Vec::new();
        decompress(&dense, data.len(), &mut unpacked).expect("a block the thorough search wrote");
        assert_eq!(unpacked, data);
        let mut packed = Vec::new();
        compress(data, &mut packed);
        assert!(
            dense.len() <= packed.len() + 8,
            "{} against {}",
            dense.len(),
            packed.len()
        );
        assert!(packed.len() <= max_compressed_len(data.len()));
        let mut unpacked = vec![0xAA; 3];
        decompress(&packed, data.len(), &mut unpacked).expect("a block this crate wrote");
        assert_eq!(&unpacked[..3], [0xAA; 3], "existing output is kept");
        assert_eq!(&unpacked[3..], data);
        packed.len()
    }

    #[test]
    fn random_and_repetitive_data_round_trip() {
        let mut random = Xorshift(0x1234_5678_9ABC_DEF1);
        for len in [
            0, 1, 4, 5, 12, 13, 14, 15, 16, 64, 255, 256, 270, 1000, 70_000,
        ] {
            let noise = random.bytes(len);
            round_trip(&noise);
            round_trip(&vec![7_u8; len]);
        }
        // Repetitive data shrinks a great deal; noise barely grows.
        let zeros = vec![0_u8; 100_000];
        assert!(round_trip(&zeros) < 500);
        let text = b"the quick brown fox jumps over the lazy dog. ".repeat(500);
        assert!(round_trip(&text) < text.len() / 10);
        let noise = random.bytes(100_000);
        assert!(round_trip(&noise) <= noise.len() + noise.len() / 200 + 16);

        // Structured records: a counter and mostly-constant fields.
        let mut records = Vec::new();
        for index in 0..5000_u32 {
            records.extend_from_slice(&index.to_le_bytes());
            records.extend_from_slice(&[1, 0, 0, 0, 0xFF, 0xFF, 0, 0]);
            records.extend_from_slice(&(index % 7).to_le_bytes());
        }
        assert!(round_trip(&records) < records.len() / 2);

        // Matches farther back than the window cannot be used, and data
        // mixing both kinds still round-trips.
        let mut mixed = random.bytes(3000);
        mixed.extend(random.bytes(70_000));
        let head = mixed[..3000].to_vec();
        mixed.extend_from_slice(&head);
        mixed.extend_from_slice(&[9; 300]);
        round_trip(&mixed);

        // A reused compressor gives the same block as a fresh one.
        let mut reused = Compressor::new();
        let (mut first, mut second, mut fresh) = (Vec::new(), Vec::new(), Vec::new());
        reused.compress(&noise, &mut first);
        reused.compress(&text, &mut second);
        compress(&text, &mut fresh);
        assert_eq!(second, fresh);
    }

    #[test]
    fn the_thorough_search_finds_more_on_text_like_data() {
        let words = [
            "save",
            "player",
            "position",
            "inventory",
            "quest",
            "health",
            "weapon",
            "armour",
            "village",
            "forest",
            "castle",
            "dragon",
            "merchant",
            "potion",
            "level",
            "experience",
        ];
        let mut random = Xorshift(7);
        let mut text = Vec::new();
        while text.len() < 60_000 {
            let word = words[usize::from(random.next().to_le_bytes()[2] % 16)];
            text.extend_from_slice(word.as_bytes());
            text.push(b' ');
        }
        let (mut fast, mut high) = (Vec::new(), Vec::new());
        compress(&text, &mut fast);
        compress_high(&text, &mut high);
        assert!(
            high.len() * 100 < fast.len() * 90,
            "thorough {} against fast {} of {}",
            high.len(),
            fast.len(),
            text.len()
        );
    }

    #[test]
    fn a_block_from_the_format_description_decodes() {
        // Token 0x8F: eight literals, match length 15+4 continued by one
        // extra byte (3) = 22, offset 8; then five final literals.
        let mut block = vec![0x8F];
        block.extend_from_slice(b"abcdefgh");
        block.extend_from_slice(&[8, 0, 3]);
        block.push(0x50);
        block.extend_from_slice(b"vwxyz");
        let mut out = Vec::new();
        decompress(&block, 35, &mut out).expect("a hand-built block");
        assert_eq!(out, b"abcdefghabcdefghabcdefghabcdefvwxyz");

        // Offset 1 repeats a single byte.
        let run = [0x1B, b'z', 1, 0, 0x50, b'a', b'b', b'c', b'd', b'e'];
        let mut out = Vec::new();
        decompress(&run, 21, &mut out).expect("an overlapping match");
        assert_eq!(out, b"zzzzzzzzzzzzzzzzabcde");
    }

    #[test]
    fn malformed_blocks_are_refused_and_leave_the_output_alone() {
        let refuse = |block: &[u8], raw_len: usize| {
            let mut out = vec![1, 2, 3];
            let error = decompress(block, raw_len, &mut out).expect_err("a malformed block");
            assert_eq!(out, [1, 2, 3], "a refusal leaves the output as it was");
            error
        };
        assert_eq!(refuse(&[], 0), Lz4Error::TruncatedInput);
        // Literals that are not there.
        assert_eq!(refuse(&[0x50, b'a', b'b'], 5), Lz4Error::TruncatedInput);
        // A literal length that never stops.
        assert_eq!(
            refuse(&[0xF0, 255, 255, 255], 4000),
            Lz4Error::TruncatedInput
        );
        // A match with half its offset: not enough input left for any
        // sequence but the last.
        assert_eq!(refuse(&[0x10, b'a', 1], 10), Lz4Error::EndOfBlock { at: 2 });
        let tail = [0x50, b'v', b'w', b'x', b'y', b'z'];
        let with_tail = |head: &[u8]| [head, &tail[..]].concat();
        // Offset zero.
        assert_eq!(
            refuse(&with_tail(&[0x10, b'a', 0, 0]), 30),
            Lz4Error::ZeroOffset { at: 2 }
        );
        // An offset reaching before the start of this block's output —
        // even though the output buffer has older bytes in front of it.
        assert_eq!(
            refuse(&with_tail(&[0x10, b'a', 2, 0]), 30),
            Lz4Error::OffsetOutOfRange { at: 2 }
        );
        // More output than declared: by literals, and by a match.
        assert_eq!(
            refuse(&[0x30, b'a', b'b', b'c'], 2),
            Lz4Error::OutputOverrun
        );
        assert_eq!(
            refuse(&with_tail(&[0x1F, b'a', 1, 0, 255, 255, 0]), 100),
            Lz4Error::OutputOverrun
        );
        // Less output than declared.
        assert_eq!(
            refuse(&[0x20, b'a', b'b'], 9),
            Lz4Error::OutputShort { wanted: 9, got: 2 }
        );
        // A block that ends on a match instead of final literals.
        assert_eq!(
            refuse(&[0x10, b'a', 1, 0], 5),
            Lz4Error::EndOfBlock { at: 2 }
        );
        // The end-of-block rules other decoders enforce: a match that
        // ends one byte before the end (the last five bytes are always
        // literals) ...
        assert_eq!(
            refuse(&[0x40, b'a', b'b', b'c', b'd', 4, 0, 0x10, b'X'], 9),
            Lz4Error::EndOfBlock { at: 5 }
        );
        assert_eq!(
            refuse(&[0x1F, b'a', 1, 0, 0, 0x40, b'w', b'x', b'y', b'z'], 24),
            Lz4Error::EndOfBlock { at: 2 }
        );
        // ... and a match starting within the last twelve bytes.
        assert_eq!(
            refuse(&with_tail(&[0x50, b'a', b'b', b'c', b'd', b'e', 5, 0]), 14),
            Lz4Error::EndOfBlock { at: 6 }
        );

        // Every truncation and every single-byte corruption of a real
        // block is either refused or decodes to the declared length —
        // never a panic, never an overrun.
        let mut random = Xorshift(42);
        let mut data = b"abcabcabcabc-0123456789-".repeat(40);
        data.extend(random.bytes(200));
        let mut packed = Vec::new();
        compress(&data, &mut packed);
        for cut in 0..packed.len() {
            let mut out = Vec::new();
            assert!(
                decompress(&packed[..cut], data.len(), &mut out).is_err(),
                "cut at {cut}"
            );
        }
        for index in 0..packed.len() {
            let mut damaged = packed.clone();
            damaged[index] ^= 1 << (index % 8);
            let mut out = Vec::new();
            if decompress(&damaged, data.len(), &mut out).is_ok() {
                assert_eq!(out.len(), data.len());
            } else {
                assert_eq!(out, b"");
            }
        }
    }

    #[test]
    fn errors_describe_the_damage() {
        let cases = [
            (
                Lz4Error::TruncatedInput,
                "the block ends inside a sequence".to_owned(),
            ),
            (
                Lz4Error::ZeroOffset { at: 4 },
                "a match offset of zero at byte 4".to_owned(),
            ),
            (
                Lz4Error::OffsetOutOfRange { at: 6 },
                "the match at byte 6 reaches before the start of the output".to_owned(),
            ),
            (
                Lz4Error::OutputOverrun,
                "the block holds more than its declared length".to_owned(),
            ),
            (
                Lz4Error::OutputShort { wanted: 9, got: 3 },
                "the block holds 3 bytes and declares 9".to_owned(),
            ),
            (
                Lz4Error::EndOfBlock { at: 2 },
                "the sequence at byte 2 breaks the end-of-block rules".to_owned(),
            ),
        ];
        for (error, text) in cases {
            assert_eq!(error.to_string(), text);
        }
    }

    #[test]
    fn default_compressor_matches_a_new_one() {
        let data = b"abcdabcdabcdabcdabcdabcdabcdabcdabcdabcd-tail-bytes".repeat(3);
        let mut a = Vec::new();
        let mut b = Vec::new();
        Compressor::default().compress(&data, &mut a);
        Compressor::new().compress(&data, &mut b);
        assert_eq!(a, b);
    }

    #[test]
    fn low_entropy_inputs_round_trip_with_backward_extended_matches() {
        let mut random = Xorshift(0xDEAD_BEEF_0BAD_F00D);
        for _ in 0..400 {
            let len = 20 + usize::try_from(random.next() % 300).unwrap_or(0);
            let alphabet = 2 + random.next() % 3;
            let data: Vec<u8> = (0..len)
                .map(|_| u8::try_from(random.next() % alphabet).unwrap_or(0))
                .collect();
            round_trip(&data);
        }
    }

    #[test]
    fn a_later_longer_match_is_extended_back_over_the_byte_the_search_skipped() {
        let mut random = Xorshift(0x0123_4567_89AB_CDEF);
        let noise = |random: &mut Xorshift, len: usize| -> Vec<u8> {
            random
                .bytes(len)
                .into_iter()
                .map(|byte| byte | 0x80)
                .collect()
        };
        let mut data = b"Qabcdefgh12345XYZ".to_vec();
        data.extend(noise(&mut random, 40));
        // More look-alike starts than the search will walk, each nearer
        // than the real earlier copy and none of them continuing it.
        for _ in 0..100 {
            data.extend_from_slice(b"Qabc");
            data.extend(noise(&mut random, 3));
        }
        data.extend(noise(&mut random, 8));
        data.extend_from_slice(b"Qabcdefgh12345XYZ");
        data.extend(noise(&mut random, 20));
        let size = round_trip(&data);
        assert!(size < data.len());
    }
}
