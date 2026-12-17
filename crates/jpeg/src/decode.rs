//! Marker parsing, scan decoding and the path from coefficients to pixels.

use crate::bits::{BitReader, HuffTable, ZIGZAG, next_marker};
use crate::idct::Sample;
use crate::meta::Meta;
use crate::{Coding, Decoded, Error, Info, Layout, Options, SourceColor, idct};

/// Decode a JPEG with the default [`Options`].
///
/// # Errors
///
/// Every way the bytes can fail to be a decodable JPEG, by name — see
/// [`Error`].
pub fn decode(bytes: &[u8]) -> Result<Decoded, Error> {
    decode_with(bytes, &Options::default())
}

/// Decode a JPEG.
///
/// # Errors
///
/// Every way the bytes can fail to be a decodable JPEG, by name — see
/// [`Error`]. In strict mode a truncated or damaged file is an error too.
pub fn decode_with(bytes: &[u8], options: &Options) -> Result<Decoded, Error> {
    let mut decoder = Decoder::new(bytes, *options);
    decoder.parse(false)?;
    decoder.finish()
}

/// Read the headers of a JPEG without decoding any pixels.
///
/// # Errors
///
/// The same structural errors as [`decode`], for the part of the file up to
/// its first scan.
pub fn read_info(bytes: &[u8]) -> Result<Info, Error> {
    let mut decoder = Decoder::new(bytes, Options::default());
    decoder.parse(true)?;
    decoder.info().ok_or(Error::NoImageData)
}

/// One component of the frame.
struct Component {
    id: u8,
    h: usize,
    v: usize,
    tq: u8,
    /// Real sample extent.
    width: usize,
    height: usize,
    /// Extent in blocks, padded to whole MCUs.
    blocks_w: usize,
    blocks_h: usize,
    /// `blocks_w * blocks_h * 64` coefficients in natural order.
    coefficients: Vec<i16>,
    /// The quantisation table in force when the component was first scanned.
    quant: Option<[u16; 64]>,
}

/// The frame header.
struct Frame {
    width: usize,
    height: usize,
    /// Bits per sample: 8 or 12.
    precision: u8,
    coding: Coding,
    h_max: usize,
    v_max: usize,
    mcus_x: usize,
    mcus_y: usize,
    components: Vec<Component>,
}

/// One component's part in a scan.
#[derive(Clone, Copy, Default)]
struct ScanComponent {
    index: usize,
    dc: usize,
    ac: usize,
}

/// A scan header.
struct Scan {
    components: [ScanComponent; 4],
    count: usize,
    ss: usize,
    se: usize,
    ah: u32,
    al: u32,
}

struct Decoder<'a> {
    bytes: &'a [u8],
    options: Options,
    meta: Meta,
    frame: Option<Frame>,
    quant: [Option<[u16; 64]>; 4],
    dc_tables: [Option<Box<HuffTable>>; 4],
    ac_tables: [Option<Box<HuffTable>>; 4],
    restart_interval: usize,
    /// The interval in force at the first scan, for [`Info`].
    first_interval: Option<usize>,
    scans: usize,
    /// Work units the scans decoded so far have been charged (see
    /// [`Decoder::scan_cost`]).
    work: u64,
    /// Blocks the entropy decoder has actually visited, over all scans.
    visits: u64,
    truncated: bool,
    damaged: bool,
    damaged_at: usize,
}

/// What visiting one block costs a scan, in coefficient visits, before any
/// coefficient of its band is read. Measured: a block that an end-of-band
/// run passes over in a refinement scan costs 40–100 % of one whose 63 AC
/// coefficients are all refined (the block's memory is touched either
/// way), and in a first scan about as much as ten to fifteen coefficients.
/// Charging a full band's worth keeps a scan of one coefficient within
/// about twice the time per unit of a full one.
const BLOCK_VISIT: u64 = 64;

/// `len` copies of `fill`, or [`Error::LimitExceeded`] when the system
/// will not provide the memory: a buffer the limits admit but the machine
/// cannot hold is refused by name instead of aborting the process.
fn filled<T: Clone>(len: usize, fill: T, width: usize, height: usize) -> Result<Vec<T>, Error> {
    let mut data = Vec::new();
    data.try_reserve_exact(len)
        .map_err(|_| Error::LimitExceeded {
            width: width as u32,
            height: height as u32,
            bytes: (len as u64).saturating_mul(size_of::<T>() as u64),
        })?;
    data.resize(len, fill);
    Ok(data)
}

fn be16(bytes: &[u8], at: usize) -> Option<usize> {
    let pair = bytes.get(at..at.checked_add(2)?)?;
    Some(usize::from(u16::from_be_bytes([pair[0], pair[1]])))
}

impl<'a> Decoder<'a> {
    fn new(bytes: &'a [u8], options: Options) -> Self {
        Self {
            bytes,
            options,
            meta: Meta::default(),
            frame: None,
            quant: [None; 4],
            dc_tables: [None, None, None, None],
            ac_tables: [None, None, None, None],
            restart_interval: 0,
            first_interval: None,
            scans: 0,
            work: 0,
            visits: 0,
            truncated: false,
            damaged: false,
            damaged_at: 0,
        }
    }

    /// Walk the markers, decoding every scan (or stopping at the first one
    /// when only the headers are wanted).
    fn parse(&mut self, headers_only: bool) -> Result<(), Error> {
        let bytes = self.bytes;
        if bytes.get(..2) != Some(&[0xFF, 0xD8]) {
            return Err(Error::NotAJpeg);
        }
        let mut pos = 2;
        loop {
            let Some((marker, at)) = next_marker(bytes, pos) else {
                self.truncated = true;
                break;
            };
            pos = at + 2;
            match marker {
                0xD9 => break,
                // Markers that stand alone: a stray start-of-image, restart
                // markers outside a scan, and the reserved TEM.
                0xD8 | 0xD0..=0xD7 | 0x01 => continue,
                _ => {}
            }
            let Some(length) = be16(bytes, pos) else {
                self.truncated = true;
                break;
            };
            if length < 2 {
                return Err(Error::BadSegment { marker, at: pos });
            }
            let Some(body) = bytes.get(pos + 2..pos + length) else {
                self.truncated = true;
                break;
            };
            let segment_at = pos;
            pos += length;
            match marker {
                0xC0..=0xC2 => self.read_frame(marker, body)?,
                0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF => {
                    return Err(Error::UnsupportedCoding { marker });
                }
                0xC4 => self.read_huffman(body, segment_at)?,
                0xDB => self.read_quant(body, segment_at)?,
                0xDD => {
                    let interval = be16(body, 0).filter(|_| body.len() == 2);
                    self.restart_interval = interval.ok_or(Error::BadSegment {
                        marker,
                        at: segment_at,
                    })?;
                }
                0xDA => {
                    if headers_only {
                        if self.frame.is_none() {
                            return Err(Error::ScanBeforeFrame);
                        }
                        self.first_interval.get_or_insert(self.restart_interval);
                        return Ok(());
                    }
                    let scan = self.read_scan(body)?;
                    self.first_interval.get_or_insert(self.restart_interval);
                    // Charge the scan's whole cost before decoding it: past
                    // the budget, the file is cut off here as if damaged.
                    let (cost, budget) = self.scan_cost(&scan);
                    if self.work.saturating_add(cost) > budget {
                        self.mark_damaged(segment_at);
                        break;
                    }
                    self.work += cost;
                    pos = self.decode_scan(&scan, pos, segment_at);
                    self.scans += 1;
                }
                0xE0 => self.meta.app0(body),
                0xE1 => self.meta.app1(body),
                0xEE => self.meta.app14(body),
                _ => {}
            }
        }
        if headers_only {
            return if self.frame.is_some() {
                Ok(())
            } else if self.truncated {
                Err(Error::Truncated { at: bytes.len() })
            } else {
                Err(Error::NoImageData)
            };
        }
        // Every block visited was charged at least a visit and one
        // coefficient before its scan was decoded.
        debug_assert!(self.visits.saturating_mul(BLOCK_VISIT + 1) <= self.work);
        if self.frame.is_none() || self.scans == 0 {
            return Err(if self.truncated {
                Error::Truncated { at: bytes.len() }
            } else {
                Error::NoImageData
            });
        }
        if self.options.strict {
            if self.damaged {
                return Err(Error::Damaged {
                    at: self.damaged_at,
                });
            }
            if self.truncated {
                return Err(Error::Truncated { at: bytes.len() });
            }
        }
        Ok(())
    }

