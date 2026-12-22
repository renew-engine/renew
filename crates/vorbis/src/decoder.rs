//! Audio packet decode and synthesis (specification section 4.3).

use std::f64::consts::FRAC_PI_2;

use crate::bits::{BitReader, ilog};
use crate::error::VorbisError;
use crate::floor::FloorState;
use crate::header::{self, Comments, Setup, VorbisInfo};
use crate::mdct::{Imdct, ImdctScratch};
use crate::residue::ResidueScratch;

/// Decodes Vorbis audio packets, given the three header packets.
///
/// For callers that carry Vorbis in a container other than Ogg (or take
/// packets from their own Ogg reader). Each [`decode`](Self::decode)
/// returns the frames that packet finished; they are read per channel
/// with [`channel`](Self::channel) until the next call. All memory is
/// allocated when the decoder is built.
pub struct PacketDecoder {
    info: VorbisInfo,
    comments: Comments,
    setup: Setup,
    imdct: [Imdct; 2],
    imdct_scratch: ImdctScratch,
    /// Rising window slopes for halves of the short and the long block.
    slopes: [Vec<f32>; 2],
    floors: Vec<FloorState>,
    /// The channel's floor decoded as used in this packet.
    floor_used: Vec<bool>,
    /// The channel's residue is not decoded (after coupling propagation).
    no_residue: Vec<bool>,
    /// Channel spectra, `stride` values each.
    spectra: Vec<f32>,
    /// One block of time-domain samples.
    pcm: Vec<f32>,
    /// The right half of each channel's previous window, `stride` each.
    tail: Vec<f32>,
    /// The frames the last packet finished, `stride` per channel.
    output: Vec<f32>,
    frames: usize,
    stride: usize,
    /// The previous block was long; `None` before the first packet.
    previous: Option<bool>,
    residue_scratch: ResidueScratch,
}

impl PacketDecoder {
    /// A decoder for the stream the three header packets describe.
    ///
    /// # Errors
    ///
    /// A [`VorbisError`] naming what is wrong with a header.
    pub fn new(identification: &[u8], comment: &[u8], setup: &[u8]) -> Result<Self, VorbisError> {
        let info = header::identification(identification)?;
        let comments = header::comments(comment)?;
        let setup = header::setup(setup, &info)?;
        Ok(Self::from_parts(info, comments, setup))
    }

    pub(crate) fn from_parts(info: VorbisInfo, comments: Comments, setup: Setup) -> Self {
        let channels = usize::from(info.channels);
        let short = usize::from(info.blocksize_short);
        let long = usize::from(info.blocksize_long);
        let stride = long / 2;
        let slope = |half: usize| -> Vec<f32> {
            (0..half)
                .map(|i| {
                    let x = (i as f64 + 0.5) / half as f64 * FRAC_PI_2;
                    (FRAC_PI_2 * x.sin().powi(2)).sin() as f32
                })
                .collect()
        };
        let mut residue_scratch = ResidueScratch::new();
        for residue in &setup.residues {
            residue_scratch.reserve(residue, channels, stride);
        }
        Self {
            info,
            comments,
            imdct: [Imdct::new(short), Imdct::new(long)],
            imdct_scratch: ImdctScratch::new(long),
            slopes: [slope(short / 2), slope(long / 2)],
            floors: (0..channels).map(|_| FloorState::new()).collect(),
            floor_used: vec![false; channels],
            no_residue: vec![false; channels],
            spectra: vec![0.0; channels * stride],
            pcm: vec![0.0; long],
            tail: vec![0.0; channels * stride],
            output: vec![0.0; channels * stride],
            frames: 0,
            stride,
            previous: None,
            residue_scratch,
            setup,
        }
    }

    /// What the identification header says.
    #[must_use]
    pub fn info(&self) -> &VorbisInfo {
        &self.info
    }

