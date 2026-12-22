//! Floors (specification sections 6 and 7): the spectral envelope each
//! channel's residue is multiplied by.

use crate::bits::{BitReader, ilog};
use crate::codebook::Codebook;
use crate::error::{Header, VorbisError};
use crate::tables::FLOOR1_INVERSE_DB;

/// The most X values a floor 1 may declare, including the two implicit
/// end points (section 7.2.2).
pub(crate) const FLOOR1_MAX_VALUES: usize = 65;

/// The longest LSP order a floor 0 can declare (8 bits).
pub(crate) const FLOOR0_MAX_ORDER: usize = 255;

/// One floor configuration of the setup header.
#[derive(Debug, Clone)]
pub(crate) enum Floor {
    Zero(Floor0),
    One(Floor1),
}

/// Floor type 0: an LSP filter response on a Bark-scale axis.
#[derive(Debug, Clone)]
pub(crate) struct Floor0 {
    order: usize,
    amplitude_bits: u32,
    amplitude_offset: u32,
    books: Vec<u8>,
    bark_map_size: u32,
    /// The Bark map for the short and the long block (section 6.2.3),
    /// one entry per spectral line.
    maps: [Vec<u32>; 2],
}

/// One partition class of a floor 1.
#[derive(Debug, Clone, Copy)]
struct Class {
    dimensions: usize,
    subclass_bits: u32,
    masterbook: u8,
    /// Books per subclass; `None` codes a zero.
    books: [Option<u8>; 8],
}

/// Floor type 1: a piecewise-linear envelope in a dB-like domain.
#[derive(Debug, Clone)]
pub(crate) struct Floor1 {
    partitions: Vec<u8>,
    classes: Vec<Class>,
    multiplier: i32,
    xs: Vec<u32>,
    /// Indices into `xs` in ascending X order.
    order: Vec<u8>,
    /// Low and high neighbour of each X value from the third on.
    neighbors: Vec<(u8, u8)>,
}

/// The per-channel result of decoding a floor from a packet.
pub(crate) struct FloorState {
    /// Floor 1 Y values, and after synthesis step 1 the final Y values.
    /// Wide: before the final clamp, a hostile setup can drive the
    /// predictions far outside the floor's range.
    pub(crate) ys: [i64; FLOOR1_MAX_VALUES],
    /// Floor 1 step-2 flags.
    pub(crate) used: [bool; FLOOR1_MAX_VALUES],
    /// Floor 0 amplitude.
    pub(crate) amplitude: u64,
    /// Floor 0 LSP coefficients, cosines already taken.
    pub(crate) lsp_cos: [f32; FLOOR0_MAX_ORDER],
}

impl FloorState {
    pub(crate) fn new() -> Self {
        Self {
            ys: [0; FLOOR1_MAX_VALUES],
            used: [false; FLOOR1_MAX_VALUES],
            amplitude: 0,
            lsp_cos: [0.0; FLOOR0_MAX_ORDER],
        }
    }
}

fn bad(floor: u8, reason: &'static str) -> VorbisError {
    VorbisError::InvalidFloor { floor, reason }
}

const TRUNCATED: VorbisError = VorbisError::HeaderTruncated {
    header: Header::Setup,
};

/// The Bark scale (section 6.2.3, as corrected by the 2015-02-27 errata).
fn bark(x: f64) -> f64 {
    13.1 * (0.000_74 * x).atan() + 2.24 * (0.000_000_018_5 * x * x).atan() + 0.000_1 * x
}

impl Floor {
    /// Read one floor configuration. `blocksizes` are the short and long
    /// block sizes, for the floor 0 Bark maps.
    pub(crate) fn read(
        reader: &mut BitReader<'_>,
        index: u8,
        books: &[Codebook],
        blocksizes: [usize; 2],
    ) -> Result<Self, VorbisError> {
        match reader.read(16).ok_or(TRUNCATED)? {
            0 => Floor0::read(reader, index, books, blocksizes).map(Floor::Zero),
            1 => Floor1::read(reader, index, books).map(Floor::One),
            _ => Err(bad(index, "a floor type above 1 is reserved")),
        }
    }

