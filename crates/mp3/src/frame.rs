//! Frame-level decoding: header, side information, the bit reservoir and
//! the per-channel filter-bank state.

use crate::Mp3Error;
use crate::bits::BitReader;
use crate::header::{FrameHeader, MpegVersion};
use crate::layer3::{
    self, GranuleInfo, Hybrid, MAX_VALUE, ScaleFactors, SpectrumError, read_scalefactors_lsf,
    read_scalefactors_mpeg1, read_side_info, read_spectrum, requantize,
};
use crate::synth::{SynthTables, Synthesis};

/// Largest frame, in bytes, the decoder accepts. The largest standard
/// Layer III frame (320 kbit/s at 32 kHz, padded) is 1441 bytes; the margin
/// leaves room for free-format streams up to 640 kbit/s.
pub const MAX_FRAME_BYTES: usize = 4096;

/// `main_data_begin` has 9 bits in MPEG-1, so it reaches back at most 511 bytes.
const RESERVOIR_BYTES: usize = 511;

struct State {
    reservoir: [u8; RESERVOIR_BYTES],
    reservoir_len: usize,
    main: [u8; RESERVOIR_BYTES + MAX_FRAME_BYTES],
    values: [i32; 576],
    xr: [[f32; 576]; 2],
    scratch: [f32; 576],
    overlap: [[f32; 576]; 2],
    synthesis: [Synthesis; 2],
    subbands: [[f32; 32]; 18],
    /// |v|^(4/3) for every value a Huffman code can produce.
    pow43: Box<[f32]>,
    hybrid: Hybrid,
    synth_tables: SynthTables,
    check_crc: bool,
    damage: Option<Mp3Error>,
}

/// Decodes one Layer III frame at a time, keeping the bit reservoir and
/// the filter-bank state between frames. Every buffer is allocated once,
/// in [`FrameDecoder::new`].
///
/// Damage inside a frame never stops decoding: a granule whose data is
/// unusable is decoded as silence (the filter bank still runs, so the
/// previous frame decays naturally), the output always has the frame's
/// full length, and [`FrameDecoder::damage`] says what was wrong.
pub struct FrameDecoder {
    state: Box<State>,
}

impl Default for FrameDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameDecoder {
    /// A decoder with an empty bit reservoir and silent filter banks.
    #[must_use]
    pub fn new() -> Self {
        let pow43: Box<[f32]> = (0..=MAX_VALUE)
            .map(|i| (i as f64).powf(4.0 / 3.0) as f32)
            .collect();
        Self {
            state: Box::new(State {
                reservoir: [0; RESERVOIR_BYTES],
                reservoir_len: 0,
                main: [0; RESERVOIR_BYTES + MAX_FRAME_BYTES],
                values: [0; 576],
                xr: [[0.0; 576]; 2],
                scratch: [0.0; 576],
                overlap: [[0.0; 576]; 2],
                synthesis: [Synthesis::new(), Synthesis::new()],
                subbands: [[0.0; 32]; 18],
                pow43,
                hybrid: Hybrid::new(),
                synth_tables: SynthTables::new(),
                check_crc: false,
                damage: None,
            }),
        }
    }

    /// Forgets the bit reservoir and silences the filter banks, as after a seek.
    pub fn reset(&mut self) {
        let s = &mut *self.state;
        s.reservoir_len = 0;
        s.overlap = [[0.0; 576]; 2];
        for synthesis in &mut s.synthesis {
            synthesis.reset();
        }
        s.damage = None;
    }

    /// Whether frames that carry a CRC are checked. A frame that fails the
    /// check is decoded as silence. Off by default.
    pub fn set_check_crc(&mut self, check: bool) {
        self.state.check_crc = check;
    }

    /// What was wrong with the last decoded frame, if anything: one of the
    /// damage variants of [`Mp3Error`]. The first problem found is kept.
    #[must_use]
    pub fn damage(&self) -> Option<Mp3Error> {
        self.state.damage
    }

