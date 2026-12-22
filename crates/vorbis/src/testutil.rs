//! Helpers for building bitstreams in tests.

/// Packs values least significant bit first, as the Vorbis bit packer.
pub(crate) struct BitWriter {
    pub(crate) bytes: Vec<u8>,
    bit: u32,
}

impl BitWriter {
    pub(crate) fn new() -> Self {
        Self {
            bytes: Vec::new(),
            bit: 0,
        }
    }

    pub(crate) fn write(&mut self, value: u32, bits: u32) {
        for i in 0..bits {
            if self.bit == 0 {
                self.bytes.push(0);
            }
            let last = self.bytes.len() - 1;
            self.bytes[last] |= (((value >> i) & 1) as u8) << self.bit;
            self.bit = (self.bit + 1) % 8;
        }
    }
}