    /// Read this floor's data for one channel from an audio packet.
    /// Returns `false` when the channel is unused in this packet,
    /// including at end-of-packet (sections 6.2.2 and 7.2.3).
    pub(crate) fn decode(
        &self,
        reader: &mut BitReader<'_>,
        books: &[Codebook],
        state: &mut FloorState,
    ) -> bool {
        match self {
            Floor::Zero(floor) => floor.decode(reader, books, state).is_some(),
            Floor::One(floor) => floor.decode(reader, books, state).is_some(),
        }
    }

    /// Multiply the first `n` values of `spectrum` by this floor's curve.
    pub(crate) fn apply(&self, state: &mut FloorState, long: bool, spectrum: &mut [f32]) {
        match self {
            Floor::Zero(floor) => floor.apply(state, long, spectrum),
            Floor::One(floor) => floor.apply(state, spectrum),
        }
    }
}

impl Floor0 {
    fn read(
        reader: &mut BitReader<'_>,
        index: u8,
        books: &[Codebook],
        blocksizes: [usize; 2],
    ) -> Result<Self, VorbisError> {
        let order = reader.read(8).ok_or(TRUNCATED)? as usize;
        let rate = reader.read(16).ok_or(TRUNCATED)?;
        let bark_map_size = reader.read(16).ok_or(TRUNCATED)?;
        let amplitude_bits = reader.read(6).ok_or(TRUNCATED)?;
        let amplitude_offset = reader.read(8).ok_or(TRUNCATED)?;
        let book_count = reader.read(4).ok_or(TRUNCATED)? as usize + 1;
        let mut list = Vec::with_capacity(book_count);
        for _ in 0..book_count {
            let book = reader.read(8).ok_or(TRUNCATED)? as u8;
            if usize::from(book) >= books.len() {
                return Err(bad(index, "a floor 0 book beyond the last codebook"));
            }
            list.push(book);
        }
        if bark_map_size == 0 {
            return Err(bad(index, "a floor 0 with an empty Bark map"));
        }
        let maps = blocksizes.map(|size| {
            let n = size / 2;
            let scale = f64::from(bark_map_size) / bark(0.5 * f64::from(rate));
            (0..n)
                .map(|i| {
                    let foobar =
                        (bark(f64::from(rate) * i as f64 / (2.0 * n as f64)) * scale).floor();
                    // A rate of zero makes the scale infinite; such a floor
                    // maps every line to the top of the map.
                    let foobar = if foobar.is_finite() && foobar >= 0.0 {
                        foobar as u32
                    } else {
                        u32::MAX
                    };
                    foobar.min(bark_map_size - 1)
                })
                .collect()
        });
        Ok(Self {
            order,
            amplitude_bits,
            amplitude_offset,
            books: list,
            bark_map_size,
            maps,
        })
    }

    fn decode(
        &self,
        reader: &mut BitReader<'_>,
        books: &[Codebook],
        state: &mut FloorState,
    ) -> Option<()> {
        let amplitude = reader.read(self.amplitude_bits.min(32))?;
        // Fields are packed least significant bit first, so the bits of a
        // field wider than 32 bits that follow are its high part.
        let amplitude = if self.amplitude_bits > 32 {
            let high = reader.read(self.amplitude_bits - 32)?;
            u64::from(amplitude) | (u64::from(high) << 32)
        } else {
            u64::from(amplitude)
        };
        if amplitude == 0 {
            return None;
        }
        let book_bits = ilog(self.books.len() as u32);
        let number = reader.read(book_bits)? as usize;
        let book = books.get(usize::from(*self.books.get(number)?))?;
        let mut count = 0;
        let mut last = 0.0_f32;
        // At least one vector is read, even for an order of zero.
        loop {
            let mut vector_last = last;
            // Only the values up to the order are kept, and a vector that
            // reaches the order is the last one read, so its final value
            // (which a following vector would start from) is not needed.
            let ok = book.decode_vector(reader, self.order - count.min(self.order), |i, value| {
                let value = value + last;
                if let Some(slot) = state.lsp_cos[..self.order].get_mut(count + i) {
                    *slot = value;
                }
                vector_last = value;
            });
            if !ok {
                return None;
            }
            count += book.dimensions;
            last = vector_last;
            if count >= self.order {
                break;
            }
        }
        for value in &mut state.lsp_cos[..self.order] {
            *value = value.cos();
        }
        state.amplitude = amplitude;
        Some(())
    }

