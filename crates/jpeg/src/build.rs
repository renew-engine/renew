//! A JPEG assembler for tests: writes files from coefficients, so a test
//! states the picture it wants as numbers and needs no second decoder to
//! know what the answer is.
//!
//! The Huffman tables it writes are flat: every one of the 256 byte values
//! is a symbol, the first 128 with an eight-bit code and the rest with
//! nine bits. Any symbol a test wants to write is therefore legal in any
//! table, and the codes that are left over (the last 128 nine-bit ones)
//! are available for writing a code that names nothing.

/// A component of a frame header.
#[derive(Clone, Copy)]
pub(crate) struct Comp {
    pub id: u8,
    pub h: u8,
    pub v: u8,
    pub tq: u8,
}

/// A frame and what goes around it.
#[derive(Clone)]
pub(crate) struct Image {
    pub width: u16,
    pub height: u16,
    /// 0xC0 baseline, 0xC1 extended, 0xC2 progressive.
    pub marker: u8,
    pub precision: u8,
    pub comps: Vec<Comp>,
    /// MCUs per restart interval; 0 for none.
    pub restart: u16,
    /// Whole segments written straight after the start-of-image marker.
    pub before: Vec<Vec<u8>>,
}

impl Image {
    /// A baseline eight-bit frame with the given components, each
    /// numbered from 1 and using quantisation table 0.
    pub fn new(width: u16, height: u16, sampling: &[(u8, u8)]) -> Self {
        Self {
            width,
            height,
            marker: 0xC0,
            precision: 8,
            comps: sampling
                .iter()
                .zip(1u8..)
                .map(|(&(h, v), id)| Comp { id, h, v, tq: 0 })
                .collect(),
            restart: 0,
            before: Vec::new(),
        }
    }

    /// One component.
    pub fn grey(width: u16, height: u16) -> Self {
        Self::new(width, height, &[(1, 1)])
    }

    /// Three components without subsampling.
    pub fn colour(width: u16, height: u16) -> Self {
        Self::new(width, height, &[(1, 1), (1, 1), (1, 1)])
    }

    /// Blocks across and down one MCU's worth of component `index`, and
    /// the number of MCUs across and down the frame.
    fn geometry(&self) -> (Vec<(usize, usize)>, usize, usize) {
        if self.comps.len() == 1 {
            return (
                vec![(1, 1)],
                usize::from(self.width).div_ceil(8),
                usize::from(self.height).div_ceil(8),
            );
        }
        let h_max = self.comps.iter().map(|c| c.h).max().unwrap_or(1);
        let v_max = self.comps.iter().map(|c| c.v).max().unwrap_or(1);
        (
            self.comps
                .iter()
                .map(|c| (usize::from(c.h), usize::from(c.v)))
                .collect(),
            usize::from(self.width).div_ceil(8 * usize::from(h_max)),
            usize::from(self.height).div_ceil(8 * usize::from(v_max)),
        )
    }

    /// The four unit quantisation tables, as segments.
    pub fn quant() -> Vec<u8> {
        let mut out = Vec::new();
        for slot in 0..4u8 {
            let mut body = vec![slot];
            body.extend_from_slice(&[1; 64]);
            out.extend_from_slice(&segment(0xDB, &body));
        }
        out
    }

    /// The frame header segment.
    pub fn frame(&self) -> Vec<u8> {
        let mut frame = vec![self.precision];
        frame.extend_from_slice(&self.height.to_be_bytes());
        frame.extend_from_slice(&self.width.to_be_bytes());
        frame.push(self.comps.len() as u8);
        for c in &self.comps {
            frame.extend_from_slice(&[c.id, c.h << 4 | c.v, c.tq]);
        }
        segment(self.marker, &frame)
    }

    /// Everything before the scan: start of image, `before`, the
    /// quantisation tables, the frame header, the flat Huffman tables and
    /// the restart interval.
    pub fn head(&self) -> Vec<u8> {
        let mut out = vec![0xFF, 0xD8];
        for segment in &self.before {
            out.extend_from_slice(segment);
        }
        out.extend_from_slice(&Self::quant());
        out.extend_from_slice(&self.frame());
        out.extend_from_slice(&flat_tables());
        if self.restart > 0 {
            out.extend_from_slice(&segment(0xDD, &self.restart.to_be_bytes()));
        }
        out
    }

    /// A scan header over every component, table slot 0 for each.
    pub fn sos(&self, ss: u8, se: u8, ah_al: u8) -> Vec<u8> {
        let mut body = vec![self.comps.len() as u8];
        for c in &self.comps {
            body.extend_from_slice(&[c.id, 0x00]);
        }
        body.extend_from_slice(&[ss, se, ah_al]);
        segment(0xDA, &body)
    }

    /// The entropy-coded data of a sequential scan over every component.
    /// `block(component, column, row)` gives a block's coefficients in
    /// zigzag order, `[0]` being the DC value, for the block at that
    /// position of the component's own block grid.
    pub fn scan_data(&self, block: &dyn Fn(usize, usize, usize) -> [i32; 64]) -> Vec<u8> {
        let (shape, mcus_x, mcus_y) = self.geometry();
        let mut sink = Sink::default();
        let mut previous = [0i32; 4];
        let mut mcu = 0usize;
        for row in 0..mcus_y {
            for column in 0..mcus_x {
                if self.restart > 0 && mcu > 0 && mcu.is_multiple_of(usize::from(self.restart)) {
                    let number = (mcu / usize::from(self.restart) - 1) % 8;
                    sink.marker(0xD0 + number as u8);
                    previous = [0; 4];
                }
                for (index, &(across, down)) in shape.iter().enumerate() {
                    for by in 0..down {
                        for bx in 0..across {
                            let coefficients = block(index, column * across + bx, row * down + by);
                            sink.block(&coefficients, &mut previous[index]);
                        }
                    }
                }
                mcu += 1;
            }
        }
        sink.align();
        sink.bytes
    }

