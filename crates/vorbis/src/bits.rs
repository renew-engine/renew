//! The Vorbis bit packer, read side (specification section 2): values
//! are packed from the least significant bit of each byte upwards, and
//! reading past the end of a packet is a state, not a fault.

/// Reads unsigned fields of 0 to 32 bits from a packet, least
/// significant bit first.
///
/// Once a read asks for more bits than remain, the reader is at
/// end-of-packet: that read and every later one return `None`
/// (section 2.1.8), and nothing is consumed by the failing read.
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    /// Next byte of `data` to move into the accumulator.
    next: usize,
    /// Buffered bits, the next one in bit 0.
    acc: u64,
    /// How many bits of `acc` are valid.
    count: u32,
    eop: bool,
}

impl<'a> BitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Self {
        let mut reader = Self {
            data,
            next: 0,
            acc: 0,
            count: 0,
            eop: false,
        };
        reader.refill();
        reader
    }

    /// Keep at least 57 bits buffered while the packet has them.
    #[inline]
    fn refill(&mut self) {
        while self.count <= 56 {
            let Some(&byte) = self.data.get(self.next) else {
                return;
            };
            self.acc |= u64::from(byte) << self.count;
            self.next += 1;
            self.count += 8;
        }
    }

    /// The next `bits` bits without consuming them; bits past the end of
    /// the packet read as zero. `bits` is at most 32.
    #[inline]
    pub(crate) fn peek(&mut self, bits: u32) -> u32 {
        debug_assert!(bits <= 32, "peek of {bits} bits is wider than 32");
        if self.count < bits {
            self.refill();
        }
        (self.acc & ((1_u64 << bits) - 1)) as u32
    }

    /// Bits still unread.
    pub(crate) fn remaining(&self) -> u64 {
        if self.eop {
            return 0;
        }
        u64::from(self.count) + 8 * (self.data.len() - self.next) as u64
    }

    /// Consume `bits` bits already examined with [`peek`](Self::peek).
    /// Returns `false` (and enters end-of-packet) when fewer remain.
    #[inline]
    pub(crate) fn consume(&mut self, bits: u32) -> bool {
        if self.eop {
            return false;
        }
        if self.count < bits {
            self.refill();
            if self.count < bits {
                self.eop = true;
                return false;
            }
        }
        self.acc = self.acc.checked_shr(bits).unwrap_or(0);
        self.count -= bits;
        true
    }

    /// Read an unsigned field of `bits` bits (0 to 32).
    #[inline]
    pub(crate) fn read(&mut self, bits: u32) -> Option<u32> {
        if self.eop {
            return None;
        }
        let value = self.peek(bits);
        if self.consume(bits) {
            Some(value)
        } else {
            None
        }
    }

    /// Read one bit as a flag.
    #[inline]
    pub(crate) fn flag(&mut self) -> Option<bool> {
        self.read(1).map(|bit| bit == 1)
    }
}

/// The position of the highest set bit, counting from one; zero for
/// zero (`ilog`, section 9.2.1).
pub(crate) fn ilog(value: u32) -> u32 {
    32 - value.leading_zeros()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_come_least_significant_bit_first() {
        // The coding example of section 2.1.6: 12 (4 bits), -1 as 3 bits
        // (7), 17 (7 bits), 6969 (13 bits) packed into these bytes.
        let bytes = [0b1111_1100, 0b0100_1000, 0b1100_1110, 0b0000_0110];
        let mut reader = BitReader::new(&bytes);
        assert_eq!(reader.read(4), Some(12));
        assert_eq!(reader.read(3), Some(7));
        assert_eq!(reader.read(7), Some(17));
        assert_eq!(reader.read(13), Some(6969));
    }

    #[test]
    fn end_of_packet_sticks_and_zero_bit_reads_follow_the_rules() {
        let bytes = [0xff];
        let mut reader = BitReader::new(&bytes);
        assert_eq!(reader.read(8), Some(0xff));
        // At the end but not past it: a zero-bit read succeeds.
        assert_eq!(reader.read(0), Some(0));
        assert_eq!(reader.read(1), None);
        assert_eq!(reader.remaining(), 0);
        // After end-of-packet even a zero-bit read fails.
        assert_eq!(reader.read(0), None);
    }

    #[test]
    fn a_failed_read_consumes_nothing_and_32_bit_reads_work() {
        let bytes = [0x78, 0x56, 0x34, 0x12, 0xab];
        let mut reader = BitReader::new(&bytes);
        assert_eq!(reader.read(32), Some(0x1234_5678));
        assert_eq!(reader.remaining(), 8);
        assert_eq!(reader.read(9), None);
        assert_eq!(reader.remaining(), 0);
    }

    #[test]
    fn ilog_matches_the_specification_examples() {
        assert_eq!(ilog(0), 0);
        assert_eq!(ilog(1), 1);
        assert_eq!(ilog(2), 2);
        assert_eq!(ilog(3), 2);
        assert_eq!(ilog(4), 3);
        assert_eq!(ilog(7), 3);
        assert_eq!(ilog(u32::MAX), 32);
    }
}

#[test]
fn consuming_across_the_accumulator_preserves_the_next_field() {
    let mut bits = BitReader::new(&[1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    assert!(bits.consume(32));
    assert!(bits.consume(24));
    assert!(bits.consume(16));
    assert_eq!(bits.read(8), Some(10));
    assert_eq!(bits.remaining(), 0);
}
