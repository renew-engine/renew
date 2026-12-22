//! Streaming decoding of a whole MP3 stream from any `Read + Seek`.

use std::io::{Read, Seek, SeekFrom};

use crate::Mp3Error;
use crate::frame::{FrameDecoder, MAX_FRAME_BYTES, side_info_range};
use crate::header::{ChannelMode, FrameHeader, MpegVersion, mpeg_layer};
use crate::tags::{InfoTag, apev2_len, id3v2_footer_len, id3v2_len, is_id3v1, parse_info_frame};

/// Bytes read from the source at a time.
const BUFFER_BYTES: usize = 64 * 1024;
/// Entries the frame index keeps before thinning to every other one.
const MAX_INDEX_ENTRIES: usize = 1 << 14;
/// Free-format candidates whose frame length could not be found before the
/// search for the first frame stops considering free format.
const MAX_FREE_FORMAT_PROBES: u32 = 64;
/// The standard's decoder delay: the filter banks delay the signal by 529 samples.
const DECODER_DELAY: u64 = 529;
/// Audio frames whose channel count is checked at open when the
/// information frame's count spares the full walk.
const FIRST_FRAMES_CHECKED: u64 = 16;

/// Stream properties, fixed when the reader opens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Mp3Info {
    /// Output channels (1 or 2), taken from the first audio frame. Later
    /// frames with another count are converted (mono duplicated, stereo averaged).
    pub channels: u16,
    /// Sampling frequency in Hz. Frames at another rate are skipped as junk.
    pub sample_rate: u32,
    /// MPEG version of the stream.
    pub version: MpegVersion,
    /// Channel mode of the first audio frame.
    pub channel_mode: ChannelMode,
    /// Bitrate in kbit/s: the average when an information frame gives
    /// frame and byte counts, otherwise that of the first audio frame
    /// (computed from the frame length for free format).
    pub bitrate_kbps: u32,
    /// Whether an information frame marks the stream as variable bitrate.
    pub vbr: bool,
    /// Whether the stream is free format.
    pub free_format: bool,
    /// PCM frames after gapless trimming.
    pub total_frames: Option<u64>,
    /// Encoder delay from a LAME tag, in samples (0 when absent).
    pub encoder_delay: u32,
    /// Encoder padding from a LAME tag, in samples (0 when absent).
    pub encoder_padding: u32,
}

/// What every frame of the stream shares. A frame that differs is junk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Signature {
    version: MpegVersion,
    sample_rate: u32,
    /// Unpadded frame length of a free-format stream.
    free_len: Option<usize>,
}

impl Signature {
    /// The length of a frame with this header, if it belongs to the stream.
    fn frame_len(&self, header: &FrameHeader) -> Option<usize> {
        if header.version != self.version || header.sample_rate != self.sample_rate {
            return None;
        }
        let len = match (self.free_len, header.frame_bytes()) {
            (None, Some(len)) => len,
            (Some(len), None) => len + usize::from(header.padding),
            _ => return None,
        };
        (len >= side_info_range(header).end && len <= MAX_FRAME_BYTES).then_some(len)
    }
}

#[derive(Clone, Copy, Debug)]
struct FrameLoc {
    offset: u64,
    len: usize,
    /// Bytes present: less than `len` only for a last frame cut short.
    available: usize,
    header: FrameHeader,
}

impl FrameLoc {
    fn end(&self) -> u64 {
        self.offset + self.len as u64
    }
}

/// The bytes of the frame at `loc`; a frame cut short by the end of the
/// audio is completed with zero bytes in `padded`.
fn fetch_frame<'a, R: Read + Seek>(
    input: &'a mut Input,
    src: &mut R,
    padded: &'a mut [u8],
    loc: &FrameLoc,
    audio_end: u64,
) -> Result<&'a [u8], Mp3Error> {
    let bytes = input.fetch(src, loc.offset, loc.len, audio_end)?;
    if bytes.len() >= loc.len {
        return Ok(bytes);
    }
    let Some(frame) = padded.get_mut(..loc.len) else {
        return Ok(bytes);
    };
    frame.fill(0);
    frame[..bytes.len()].copy_from_slice(bytes);
    Ok(frame)
}