    fn apply(&self, state: &FloorState, long: bool, spectrum: &mut [f32]) {
        let map = &self.maps[usize::from(long)];
        let order = self.order;
        let lsp = &state.lsp_cos[..order];
        let amplitude = state.amplitude as f64;
        let max_amplitude = if self.amplitude_bits >= 64 {
            u64::MAX as f64
        } else {
            ((1_u64 << self.amplitude_bits) - 1) as f64
        };
        let offset = f64::from(self.amplitude_offset);
        let n = spectrum.len().min(map.len());
        let mut i = 0;
        while i < n {
            let current = map[i];
            let omega = std::f64::consts::PI * f64::from(current) / f64::from(self.bark_map_size);
            let cos_omega = omega.cos();
            let (mut p, mut q);
            if order % 2 == 1 {
                p = 1.0 - cos_omega * cos_omega;
                q = 0.25;
            } else {
                p = 0.5 - cos_omega / 2.0;
                q = 0.5 + cos_omega / 2.0;
            }
            for pair in lsp.chunks(2) {
                let even = 4.0 * (f64::from(pair[0]) - cos_omega).powi(2);
                q *= even;
                if let Some(&odd) = pair.get(1) {
                    p *= 4.0 * (f64::from(odd) - cos_omega).powi(2);
                }
            }
            let root = (p + q).sqrt();
            let value =
                (0.115_129_25 * (amplitude * offset / (max_amplitude * root) - offset)).exp();
            // A value beyond single precision only comes from a damaged
            // or hostile floor: it is silenced rather than passed on.
            let value = value as f32;
            let value = if value.is_finite() { value } else { 0.0 };
            while i < n && map[i] == current {
                spectrum[i] *= value;
                i += 1;
            }
        }
        spectrum[n..].fill(0.0);
    }
}

