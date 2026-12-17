//! The entropy-coded segment: a bit reader that undoes byte stuffing and
//! stops at markers, and canonical Huffman tables with a nine-bit lookup.

/// Zig-zag position → natural (row-major) position inside an 8×8 block.
pub(crate) const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// How many leading bits the direct lookup resolves.
const FAST_BITS: u32 = 9;

/// A canonical Huffman code as a decoder wants it.
pub(crate) struct HuffTable {
    /// Indexed by the next nine bits: `(length << 8) | symbol`, or zero when
    /// the code is longer than nine bits.
    fast: [u16; 1 << FAST_BITS],
    /// One past the largest code of each length, left-aligned to 16 bits.
    limit: [u32; 18],
    /// Index of the first symbol of each length minus its first code.
    delta: [i32; 17],
    /// Symbols in code order.
    values: [u8; 256],
    /// How many symbols the table defines.
    count: usize,
}

impl HuffTable {
    /// Build a table from the sixteen per-length counts and the symbols in
    /// code order. `None` when the counts describe more codes than a prefix
    /// code can hold or disagree with the number of symbols.
    pub(crate) fn build(counts: &[u8; 16], symbols: &[u8]) -> Option<Self> {
        let total: usize = counts.iter().map(|count| usize::from(*count)).sum();
        if total > 256 || symbols.len() != total {
            return None;
        }
        let mut table = Self {
            fast: [0; 1 << FAST_BITS],
            limit: [0; 18],
            delta: [0; 17],
            values: [0; 256],
            count: total,
        };
        table.values[..total].copy_from_slice(symbols);
        let mut code: u32 = 0;
        let mut next: usize = 0;
        for length in 1..=16u32 {
            let here = u32::from(counts[length as usize - 1]);
            table.delta[length as usize] = next as i32 - code as i32;
            if code + here > (1 << length) {
                return None;
            }
            if length <= FAST_BITS {
                let shift = FAST_BITS - length;
                for offset in 0..here {
                    let symbol = table.values[next + offset as usize];
                    let first = ((code + offset) << shift) as usize;
                    for entry in &mut table.fast[first..first + (1 << shift)] {
                        *entry = ((length as u16) << 8) | u16::from(symbol);
                    }
                }
            }
            code += here;
            next += here as usize;
            table.limit[length as usize] = code << (16 - length);
            code <<= 1;
        }
        table.limit[17] = u32::MAX;
        Some(table)
    }
}

/// Reads bits most-significant first from an entropy-coded segment.
///
/// A stuffed `FF 00` yields the byte `FF`. Any other `FF xx` is a marker:
/// the reader stops there and supplies zero bits instead, counting them so
/// the caller can tell real data from padding.
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    /// The next byte to take from `data`.
    pub(crate) pos: usize,
    acc: u64,
    bits: u32,
    /// Zero bits supplied since the last restart.
    padded: u32,
    stopped: bool,
    /// The data ran out (as opposed to a marker being reached).
    pub(crate) eof: bool,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8], pos: usize) -> Self {
        Self {
            data,
            pos,
            acc: 0,
            bits: 0,
            padded: 0,
            stopped: false,
            eof: false,
        }
    }

    fn next_byte(&mut self) -> u8 {
        if !self.stopped {
            match self.data.get(self.pos) {
                Some(0xFF) => match self.data.get(self.pos + 1) {
                    Some(0x00) => {
                        self.pos += 2;
                        return 0xFF;
                    }
                    Some(_) => self.stopped = true,
                    None => {
                        self.stopped = true;
                        self.eof = true;
                    }
                },
                Some(byte) => {
                    self.pos += 1;
                    return *byte;
                }
                None => {
                    self.stopped = true;
                    self.eof = true;
                }
            }
        }
        self.padded = self.padded.saturating_add(8);
        0
    }

    #[inline]
    fn fill(&mut self) {
        while self.bits <= 56 {
            let byte = self.next_byte();
            self.acc |= u64::from(byte) << (56 - self.bits);
            self.bits += 8;
        }
    }

    /// The next `count` bits (1..=16) as an unsigned number.
    #[inline]
    pub(crate) fn take(&mut self, count: u32) -> u32 {
        debug_assert!((1..=16).contains(&count));
        if self.bits < count {
            self.fill();
        }
        let value = (self.acc >> (64 - count)) as u32;
        self.acc <<= count;
        self.bits -= count;
        value
    }

    /// One bit.
    #[inline]
    pub(crate) fn bit(&mut self) -> bool {
        self.take(1) == 1
    }

    /// `count` bits (1..=16) read as JPEG's sign-extended magnitude.
    #[inline]
    pub(crate) fn receive_extend(&mut self, count: u32) -> i32 {
        let value = self.take(count) as i32;
        if value < (1 << (count - 1)) {
            value - (1 << count) + 1
        } else {
            value
        }
    }

    /// The next Huffman symbol, or `None` when the bits match no code.
    #[inline]
    pub(crate) fn decode(&mut self, table: &HuffTable) -> Option<u8> {
        if self.bits < 16 {
            self.fill();
        }
        let entry = table.fast[(self.acc >> (64 - FAST_BITS)) as usize];
        if entry != 0 {
            let length = u32::from(entry >> 8);
            self.acc <<= length;
            self.bits -= length;
            return Some(entry as u8);
        }
        let window = (self.acc >> 48) as u32;
        let mut length = FAST_BITS as usize + 1;
        while length <= 16 && window >= table.limit[length] {
            length += 1;
        }
        if length > 16 {
            return None;
        }
        let code = (window >> (16 - length)) as i32;
        let index = usize::try_from(code + table.delta[length]).ok()?;
        if index >= table.count {
            return None;
        }
        self.acc <<= length;
        self.bits -= length as u32;
        Some(table.values[index])
    }

    /// Whether padding bits have been consumed: the segment ended before
    /// the decoder was done with it.
    #[inline]
    pub(crate) fn overran(&self) -> bool {
        self.padded > self.bits
    }

    /// Drop buffered bits and resume reading at `pos`.
    pub(crate) fn restart(&mut self) {
        self.acc = 0;
        self.bits = 0;
        self.padded = 0;
        self.stopped = false;
    }

    /// Drop buffered bits and move to the next marker at or after `pos`,
    /// returning its code and leaving `pos` on its `FF`. `None` at the end
    /// of the data.
    pub(crate) fn find_marker(&mut self) -> Option<u8> {
        self.restart();
        let (marker, at) = next_marker(self.data, self.pos)?;
        self.pos = at;
        Some(marker)
    }
}