    /// Feeds a frame's main data into the bit reservoir without decoding
    /// it, so that the frames after it can be decoded (used when starting
    /// in the middle of a stream).
    ///
    /// # Errors
    ///
    /// Fails when `frame` does not start with a Layer III header or is
    /// shorter than the header and side information say.
    pub fn prime(&mut self, frame: &[u8]) -> Result<(), Mp3Error> {
        let (header, frame) = frame_parts(frame)?;
        let side_end = side_info_range(&header).end;
        let main = frame.get(side_end..).ok_or(Mp3Error::FrameTruncated {
            needed: side_end,
            got: frame.len(),
        })?;
        let s = &mut *self.state;
        push_reservoir(&mut s.reservoir, &mut s.reservoir_len, main);
        Ok(())
    }

    /// Decodes one frame into `out` as interleaved samples (full scale ±1, not clamped) and
    /// returns the number of PCM frames written (1152 or 576).
    ///
    /// `frame` starts with the header. For a fixed bitrate the header gives
    /// the length and later bytes are ignored; for free format the whole
    /// slice is the frame.
    ///
    /// # Errors
    ///
    /// Fails, without touching the decoder state, when the bytes are not a
    /// Layer III header, the frame is truncated or too large, or `out`
    /// cannot hold `samples_per_frame * channels` samples.
    pub fn decode(&mut self, frame: &[u8], out: &mut [f32]) -> Result<usize, Mp3Error> {
        let (header, frame) = frame_parts(frame)?;
        let channels = usize::from(header.channels());
        let samples = header.samples_per_frame();
        let needed = samples * channels;
        let Some(out) = out.get_mut(..needed) else {
            return Err(Mp3Error::OutputTooSmall {
                needed,
                got: out.len(),
            });
        };
        let side_range = side_info_range(&header);
        let side_bytes = frame
            .get(side_range.clone())
            .ok_or(Mp3Error::FrameTruncated {
                needed: side_range.end,
                got: frame.len(),
            })?;
        let side = read_side_info(&header, side_bytes);
        let main_bytes = &frame[side_range.end..];

        let State {
            reservoir,
            reservoir_len,
            main,
            values,
            xr,
            scratch,
            overlap,
            synthesis,
            subbands,
            pow43,
            hybrid,
            synth_tables,
            check_crc,
            damage,
        } = &mut *self.state;
        *damage = None;

        let mut usable = true;
        if *check_crc && header.protected {
            let stored = u16::from_be_bytes([frame[4], frame[5]]);
            let computed = crc16(&[&frame[2..4], side_bytes]);
            if stored != computed {
                *damage = Some(Mp3Error::CrcMismatch { stored, computed });
                usable = false;
            }
        }

        // Assemble main data: the reservoir tail main_data_begin points at,
        // then this frame's own bytes after the side information.
        let begin = usize::from(side.main_data_begin);
        let main_len = if begin <= *reservoir_len {
            main[..begin].copy_from_slice(&reservoir[*reservoir_len - begin..*reservoir_len]);
            main[begin..begin + main_bytes.len()].copy_from_slice(main_bytes);
            begin + main_bytes.len()
        } else {
            if usable {
                *damage = Some(Mp3Error::ReservoirUnderflow {
                    needed: begin as u16,
                    available: *reservoir_len as u16,
                });
            }
            usable = false;
            0
        };
        push_reservoir(reservoir, reservoir_len, main_bytes);

        let mpeg1 = header.version == MpegVersion::Mpeg1;
        let rate = header.rate_table_index();
        let mut scalefactors = [ScaleFactors::cleared(mpeg1); 2];
        let mut reader = BitReader::new(&main[..main_len]);
        let available_bits = main_len * 8;
        let mut bit = 0usize;
        for gr in 0..header.granules() {
            for ch in 0..channels {
                let g = side.granules[gr][ch];
                let start = bit;
                let end = start + usize::from(g.part2_3_length);
                bit = end;
                let mut note = |error: Mp3Error| {
                    if damage.is_none() {
                        *damage = Some(error);
                    }
                };
                let (granule, channel) = (gr as u8, ch as u8);
                if !usable {
                    xr[ch].fill(0.0);
                    continue;
                }
                if end > available_bits {
                    note(Mp3Error::MainDataOverrun {
                        granule,
                        channel,
                        end_bit: end as u32,
                        available_bits: available_bits as u32,
                    });
                    xr[ch].fill(0.0);
                    continue;
                }
                if g.window_switching && g.block_type == 0 {
                    note(Mp3Error::ForbiddenBlockType { granule, channel });
                    xr[ch].fill(0.0);
                    continue;
                }
                if g.big_values > 288 {
                    note(Mp3Error::BigValuesTooLarge {
                        granule,
                        channel,
                        big_values: g.big_values,
                    });
                }
                reader.set_position(start);
                let sf = &mut scalefactors[ch];
                if mpeg1 {
                    read_scalefactors_mpeg1(&mut reader, &g, side.scfsi[ch], gr, sf);
                } else {
                    read_scalefactors_lsf(
                        &mut reader,
                        &g,
                        ch == 1 && header.intensity_stereo(),
                        sf,
                    );
                }
                match read_spectrum(&mut reader, &g, rate, end, values) {
                    Ok(decoded) => requantize(&g, sf, rate, values, decoded, pow43, &mut xr[ch]),
                    Err(error) => {
                        note(match error {
                            SpectrumError::ForbiddenTable(table) => {
                                Mp3Error::ForbiddenHuffmanTable {
                                    granule,
                                    channel,
                                    table,
                                }
                            }
                            SpectrumError::Overrun => Mp3Error::HuffmanOverrun { granule, channel },
                        });
                        xr[ch].fill(0.0);
                    }
                }
            }
            if channels == 2 && usable {
                layer3::stereo(&header, &side.granules[gr][1], &scalefactors[1], rate, xr);
            }
            for ch in 0..channels {
                let g: GranuleInfo = side.granules[gr][ch];
                Hybrid::reorder(&g, rate, &mut xr[ch], scratch);
                hybrid.alias_reduce(&g, rate, &mut xr[ch]);
                hybrid.transform(&g, rate, &xr[ch], &mut overlap[ch], subbands);
                let base = gr * 576;
                for (t, block) in subbands.iter().enumerate() {
                    let at = base + t * 32;
                    synthesis[ch].run(synth_tables, block, |j, x| {
                        out[(at + j) * channels + ch] = x;
                    });
                }
            }
        }
        Ok(samples)
    }
}