impl Floor1 {
    fn read(
        reader: &mut BitReader<'_>,
        index: u8,
        books: &[Codebook],
    ) -> Result<Self, VorbisError> {
        let partition_count = reader.read(5).ok_or(TRUNCATED)? as usize;
        let mut partitions = Vec::with_capacity(partition_count);
        for _ in 0..partition_count {
            partitions.push(reader.read(4).ok_or(TRUNCATED)? as u8);
        }
        let class_count = partitions
            .iter()
            .map(|&c| usize::from(c) + 1)
            .max()
            .unwrap_or(0);
        let book_ok = |book: u32| (book as usize) < books.len();
        let mut classes = Vec::with_capacity(class_count);
        for _ in 0..class_count {
            let dimensions = reader.read(3).ok_or(TRUNCATED)? as usize + 1;
            let subclass_bits = reader.read(2).ok_or(TRUNCATED)?;
            let mut masterbook = 0;
            if subclass_bits > 0 {
                let book = reader.read(8).ok_or(TRUNCATED)?;
                if !book_ok(book) {
                    return Err(bad(index, "a floor 1 master book beyond the last codebook"));
                }
                masterbook = book as u8;
            }
            let mut class_books = [None; 8];
            for slot in class_books.iter_mut().take(1 << subclass_bits) {
                let book = reader.read(8).ok_or(TRUNCATED)?;
                if book > 0 {
                    if !book_ok(book - 1) {
                        return Err(bad(
                            index,
                            "a floor 1 subclass book beyond the last codebook",
                        ));
                    }
                    *slot = Some((book - 1) as u8);
                }
            }
            classes.push(Class {
                dimensions,
                subclass_bits,
                masterbook,
                books: class_books,
            });
        }
        let multiplier = reader.read(2).ok_or(TRUNCATED)? as i32 + 1;
        let range_bits = reader.read(4).ok_or(TRUNCATED)?;
        let mut xs = vec![0, 1 << range_bits];
        for &class in &partitions {
            let dimensions = classes[usize::from(class)].dimensions;
            for _ in 0..dimensions {
                if xs.len() == FLOOR1_MAX_VALUES {
                    return Err(bad(index, "a floor 1 with more than 65 X values"));
                }
                xs.push(reader.read(range_bits).ok_or(TRUNCATED)?);
            }
        }
        let mut order: Vec<u8> = (0..xs.len() as u8).collect();
        order.sort_by_key(|&i| xs[usize::from(i)]);
        if order
            .windows(2)
            .any(|w| xs[usize::from(w[0])] == xs[usize::from(w[1])])
        {
            return Err(bad(index, "a floor 1 X value appears twice"));
        }
        let neighbors = (2..xs.len())
            .map(|i| {
                let x = xs[i];
                let mut low = 0;
                let mut high = 1;
                for j in 0..i {
                    let v = xs[j];
                    if v < x && v > xs[low] {
                        low = j;
                    }
                    if v > x && v < xs[high] {
                        high = j;
                    }
                }
                (low as u8, high as u8)
            })
            .collect();
        Ok(Self {
            partitions,
            classes,
            multiplier,
            xs,
            order,
            neighbors,
        })
    }

    fn range(&self) -> i64 {
        [256, 128, 86, 64][(self.multiplier - 1) as usize]
    }

    fn decode(
        &self,
        reader: &mut BitReader<'_>,
        books: &[Codebook],
        state: &mut FloorState,
    ) -> Option<()> {
        if !reader.flag()? {
            return None;
        }
        let bits = ilog((self.range() - 1) as u32);
        state.ys[0] = i64::from(reader.read(bits)?);
        state.ys[1] = i64::from(reader.read(bits)?);
        let mut offset = 2;
        for &class in &self.partitions {
            let class = &self.classes[usize::from(class)];
            let mask = (1_u32 << class.subclass_bits) - 1;
            let mut cval = if class.subclass_bits > 0 {
                books
                    .get(usize::from(class.masterbook))?
                    .decode_scalar(reader)?
            } else {
                0
            };
            for j in 0..class.dimensions {
                let book = class.books[(cval & mask) as usize];
                cval >>= class.subclass_bits;
                state.ys[offset + j] = match book {
                    Some(book) => i64::from(books.get(usize::from(book))?.decode_scalar(reader)?),
                    None => 0,
                };
            }
            offset += class.dimensions;
        }
        Some(())
    }