    // Field-by-field validation of one header, in the header's order.
    #[allow(clippy::too_many_lines)]
    fn read_frame(&mut self, marker: u8, body: &[u8]) -> Result<(), Error> {
        if self.frame.is_some() {
            return Err(Error::DuplicateFrame);
        }
        let bad = |what| Error::BadFrame { what };
        let (Some(&precision), Some(height), Some(width), Some(&count)) =
            (body.first(), be16(body, 1), be16(body, 3), body.get(5))
        else {
            return Err(bad("header shorter than six bytes"));
        };
        // Twelve-bit samples exist in the extended and progressive
        // processes only; a baseline frame is eight-bit by definition.
        let twelve = precision == 12 && marker != 0xC0;
        if precision != 8 && !twelve {
            return Err(if precision == 12 || precision == 16 {
                Error::UnsupportedPrecision { bits: precision }
            } else {
                bad("sample precision")
            });
        }
        let sample_bytes: u64 = if twelve { 2 } else { 1 };
        if !matches!(count, 1 | 3 | 4) {
            return Err(bad("component count is not 1, 3 or 4"));
        }
        let count = usize::from(count);
        if body.len() != 6 + 3 * count {
            return Err(bad("length does not match the component count"));
        }
        if width == 0 || height == 0 {
            return Err(Error::ZeroExtent {
                width: width as u32,
                height: height as u32,
            });
        }
        let mut components = Vec::with_capacity(count);
        for spec in body[6..].chunks_exact(3) {
            let (id, h, v, tq) = (
                spec[0],
                usize::from(spec[1] >> 4),
                usize::from(spec[1] & 15),
                spec[2],
            );
            if !(1..=4).contains(&h) || !(1..=4).contains(&v) {
                return Err(bad("sampling factor outside 1..=4"));
            }
            if tq > 3 {
                return Err(bad("quantisation table slot above 3"));
            }
            if components.iter().any(|other: &Component| other.id == id) {
                return Err(bad("two components share an identifier"));
            }
            components.push(Component {
                id,
                h,
                v,
                tq,
                width: 0,
                height: 0,
                blocks_w: 0,
                blocks_h: 0,
                coefficients: Vec::new(),
                quant: None,
            });
        }
        // A lone component is never interleaved, so its factors mean
        // nothing; normalising them keeps one block per MCU.
        if count == 1 {
            components[0].h = 1;
            components[0].v = 1;
        }
        let h_max = components.iter().map(|c| c.h).max().unwrap_or(1);
        let v_max = components.iter().map(|c| c.v).max().unwrap_or(1);
        let mcus_x = width.div_ceil(8 * h_max);
        let mcus_y = height.div_ceil(8 * v_max);

        let mut need = (width * height * if count == 1 { 1 } else { 3 }) as u64 * sample_bytes;
        for component in &mut components {
            component.width = (width * component.h).div_ceil(h_max);
            component.height = (height * component.v).div_ceil(v_max);
            component.blocks_w = mcus_x * component.h;
            component.blocks_h = mcus_y * component.v;
            let blocks = (component.blocks_w * component.blocks_h) as u64;
            // Two bytes per coefficient, one or two per sample.
            need += blocks * 64 * (2 + sample_bytes);
        }
        let limits = self.options.limits;
        if width as u64 > u64::from(limits.max_width)
            || height as u64 > u64::from(limits.max_height)
            || need > limits.max_bytes as u64
        {
            return Err(Error::LimitExceeded {
                width: width as u32,
                height: height as u32,
                bytes: need,
            });
        }
        self.frame = Some(Frame {
            width,
            height,
            precision,
            coding: match marker {
                0xC0 => Coding::Baseline,
                0xC1 => Coding::ExtendedSequential,
                _ => Coding::Progressive,
            },
            h_max,
            v_max,
            mcus_x,
            mcus_y,
            components,
        });
        Ok(())
    }

    fn read_quant(&mut self, mut body: &[u8], at: usize) -> Result<(), Error> {
        let bad = Error::BadQuantTable { at };
        while let Some((&head, rest)) = body.split_first() {
            let (wide, slot) = (head >> 4, usize::from(head & 15));
            if wide > 1 || slot > 3 {
                return Err(bad);
            }
            let size = if wide == 1 { 128 } else { 64 };
            let values = rest.get(..size).ok_or(bad)?;
            let mut table = [0u16; 64];
            for (index, natural) in ZIGZAG.iter().enumerate() {
                table[usize::from(*natural)] = if wide == 1 {
                    u16::from_be_bytes([values[index * 2], values[index * 2 + 1]])
                } else {
                    u16::from(values[index])
                };
            }
            self.quant[slot] = Some(table);
            body = &rest[size..];
        }
        Ok(())
    }

    fn read_huffman(&mut self, mut body: &[u8], at: usize) -> Result<(), Error> {
        let bad = Error::BadHuffmanTable { at };
        while let Some((&head, rest)) = body.split_first() {
            let (class, slot) = (head >> 4, usize::from(head & 15));
            if class > 1 || slot > 3 {
                return Err(bad);
            }
            let counts: &[u8; 16] = rest.first_chunk().ok_or(bad)?;
            let total: usize = counts.iter().map(|count| usize::from(*count)).sum();
            let symbols = rest.get(16..16 + total).ok_or(bad)?;
            let table = Box::new(HuffTable::build(counts, symbols).ok_or(bad)?);
            if class == 0 {
                self.dc_tables[slot] = Some(table);
            } else {
                self.ac_tables[slot] = Some(table);
            }
            body = &rest[16 + total..];
        }
        Ok(())
    }

    fn read_scan(&mut self, body: &[u8]) -> Result<Scan, Error> {
        let bad = |what| Error::BadScan { what };
        let frame = self.frame.as_mut().ok_or(Error::ScanBeforeFrame)?;
        let count = usize::from(*body.first().ok_or(bad("empty header"))?);
        if !(1..=4).contains(&count) || count > frame.components.len() {
            return Err(bad("component count"));
        }
        if body.len() != 4 + 2 * count {
            return Err(bad("length does not match the component count"));
        }
        let mut scan = Scan {
            components: [ScanComponent::default(); 4],
            count,
            ss: usize::from(body[1 + 2 * count]),
            se: usize::from(body[2 + 2 * count]),
            ah: u32::from(body[3 + 2 * count] >> 4),
            al: u32::from(body[3 + 2 * count] & 15),
        };
        for slot in 0..count {
            let (id, tables) = (body[1 + 2 * slot], body[2 + 2 * slot]);
            let index = frame
                .components
                .iter()
                .position(|component| component.id == id)
                .ok_or(bad("names a component the frame does not have"))?;
            if scan.components[..slot].iter().any(|c| c.index == index) {
                return Err(bad("names a component twice"));
            }
            let (dc, ac) = (usize::from(tables >> 4), usize::from(tables & 15));
            if dc > 3 || ac > 3 {
                return Err(bad("Huffman table slot above 3"));
            }
            scan.components[slot] = ScanComponent { index, dc, ac };
        }

        let progressive = frame.coding == Coding::Progressive;
        if progressive {
            if scan.ss > scan.se || scan.se > 63 {
                return Err(bad("spectral selection"));
            }
            if scan.ss == 0 && scan.se != 0 {
                return Err(bad("a progressive scan mixes DC and AC coefficients"));
            }
            if scan.ss > 0 && count != 1 {
                return Err(bad("a progressive AC scan interleaves components"));
            }
            if scan.ah > 13 || scan.al > 13 {
                return Err(bad("successive approximation position above 13"));
            }
        } else {
            scan.ss = 0;
            scan.se = 63;
            scan.ah = 0;
            scan.al = 0;
        }
        for part in &scan.components[..count] {
            let needs_dc = scan.ss == 0 && scan.ah == 0;
            let needs_ac = !progressive || scan.ss > 0;
            if needs_dc && self.dc_tables[part.dc].is_none() {
                return Err(Error::MissingHuffmanTable {
                    table: part.dc as u8,
                    ac: false,
                });
            }
            if needs_ac && self.ac_tables[part.ac].is_none() {
                return Err(Error::MissingHuffmanTable {
                    table: part.ac as u8,
                    ac: true,
                });
            }
            let component = &mut frame.components[part.index];
            if component.quant.is_none() {
                component.quant = self.quant[usize::from(component.tq)];
            }
            if component.coefficients.is_empty() {
                let len = component.blocks_w * component.blocks_h * 64;
                component.coefficients = filled(len, 0, frame.width, frame.height)?;
            }
        }
        Ok(scan)
    }