/// The first marker at or after `from`: its code and the offset of its
/// `FF`. Stuffed bytes and fill bytes are passed over.
pub(crate) fn next_marker(data: &[u8], from: usize) -> Option<(u8, usize)> {
    let mut at = from;
    loop {
        let offset = data.get(at..)?.iter().position(|byte| *byte == 0xFF)?;
        at += offset;
        match data.get(at + 1) {
            Some(0x00) => at += 2,
            Some(0xFF) => at += 1,
            Some(code) => return Some((*code, at)),
            None => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_small_code_decodes_and_stops_at_a_marker() {
        // Lengths: one 1-bit code (A), one 2-bit (B), two 3-bit (C, D).
        let mut counts = [0u8; 16];
        counts[0] = 1;
        counts[1] = 1;
        counts[2] = 2;
        let table = HuffTable::build(&counts, b"ABCD").expect("a valid code");
        // 0 | 10 | 110 | 111 | 0 ... then a stuffed FF and a marker.
        let data = [0b0101_1011, 0b1000_0000, 0xFF, 0x00, 0xFF, 0xD9];
        let mut reader = BitReader::new(&data, 0);
        let symbols: Vec<u8> = (0..4).filter_map(|_| reader.decode(&table)).collect();
        assert_eq!(symbols, b"ABCD");
        assert!(!reader.overran());
        assert_eq!(reader.take(7), 0);
        assert_eq!(reader.take(8), 0xFF, "the stuffed byte reads as FF");
        assert!(!reader.overran());
        reader.take(8);
        assert!(reader.overran(), "bits past the marker are padding");
        assert_eq!(reader.find_marker(), Some(0xD9));
    }

    #[test]
    fn oversubscribed_tables_are_refused() {
        let mut counts = [0u8; 16];
        counts[0] = 3;
        assert!(HuffTable::build(&counts, b"ABC").is_none());
        assert!(HuffTable::build(&[0; 16], b"A").is_none());
    }

    #[test]
    fn long_codes_take_the_slow_path() {
        // One code at each length 1..=12: 0, 10, 110, ...
        let mut counts = [0u8; 16];
        for count in counts.iter_mut().take(12) {
            *count = 1;
        }
        let symbols: Vec<u8> = (0..12).collect();
        let table = HuffTable::build(&counts, &symbols).expect("a valid code");
        // Eleven ones then a zero is the 12-bit code.
        let data = [0b1111_1111, 0x00, 0b1110_0000];
        let mut reader = BitReader::new(&data, 0);
        assert_eq!(reader.decode(&table), Some(11));
        assert_eq!(reader.decode(&table), Some(0));
    }
}