    fn apply(&self, state: &mut FloorState, spectrum: &mut [f32]) {
        let range = self.range();
        let values = self.xs.len();
        // Step 1: amplitude value synthesis (section 7.2.4).
        state.used[0] = true;
        state.used[1] = true;
        for i in 2..values {
            let (low, high) = self.neighbors[i - 2];
            let (low, high) = (usize::from(low), usize::from(high));
            let predicted = render_point(
                i64::from(self.xs[low]),
                state.ys[low],
                i64::from(self.xs[high]),
                state.ys[high],
                i64::from(self.xs[i]),
            );
            let value = state.ys[i];
            let high_room = range - predicted;
            let low_room = predicted;
            let room = if high_room < low_room {
                high_room * 2
            } else {
                low_room * 2
            };
            if value != 0 {
                state.used[low] = true;
                state.used[high] = true;
                state.used[i] = true;
                state.ys[i] = if value >= room {
                    if high_room > low_room {
                        value - low_room + predicted
                    } else {
                        predicted - value + high_room - 1
                    }
                } else if value % 2 == 1 {
                    predicted - (value + 1) / 2
                } else {
                    predicted + value / 2
                };
            } else {
                state.used[i] = false;
                state.ys[i] = predicted;
            }
        }
        // Guard against setups abusing the codebooks into out-of-range
        // values, as the specification suggests.
        for y in &mut state.ys[..values] {
            *y = (*y).clamp(0, range - 1);
        }
        // Step 2: curve synthesis.
        let n = spectrum.len();
        // After the clamp every Y is below 256, so the products fit.
        let multiplier = self.multiplier;
        let mut lx = 0_usize;
        let mut ly = state.ys[usize::from(self.order[0])] as i32 * multiplier;
        for &index in &self.order[1..] {
            let index = usize::from(index);
            if !state.used[index] {
                continue;
            }
            let hy = state.ys[index] as i32 * multiplier;
            let hx = self.xs[index] as usize;
            render_line(lx, ly, hx, hy, spectrum);
            lx = hx;
            ly = hy;
        }
        if lx < n {
            let level = FLOOR1_INVERSE_DB[ly.clamp(0, 255) as usize];
            for value in &mut spectrum[lx..] {
                *value *= level;
            }
        }
    }
}

/// `render_point` (section 9.2.6).
fn render_point(x0: i64, y0: i64, x1: i64, y1: i64, x: i64) -> i64 {
    let dy = y1 - y0;
    let adx = (x1 - x0).max(1);
    let err = dy.abs() * (x - x0);
    let off = err / adx;
    if dy < 0 { y0 - off } else { y0 + off }
}