    /// The work `scan` can do and the budget for all scans together, in
    /// units of one coefficient visit.
    ///
    /// A scan visits every block it covers whatever its band: the MCU loop,
    /// the block lookup and the call cost the same for a block an
    /// end-of-band run skips as for one with coefficients, and a refinement
    /// touches the block's memory either way. So each block is charged
    /// [`BLOCK_VISIT`] plus the width of the band. One pass is every block
    /// of every component visited with the full band, `64 + BLOCK_VISIT`
    /// per block; a baseline file costs exactly one, and the budget is
    /// [`crate::Limits::max_passes`] of them.
    fn scan_cost(&self, scan: &Scan) -> (u64, u64) {
        let Some(frame) = self.frame.as_ref() else {
            return (0, 0);
        };
        let parts = &scan.components[..scan.count];
        let blocks: u64 = if scan.count == 1 {
            frame.components.get(parts[0].index).map_or(0, |only| {
                (only.width.div_ceil(8) * only.height.div_ceil(8)) as u64
            })
        } else {
            let per_mcu: usize = parts
                .iter()
                .filter_map(|part| frame.components.get(part.index))
                .map(|component| component.h * component.v)
                .sum();
            (frame.mcus_x * frame.mcus_y * per_mcu) as u64
        };
        let band = (scan.se + 1).saturating_sub(scan.ss) as u64;
        let all: u64 = frame
            .components
            .iter()
            .map(|component| (component.blocks_w * component.blocks_h) as u64)
            .sum();
        let pass = all.saturating_mul(64 + BLOCK_VISIT);
        let budget = pass.saturating_mul(u64::from(self.options.limits.max_passes));
        (blocks.saturating_mul(band + BLOCK_VISIT), budget)
    }

    fn mark_damaged(&mut self, at: usize) {
        if !self.damaged {
            self.damaged = true;
            self.damaged_at = at;
        }
    }

    /// Decode one scan's entropy-coded data starting at `start`; returns
    /// where marker parsing should resume.
    // The MCU loop and its three ways out (restart, damage, truncation)
    // share every local; apart they would share them through arguments.
    #[allow(clippy::too_many_lines)]
    fn decode_scan(&mut self, scan: &Scan, start: usize, scan_at: usize) -> usize {
        let Some(frame) = self.frame.as_mut() else {
            return start;
        };
        let progressive = frame.coding == Coding::Progressive;
        let parts = &scan.components[..scan.count];
        let (mcus_x, mcus_y) = if scan.count == 1 {
            let only = &frame.components[parts[0].index];
            (only.width.div_ceil(8), only.height.div_ceil(8))
        } else {
            (frame.mcus_x, frame.mcus_y)
        };
        let total = mcus_x * mcus_y;
        let interval = self.restart_interval;
        let mut reader = BitReader::new(self.bytes, start);
        let mut predictions = [0i32; 4];
        let mut eob_run = 0u32;
        let mut damaged = false;
        let mut mcu = 0usize;
        // Set when damage recovery has just consumed the restart marker
        // that opens the interval at `mcu`, so the boundary check below
        // must not look for it a second time.
        let mut resynced = false;
        let mut visits = 0u64;

        'mcus: while mcu < total {
            if interval > 0 && mcu > 0 && mcu.is_multiple_of(interval) && !resynced {
                let Some(next) = resync(&mut reader, mcu / interval - 1) else {
                    if reader.eof {
                        self.truncated = true;
                    } else {
                        damaged = true;
                    }
                    break;
                };
                if next * interval != mcu {
                    damaged = true;
                    mcu = next * interval;
                    if mcu >= total {
                        break;
                    }
                }
                predictions = [0; 4];
                eob_run = 0;
            }
            resynced = false;
            let (mcu_x, mcu_y) = (mcu % mcus_x, mcu / mcus_x);
            let mut sound = true;
            'blocks: for (slot, part) in parts.iter().enumerate() {
                let component = &mut frame.components[part.index];
                let (across, down) = if scan.count == 1 {
                    (1, 1)
                } else {
                    (component.h, component.v)
                };
                for block_y in 0..down {
                    for block_x in 0..across {
                        let column = mcu_x * across + block_x;
                        let row = mcu_y * down + block_y;
                        let at = (row * component.blocks_w + column) * 64;
                        let block = component
                            .coefficients
                            .get_mut(at..at + 64)
                            .and_then(|slice| <&mut [i16; 64]>::try_from(slice).ok());
                        let Some(block) = block else {
                            sound = false;
                            break 'blocks;
                        };
                        visits += 1;
                        let dc = self.dc_tables[part.dc].as_deref();
                        let ac = self.ac_tables[part.ac].as_deref();
                        let done = if !progressive {
                            sequential_block(&mut reader, dc, ac, &mut predictions[slot], block)
                        } else if scan.ss == 0 {
                            progressive_dc(&mut reader, dc, &mut predictions[slot], block, scan)
                        } else if scan.ah == 0 {
                            progressive_ac_first(&mut reader, ac, &mut eob_run, block, scan)
                        } else {
                            progressive_ac_refine(&mut reader, ac, &mut eob_run, block, scan)
                        };
                        if done.is_none() {
                            sound = false;
                            break 'blocks;
                        }
                    }
                }
            }
            if !sound || reader.overran() {
                if reader.eof {
                    self.truncated = true;
                    break;
                }
                damaged = true;
                if interval == 0 {
                    break;
                }
                // The next restart marker says where decoding can resume.
                let Some(next) = resync(&mut reader, mcu / interval) else {
                    if reader.eof {
                        self.truncated = true;
                    }
                    break;
                };
                mcu = next * interval;
                predictions = [0; 4];
                eob_run = 0;
                resynced = true;
                continue 'mcus;
            }
            mcu += 1;
        }
        self.visits = self.visits.saturating_add(visits);
        if damaged {
            self.mark_damaged(scan_at);
        }
        reader.pos
    }

    fn info(&self) -> Option<Info> {
        let frame = self.frame.as_ref()?;
        let mut sampling = [(0u8, 0u8); 4];
        for (slot, component) in sampling.iter_mut().zip(&frame.components) {
            *slot = (component.h as u8, component.v as u8);
        }
        Some(Info {
            width: frame.width as u32,
            height: frame.height as u32,
            components: frame.components.len() as u8,
            precision: frame.precision,
            coding: frame.coding,
            color: self.color(frame),
            sampling,
            orientation: self.meta.orientation,
            density: self.meta.density(),
            restart_interval: self.first_interval.unwrap_or(self.restart_interval) as u16,
        })
    }

    fn color(&self, frame: &Frame) -> SourceColor {
        let ids: Vec<u8> = frame.components.iter().map(|c| c.id).collect();
        match (frame.components.len(), self.meta.adobe_transform) {
            (1, _) => SourceColor::Gray,
            (3, Some(0)) => SourceColor::Rgb,
            (3, None) if !self.meta.jfif && ids == *b"RGB" => SourceColor::Rgb,
            (3, _) => SourceColor::YCbCr,
            (_, Some(2)) => SourceColor::Ycck,
            _ => SourceColor::Cmyk,
        }
    }

    /// Coefficients to pixels.
    /// Coefficients to pixels.
    fn finish(self) -> Result<Decoded, Error> {
        if self
            .frame
            .as_ref()
            .is_some_and(|frame| frame.precision == 12)
        {
            self.render::<u16>()
        } else {
            self.render::<u8>()
        }
    }

    // Three stages in a row — inverse transform, upsample, colour — over
    // the same planes.
    #[allow(clippy::too_many_lines)]
    fn render<T: Sample>(self) -> Result<Decoded, Error> {
        let info = self.info().ok_or(Error::NoImageData)?;
        let inverted_inks = self.meta.adobe_transform.is_some();
        let frame = self.frame.ok_or(Error::NoImageData)?;
        let (width, height) = (frame.width, frame.height);
        let (centre, max) = (T::CENTRE as i32, T::MAX as i32);
        let wide = max > 255;

        // Inverse transform every component into a sample plane.
        let mut planes: Vec<Plane<T>> = Vec::with_capacity(frame.components.len());
        for component in &frame.components {
            let stride = component.blocks_w * 8;
            let mut samples = filled(
                stride * component.blocks_h * 8,
                T::store(T::CENTRE),
                width,
                height,
            )?;
            if !component.coefficients.is_empty() {
                let quant = component
                    .quant
                    .or(self.quant[usize::from(component.tq)])
                    .ok_or(Error::MissingQuantTable {
                        table: component.tq,
                    })?;
                let used_w = component.width.div_ceil(8);
                let used_h = component.height.div_ceil(8);
                for row in 0..used_h {
                    for column in 0..used_w {
                        let at = (row * component.blocks_w + column) * 64;
                        let Some(block) = component
                            .coefficients
                            .get(at..at + 64)
                            .and_then(|slice| <&[i16; 64]>::try_from(slice).ok())
                        else {
                            continue;
                        };
                        let out = samples.get_mut(row * 8 * stride + column * 8..);
                        if let Some(out) = out {
                            idct::block(block, &quant, out, stride);
                        }
                    }
                }
            }
            planes.push(Plane {
                samples,
                stride,
                width: component.width,
                height: component.height,
                across: Axis::new(width, component.width, component.h, frame.h_max),
                down: Axis::new(height, component.height, component.v, frame.v_max),
            });
        }

        let layout = match (planes.len() == 1, wide) {
            (true, false) => Layout::Gray8,
            (true, true) => Layout::Gray16,
            (false, false) => Layout::Rgb8,
            (false, true) => Layout::Rgb16,
        };
        // Eight-bit samples are stored as they are; twelve-bit ones are
        // widened to the full sixteen-bit range, little-endian.
        let sample_bytes = layout.bytes_per_sample();
        let put = |target: &mut [u8], value: i32| {
            if wide {
                let full = ((value << 4) | (value >> 8)) as u16;
                target.copy_from_slice(&full.to_le_bytes());
            } else {
                target[0] = value as u8;
            }
        };
        let put_colour = |pixel: &mut [u8], colour: [i32; 3]| {
            for (target, value) in pixel.chunks_exact_mut(sample_bytes).zip(colour) {
                put(target, value);
            }
        };
        let pixel_bytes = layout.channels() * sample_bytes;
        let mut pixels = filled(width * height * pixel_bytes, 0u8, width, height)?;
        let mut rows: Vec<Vec<u16>> = planes.iter().map(|_| vec![0u16; width]).collect();
        let mut scratch = vec![0u32; planes.iter().map(|p| p.width).max().unwrap_or(0)];
        let level = |row: &[u16], x: usize| i32::from(row[x]);
        for (y, out) in pixels.chunks_exact_mut(width * pixel_bytes).enumerate() {
            for (plane, row) in planes.iter().zip(&mut rows) {
                plane.row(y, row, &mut scratch);
            }
            match (info.color, rows.as_slice()) {
                (SourceColor::Gray, [grey]) => {
                    for (target, value) in out.chunks_exact_mut(sample_bytes).zip(grey) {
                        put(target, i32::from(*value));
                    }
                }
                (SourceColor::Rgb, [r, g, b]) => {
                    for (x, pixel) in out.chunks_exact_mut(pixel_bytes).enumerate() {
                        put_colour(pixel, [level(r, x), level(g, x), level(b, x)]);
                    }
                }
                (SourceColor::YCbCr, [luma, cb, cr]) => {
                    for (x, pixel) in out.chunks_exact_mut(pixel_bytes).enumerate() {
                        let colour =
                            ycc_to_rgb(level(luma, x), level(cb, x), level(cr, x), centre, max);
                        put_colour(pixel, colour);
                    }
                }
                (SourceColor::Cmyk, [c, m, yellow, k]) => {
                    for (x, pixel) in out.chunks_exact_mut(pixel_bytes).enumerate() {
                        let inks = [level(c, x), level(m, x), level(yellow, x), level(k, x)];
                        // Adobe stores inks inverted: the maximum is no ink.
                        let [c, m, yellow, k] = if inverted_inks {
                            inks
                        } else {
                            inks.map(|ink| max - ink)
                        };
                        put_colour(
                            pixel,
                            [scale(c, k, max), scale(m, k, max), scale(yellow, k, max)],
                        );
                    }
                }
                (SourceColor::Ycck, [luma, cb, cr, k]) => {
                    for (x, pixel) in out.chunks_exact_mut(pixel_bytes).enumerate() {
                        let [r, g, b] =
                            ycc_to_rgb(level(luma, x), level(cb, x), level(cr, x), centre, max);
                        let key = level(k, x);
                        put_colour(
                            pixel,
                            [
                                scale(max - r, key, max),
                                scale(max - g, key, max),
                                scale(max - b, key, max),
                            ],
                        );
                    }
                }
                _ => {}
            }
        }
        Ok(Decoded {
            info,
            layout,
            pixels,
            truncated: self.truncated,
            damaged: self.damaged,
        })
    }
}