/// A window of the source held in memory.
struct Input {
    buf: Box<[u8]>,
    start: u64,
    len: usize,
}

impl Input {
    /// Up to `want` bytes at `offset`, never past `limit`; fewer at the end.
    fn fetch<R: Read + Seek>(
        &mut self,
        src: &mut R,
        offset: u64,
        want: usize,
        limit: u64,
    ) -> Result<&[u8], Mp3Error> {
        let end = offset
            .saturating_add(want.min(self.buf.len()) as u64)
            .min(limit);
        if offset >= end {
            return Ok(&[]);
        }
        let held_end = self.start + self.len as u64;
        if offset < self.start || end > held_end {
            src.seek(SeekFrom::Start(offset))?;
            let max = (limit - offset).min(self.buf.len() as u64) as usize;
            let mut filled = 0;
            while filled < max {
                match src.read(&mut self.buf[filled..max]) {
                    Ok(0) => break,
                    Ok(n) => filled += n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(e) => {
                        self.len = 0;
                        return Err(e.into());
                    }
                }
            }
            self.start = offset;
            self.len = filled;
        }
        let a = (offset - self.start) as usize;
        let b = ((end - self.start) as usize).min(self.len).max(a);
        Ok(&self.buf[a..b])
    }
}

/// Byte offsets of every `stride`-th audio frame, built as frames are
/// walked; thinned to every other entry when full, so memory stays bounded.
struct FrameIndex {
    offsets: Vec<u64>,
    stride: u64,
    /// Frames walked so far.
    known: u64,
    /// Where the search for frame `known` starts.
    frontier: u64,
}

impl FrameIndex {
    fn note(&mut self, frame: u64, loc: &FrameLoc) {
        if frame != self.known {
            return;
        }
        if frame.is_multiple_of(self.stride) {
            self.offsets.push(loc.offset);
            if self.offsets.len() >= MAX_INDEX_ENTRIES {
                let mut i = 0;
                self.offsets.retain(|_| {
                    i += 1;
                    i % 2 == 1
                });
                self.stride *= 2;
            }
        }
        self.known += 1;
        self.frontier = loc.end();
    }
}

/// The smallest and largest frame a stream like `header` can have, in
/// bytes: its version and rate at the lowest and highest bitrate, or the
/// free-format length (with and without padding).
fn frame_size_range(header: &FrameHeader, free_len: Option<usize>) -> (u64, u64) {
    if let Some(len) = free_len {
        return (len as u64, len as u64 + 1);
    }
    let mpeg1 = header.version == MpegVersion::Mpeg1;
    let size = |kbps: u32, padding: bool| {
        let mut h = *header;
        h.bitrate_kbps = kbps;
        h.padding = padding;
        h.frame_bytes().unwrap_or(0) as u64
    };
    if mpeg1 {
        (size(32, false), size(320, true))
    } else {
        (size(8, false), size(160, true))
    }
}

/// Decodes an MP3 stream frame by frame into caller-supplied buffers.
///
/// Opening reads the tags at both ends, finds the first frame and, unless
/// an information frame states the frame count, walks every frame header
/// once to count them. After that, reading allocates nothing.
pub struct Mp3Reader<R> {
    src: R,
    info: Mp3Info,
    input: Input,
    audio_start: u64,
    audio_end: u64,
    signature: Signature,
    decoder: FrameDecoder,
    /// One decoded frame in the frame's own channel count.
    frame_pcm: Box<[f32]>,
    /// The same frame converted to the stream's channel count.
    pcm: Box<[f32]>,
    pcm_read: usize,
    pcm_end: usize,
    /// A last frame cut short, completed with zero bytes.
    padded: Box<[u8]>,
    samples_per_frame: u64,
    /// Where the search for the next frame to decode starts.
    cursor: u64,
    /// Index of the next audio frame to decode.
    frame_no: u64,
    /// Raw sample positions (counted from the first audio frame) of the
    /// first sample to output and one past the last.
    start_raw: u64,
    end_raw: u64,
    /// Raw samples before this position are decoded but not output (seeking).
    discard_until: u64,
    position: u64,
    /// Frames walked back over to refill the bit reservoir before a seek target.
    prime_frames: u64,
    index: FrameIndex,
    damaged: u64,
}