    /// The comment header.
    #[must_use]
    pub fn comments(&self) -> &Comments {
        &self.comments
    }

    /// Forget the overlap with the previous packet: the next packet only
    /// primes the decoder, as at the start of a stream. Call after
    /// repositioning.
    pub fn reset(&mut self) {
        self.previous = None;
        self.frames = 0;
    }

    /// The frames the last [`decode`](Self::decode) finished.
    #[must_use]
    pub fn frames(&self) -> usize {
        self.frames
    }

    /// The samples of channel `index` the last [`decode`](Self::decode)
    /// finished; empty for a channel the stream does not have.
    #[must_use]
    pub fn channel(&self, index: usize) -> &[f32] {
        let start = index * self.stride;
        self.output.get(start..start + self.frames).unwrap_or(&[])
    }

    /// Mode, block size and window flags of an audio packet; `None` for a
    /// packet the decoder ignores (not audio, an unknown mode, or too
    /// short to say).
    fn packet_mode(&self, reader: &mut BitReader<'_>) -> Option<(usize, bool, bool, bool)> {
        if reader.read(1)? != 0 {
            return None;
        }
        let bits = ilog(self.setup.modes.len() as u32 - 1);
        let mode = reader.read(bits)? as usize;
        let long = self.setup.modes.get(mode)?.long;
        let (previous, next) = if long {
            (reader.flag()?, reader.flag()?)
        } else {
            (false, false)
        };
        Some((mode, long, previous, next))
    }

    /// The block size an audio packet would use, or `None` for a packet
    /// [`decode`](Self::decode) ignores.
    #[must_use]
    pub fn packet_blocksize(&self, packet: &[u8]) -> Option<u16> {
        let (_, long, _, _) = self.packet_mode(&mut BitReader::new(packet))?;
        Some(if long {
            self.info.blocksize_long
        } else {
            self.info.blocksize_short
        })
    }

    /// The frames a packet of block size `current` finishes after one of
    /// block size `previous`.
    pub(crate) fn frames_between(previous: u16, current: u16) -> u64 {
        u64::from(previous) / 4 + u64::from(current) / 4
    }