/// Move to the next restart marker and say which interval follows it.
///
/// `finished` is the index of the interval that was being decoded. The
/// marker's number tells how many whole intervals were lost before it, so a
/// damaged stretch costs only itself.
fn resync(reader: &mut BitReader<'_>, finished: usize) -> Option<usize> {
    let marker = reader.find_marker()?;
    if !(0xD0..=0xD7).contains(&marker) {
        return None;
    }
    reader.pos += 2;
    let number = usize::from(marker - 0xD0);
    let skipped = (number + 8 - finished % 8) % 8;
    Some(finished + 1 + skipped)
}

fn sequential_block(
    reader: &mut BitReader<'_>,
    dc: Option<&HuffTable>,
    ac: Option<&HuffTable>,
    prediction: &mut i32,
    block: &mut [i16; 64],
) -> Option<()> {
    let size = u32::from(reader.decode(dc?)?);
    if size > 16 {
        return None;
    }
    if size > 0 {
        *prediction = prediction.wrapping_add(reader.receive_extend(size));
    }
    block[0] = *prediction as i16;
    let ac = ac?;
    let mut k = 1usize;
    while k < 64 {
        let symbol = reader.decode(ac)?;
        let (run, size) = (usize::from(symbol >> 4), u32::from(symbol & 15));
        if size == 0 {
            if run != 15 {
                break;
            }
            k += 16;
            continue;
        }
        k += run;
        if k > 63 {
            return None;
        }
        block[usize::from(ZIGZAG[k])] = reader.receive_extend(size) as i16;
        k += 1;
    }
    Some(())
}

fn progressive_dc(
    reader: &mut BitReader<'_>,
    dc: Option<&HuffTable>,
    prediction: &mut i32,
    block: &mut [i16; 64],
    scan: &Scan,
) -> Option<()> {
    if scan.ah == 0 {
        let size = u32::from(reader.decode(dc?)?);
        if size > 16 {
            return None;
        }
        if size > 0 {
            *prediction = prediction.wrapping_add(reader.receive_extend(size));
        }
        block[0] = prediction.wrapping_shl(scan.al) as i16;
    } else if reader.bit() {
        block[0] |= 1i16.wrapping_shl(scan.al);
    }
    Some(())
}

fn progressive_ac_first(
    reader: &mut BitReader<'_>,
    ac: Option<&HuffTable>,
    eob_run: &mut u32,
    block: &mut [i16; 64],
    scan: &Scan,
) -> Option<()> {
    if *eob_run > 0 {
        *eob_run -= 1;
        return Some(());
    }
    let ac = ac?;
    let mut k = scan.ss;
    while k <= scan.se {
        let symbol = reader.decode(ac)?;
        let (run, size) = (u32::from(symbol >> 4), u32::from(symbol & 15));
        if size == 0 {
            if run < 15 {
                *eob_run = (1 << run) - 1;
                if run > 0 {
                    *eob_run += reader.take(run);
                }
                break;
            }
            k += 16;
        } else {
            k += run as usize;
            if k > scan.se {
                return None;
            }
            block[usize::from(ZIGZAG[k])] =
                reader.receive_extend(size).wrapping_shl(scan.al) as i16;
            k += 1;
        }
    }
    Some(())
}

/// Add one more bit of precision to a coefficient that is already nonzero.
#[inline]
fn refine(reader: &mut BitReader<'_>, value: &mut i16, bit: i16) {
    if reader.bit() && *value & bit == 0 {
        *value = if *value > 0 {
            value.wrapping_add(bit)
        } else {
            value.wrapping_sub(bit)
        };
    }
}

fn progressive_ac_refine(
    reader: &mut BitReader<'_>,
    ac: Option<&HuffTable>,
    eob_run: &mut u32,
    block: &mut [i16; 64],
    scan: &Scan,
) -> Option<()> {
    let bit = 1i16.wrapping_shl(scan.al);
    let mut k = scan.ss;
    if *eob_run > 0 {
        *eob_run -= 1;
        while k <= scan.se {
            let value = &mut block[usize::from(ZIGZAG[k])];
            if *value != 0 {
                refine(reader, value, bit);
            }
            k += 1;
        }
        return Some(());
    }
    let ac = ac?;
    while k <= scan.se {
        let symbol = reader.decode(ac)?;
        let (mut run, size) = (u32::from(symbol >> 4), symbol & 15);
        let mut fresh = 0i16;
        match size {
            0 => {
                if run < 15 {
                    *eob_run = (1 << run) - 1;
                    if run > 0 {
                        *eob_run += reader.take(run);
                    }
                    // Only refinements remain in this block.
                    run = 64;
                }
            }
            1 => {
                fresh = if reader.bit() {
                    bit
                } else {
                    bit.wrapping_neg()
                }
            }
            _ => return None,
        }
        while k <= scan.se {
            let value = &mut block[usize::from(ZIGZAG[k])];
            k += 1;
            if *value != 0 {
                refine(reader, value, bit);
            } else if run == 0 {
                *value = fresh;
                break;
            } else {
                run -= 1;
            }
        }
        if reader.overran() {
            return Some(());
        }
    }
    Some(())
}

/// Where each output position reads from along one axis of a component.
struct Axis {
    /// `(first source index, weight of the next one out of 256)`.
    taps: Vec<(u32, u16)>,
    /// Whether the axis is at full resolution already.
    identity: bool,
}