impl<R: Read + Seek> Mp3Reader<R> {
    /// Opens a stream: skips ID3v2 tags at the start and ID3v1, APEv2 and
    /// ID3v2 tags at the end, finds the first Layer III frame, and reads a
    /// Xing/Info/LAME or VBRI information frame if the stream has one.
    ///
    /// # Errors
    ///
    /// [`Mp3Error::NoAudioFrames`] or [`Mp3Error::UnsupportedLayer`] when no
    /// Layer III frame is found, [`Mp3Error::Io`] when the source fails.
    pub fn new(mut src: R) -> Result<Self, Mp3Error> {
        let file_end = src.seek(SeekFrom::End(0))?;
        let mut input = Input {
            buf: vec![0; BUFFER_BYTES].into_boxed_slice(),
            start: 0,
            len: 0,
        };

        // Tags at the end, in any order.
        let mut audio_end = file_end;
        for _ in 0..8 {
            let tail_len = audio_end.min(128) as usize;
            let tail = input.fetch(&mut src, audio_end - tail_len as u64, tail_len, audio_end)?;
            let n = tail.len();
            if is_id3v1(tail) {
                audio_end -= 128;
            } else if let Some(len) = tail
                .get(n.saturating_sub(32)..)
                .and_then(apev2_len)
                .filter(|&l| l <= audio_end)
            {
                audio_end -= len;
            } else if let Some(len) = tail
                .get(n.saturating_sub(10)..)
                .and_then(id3v2_footer_len)
                .filter(|&l| l <= audio_end)
            {
                audio_end -= len;
            } else {
                break;
            }
        }

        let mut reader = Self {
            src,
            info: Mp3Info {
                channels: 2,
                sample_rate: 44_100,
                version: MpegVersion::Mpeg1,
                channel_mode: ChannelMode::Stereo,
                bitrate_kbps: 0,
                vbr: false,
                free_format: false,
                total_frames: None,
                encoder_delay: 0,
                encoder_padding: 0,
            },
            input,
            audio_start: 0,
            audio_end,
            signature: Signature {
                version: MpegVersion::Mpeg1,
                sample_rate: 44_100,
                free_len: None,
            },
            decoder: FrameDecoder::new(),
            frame_pcm: vec![0.0; 1152 * 2].into_boxed_slice(),
            pcm: Box::default(),
            padded: vec![0; MAX_FRAME_BYTES].into_boxed_slice(),
            pcm_read: 0,
            pcm_end: 0,
            samples_per_frame: 1152,
            cursor: 0,
            frame_no: 0,
            start_raw: 0,
            end_raw: 0,
            discard_until: 0,
            position: 0,
            prime_frames: 0,
            index: FrameIndex {
                offsets: Vec::new(),
                stride: 1,
                known: 0,
                frontier: 0,
            },
            damaged: 0,
        };
        reader.open()?;
        Ok(reader)
    }