    /// Decode one audio packet and return the frames it finished: none
    /// for the first packet (which only primes the overlap) and none for
    /// a packet that is ignored. A damaged packet decodes as silence of
    /// the right length.
    pub fn decode(&mut self, packet: &[u8]) -> usize {
        self.frames = 0;
        let mut reader = BitReader::new(packet);
        let Some((mode, long, previous_flag, next_flag)) = self.packet_mode(&mut reader) else {
            return 0;
        };
        let channels = usize::from(self.info.channels);
        let n = if long {
            usize::from(self.info.blocksize_long)
        } else {
            usize::from(self.info.blocksize_short)
        };
        let half = n / 2;
        let stride = self.stride;
        let setup = &self.setup;
        let mapping = &setup.mappings[usize::from(setup.modes[mode].mapping)];

        // Floors, in channel order.
        for channel in 0..channels {
            let submap = usize::from(mapping.mux[channel]);
            let floor = usize::from(mapping.submaps[submap].0);
            let used =
                setup.floors[floor].decode(&mut reader, &setup.books, &mut self.floors[channel]);
            self.floor_used[channel] = used;
            self.no_residue[channel] = !used;
        }
        // Coupled channels are decoded if either one has energy.
        for &(magnitude, angle) in &mapping.coupling {
            let (m, a) = (usize::from(magnitude), usize::from(angle));
            if !self.no_residue[m] || !self.no_residue[a] {
                self.no_residue[m] = false;
                self.no_residue[a] = false;
            }
        }
        // Residues, in submap order.
        for (submap, &(_, residue)) in mapping.submaps.iter().enumerate() {
            setup.residues[usize::from(residue)].decode(
                &mut reader,
                &setup.books,
                &mut self.spectra,
                stride,
                &mapping.submap_channels[submap],
                &self.no_residue,
                half,
                &mut self.residue_scratch,
            );
        }
        // Inverse coupling, last step first.
        for &(magnitude, angle) in mapping.coupling.iter().rev() {
            let (m, a) = (usize::from(magnitude) * stride, usize::from(angle) * stride);
            for i in 0..half {
                let (mag, ang) = (self.spectra[m + i], self.spectra[a + i]);
                let (new_m, new_a) = if mag > 0.0 {
                    if ang > 0.0 {
                        (mag, mag - ang)
                    } else {
                        (mag + ang, mag)
                    }
                } else if ang > 0.0 {
                    (mag, mag + ang)
                } else {
                    (mag - ang, mag)
                };
                self.spectra[m + i] = new_m;
                self.spectra[a + i] = new_a;
            }
        }

        // Window shape (section 4.3.1).
        let short_half = usize::from(self.info.blocksize_short) / 2;
        let (left_start, left_end, left_slope) = if long && !previous_flag {
            (n / 4 - short_half / 2, n / 4 + short_half / 2, 0)
        } else {
            (0, half, usize::from(long))
        };
        let (right_start, right_end, right_slope) = if long && !next_flag {
            (n * 3 / 4 - short_half / 2, n * 3 / 4 + short_half / 2, 0)
        } else {
            (half, n, usize::from(long))
        };

        let previous = self.previous;
        let previous_n = previous.map(|was_long| {
            if was_long {
                usize::from(self.info.blocksize_long)
            } else {
                usize::from(self.info.blocksize_short)
            }
        });
        let count = previous_n.map_or(0, |p| p / 4 + n / 4);

        for channel in 0..channels {
            let base = channel * stride;
            let pcm = &mut self.pcm[..n];
            if self.floor_used[channel] {
                let spectrum = &mut self.spectra[base..base + half];
                let submap = usize::from(mapping.mux[channel]);
                let floor = usize::from(mapping.submaps[submap].0);
                setup.floors[floor].apply(&mut self.floors[channel], long, spectrum);
                self.imdct[usize::from(long)].inverse(spectrum, pcm, &mut self.imdct_scratch);
                pcm[..left_start].fill(0.0);
                let rise = &self.slopes[left_slope];
                for (value, &w) in pcm[left_start..left_end].iter_mut().zip(rise) {
                    *value *= w;
                }
                let fall = &self.slopes[right_slope];
                for (value, &w) in pcm[right_start..right_end]
                    .iter_mut()
                    .zip(fall.iter().rev())
                {
                    *value *= w;
                }
                pcm[right_end..].fill(0.0);
            } else {
                pcm.fill(0.0);
            }
            // Overlap-add: the previous window's 3/4 point meets this
            // window's 1/4 point; the frames from the previous centre to
            // this centre are finished.
            if let Some(previous_n) = previous_n {
                let tail = &self.tail[base..base + previous_n / 2];
                let out = &mut self.output[base..base + count];
                // Output frame i is previous sample previous_n/2 + i and
                // current sample n/4 - previous_n/4 + i.
                let shift = (n / 4) as isize - (previous_n / 4) as isize;
                for (i, value) in out.iter_mut().enumerate() {
                    let from_tail = tail.get(i).copied().unwrap_or(0.0);
                    let at = i as isize + shift;
                    let from_current = if at >= 0 {
                        pcm.get(at as usize).copied().unwrap_or(0.0)
                    } else {
                        0.0
                    };
                    let sum = from_tail + from_current;
                    *value = if sum.is_finite() { sum } else { 0.0 };
                }
            }
            self.tail[base..base + half].copy_from_slice(&pcm[half..n]);
        }
        self.previous = Some(long);
        self.frames = count;
        count
    }
}

impl core::fmt::Debug for PacketDecoder {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("PacketDecoder")
            .field("info", &self.info)
            .field("frames", &self.frames)
            .finish_non_exhaustive()
    }
}