impl Axis {
    /// Sample centres of a component with factor `factor` against the frame
    /// maximum `max`: output position `x` sits at `(x + ½)·factor/max − ½`
    /// in the component, and reads the two samples around that point.
    fn new(output: usize, source: usize, factor: usize, max: usize) -> Self {
        if factor == max {
            return Self {
                taps: Vec::new(),
                identity: true,
            };
        }
        let last = source.saturating_sub(1);
        let denominator = 2 * max;
        let taps = (0..output)
            .map(|x| {
                let numerator = (2 * x + 1) * factor;
                if numerator <= max {
                    return (0, 0);
                }
                let numerator = numerator - max;
                let index = numerator / denominator;
                if index >= last {
                    return (last as u32, 0);
                }
                let weight = (numerator % denominator) * 256 / denominator;
                (index as u32, weight as u16)
            })
            .collect();
        Self {
            taps,
            identity: false,
        }
    }
}

/// One component's samples and how they map onto the output grid.
struct Plane<T> {
    samples: Vec<T>,
    stride: usize,
    width: usize,
    height: usize,
    across: Axis,
    down: Axis,
}

impl<T: Sample> Plane<T> {
    /// Fill `out` with output row `y` of this component at full width.
    fn row(&self, y: usize, out: &mut [u16], scratch: &mut [u32]) {
        let line = |row: usize| -> &[T] {
            let row = row.min(self.height.saturating_sub(1));
            self.samples
                .get(row * self.stride..row * self.stride + self.width)
                .unwrap_or(&[])
        };
        if self.across.identity && self.down.identity {
            for (target, source) in out.iter_mut().zip(line(y)) {
                *target = source.level() as u16;
            }
            return;
        }
        // Vertical blend first, kept with eight fraction bits, then the
        // horizontal one.
        let (first, weight) = if self.down.identity {
            (y, 0u32)
        } else {
            self.down
                .taps
                .get(y)
                .map_or((0, 0), |tap| (tap.0 as usize, u32::from(tap.1)))
        };
        let (upper, lower) = (line(first), line(first + 1));
        for ((mixed, a), b) in scratch.iter_mut().zip(upper).zip(lower) {
            *mixed = a.level() * (256 - weight) + b.level() * weight;
        }
        if self.across.identity {
            for (target, mixed) in out.iter_mut().zip(scratch.iter()) {
                *target = ((*mixed + 128) >> 8) as u16;
            }
            return;
        }
        let last = self.width.saturating_sub(1);
        for (target, tap) in out.iter_mut().zip(&self.across.taps) {
            let index = tap.0 as usize;
            let weight = u32::from(tap.1);
            let a = scratch.get(index).copied().unwrap_or(0);
            let b = scratch.get((index + 1).min(last)).copied().unwrap_or(0);
            *target = ((a * (256 - weight) + b * weight + 32768) >> 16) as u16;
        }
    }
}

/// Full-range BT.601 as JFIF defines it, in 16-bit fixed point; `centre`
/// is the chroma zero level and `max` the largest sample.
#[inline]
fn ycc_to_rgb(luma: i32, cb: i32, cr: i32, centre: i32, max: i32) -> [i32; 3] {
    let y = luma << 16;
    let cb = cb - centre;
    let cr = cr - centre;
    let r = (y + 91881 * cr + 32768) >> 16;
    let g = (y - 22554 * cb - 46802 * cr + 32768) >> 16;
    let b = (y + 116_130 * cb + 32768) >> 16;
    [r.clamp(0, max), g.clamp(0, max), b.clamp(0, max)]
}