    fn open(&mut self) -> Result<(), Mp3Error> {
        let (first, signature) = self.find_first_frame()?;
        self.signature = signature;
        let tag = {
            let bytes =
                self.input
                    .fetch(&mut self.src, first.offset, first.available, self.audio_end)?;
            parse_info_frame(&first.header, bytes)
        };
        let audio_start = if tag.is_some() {
            first.end()
        } else {
            first.offset
        };
        let audio_header = match tag {
            Some(_) => self
                .next_frame(audio_start)?
                .map_or(first.header, |loc| loc.header),
            None => first.header,
        };
        self.audio_start = audio_start;
        self.cursor = audio_start;
        self.index.frontier = audio_start;

        let spf = audio_header.samples_per_frame() as u64;
        self.samples_per_frame = spf;
        let (delay, padding) = tag
            .and_then(|t| t.gapless)
            .map_or((0, 0), |(d, p)| (u64::from(d), u64::from(p)));
        let gapless = tag.is_some_and(|t| t.gapless.is_some());
        // The information frame's count is a hint. It is believed only
        // when its byte count matches the bytes actually there (within two
        // frames); a count of zero, a placeholder, or a tag left over from
        // before the file was cut or joined is replaced by counting the
        // frames, as reference decoders play the data that is present.
        // A count is also checked against the bytes: that many frames of
        // this stream's smallest and largest legal size must be able to
        // fill them.
        let stated = tag.and_then(|t| t.frames).filter(|&n| n > 0);
        let span = self.audio_end.saturating_sub(first.offset);
        let slack = 2 * (first.end() - first.offset);
        let (smallest_frame, largest_frame) = frame_size_range(&audio_header, signature.free_len);
        let believed = stated.filter(|&n| {
            let n = u64::from(n);
            n.saturating_mul(smallest_frame) <= span + slack
                && n.saturating_mul(largest_frame) + slack >= span
                && tag
                    .and_then(|t| t.bytes)
                    .is_some_and(|bytes| u64::from(bytes).abs_diff(span) <= slack)
        });
        let (frames, stereo_seen) = match believed {
            Some(n) => (u64::from(n), self.stereo_in_first_frames()?),
            None => self.count_frames()?,
        };
        // The end padding belongs to the last frame the tag counted; it is
        // trimmed only when the stream really ends there.
        let ends_as_stated = believed.is_some() || stated.map(u64::from) == Some(frames);
        // A stereo frame anywhere makes the stream stereo, so no frame
        // loses its image; mono frames are then duplicated.
        let channels = if stereo_seen {
            2
        } else {
            audio_header.channels()
        };
        self.pcm = vec![0.0; 1152 * usize::from(channels)].into_boxed_slice();
        let raw_total = frames * spf;
        self.start_raw = if gapless {
            (delay + DECODER_DELAY).min(raw_total)
        } else {
            0
        };
        let end_trim = if gapless && ends_as_stated {
            padding.saturating_sub(DECODER_DELAY)
        } else {
            0
        };
        self.end_raw = raw_total.saturating_sub(end_trim).max(self.start_raw);

        let per_kbps: u64 = if audio_header.version == MpegVersion::Mpeg1 {
            144_000
        } else {
            72_000
        };
        let rate = u64::from(audio_header.sample_rate);
        let bitrate_kbps = match tag {
            Some(InfoTag {
                frames: Some(f),
                bytes: Some(b),
                ..
            }) if f > 0 => u64::from(b) * 8 * rate / (u64::from(f) * spf * 1000),
            _ => match signature.free_len {
                Some(len) => len as u64 * rate / per_kbps,
                None => u64::from(audio_header.bitrate_kbps),
            },
        };

        // Frames to walk back over so the reservoir of a seek target is full:
        // the reservoir reaches back 511 bytes (MPEG-1) or 255 bytes, and a
        // frame of the lowest bitrate carries the fewest main-data bytes.
        let reservoir: u64 = if audio_header.version == MpegVersion::Mpeg1 {
            511
        } else {
            255
        };
        let smallest = signature.free_len.unwrap_or_else(|| {
            let mut h = audio_header;
            h.bitrate_kbps = if h.version == MpegVersion::Mpeg1 {
                32
            } else {
                8
            };
            h.padding = false;
            h.frame_bytes().unwrap_or(0)
        });
        let main_bytes = smallest.saturating_sub(6 + 32).max(1) as u64;
        self.prime_frames = reservoir.div_ceil(main_bytes).min(512);

        self.info = Mp3Info {
            channels,
            sample_rate: audio_header.sample_rate,
            version: audio_header.version,
            channel_mode: audio_header.channel_mode,
            bitrate_kbps: u32::try_from(bitrate_kbps).unwrap_or(u32::MAX),
            vbr: tag.is_some_and(|t| t.vbr),
            free_format: signature.free_len.is_some(),
            total_frames: Some(self.end_raw - self.start_raw),
            encoder_delay: delay as u32,
            encoder_padding: padding as u32,
        };
        Ok(())
    }

