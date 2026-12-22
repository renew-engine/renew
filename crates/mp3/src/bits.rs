//! A most-significant-bit-first reader over a byte slice. Reads past the end
//! yield zero bits; callers compare the position with their own limits.

pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    /// Current position in bits from the start of the slice.
    pub(crate) fn position(&self) -> usize {
        self.pos
    }

    pub(crate) fn set_position(&mut self, bit: usize) {
        self.pos = bit;
    }

    /// The next 64 bits, left-aligned, without consuming them. At least 57
    /// of them are valid stream bits (or zeros past the end).
    #[inline]
    pub(crate) fn peek64(&self) -> u64 {
        let byte = self.pos >> 3;
        let mut b = [0u8; 8];
        if let Some(chunk) = self.data.get(byte..byte + 8) {
            b.copy_from_slice(chunk);
        } else {
            for (i, slot) in b.iter_mut().enumerate() {
                *slot = self.data.get(byte + i).copied().unwrap_or(0);
            }
        }
        let word = u64::from_be_bytes(b);
        word << (self.pos & 7)
    }

    #[inline]
    pub(crate) fn skip(&mut self, bits: usize) {
        self.pos += bits;
    }

    /// Reads `n` bits (at most 32) as an unsigned number.
    #[inline]
    pub(crate) fn read(&mut self, n: u32) -> u32 {
        debug_assert!(
            n <= 32,
            "bit reads are at most 32 bits wide (asked for {n})"
        );
        if n == 0 {
            return 0;
        }
        let value = (self.peek64() >> (64 - n)) as u32;
        self.pos += n as usize;
        value
    }

    #[inline]
    pub(crate) fn read_bool(&mut self) -> bool {
        self.read(1) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::BitReader;

    #[test]
    fn reads_across_bytes_and_past_the_end() {
        let mut r = BitReader::new(&[0b1010_1100, 0b0101_0011]);
        assert_eq!(r.read(3), 0b101);
        assert_eq!(r.read(7), 0b011_0001);
        assert_eq!(r.read(6), 0b01_0011);
        assert_eq!(r.position(), 16);
        assert_eq!(r.read(9), 0, "past the end reads zeros");
    }
}