/// `a * b / max`, rounded.
#[inline]
const fn scale(a: i32, b: i32, max: i32) -> i32 {
    (a * b + max / 2) / max
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::build::{Image, Sink, flat, level};
    use std::path::PathBuf;

    /// Small first-party files, drawn from formulas and committed beside
    /// the tests: 4:2:0 baseline, 4:2:0 progressive, 4:4:4 baseline, and a
    /// grey baseline file with a restart marker every two MCUs.
    const FIXTURES: [(&str, &[u8]); 4] = [
        (
            "baseline_420.jpg",
            include_bytes!("../tests/fixtures/baseline_420.jpg"),
        ),
        (
            "progressive_420.jpg",
            include_bytes!("../tests/fixtures/progressive_420.jpg"),
        ),
        (
            "baseline_444.jpg",
            include_bytes!("../tests/fixtures/baseline_444.jpg"),
        ),
        (
            "restart_grey.jpg",
            include_bytes!("../tests/fixtures/restart_grey.jpg"),
        ),
    ];

    /// The committed fixtures, then — only when `RENEW_TEST_IMAGE_DIR`
    /// names a directory — the smallest `.jpg` files under it.
    fn sample_files() -> Vec<(PathBuf, Vec<u8>)> {
        let mut files: Vec<(PathBuf, Vec<u8>)> = FIXTURES
            .iter()
            .map(|(name, bytes)| (PathBuf::from(name), bytes.to_vec()))
            .collect();
        // A four-component file, which has no formula to check against.
        let mut ink = Image::new(16, 16, &[(1, 1); 4]);
        ink.before = vec![crate::build::segment(
            0xEE,
            b"Adobe\x00d\x00\x00\x00\x00\x00",
        )];
        files.push((
            PathBuf::from("generated_cmyk.jpg"),
            ink.file(&|component, _, _| flat(level(60 + 40 * component as i32))),
        ));
        files.extend(machine_files());
        files
    }

    /// Every `.jpg` under the directory named by `RENEW_TEST_IMAGE_DIR`;
    /// empty when the variable is unset.
    // Test-only: the decoder itself never touches the filesystem.
    #[allow(clippy::disallowed_methods)]
    fn machine_files() -> Vec<(PathBuf, Vec<u8>)> {
        std::env::var("RENEW_TEST_IMAGE_DIR")
            .map_or_else(|_| Vec::new(), |root| files_under(PathBuf::from(root)))
    }

    /// The four smallest `.jpg` or `.jpeg` files under `root`, smallest
    /// first.
    #[allow(clippy::disallowed_methods)]
    fn files_under(root: PathBuf) -> Vec<(PathBuf, Vec<u8>)> {
        let mut pending = vec![root];
        let mut found = Vec::new();
        while let Some(directory) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let jpeg = path.extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("jpg") || ext.eq_ignore_ascii_case("jpeg")
                });
                if path.is_dir() {
                    pending.push(path);
                } else if let (true, Ok(bytes)) = (jpeg, std::fs::read(&path)) {
                    found.push((path, bytes));
                }
            }
        }
        found.sort_by_key(|(path, bytes)| (bytes.len(), path.clone()));
        found.truncate(4);
        found
    }

    /// The fixtures are drawn from formulas; the decoded pixels must be
    /// close to them, not merely self-consistent.
    #[test]
    fn committed_fixtures_decode_close_to_the_formula_that_drew_them() {
        let colour = |w: i32, h: i32, x: i32, y: i32| {
            [
                x * 255 / (w - 1),
                y * 255 / (h - 1),
                255 - (x + y) * 255 / (w + h - 2),
            ]
        };
        for (name, bytes, coding) in [
            ("baseline_420", FIXTURES[0].1, Coding::Baseline),
            ("progressive_420", FIXTURES[1].1, Coding::Progressive),
            ("baseline_444", FIXTURES[2].1, Coding::Baseline),
        ] {
            let decoded = decode(bytes).expect(name);
            assert_eq!(decoded.info.coding, coding, "{name}");
            assert!(!decoded.truncated && !decoded.damaged, "{name}");
            let (w, h) = (decoded.info.width as i32, decoded.info.height as i32);
            let mut error = 0i64;
            for (index, pixel) in decoded.pixels.chunks_exact(3).enumerate() {
                let (x, y) = (index as i32 % w, index as i32 / w);
                for (have, want) in pixel.iter().zip(colour(w, h, x, y)) {
                    error += i64::from((i32::from(*have) - want).abs());
                }
            }
            let mean = error as f64 / (w * h * 3) as f64;
            assert!(mean < 4.0, "{name}: mean error {mean}");
        }
        let grey = decode(FIXTURES[3].1).expect("restart_grey");
        assert_eq!(grey.info.restart_interval, 2);
        assert_eq!(grey.layout, Layout::Gray8);
    }

    /// A progressive grey frame of `scans` cheap scans that each visit
    /// every block: AC scans over `ss..=se` (first or refinement) made of
    /// end-of-band runs, or — with `ss` 0 — DC scans of one bit per block.
    fn scan_bomb(side: u16, scans: usize, ss: u8, se: u8, refine: bool) -> Vec<u8> {
        let mut v = vec![0xFF, 0xD8, 0xFF, 0xDB, 0, 67, 0];
        v.extend_from_slice(&[1u8; 64]);
        v.extend_from_slice(&[0xFF, 0xC2, 0, 11, 8]);
        v.extend_from_slice(&side.to_be_bytes());
        v.extend_from_slice(&side.to_be_bytes());
        v.extend_from_slice(&[1, 1, 0x11, 0]);
        // One table of each class with a single one-bit code: for AC
        // 0xE0, a run of 2^14 + 14 extra bits of end-of-band blocks; for
        // DC a difference of zero.
        for (class, symbol) in [(0x10, 0xE0), (0x00, 0x00)] {
            v.extend_from_slice(&[0xFF, 0xC4, 0, 20, class, 1]);
            v.extend_from_slice(&[0u8; 15]);
            v.push(symbol);
        }
        let blocks = usize::from(side).div_ceil(8).pow(2);
        let approximation = if refine { 0x10 } else { 0x00 };
        for _ in 0..scans {
            v.extend_from_slice(&[0xFF, 0xDA, 0, 8, 1, 1, 0x00, ss, se, approximation]);
            if ss == 0 {
                // A zero bit per block.
                v.resize(v.len() + blocks.div_ceil(8), 0);
            } else {
                // `0` then fourteen ones: a run of 32767 blocks, padded with
                // ones.
                assert!(blocks <= 32767, "one run covers the frame");
                v.extend_from_slice(&[0x7F, 0xFF, 0x00, 0xFF, 0x00]);
            }
        }
        v.extend_from_slice(&[0xFF, 0xD9]);
        v
    }

    #[test]
    fn the_work_of_all_scans_together_is_bounded_by_the_limits() {
        // 64 blocks. Whatever the band, a scan visits every block, and a
        // visit costs time even where an end-of-band run skips the block,
        // so the blocks visited over all scans must stay within a small
        // multiple of the frame's blocks times the passes allowed — two,
        // since a visit is charged at least half a pass's share.
        let frame_blocks = 64u64;
        let passes = u64::from(crate::Limits::default().max_passes);
        for (ss, se, refine, decoded_scans) in [
            (1u8, 63u8, true, 16usize),
            (1, 63, false, 16),
            (1, 1, true, 31),
            (1, 2, false, 31),
            (0, 0, false, 31),
            (0, 0, true, 31),
        ] {
            let bomb = scan_bomb(64, 2000, ss, se, refine);
            let what = format!("band {ss}-{se}, refine {refine}");
            let decoded = decode(&bomb).unwrap_or_else(|e| panic!("{what}: {e}"));
            assert!(
                decoded.damaged,
                "{what}: scans past the budget are reported"
            );
            assert!(!decoded.truncated, "{what}");
            let mut decoder = Decoder::new(&bomb, Options::default());
            decoder.parse(false).expect("parses");
            assert!(
                decoder.visits <= 2 * passes * frame_blocks,
                "{what}: {} block visits",
                decoder.visits
            );
            assert_eq!(
                decoder.visits,
                decoded_scans as u64 * frame_blocks,
                "{what}"
            );
            assert_eq!(decoder.scans, decoded_scans, "{what}");
        }
        let bomb = scan_bomb(64, 2000, 1, 63, true);
        let strict = Options {
            strict: true,
            ..Options::default()
        };
        assert!(matches!(
            decode_with(&bomb, &strict),
            Err(Error::Damaged { .. })
        ));
        // A budget of nothing decodes nothing; a frame-sized one decodes a
        // real file whole.
        let none = Options {
            limits: crate::Limits {
                max_passes: 0,
                ..crate::Limits::default()
            },
            strict: false,
        };
        assert_eq!(decode_with(&bomb, &none), Err(Error::NoImageData));
        let tight = Options {
            limits: crate::Limits {
                max_passes: 1,
                ..crate::Limits::default()
            },
            strict: true,
        };
        assert!(decode_with(FIXTURES[0].1, &tight).is_ok());
        // The usual ten-scan progressive script, per-block visits included,
        // stays well inside the default budget.
        let half = Options {
            limits: crate::Limits {
                max_passes: crate::Limits::default().max_passes / 2,
                ..crate::Limits::default()
            },
            strict: true,
        };
        assert!(decode_with(FIXTURES[1].1, &half).is_ok());
        // Limits at their extremes: refused by name, or decoded.
        for limits in [
            crate::Limits {
                max_width: 0,
                ..crate::Limits::default()
            },
            crate::Limits {
                max_height: 0,
                ..crate::Limits::default()
            },
            crate::Limits {
                max_bytes: 0,
                ..crate::Limits::default()
            },
        ] {
            let options = Options {
                limits,
                strict: false,
            };
            assert!(matches!(
                decode_with(FIXTURES[1].1, &options),
                Err(Error::LimitExceeded { .. })
            ));
        }
        let unbounded = Options {
            limits: crate::Limits {
                max_width: u32::MAX,
                max_height: u32::MAX,
                max_bytes: usize::MAX,
                max_passes: u32::MAX,
            },
            strict: true,
        };
        assert!(decode_with(FIXTURES[1].1, &unbounded).is_ok());
    }

    #[test]
    fn a_damaged_restart_interval_costs_only_itself() {
        let clean_bytes = FIXTURES[3].1;
        let clean = decode(clean_bytes).expect("clean");
        let (width, interval) = (clean.info.width as usize, 2usize);
        let mcus_x = width.div_ceil(8);
        let marks: Vec<usize> = (0..clean_bytes.len() - 1)
            .filter(|&at| clean_bytes[at] == 0xFF && (0xD0..=0xD7).contains(&clean_bytes[at + 1]))
            .collect();
        assert!(marks.len() > 6);
        for k in 1..marks.len() - 1 {
            // Interval k lies between marker k-1 and marker k. Replace its
            // data with ones, which no Huffman code can start with.
            let (start, end) = (marks[k - 1] + 2, marks[k]);
            let mut bytes = clean_bytes[..start].to_vec();
            for _ in 0..(end - start).div_ceil(2) {
                bytes.extend_from_slice(&[0xFF, 0x00]);
            }
            bytes.extend_from_slice(&clean_bytes[end..]);
            let decoded = decode(&bytes).expect("decodes");
            assert!(decoded.damaged, "interval {k}");
            let mut lost = Vec::new();
            for (index, (a, b)) in decoded.pixels.iter().zip(&clean.pixels).enumerate() {
                let (x, y) = (index % width, index / width);
                let which = ((y / 8) * mcus_x + x / 8) / interval;
                if a != b && !lost.contains(&which) {
                    lost.push(which);
                }
            }
            assert_eq!(lost, [k], "damage in interval {k} lost {lost:?}");
        }
    }

    /// The picture's mean colour computed without the inverse transform,
    /// the upsampler or per-pixel conversion: the DC term of a block is
    /// eight times its mean.
    fn mean_from_dc(decoder: &Decoder<'_>) -> Vec<f64> {
        let frame = decoder.frame.as_ref().expect("a frame");
        frame
            .components
            .iter()
            .map(|component| {
                let quant = component.quant.expect("a quantisation table");
                let (mut sum, mut count) = (0.0f64, 0.0f64);
                for row in 0..component.height / 8 {
                    for column in 0..component.width / 8 {
                        let at = (row * component.blocks_w + column) * 64;
                        sum += f64::from(component.coefficients[at]) * f64::from(quant[0]) / 8.0;
                        count += 1.0;
                    }
                }
                sum / count.max(1.0) + 128.0
            })
            .collect()
    }

    #[test]
    fn real_files_decode_to_their_declared_size_and_mean_colour() {
        for (path, bytes) in sample_files() {
            let info = read_info(&bytes).expect("a readable header");
            let mut decoder = Decoder::new(&bytes, Options::default());
            decoder.parse(false).expect("a parseable file");
            let dc = mean_from_dc(&decoder);
            // The DC mean counts whole blocks only, so it speaks for the
            // whole picture when every component is a whole number of
            // blocks.
            let whole = decoder.frame.as_ref().is_some_and(|frame| {
                frame
                    .components
                    .iter()
                    .all(|c| c.width % 8 == 0 && c.height % 8 == 0)
            });
            let decoded = decoder.finish().expect("a decodable file");
            assert_eq!(decoded.info, info, "{}", path.display());
            assert!(!decoded.truncated && !decoded.damaged, "{}", path.display());
            let channels = decoded.layout.channels();
            assert_eq!(
                decoded.pixels.len(),
                info.width as usize * info.height as usize * channels
            );
            let mut mean = vec![0.0f64; channels];
            for pixel in decoded.pixels.chunks_exact(channels) {
                for (sum, value) in mean.iter_mut().zip(pixel) {
                    *sum += f64::from(*value);
                }
            }
            let count = f64::from(info.width) * f64::from(info.height);
            for sum in &mut mean {
                *sum /= count;
            }
            let expected = match info.color {
                SourceColor::YCbCr => vec![
                    dc[0] + 1.402 * (dc[2] - 128.0),
                    dc[0] - 0.344_136 * (dc[1] - 128.0) - 0.714_136 * (dc[2] - 128.0),
                    dc[0] + 1.772 * (dc[1] - 128.0),
                ],
                SourceColor::Gray | SourceColor::Rgb => dc.clone(),
                _ => continue,
            };
            // In a small picture the partial edge blocks weigh too much.
            if !whole && info.width * info.height < 1 << 16 {
                continue;
            }
            for (have, want) in mean.iter().zip(&expected) {
                assert!(
                    (have - want).abs() < 3.0,
                    "{}: mean {mean:?} but the DC terms say {expected:?}",
                    path.display()
                );
            }
        }
    }

    #[test]
    fn truncation_never_panics_and_is_reported() {
        let (path, bytes) = sample_files().into_iter().next().expect("a fixture");
        // Every tenth byte through the headers and the start of the data
        // with a full decode; the rest of the file through the parser alone,
        // which is where the entropy decoder meets the cut.
        let dense = bytes.len().min(3000);
        for keep in (0..dense).step_by(10) {
            if let Ok(decoded) = decode(&bytes[..keep]) {
                assert!(
                    decoded.truncated,
                    "{}: {keep} bytes look whole",
                    path.display()
                );
                assert_eq!(
                    decoded.pixels.len(),
                    decoded.info.width as usize
                        * decoded.info.height as usize
                        * decoded.layout.channels()
                );
            }
        }
        let stride = (bytes.len() / 400).max(10);
        for keep in (0..bytes.len()).step_by(stride) {
            let mut decoder = Decoder::new(&bytes[..keep], Options::default());
            if decoder.parse(false).is_ok() {
                assert!(
                    decoder.truncated,
                    "{}: {keep} bytes look whole",
                    path.display()
                );
            }
        }
        let strict = Options {
            strict: true,
            ..Options::default()
        };
        assert!(decode_with(&bytes[..bytes.len() / 2], &strict).is_err());
    }

    #[test]
    fn corrupt_bytes_never_panic() {
        let (_, bytes) = sample_files().into_iter().next().expect("a fixture");
        let mut seed = 0x9e37_79b9u32;
        for _ in 0..40 {
            let mut copy = bytes.clone();
            for _ in 0..8 {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = seed as usize % copy.len();
                copy[at] = (seed >> 24) as u8;
            }
            let mut decoder = Decoder::new(&copy, Options::default());
            if decoder.parse(false).is_ok() {
                let _ = decoder.finish();
            }
        }
    }

    #[test]
    fn structural_faults_are_named() {
        assert_eq!(decode(b"not a jpeg"), Err(Error::NotAJpeg));
        assert_eq!(decode(&[]), Err(Error::NotAJpeg));
        assert_eq!(decode(&[0xFF, 0xD8]), Err(Error::Truncated { at: 2 }));
        assert_eq!(decode(&[0xFF, 0xD8, 0xFF, 0xD9]), Err(Error::NoImageData));
        // A lossless frame.
        let lossless = [0xFF, 0xD8, 0xFF, 0xC3, 0, 2];
        assert_eq!(
            decode(&lossless),
            Err(Error::UnsupportedCoding { marker: 0xC3 })
        );
        // A 1x1 grey frame at 12 bits, then one that is too large.
        let frame = |precision: u8, height: u16, width: u16| {
            let mut bytes = vec![0xFF, 0xD8, 0xFF, 0xC0, 0, 11, precision];
            bytes.extend_from_slice(&height.to_be_bytes());
            bytes.extend_from_slice(&width.to_be_bytes());
            bytes.extend_from_slice(&[1, 1, 0x11, 0]);
            bytes
        };
        assert_eq!(
            decode(&frame(12, 1, 1)),
            Err(Error::UnsupportedPrecision { bits: 12 })
        );
        assert!(matches!(
            decode(&frame(8, 0, 1)),
            Err(Error::ZeroExtent { .. })
        ));
        assert!(matches!(
            decode(&frame(8, 65535, 65535)),
            Err(Error::LimitExceeded { .. })
        ));
        // A scan before any frame, and a scan with no Huffman tables.
        let scan = [0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0];
        let mut early = vec![0xFF, 0xD8];
        early.extend_from_slice(&scan);
        assert_eq!(decode(&early), Err(Error::ScanBeforeFrame));
        let mut bare = frame(8, 1, 1);
        bare.extend_from_slice(&scan);
        assert_eq!(
            decode(&bare),
            Err(Error::MissingHuffmanTable {
                table: 0,
                ac: false
            })
        );
        // A Huffman table that is not a prefix code.
        let mut table = vec![0xFF, 0xD8, 0xFF, 0xC4, 0, 22, 0, 3];
        table.extend_from_slice(&[0; 15]);
        table.extend_from_slice(&[1, 2, 3]);
        assert!(matches!(decode(&table), Err(Error::BadHuffmanTable { .. })));
    }

    #[test]
    fn chroma_sample_centres_sit_between_luma_samples() {
        // Two-to-one: output 0 and 1 straddle source 0, a quarter either side.
        let axis = Axis::new(8, 4, 1, 2);
        assert_eq!(axis.taps[0], (0, 0));
        assert_eq!(axis.taps[1], (0, 64));
        assert_eq!(axis.taps[2], (0, 192));
        assert_eq!(axis.taps[3], (1, 64));
        assert_eq!(axis.taps[7], (3, 0));
        assert!(Axis::new(8, 8, 2, 2).identity);
    }

    /// A 12-bit extended-sequential file, 16x16, grey: sample `250x + 10y`.
    const TWELVE_BIT_GREY: [u8; 174] = [
        255, 216, 255, 219, 0, 67, 0, 16, 11, 12, 14, 12, 10, 16, 14, 13, 14, 18, 17, 16, 19, 24,
        40, 26, 24, 22, 22, 24, 49, 35, 37, 29, 40, 58, 51, 61, 60, 57, 51, 56, 55, 64, 72, 92, 78,
        64, 68, 87, 69, 55, 56, 80, 109, 81, 87, 95, 98, 103, 104, 103, 62, 77, 113, 121, 112, 100,
        120, 92, 101, 103, 99, 255, 193, 0, 11, 12, 0, 16, 0, 16, 1, 1, 17, 0, 255, 196, 0, 20, 0,
        1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 10, 255, 196, 0, 26, 16, 0, 0, 7, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 4, 9, 33, 53, 83, 193, 255, 218, 0, 8, 1, 1, 0, 0, 63, 0,
        56, 200, 194, 66, 5, 171, 192, 250, 17, 132, 132, 11, 87, 128, 31, 163, 9, 8, 22, 175, 3,
        232, 70, 18, 16, 45, 94, 15, 255, 217,
    ];

    /// A 12-bit extended-sequential file, 8x8, 4:4:4: `(500x, 500y, 2000)`.
    const TWELVE_BIT_COLOUR: [u8; 301] = [
        255, 216, 255, 219, 0, 67, 0, 16, 11, 12, 14, 12, 10, 16, 14, 13, 14, 18, 17, 16, 19, 24,
        40, 26, 24, 22, 22, 24, 49, 35, 37, 29, 40, 58, 51, 61, 60, 57, 51, 56, 55, 64, 72, 92, 78,
        64, 68, 87, 69, 55, 56, 80, 109, 81, 87, 95, 98, 103, 104, 103, 62, 77, 113, 121, 112, 100,
        120, 92, 101, 103, 99, 255, 219, 0, 67, 1, 32, 22, 24, 28, 24, 20, 32, 28, 26, 28, 36, 34,
        32, 38, 48, 80, 52, 48, 44, 44, 48, 98, 70, 74, 58, 80, 116, 102, 122, 120, 114, 102, 112,
        110, 128, 144, 184, 156, 128, 136, 174, 138, 110, 112, 160, 218, 162, 174, 190, 196, 206,
        208, 206, 124, 154, 226, 242, 224, 200, 240, 184, 202, 206, 198, 255, 193, 0, 17, 12, 0, 8,
        0, 8, 3, 1, 17, 0, 2, 17, 1, 3, 17, 1, 255, 196, 0, 20, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 8, 255, 196, 0, 21, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 5,
        255, 196, 0, 27, 16, 0, 0, 7, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 8, 9, 38, 53, 67,
        82, 225, 255, 196, 0, 28, 17, 0, 0, 6, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7, 8, 36,
        66, 51, 52, 81, 82, 255, 218, 0, 12, 3, 1, 0, 2, 17, 3, 17, 0, 63, 0, 60, 16, 116, 65, 141,
        107, 230, 142, 11, 230, 49, 253, 107, 189, 200, 18, 48, 83, 248, 15, 185, 144, 255, 217,
    ];

    /// Twelve-bit files come back as sixteen-bit samples spanning the
    /// full range, close to the picture that was encoded.
    #[test]
    fn twelve_bit_files_decode_to_sixteen_bit_samples() {
        let wide = |bytes: &[u8]| -> Vec<i32> {
            bytes
                .chunks_exact(2)
                .map(|pair| i32::from(u16::from_le_bytes([pair[0], pair[1]])) >> 4)
                .collect()
        };
        let grey = decode(&TWELVE_BIT_GREY).expect("decodes");
        assert_eq!(grey.layout, Layout::Gray16);
        assert_eq!(
            (grey.info.precision, grey.info.coding),
            (12, Coding::ExtendedSequential)
        );
        assert_eq!(grey.pixels.len(), 16 * 16 * 2);
        for (index, value) in wide(&grey.pixels).iter().enumerate() {
            let want = 250 * (index as i32 % 16) + 10 * (index as i32 / 16);
            assert!(
                (value - want).abs() <= 16,
                "sample {index} is {value}, drawn as {want}"
            );
        }

        let colour = decode(&TWELVE_BIT_COLOUR).expect("decodes");
        assert_eq!(colour.layout, Layout::Rgb16);
        for (index, pixel) in wide(&colour.pixels).chunks_exact(3).enumerate() {
            let want = [500 * (index as i32 % 8), 500 * (index as i32 / 8), 2000];
            for (have, want) in pixel.iter().zip(want) {
                assert!((have - want).abs() <= 48, "pixel {index} is {pixel:?}");
            }
        }
        // The same precision in a baseline frame, or sixteen bits anywhere,
        // is refused by name; and no prefix panics.
        let mut baseline = TWELVE_BIT_GREY.to_vec();
        let frame = baseline
            .windows(2)
            .position(|pair| pair == [0xFF, 0xC1])
            .expect("a frame header");
        baseline[frame + 1] = 0xC0;
        assert_eq!(
            decode(&baseline),
            Err(Error::UnsupportedPrecision { bits: 12 })
        );
        for keep in 0..TWELVE_BIT_COLOUR.len() {
            let _ = decode(&TWELVE_BIT_COLOUR[..keep]);
        }
    }

    /// The `.jpg` files under a directory come back smallest first, at most
    /// four of them, whatever the case of the extension and however deep.
    #[test]
    #[allow(clippy::disallowed_methods)]
    fn the_corpus_directory_is_searched_for_the_smallest_jpegs() {
        let root = std::env::temp_dir().join(format!("renew-jpeg-corpus-{}", std::process::id()));
        let deep = root.join("a").join("b");
        std::fs::create_dir_all(&deep).expect("a scratch directory");
        let mut sizes = Vec::new();
        for (name, at) in [
            ("one.jpg", &root),
            ("two.JPEG", &deep),
            ("three.jpg", &deep),
            ("four.jpeg", &root),
            ("five.jpg", &root),
            ("six.jpg", &root),
        ] {
            let bytes = vec![0xA5; 10 * (sizes.len() + 1)];
            std::fs::write(at.join(name), &bytes).expect("a scratch file");
            sizes.push(bytes.len());
        }
        std::fs::write(root.join("notes.txt"), [0u8; 3]).expect("a scratch file");
        let found = files_under(root.clone());
        let _ = std::fs::remove_dir_all(&root);
        let lengths: Vec<usize> = found.iter().map(|(_, bytes)| bytes.len()).collect();
        assert_eq!(lengths, [10, 20, 30, 40]);
        assert!(
            found
                .iter()
                .any(|(path, _)| path.ends_with("two.JPEG") || path.ends_with("three.jpg")),
            "files in nested directories are found"
        );
        assert_eq!(files_under(root.join("missing")).len(), 0);
    }

    /// A progressive 8x8 grey file whose scans are the given
    /// `(spectral start, end, approximation, data)` quadruples.
    fn progressive(width: u16, height: u16, scans: &[(u8, u8, u8, Sink)]) -> Vec<u8> {
        let mut image = Image::grey(width, height);
        image.marker = 0xC2;
        let mut bytes = image.head();
        for (ss, se, approximation, data) in scans {
            bytes.extend_from_slice(&image.sos(*ss, *se, *approximation));
            let mut data = data.clone();
            data.align();
            bytes.extend_from_slice(&data.bytes);
        }
        bytes.extend_from_slice(&[0xFF, 0xD9]);
        bytes
    }

    fn coefficient(decoder: &Decoder<'_>, block: usize, zigzag: usize) -> i16 {
        let frame = decoder.frame.as_ref().expect("a frame");
        frame.components[0].coefficients[block * 64 + usize::from(ZIGZAG[zigzag])]
    }

    #[test]
    fn successive_approximation_adds_one_bit_to_each_coefficient_per_scan() {
        // DC first, with one bit still to come: 5 << 1.
        let mut dc = Sink::default();
        dc.symbol(3);
        dc.value(5);
        // Its refinement bit.
        let mut dc_bit = Sink::default();
        dc_bit.put(1, 1);
        // AC first, at one bit short: +1, then -3 two places on, then a
        // run of sixteen zeros, then -1.
        let mut ac = Sink::default();
        ac.symbol(0x01);
        ac.value(1);
        ac.symbol(0x22);
        ac.value(-3);
        ac.symbol(0xF0);
        ac.symbol(0x01);
        ac.value(-1);
        ac.symbol(0x00);
        // AC refinement: a new +1 after the first coefficient (whose bit is
        // set), a sixteen-zero run passing a coefficient whose bit is set,
        // then the end of the block, passing one more.
        let mut refine = Sink::default();
        refine.symbol(0x01);
        refine.put(1, 1);
        refine.put(1, 1);
        refine.symbol(0xF0);
        refine.put(1, 1);
        refine.symbol(0x00);
        refine.put(1, 1);
        let bytes = progressive(
            8,
            8,
            &[
                (0, 0, 0x01, dc),
                (0, 0, 0x10, dc_bit),
                (1, 63, 0x01, ac),
                (1, 63, 0x10, refine),
            ],
        );
        let mut decoder = Decoder::new(&bytes, Options::default());
        decoder.parse(false).expect("parses");
        assert!(!decoder.damaged && !decoder.truncated);
        assert_eq!(coefficient(&decoder, 0, 0), 11);
        assert_eq!(coefficient(&decoder, 0, 1), 3);
        assert_eq!(coefficient(&decoder, 0, 2), 1);
        assert_eq!(coefficient(&decoder, 0, 4), -7);
        assert_eq!(coefficient(&decoder, 0, 21), -3);
        assert_eq!(coefficient(&decoder, 0, 3), 0);
    }

    #[test]
    fn end_of_band_runs_span_blocks_in_first_and_refinement_scans() {
        // 8x24: three blocks. One symbol says the bands of this block and
        // the next one are empty (a run of two); the third block has one
        // coefficient.
        let mut first = Sink::default();
        first.symbol(0x10);
        first.put(0, 1);
        first.symbol(0x01);
        first.value(1);
        first.symbol(0x00);
        let mut refine = Sink::default();
        refine.symbol(0x10);
        refine.put(0, 1);
        refine.symbol(0x00);
        refine.put(1, 1);
        let bytes = progressive(8, 24, &[(1, 63, 0x01, first), (1, 63, 0x10, refine)]);
        let mut decoder = Decoder::new(&bytes, Options::default());
        decoder.parse(false).expect("parses");
        assert!(!decoder.damaged);
        assert_eq!(coefficient(&decoder, 0, 1), 0);
        assert_eq!(coefficient(&decoder, 1, 1), 0);
        assert_eq!(coefficient(&decoder, 2, 1), 3, "2, then one more bit");
    }

    #[test]
    fn impossible_symbols_in_scans_damage_the_picture_and_nothing_else() {
        // A DC difference needing more than sixteen bits.
        let mut dc = Sink::default();
        dc.symbol(17);
        let bytes = progressive(8, 8, &[(0, 0, 0x00, dc)]);
        let decoded = decode(&bytes).expect("decodes");
        assert!(decoded.damaged);
        // The same in a sequential file.
        let image = Image::grey(8, 8);
        let mut bytes = image.head();
        bytes.extend_from_slice(&image.sos(0, 63, 0));
        let mut sink = Sink::default();
        sink.symbol(17);
        sink.align();
        bytes.extend_from_slice(&sink.bytes);
        bytes.extend_from_slice(&[0xFF, 0xD9]);
        assert!(decode(&bytes).expect("decodes").damaged);
        // A run that carries a first-scan coefficient past its band.
        let mut run = Sink::default();
        run.symbol(0xA1);
        run.value(1);
        let bytes = progressive(8, 8, &[(1, 5, 0x00, run)]);
        assert!(decode(&bytes).expect("decodes").damaged);
        // A refinement symbol that names a magnitude above one.
        let mut refine = Sink::default();
        refine.symbol(0x02);
        let bytes = progressive(8, 8, &[(1, 63, 0x10, refine)]);
        assert!(decode(&bytes).expect("decodes").damaged);
        // A sequential run past the last coefficient.
        let mut bytes = image.head();
        bytes.extend_from_slice(&image.sos(0, 63, 0));
        let mut sink = Sink::default();
        sink.symbol(0);
        for _ in 0..4 {
            sink.symbol(0xF1);
            sink.put(1, 1);
        }
        sink.align();
        bytes.extend_from_slice(&sink.bytes);
        bytes.extend_from_slice(&[0xFF, 0xD9]);
        assert!(decode(&bytes).expect("decodes").damaged);
    }
}