    /// Stream properties.
    #[must_use]
    pub fn info(&self) -> &Mp3Info {
        &self.info
    }

    /// PCM frames in the stream after gapless trimming: from the
    /// information frame when there is one, otherwise from counting frames.
    #[must_use]
    pub fn total_frames(&self) -> Option<u64> {
        self.info.total_frames
    }

    /// The PCM frame the next [`read`](Self::read) returns first.
    #[must_use]
    pub fn position(&self) -> u64 {
        self.position
    }

    /// Frames decoded so far that were damaged (concealed as silence in part
    /// or whole).
    #[must_use]
    pub fn damaged_frames(&self) -> u64 {
        self.damaged
    }

    /// Whether frames that carry a CRC are checked; a frame that fails is
    /// decoded as silence. Off by default.
    pub fn set_check_crc(&mut self, check: bool) {
        self.decoder.set_check_crc(check);
    }

    /// Gives back the source.
    pub fn into_inner(self) -> R {
        self.src
    }

    /// Decodes into `out` as interleaved `f32` samples (full scale ±1, not clamped) and returns
    /// the number of whole PCM frames written; 0 means the end of the stream.
    ///
    /// # Errors
    ///
    /// [`Mp3Error::OutputTooSmall`] when `out` cannot hold one PCM frame,
    /// [`Mp3Error::Io`] when the source fails. Damaged audio is concealed,
    /// not reported as an error.
    pub fn read(&mut self, out: &mut [f32]) -> Result<usize, Mp3Error> {
        let channels = usize::from(self.info.channels);
        if out.len() < channels {
            return Err(Mp3Error::OutputTooSmall {
                needed: channels,
                got: out.len(),
            });
        }
        let capacity = out.len() / channels;
        let mut done = 0;
        while done < capacity {
            if self.pcm_read < self.pcm_end {
                let n = (capacity - done).min(self.pcm_end - self.pcm_read);
                out[done * channels..(done + n) * channels].copy_from_slice(
                    &self.pcm[self.pcm_read * channels..(self.pcm_read + n) * channels],
                );
                self.pcm_read += n;
                done += n;
                self.position += n as u64;
            } else if !self.decode_next()? {
                break;
            }
        }
        Ok(done)
    }

    /// Moves to PCM frame `frame` (after gapless trimming). The samples read
    /// next equal those a linear decode produces at that position: the bit
    /// reservoir is refilled from the frames before the target and the
    /// filter banks are run over the granules just before it.
    ///
    /// # Errors
    ///
    /// [`Mp3Error::Io`] when the
    /// source fails.
    pub fn seek(&mut self, frame: u64) -> Result<(), Mp3Error> {
        let total = self.end_raw - self.start_raw;
        // Past the end is the end, as for the engine's other decoders.
        let frame = frame.min(total);
        let raw = frame + self.start_raw;
        let spf = self.samples_per_frame;
        let target = raw / spf;
        // The overlap and synthesis state depend on the last two granules.
        let warm = if spf == 1152 { 1 } else { 2 };
        let first = target.saturating_sub(warm);
        let prime_start = first.saturating_sub(self.prime_frames);
        self.decoder.reset();
        self.pcm_read = 0;
        self.pcm_end = 0;
        self.discard_until = raw;
        self.position = frame;
        let mut offset = self.locate(prime_start)?;
        let mut no = prime_start;
        while no < first {
            let Some(loc) = self.next_frame(offset)? else {
                break;
            };
            self.index.note(no, &loc);
            let bytes = fetch_frame(
                &mut self.input,
                &mut self.src,
                &mut self.padded,
                &loc,
                self.audio_end,
            )?;
            // A frame that cannot be primed only leaves the reservoir shorter.
            let _ = self.decoder.prime(bytes);
            offset = loc.end();
            no += 1;
        }
        self.cursor = offset;
        self.frame_no = no;
        Ok(())
    }