/// `render_line` (section 9.2.7), multiplying each line it draws below
/// `spectrum.len()` into the spectrum through the inverse dB table.
fn render_line(x0: usize, y0: i32, x1: usize, y1: i32, spectrum: &mut [f32]) {
    let n = spectrum.len();
    if x0 >= n || x1 <= x0 {
        return;
    }
    let dy = y1 - y0;
    let adx = (x1 - x0) as i32;
    let base = dy / adx;
    let sy = if dy < 0 { base - 1 } else { base + 1 };
    let ady = dy.abs() - base.abs() * adx;
    let mut y = y0;
    let mut err = 0;
    spectrum[x0] *= FLOOR1_INVERSE_DB[y.clamp(0, 255) as usize];
    for value in &mut spectrum[x0 + 1..x1.min(n)] {
        err += ady;
        if err >= adx {
            err -= adx;
            y += sy;
        } else {
            y += base;
        }
        *value *= FLOOR1_INVERSE_DB[y.clamp(0, 255) as usize];
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::BitWriter;

    #[test]
    fn render_line_draws_the_specification_line() {
        // A line from (0, 10) to (8, 14): integer steps of 0.5 per X.
        let mut values = [1.0_f32; 10];
        render_line(0, 10, 8, 14, &mut values);
        let ys: Vec<usize> = values[..8]
            .iter()
            .map(|v| {
                FLOOR1_INVERSE_DB
                    .iter()
                    .position(|t| t.to_bits() == v.to_bits())
                    .unwrap()
            })
            .collect();
        assert_eq!(ys, vec![10, 10, 11, 11, 12, 12, 13, 13]);
        // The end point itself is drawn by the next segment.
        assert_eq!(values[8], 1.0);
        // Descending, and steeper than one step per X.
        let mut values = [1.0_f32; 4];
        render_line(0, 20, 4, 9, &mut values);
        let ys: Vec<usize> = values
            .iter()
            .map(|v| {
                FLOOR1_INVERSE_DB
                    .iter()
                    .position(|t| t.to_bits() == v.to_bits())
                    .unwrap()
            })
            .collect();
        assert_eq!(ys, vec![20, 18, 15, 12]);
    }

    #[test]
    fn render_point_interpolates_toward_zero() {
        assert_eq!(render_point(0, 10, 8, 14, 3), 11);
        assert_eq!(render_point(0, 14, 8, 10, 3), 13);
        assert_eq!(render_point(4, 0, 4, 9, 4), 0);
    }

    #[test]
    fn the_inverse_db_table_rises_by_a_constant_ratio() {
        for pair in FLOOR1_INVERSE_DB.windows(2) {
            let ratio = pair[1] / pair[0];
            assert!((ratio - 1.064_986).abs() < 2e-4, "ratio {ratio}");
        }
        assert_eq!(FLOOR1_INVERSE_DB[255], 1.0);
    }

    /// The floor 0 curve, transcribed plainly from section 6.2.3.
    fn floor0_reference(
        coefficients: &[f64],
        amplitude: f64,
        bits: u32,
        offset: f64,
        rate: f64,
        map_size: f64,
        n: usize,
    ) -> Vec<f64> {
        let order = coefficients.len();
        (0..n)
            .map(|i| {
                let foobar = (bark(rate * i as f64 / (2.0 * n as f64)) * map_size
                    / bark(0.5 * rate))
                .floor();
                let map = foobar.min(map_size - 1.0);
                let omega = std::f64::consts::PI * map / map_size;
                let c = omega.cos();
                let term = |k: usize| 4.0 * (coefficients[k].cos() - c).powi(2);
                let (p, q) = if order % 2 == 1 {
                    let p: f64 = (0..=(order - 3) / 2).map(|j| term(2 * j + 1)).product();
                    let q: f64 = (0..=(order - 1) / 2).map(|j| term(2 * j)).product();
                    ((1.0 - c * c) * p, 0.25 * q)
                } else {
                    let p: f64 = (0..=(order - 2) / 2).map(|j| term(2 * j + 1)).product();
                    let q: f64 = (0..=(order - 2) / 2).map(|j| term(2 * j)).product();
                    ((1.0 - c) / 2.0 * p, f64::midpoint(1.0, c) * q)
                };
                let max = f64::from((1_u32 << bits) - 1);
                (0.115_129_25 * (amplitude * offset / (max * (p + q).sqrt()) - offset)).exp()
            })
            .collect()
    }

    fn floor_books() -> Vec<Codebook> {
        use crate::codebook::{Budget, MAX_EXPANDED_VALUES, MAX_TABLE_VALUES};
        // A two-dimensional book: entry 0 is [0.5, 1.25], entry 1 is
        // [1.0, 1.5] (codewords 00 and 01; entries 2 and 3 unused).
        let mut w = BitWriter::new();
        w.write(0x56_4342, 24);
        w.write(2, 16);
        w.write(4, 24);
        w.write(0, 1);
        w.write(0, 1);
        for _ in 0..4 {
            w.write(1, 5);
        }
        w.write(2, 4);
        w.write(0, 32); // minimum 0
        w.write((786 << 21) | 1, 32); // delta 0.25
        w.write(3, 4); // four bits per value
        w.write(0, 1);
        for value in [2, 5, 4, 6, 0, 0, 0, 0] {
            w.write(value, 4);
        }
        let mut budget = Budget {
            entries: 1 << 20,
            values: MAX_EXPANDED_VALUES,
            tables: MAX_TABLE_VALUES,
        };
        vec![Codebook::read(&mut BitReader::new(&w.bytes), 0, &mut budget).unwrap()]
    }

    #[test]
    fn floor_0_reads_its_coefficients_and_draws_the_lsp_curve() {
        let books = floor_books();
        for order in [3_u32, 4] {
            let mut setup = BitWriter::new();
            setup.write(0, 16); // floor type 0
            setup.write(order, 8);
            setup.write(22_050, 16);
            setup.write(64, 16);
            setup.write(6, 6);
            setup.write(80, 8);
            setup.write(0, 4);
            setup.write(0, 8);
            let floor =
                Floor::read(&mut BitReader::new(&setup.bytes), 0, &books, [256, 2048]).unwrap();
            let mut packet = BitWriter::new();
            packet.write(40, 6); // amplitude
            packet.write(0, 1); // book 0
            packet.write(0, 1); // entry 0: codeword 00
            packet.write(0, 1);
            packet.write(0, 1); // entry 1: codeword 01
            packet.write(1, 1);
            let mut state = FloorState::new();
            assert!(floor.decode(&mut BitReader::new(&packet.bytes), &books, &mut state));
            // The second vector is offset by the last value of the first.
            let coefficients = [0.5, 1.25, 2.25, 2.75];
            let mut spectrum = vec![1.0_f32; 128];
            floor.apply(&mut state, false, &mut spectrum);
            let expected = floor0_reference(
                &coefficients[..order as usize],
                40.0,
                6,
                80.0,
                22_050.0,
                64.0,
                128,
            );
            for (i, (&got, &want)) in spectrum.iter().zip(&expected).enumerate() {
                let error = (f64::from(got) - want).abs() / want;
                assert!(
                    error < 1e-4,
                    "order {order}, line {i}: {got} against {want}"
                );
            }
        }
        // An amplitude of zero leaves the channel unused.
        let mut setup = BitWriter::new();
        setup.write(0, 16);
        setup.write(4, 8);
        setup.write(22_050, 16);
        setup.write(64, 16);
        setup.write(6, 6);
        setup.write(80, 8);
        setup.write(0, 4);
        setup.write(0, 8);
        let floor = Floor::read(&mut BitReader::new(&setup.bytes), 0, &books, [256, 2048]).unwrap();
        let mut state = FloorState::new();
        assert!(!floor.decode(&mut BitReader::new(&[0]), &books, &mut state));
    }

    #[test]
    fn hostile_floor_1_values_cannot_overflow_the_prediction() {
        use crate::codebook::{Budget, MAX_EXPANDED_VALUES, MAX_TABLE_VALUES};
        // Any codebook will do for the setup; the values are planted.
        let mut w = BitWriter::new();
        w.write(0x56_4342, 24);
        w.write(1, 16);
        w.write(2, 24);
        w.write(0, 1);
        w.write(0, 1);
        w.write(0, 5);
        w.write(0, 5);
        w.write(0, 4);
        let mut budget = Budget {
            entries: 1 << 20,
            values: MAX_EXPANDED_VALUES,
            tables: MAX_TABLE_VALUES,
        };
        let books = vec![Codebook::read(&mut BitReader::new(&w.bytes), 0, &mut budget).unwrap()];
        // Eight partitions of class 0 (eight values each): 66 would be one
        // too many, so seven partitions plus the two end points give 58.
        let mut setup = BitWriter::new();
        setup.write(1, 16);
        setup.write(7, 5);
        for _ in 0..7 {
            setup.write(0, 4);
        }
        setup.write(7, 3);
        setup.write(0, 2);
        setup.write(1, 8);
        setup.write(3, 2); // multiplier 4
        setup.write(15, 4);
        for x in 0..56 {
            setup.write(1 + (x * 577) % 32_000, 15);
        }
        let floor = Floor::read(&mut BitReader::new(&setup.bytes), 0, &books, [256, 2048]).unwrap();
        let mut state = FloorState::new();
        for (i, y) in state.ys.iter_mut().enumerate() {
            *y = if i % 2 == 0 { (1 << 24) - 1 } else { 0 };
        }
        let mut spectrum = vec![1.0_f32; 1024];
        floor.apply(&mut state, true, &mut spectrum);
        assert!(
            spectrum
                .iter()
                .all(|v| v.is_finite() && *v >= 0.0 && *v <= 1.0)
        );
    }

    #[test]
    fn the_bark_scale_matches_reference_points() {
        // About 8.5 Bark at 1 kHz and about 24 at 15.5 kHz.
        assert!((bark(1000.0) - 8.51).abs() < 0.05, "{}", bark(1000.0));
        assert!((bark(15_500.0) - 24.0).abs() < 0.1, "{}", bark(15_500.0));
    }

    #[test]
    fn floor_zero_checks_map_and_book_before_decoding_wide_amplitudes() {
        let books = floor_books();
        let setup = |map, book| {
            let mut w = BitWriter::new();
            w.write(2, 8);
            w.write(0, 16); // zero rate maps all frequencies to the last slot
            w.write(map, 16);
            w.write(63, 6);
            w.write(80, 8);
            w.write(0, 4);
            w.write(book, 8);
            Floor0::read(&mut BitReader::new(&w.bytes), 3, &books, [64, 128])
        };
        assert!(
            matches!(setup(0,0),Err(VorbisError::InvalidFloor{floor:3,reason}) if reason.contains("empty Bark"))
        );
        assert!(
            matches!(setup(8,1),Err(VorbisError::InvalidFloor{floor:3,reason}) if reason.contains("beyond"))
        );
        let floor = setup(8, 0).unwrap();
        assert_eq!(floor.maps[0], vec![7; 32]);
        let mut packet = [0; 9];
        packet[7] = 0x40; // bit 62 set, book 0
        let mut state = FloorState::new();
        assert_eq!(
            floor.decode(&mut BitReader::new(&packet[..8]), &books, &mut state),
            None
        );
        assert_eq!(
            floor.decode(&mut BitReader::new(&packet), &books, &mut state),
            Some(())
        );
        assert_eq!(state.amplitude, 1 << 62);
        let mut spectrum = [1.0; 32];
        floor.apply(&state, false, &mut spectrum);
        assert!(spectrum[0].is_finite());
        assert_eq!(spectrum, [spectrum[0]; 32]);
    }

    #[test]
    fn floor_one_validates_subclasses_and_predicts_from_prior_neighbors() {
        let books = floor_books();
        let setup = |master, sub, partitions, second| {
            let mut w = BitWriter::new();
            w.write(partitions, 5);
            for _ in 0..partitions {
                w.write(0, 4);
            }
            w.write(2, 3); // three dimensions
            w.write(1, 2);
            w.write(master, 8);
            w.write(0, 8); // no book for subclass 0
            w.write(sub, 8);
            w.write(0, 2);
            w.write(5, 4);
            for _ in 0..partitions {
                for x in [20, second, 12] {
                    w.write(x, 5);
                }
            }
            Floor1::read(&mut BitReader::new(&w.bytes), 4, &books)
        };
        for (m, s, n, x, why) in [
            (1, 1, 1, 8, "master"),
            (0, 2, 1, 8, "subclass"),
            (0, 1, 1, 20, "twice"),
            (0, 1, 22, 8, "65 X"),
        ] {
            assert!(
                matches!(setup(m,s,n,x),Err(VorbisError::InvalidFloor{floor:4,reason}) if reason.contains(why))
            );
        }
        let floor = setup(0, 1, 1, 8).unwrap();
        assert_eq!(floor.neighbors, [(0, 1), (0, 2), (3, 2)]);
        let mut bits = BitWriter::new();
        bits.write(1, 1);
        bits.write(120, 8);
        bits.write(90, 8);
        bits.write(2, 2); // 01 selects subclass 1 once
        bits.write(3, 2);
        let mut state = FloorState::new();
        assert_eq!(
            floor.decode(&mut BitReader::new(&bits.bytes), &books, &mut state),
            Some(())
        );
        assert_eq!(&state.ys[..5], &[120, 90, 3, 0, 0]);
    }
}