/// Parses the header and cuts the slice to the frame's length.
fn frame_parts(frame: &[u8]) -> Result<(FrameHeader, &[u8]), Mp3Error> {
    let head: [u8; 4] = match frame.get(..4) {
        Some(&[a, b, c, d]) => [a, b, c, d],
        _ => {
            return Err(Mp3Error::FrameTruncated {
                needed: 4,
                got: frame.len(),
            });
        }
    };
    let header = FrameHeader::parse(head).ok_or(Mp3Error::NotAFrameHeader { bytes: head })?;
    let len = header.frame_bytes().unwrap_or(frame.len());
    if len > MAX_FRAME_BYTES {
        return Err(Mp3Error::FrameTooLarge {
            bytes: len,
            max: MAX_FRAME_BYTES,
        });
    }
    let frame = frame.get(..len).ok_or(Mp3Error::FrameTruncated {
        needed: len,
        got: frame.len(),
    })?;
    Ok((header, frame))
}

/// Byte range of the side information within a frame.
pub(crate) fn side_info_range(header: &FrameHeader) -> core::ops::Range<usize> {
    let start = if header.protected { 6 } else { 4 };
    start..start + header.side_info_bytes()
}

/// Appends `bytes` to the reservoir, keeping the most recent 511 bytes.
fn push_reservoir(reservoir: &mut [u8; RESERVOIR_BYTES], len: &mut usize, bytes: &[u8]) {
    if bytes.len() >= RESERVOIR_BYTES {
        reservoir.copy_from_slice(&bytes[bytes.len() - RESERVOIR_BYTES..]);
        *len = RESERVOIR_BYTES;
        return;
    }
    let keep = (RESERVOIR_BYTES - bytes.len()).min(*len);
    reservoir.copy_within(*len - keep..*len, 0);
    reservoir[keep..keep + bytes.len()].copy_from_slice(bytes);
    *len = keep + bytes.len();
}