    /// Where the search for audio frame `k` starts, walking from the
    /// nearest indexed frame and extending the index.
    fn locate(&mut self, k: u64) -> Result<u64, Mp3Error> {
        let (mut frame, mut offset) = if k < self.index.known {
            let i = (k / self.index.stride) as usize;
            match self.index.offsets.get(i) {
                Some(&offset) => (i as u64 * self.index.stride, offset),
                None => (0, self.audio_start),
            }
        } else {
            (self.index.known, self.index.frontier)
        };
        while frame < k {
            let Some(loc) = self.next_frame(offset)? else {
                break;
            };
            self.index.note(frame, &loc);
            offset = loc.end();
            frame += 1;
        }
        Ok(offset)
    }

    /// Decodes the next frame into the PCM buffer. Returns `false` at the end.
    fn decode_next(&mut self) -> Result<bool, Mp3Error> {
        let spf = self.samples_per_frame;
        let r0 = self.frame_no * spf;
        if r0 >= self.end_raw {
            return Ok(false);
        }
        let Some(loc) = self.next_frame(self.cursor)? else {
            return Ok(false);
        };
        self.index.note(self.frame_no, &loc);
        self.cursor = loc.end();
        self.frame_no += 1;

        let frame_channels = usize::from(loc.header.channels());
        let n = spf as usize;
        let bytes = fetch_frame(
            &mut self.input,
            &mut self.src,
            &mut self.padded,
            &loc,
            self.audio_end,
        )?;
        let decoded = self.decoder.decode(bytes, &mut self.frame_pcm);
        if decoded.is_err() {
            self.frame_pcm[..n * frame_channels].fill(0.0);
        }
        if decoded.is_err() || self.decoder.damage().is_some() {
            self.damaged += 1;
        }
        let channels = usize::from(self.info.channels);
        let pcm = &mut self.pcm[..n * channels];
        let src = &self.frame_pcm[..n * frame_channels];
        match (frame_channels, channels) {
            (a, b) if a == b => pcm.copy_from_slice(src),
            (1, _) => {
                for (pair, &x) in pcm.as_chunks_mut::<2>().0.iter_mut().zip(src) {
                    pair[0] = x;
                    pair[1] = x;
                }
            }
            _ => {
                for (y, pair) in pcm.iter_mut().zip(src.as_chunks::<2>().0) {
                    *y = f32::midpoint(pair[0], pair[1]);
                }
            }
        }
        let from = self.start_raw.max(self.discard_until);
        let first = from.saturating_sub(r0).min(spf) as usize;
        let last = self.end_raw.saturating_sub(r0).min(spf) as usize;
        self.pcm_read = first;
        self.pcm_end = last.max(first);
        Ok(true)
    }

    /// The frame at `p`, if a frame of this stream starts exactly there and
    /// fits before the end of the audio.
    fn frame_at(&mut self, p: u64, signature: Signature) -> Result<Option<FrameLoc>, Mp3Error> {
        let loc = self.frame_or_cut_at(p, signature)?;
        Ok(loc.filter(|loc| loc.available == loc.len))
    }

    /// Like [`frame_at`](Self::frame_at), but also accepts a last frame cut
    /// short by the end of the audio, as long as its side information is whole.
    fn frame_or_cut_at(
        &mut self,
        p: u64,
        signature: Signature,
    ) -> Result<Option<FrameLoc>, Mp3Error> {
        let head = self.input.fetch(&mut self.src, p, 4, self.audio_end)?;
        let Some(&[a, b, c, d]) = head.get(..4) else {
            return Ok(None);
        };
        let Some(header) = FrameHeader::parse([a, b, c, d]) else {
            return Ok(None);
        };
        let Some(len) = signature.frame_len(&header) else {
            return Ok(None);
        };
        let available = (self.audio_end - p).min(len as u64) as usize;
        if available < side_info_range(&header).end {
            return Ok(None);
        }
        Ok(Some(FrameLoc {
            offset: p,
            len,
            available,
            header,
        }))
    }

    /// Length of an ID3v2 tag starting at `p`.
    fn tag_at(&mut self, p: u64) -> Result<Option<u64>, Mp3Error> {
        let bytes = self.input.fetch(&mut self.src, p, 10, self.audio_end)?;
        Ok(id3v2_len(bytes))
    }