    /// A whole sequential file: head, a scan header, the data and the end
    /// marker.
    pub fn file(&self, block: &dyn Fn(usize, usize, usize) -> [i32; 64]) -> Vec<u8> {
        let mut out = self.head();
        out.extend_from_slice(&self.sos(0, 63, 0));
        out.extend_from_slice(&self.scan_data(block));
        out.extend_from_slice(&[0xFF, 0xD9]);
        out
    }
}

/// A block of zigzag coefficients with only the DC value set.
pub(crate) fn flat(dc: i32) -> [i32; 64] {
    let mut block = [0; 64];
    block[0] = dc;
    block
}

/// The DC coefficient (unit quantiser) of a block that decodes to `sample`
/// at eight bits.
pub(crate) const fn level(sample: i32) -> i32 {
    (sample - 128) * 8
}

/// A marker segment: `FF marker`, the length, the body.
pub(crate) fn segment(marker: u8, body: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, marker];
    out.extend_from_slice(
        &u16::try_from(body.len() + 2)
            .unwrap_or(u16::MAX)
            .to_be_bytes(),
    );
    out.extend_from_slice(body);
    out
}

/// One Huffman table definition body for `class` (0 DC, 1 AC) and `slot`.
fn table(class: u8, slot: u8, counts: [u8; 16], symbols: &[u8]) -> Vec<u8> {
    let mut body = vec![class << 4 | slot];
    body.extend_from_slice(&counts);
    body.extend_from_slice(symbols);
    body
}

/// The flat DC and AC tables in slot 0, as two segments.
pub(crate) fn flat_tables() -> Vec<u8> {
    let mut counts = [0u8; 16];
    counts[7] = 128;
    counts[8] = 128;
    let symbols: Vec<u8> = (0..=255).collect();
    let mut out = segment(0xC4, &table(0, 0, counts, &symbols));
    out.extend_from_slice(&segment(0xC4, &table(1, 0, counts, &symbols)));
    out
}

/// A bit sink that writes JPEG entropy-coded data: bytes are stuffed,
/// markers are aligned.
#[derive(Default, Clone)]
pub(crate) struct Sink {
    pub bytes: Vec<u8>,
    acc: u32,
    held: u32,
}

impl Sink {
    /// The low `count` (at most 16) bits of `value`.
    pub fn put(&mut self, value: u32, count: u32) {
        self.acc = (self.acc << count) | (value & ((1 << count) - 1));
        self.held += count;
        while self.held >= 8 {
            let byte = ((self.acc >> (self.held - 8)) & 0xFF) as u8;
            self.bytes.push(byte);
            if byte == 0xFF {
                self.bytes.push(0);
            }
            self.held -= 8;
        }
        self.acc &= (1 << self.held) - 1;
    }

    /// The code of `symbol` in a flat table.
    pub fn symbol(&mut self, symbol: u8) {
        if symbol < 128 {
            self.put(u32::from(symbol), 8);
        } else {
            self.put(256 + u32::from(symbol) - 128, 9);
        }
    }

    /// The code no symbol has: nine one bits.
    pub fn nothing(&mut self) {
        self.put(0x1FF, 9);
    }

    /// A signed value as its magnitude category and extra bits.
    pub fn value(&mut self, value: i32) {
        let (size, bits) = magnitude(value);
        self.put(bits, size);
    }

    /// Pad to a byte with one bits.
    pub fn align(&mut self) {
        if self.held > 0 {
            let pad = 8 - self.held;
            self.put((1 << pad) - 1, pad);
        }
    }

    /// Align, then write a marker.
    pub fn marker(&mut self, marker: u8) {
        self.align();
        self.bytes.extend_from_slice(&[0xFF, marker]);
    }

    /// One sequential block: the DC difference and the run-length coded AC
    /// coefficients.
    fn block(&mut self, zigzag: &[i32; 64], previous: &mut i32) {
        let (size, bits) = magnitude(zigzag[0] - *previous);
        *previous = zigzag[0];
        self.symbol(size as u8);
        self.put(bits, size);
        let mut run = 0u8;
        for &value in &zigzag[1..] {
            if value == 0 {
                run += 1;
                continue;
            }
            while run > 15 {
                self.symbol(0xF0);
                run -= 16;
            }
            let (size, bits) = magnitude(value);
            self.symbol(run << 4 | size as u8);
            self.put(bits, size);
            run = 0;
        }
        if run > 0 {
            self.symbol(0x00);
        }
    }
}

/// A value's magnitude category and the bits written after its symbol.
fn magnitude(value: i32) -> (u32, u32) {
    let size = 32 - value.unsigned_abs().leading_zeros();
    let bits = if value < 0 {
        (value - 1) as u32
    } else {
        value as u32
    };
    (size, bits & ((1 << size) - 1))
}