/// CRC-16 with generator 0x8005 and initial value 0xFFFF (clause 2.4.3.1).
fn crc16(parts: &[&[u8]]) -> u16 {
    let mut crc = 0xFFFFu16;
    for &part in parts {
        for &byte in part {
            for bit in (0..8).rev() {
                let feedback = ((crc >> 15) ^ u16::from(byte >> bit)) & 1;
                crc <<= 1;
                if feedback != 0 {
                    crc ^= 0x8005;
                }
            }
        }
    }
    crc
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A valid MPEG-1 44.1 kHz stereo frame at 128 kbit/s whose side
    /// information is all zero: every granule is empty.
    pub(crate) fn silent_frame() -> Vec<u8> {
        let mut frame = vec![0u8; 417];
        frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x04]);
        frame
    }

    #[test]
    fn an_empty_frame_decodes_to_silence() {
        let mut decoder = FrameDecoder::new();
        let mut out = vec![1.0f32; 1152 * 2];
        assert_eq!(decoder.decode(&silent_frame(), &mut out), Ok(1152));
        assert!(out.iter().all(|&x| x == 0.0));
        assert_eq!(decoder.damage(), None);
    }

    #[test]
    fn frame_errors_are_precise() {
        let mut decoder = FrameDecoder::new();
        let mut out = vec![0.0f32; 1152 * 2];
        let frame = silent_frame();
        assert_eq!(
            decoder.decode(&frame[..100], &mut out),
            Err(Mp3Error::FrameTruncated {
                needed: 417,
                got: 100
            })
        );
        assert_eq!(
            decoder.decode(&frame, &mut out[..10]),
            Err(Mp3Error::OutputTooSmall {
                needed: 2304,
                got: 10
            })
        );
        assert_eq!(
            decoder.decode(&[0, 1, 2, 3, 4], &mut out),
            Err(Mp3Error::NotAFrameHeader {
                bytes: [0, 1, 2, 3]
            })
        );
    }

    #[test]
    fn missing_reservoir_bytes_give_silence_and_a_report() {
        let mut decoder = FrameDecoder::new();
        let mut frame = silent_frame();
        // main_data_begin = 100: nothing came before this frame.
        frame[4] = 100 >> 1;
        frame[5] = 0; // the low bit of 100 is 0
        let mut out = vec![1.0f32; 2304];
        assert_eq!(decoder.decode(&frame, &mut out), Ok(1152));
        assert!(out.iter().all(|&x| x == 0.0));
        assert_eq!(
            decoder.damage(),
            Some(Mp3Error::ReservoirUnderflow {
                needed: 100,
                available: 0
            })
        );
        // The frame's own main data now sits in the reservoir.
        assert_eq!(decoder.decode(&frame, &mut out), Ok(1152));
        assert_eq!(decoder.damage(), None);
    }

    #[test]
    fn reservoir_keeps_the_newest_bytes() {
        let mut reservoir = [0u8; RESERVOIR_BYTES];
        let mut len = 0;
        push_reservoir(&mut reservoir, &mut len, &[1; 300]);
        push_reservoir(&mut reservoir, &mut len, &[2; 300]);
        assert_eq!(len, 511);
        assert_eq!(reservoir[210], 1);
        assert_eq!(reservoir[211], 2);
        push_reservoir(&mut reservoir, &mut len, &[3; 600]);
        assert!(reservoir.iter().all(|&b| b == 3));
    }

    #[test]
    fn crc_matches_the_standard_generator() {
        // CRC-16/IBM-3740 style register (0x8005, init 0xFFFF, no reflection)
        // over "123456789" is 0xAEE7.
        assert_eq!(crc16(&[b"123456789"]), 0xAEE7);
    }
}