    /// Whether what follows `loc` confirms it: the end of the audio, another
    /// frame of the stream, or a tag.
    fn confirmed(&mut self, loc: &FrameLoc, signature: Signature) -> Result<bool, Mp3Error> {
        let next = loc.end();
        if next + 4 > self.audio_end {
            return Ok(true);
        }
        Ok(self.frame_at(next, signature)?.is_some() || self.tag_at(next)?.is_some())
    }

    /// The next frame of the stream at or after `p`: the frame at `p` if
    /// there is one, otherwise the first confirmed frame after junk.
    fn next_frame(&mut self, p: u64) -> Result<Option<FrameLoc>, Mp3Error> {
        if let Some(loc) = self.frame_or_cut_at(p, self.signature)? {
            return Ok(Some(loc));
        }
        let signature = self.signature;
        self.scan(p, |reader, at| {
            let Some(loc) = reader.frame_at(at, signature)? else {
                return Ok(None);
            };
            Ok(reader
                .confirmed(&loc, signature)?
                .then_some((loc, signature)))
        })
        .map(|found| found.map(|(loc, _)| loc))
    }

    /// Searches from `p` for a position `accept` takes, skipping ID3v2 tags.
    fn scan(
        &mut self,
        mut p: u64,
        mut accept: impl FnMut(&mut Self, u64) -> Result<Option<(FrameLoc, Signature)>, Mp3Error>,
    ) -> Result<Option<(FrameLoc, Signature)>, Mp3Error> {
        loop {
            if p + 4 > self.audio_end {
                return Ok(None);
            }
            let chunk = self
                .input
                .fetch(&mut self.src, p, BUFFER_BYTES / 2, self.audio_end)?;
            if chunk.is_empty() {
                return Ok(None);
            }
            match chunk.iter().position(|&b| b == 0xFF || b == b'I') {
                None => {
                    p += chunk.len() as u64;
                    continue;
                }
                Some(k) => p += k as u64,
            }
            if let Some(len) = self.tag_at(p)? {
                p += len;
                continue;
            }
            if let Some(found) = accept(self, p)? {
                return Ok(Some(found));
            }
            p += 1;
        }
    }

    /// Finds the first Layer III frame after the leading tags and works out
    /// the stream signature (and the frame length of a free-format stream).
    fn find_first_frame(&mut self) -> Result<(FrameLoc, Signature), Mp3Error> {
        let mut other_layer = None;
        // Each free-format candidate costs a search for the next sync; junk
        // made of such headers must not multiply the cost of opening.
        let mut free_probes_left = MAX_FREE_FORMAT_PROBES;
        let found = self.scan(0, |reader, at| {
            let head = reader
                .input
                .fetch(&mut reader.src, at, 4, reader.audio_end)?;
            let Some(&[a, b, c, d]) = head.get(..4) else {
                return Ok(None);
            };
            let bytes = [a, b, c, d];
            let Some(header) = FrameHeader::parse(bytes) else {
                if let Some(layer) = mpeg_layer(bytes) {
                    other_layer.get_or_insert(layer);
                }
                return Ok(None);
            };
            let free_len = if header.is_free_format() {
                if free_probes_left == 0 {
                    return Ok(None);
                }
                let Some(len) = reader.free_format_len(at, &header)? else {
                    free_probes_left -= 1;
                    return Ok(None);
                };
                Some(len)
            } else {
                None
            };
            let signature = Signature {
                version: header.version,
                sample_rate: header.sample_rate,
                free_len,
            };
            let Some(loc) = reader.frame_at(at, signature)? else {
                return Ok(None);
            };
            Ok(reader
                .confirmed(&loc, signature)?
                .then_some((loc, signature)))
        })?;
        match (found, other_layer) {
            (Some(found), _) => Ok(found),
            (None, Some(layer)) => Err(Mp3Error::UnsupportedLayer { layer }),
            (None, None) => Err(Mp3Error::NoAudioFrames {
                searched: self.audio_end,
            }),
        }
    }

    /// The unpadded frame length of a free-format stream whose first frame
    /// is at `p`: the distance to the next free-format header of the same
    /// version and rate, minus this frame's padding.
    fn free_format_len(&mut self, p: u64, header: &FrameHeader) -> Result<Option<usize>, Mp3Error> {
        let min = side_info_range(header).end;
        let bytes = self
            .input
            .fetch(&mut self.src, p, MAX_FRAME_BYTES + 4, self.audio_end)?;
        for (distance, &head) in bytes.array_windows::<4>().enumerate().skip(min) {
            if let Some(next) = FrameHeader::parse(head)
                && next.is_free_format()
                && next.version == header.version
                && next.sample_rate == header.sample_rate
            {
                return Ok(Some(distance - usize::from(header.padding)));
            }
        }
        // A single free-format frame running to the end of the audio.
        let rest = (self.audio_end - p) as usize;
        Ok((rest <= MAX_FRAME_BYTES && rest >= min).then(|| rest - usize::from(header.padding)))
    }

    /// Walks every frame header from the start, filling the index, and
    /// returns the number of audio frames.
    /// Walks every remaining frame header: the number of audio frames,
    /// and whether any of them is stereo.
    fn count_frames(&mut self) -> Result<(u64, bool), Mp3Error> {
        let mut offset = self.index.frontier;
        let mut frame = self.index.known;
        let mut stereo = false;
        while let Some(loc) = self.next_frame(offset)? {
            self.index.note(frame, &loc);
            stereo |= loc.header.channels() == 2;
            offset = loc.end();
            frame += 1;
        }
        Ok((frame, stereo))
    }

    /// Whether any of the first audio frames is stereo, for a stream whose
    /// length the information frame gives (so its headers are not all
    /// walked at open).
    fn stereo_in_first_frames(&mut self) -> Result<bool, Mp3Error> {
        let mut offset = self.index.frontier;
        let first = self.index.known;
        let mut stereo = false;
        for frame in first..first + FIRST_FRAMES_CHECKED {
            let Some(loc) = self.next_frame(offset)? else {
                break;
            };
            self.index.note(frame, &loc);
            stereo |= loc.header.channels() == 2;
            offset = loc.end();
        }
        Ok(stereo)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn frames() -> Vec<u8> {
        let mut frame = vec![0; 417];
        frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0]);
        frame.repeat(4)
    }

    #[test]
    fn a_missing_seek_index_entry_falls_back_to_walking_the_stream() {
        let mut reader = Mp3Reader::new(Cursor::new(frames())).unwrap();
        assert_eq!(reader.locate(2), Ok(834));
        reader.index.offsets.clear();
        assert_eq!(reader.locate(2), Ok(834));
    }

    #[test]
    fn a_cut_frame_never_writes_past_the_padding_buffer() {
        let mut reader = Mp3Reader::new(Cursor::new(frames())).unwrap();
        let loc = reader.next_frame(0).unwrap().unwrap();
        let mut padding = [9; 16];
        let got = fetch_frame(&mut reader.input, &mut reader.src, &mut padding, &loc, 36).unwrap();
        assert_eq!(got, &frames()[..36]);
        assert_eq!(padding, [9; 16]);
    }

    #[test]
    fn a_source_cut_after_the_header_was_buffered_does_not_repeat_old_pcm() {
        let mut reader = Mp3Reader::new(Cursor::new(frames())).unwrap();
        // Keep only the first header cached and truncate the source
        // before the decoder fetches the rest of that frame.
        reader.input.start = 0;
        reader.input.len = 4;
        reader.input.buf[..4].copy_from_slice(&frames()[..4]);
        reader.src.get_mut().clear();
        reader.frame_pcm.fill(0.75);
        let mut output = [1.; 2304];
        assert_eq!(reader.read(&mut output), Ok(1152));
        assert_eq!(output, [0.; 2304]);
        assert_eq!(reader.damaged_frames(), 1);
        assert_eq!(reader.read(&mut output), Ok(0));
    }
}
