//! Ogg Vorbis files: header discovery, exact length from granule
//! positions, streaming decode with start and end trimming, and
//! sample-exact seeking by bisection over pages.

use std::io::{Read, Seek};

use crate::decoder::PacketDecoder;
use crate::error::{Header, VorbisError};
use crate::header::{self, Comments, VorbisInfo};
use crate::ogg::{NO_GRANULE, PacketReader, PageReader};

/// How far from the start a stream's first Vorbis page may be.
const MAX_LEADING_BYTES: u64 = 64 * 1024;

/// Bisection stops when the interval is this small and scans it.
const BISECT_LINEAR_BYTES: u64 = 32 * 1024;

/// Chunk walked backwards from the end to find the last granule.
const TAIL_CHUNK_BYTES: u64 = 64 * 1024;

/// How far back from the end of the source the last page of the stream
/// is looked for. A stream whose last page lies further back (behind
/// that much junk, or other streams' pages) reports no length.
pub const MAX_TAIL_SCAN_BYTES: u64 = 64 << 20;

/// The most bytes checksummed while looking for the last page: junk made
/// of fake pages of this stream fails its checksums, and gives up the
/// search here rather than costing time in proportion to its claims.
const MAX_TAIL_CHECKSUM_BYTES: u64 = 64 << 20;

/// Packets examined when locating the positions after a page.
const MAX_SCAN_PACKETS: usize = 1024;

/// The longest stretch of lost pages filled with silence, in seconds;
/// a longer claimed gap is not believed.
const MAX_GAP_SECONDS: i64 = 60;

/// Lost pages may stand for at most this many times the audio the
/// stream's own pages have been seen to carry.
const GAP_PAGE_ALLOWANCE: i64 = 2;

/// A granule as a signed position; `None` for "no granule" and for
/// values no encoder writes (beyond `i64::MAX`).
fn granule_position(granule: u64) -> Option<i64> {
    if granule == NO_GRANULE {
        None
    } else {
        i64::try_from(granule).ok()
    }
}

/// Reads an Ogg Vorbis stream from any seekable byte source and decodes
/// it to interleaved `f32` samples.
///
/// The first logical stream that starts with a Vorbis identification
/// header is decoded; other multiplexed streams are skipped. Samples a
/// stream marks for discarding through its granule positions (at the
/// start or the end) are never returned, so
/// [`total_frames`](Self::total_frames) is the exact length and a file
/// encoded from a clip decodes to exactly that clip.
pub struct VorbisReader<R> {
    packets: PacketReader<R>,
    decoder: PacketDecoder,
    serial: u32,
    /// The offset of the first page after the headers.
    data_start: u64,
    /// The sequence number that first page should carry.
    first_sequence: u32,
    /// The most frames one page of the stream has been seen to carry.
    max_page_frames: i64,
    /// Frames decoded since the last page that completed a packet.
    page_frames: i64,
    /// The length of the source.
    source_end: u64,
    /// The granule position of the first sample the first two audio
    /// packets produce; negative when samples are to be trimmed.
    start_granule: i64,
    /// The granule of the first sample returned: `max(start_granule, 0)`.
    base: i64,
    /// The granule just past the last sample, from the last page.
    end_granule: Option<i64>,
    /// The granule of the next frame the decoder will produce.
    next_granule: i64,
    /// The granule of the decoder's first output frame.
    out_granule: i64,
    /// Output frames already consumed.
    cursor: usize,
    /// Frames before this granule are decoded but not returned.
    skip_until: i64,
    /// Silence standing in for lost pages: granules `silence.0` up to
    /// (not including) `silence.1`.
    silence: (i64, i64),
    /// Breaks in the page sequence already handled.
    seen_gaps: u64,
    finished: bool,
}

impl<R: Read + Seek> VorbisReader<R> {
    /// Open a stream: find the Vorbis logical stream, read its headers,
    /// and find its exact length.
    ///
    /// # Errors
    ///
    /// [`VorbisError::NotOgg`] when the source does not start with Ogg
    /// pages, [`VorbisError::NoVorbisStream`] when none of its streams is
    /// Vorbis, a header error, or [`VorbisError::Io`].
    pub fn new(mut source: R) -> Result<Self, VorbisError> {
        let origin = source.stream_position()?;
        let mut pages = PageReader::at(source, origin);
        let (serial, bos_offset) = find_vorbis_stream(&mut pages, origin)?;
        pages.seek_to(bos_offset)?;
        let mut packets = PacketReader::from_pages(pages, Some(serial));

        let mut header_packet = |header: Header| -> Result<Vec<u8>, VorbisError> {
            let before = packets.oversized();
            match packets.next()? {
                Some(_) if packets.oversized() == before => Ok(packets.data().to_vec()),
                Some(_) => Err(VorbisError::PacketTooLarge),
                None if packets.oversized() != before => Err(VorbisError::PacketTooLarge),
                None => Err(VorbisError::MissingHeader { header }),
            }
        };
        let identification = header_packet(Header::Identification)?;
        let comment = header_packet(Header::Comment)?;
        let before = packets.oversized();
        let Some(meta) = packets.next()? else {
            return Err(if packets.oversized() == before {
                VorbisError::MissingHeader {
                    header: Header::Setup,
                }
            } else {
                VorbisError::PacketTooLarge
            });
        };
        if packets.oversized() != before {
            return Err(VorbisError::PacketTooLarge);
        }
        let info = header::identification(&identification)?;
        let comments = header::comments(&comment)?;
        let setup = header::setup(packets.data(), &info)?;
        let data_start = meta.page_end;
        let first_sequence = meta.sequence.wrapping_add(1);
        let decoder = PacketDecoder::from_parts(info, comments, setup);

        let source_end = packets.pages_mut().source_len()?;
        let mut reader = Self {
            packets,
            decoder,
            serial,
            data_start,
            first_sequence,
            max_page_frames: 0,
            page_frames: 0,
            source_end,
            start_granule: 0,
            base: 0,
            end_granule: None,
            next_granule: 0,
            out_granule: 0,
            cursor: 0,
            skip_until: 0,
            silence: (0, 0),
            seen_gaps: 0,
            finished: false,
        };
        reader.start_granule = reader.find_start_granule()?;
        reader.base = reader.start_granule.max(0);
        reader.end_granule = reader.find_end_granule()?;
        reader.restart(reader.base)?;
        Ok(reader)
    }

    /// What the identification header says.
    #[must_use]
    pub fn info(&self) -> &VorbisInfo {
        self.decoder.info()
    }

    /// The comment header.
    #[must_use]
    pub fn comments(&self) -> &Comments {
        self.decoder.comments()
    }

    /// The logical stream's serial number.
    #[must_use]
    pub fn serial(&self) -> u32 {
        self.serial
    }

    /// The stream's length in frames, from its granule positions.
    #[must_use]
    pub fn total_frames(&self) -> Option<u64> {
        self.end_granule
            .map(|end| u64::try_from(end - self.base).unwrap_or(0))
    }

    /// The frame the next [`read`](Self::read) starts at.
    #[must_use]
    pub fn position(&self) -> u64 {
        let next = if self.cursor < self.decoder.frames() {
            self.out_granule.saturating_add(self.cursor as i64)
        } else if self.silence.0 < self.silence.1 {
            self.silence.0
        } else {
            self.next_granule
        };
        let mut next = next.max(self.skip_until);
        if let Some(end) = self.end_granule {
            next = next.min(end);
        }
        u64::try_from(next - self.base).unwrap_or(0)
    }

    /// The source, positioned somewhere inside the stream.
    pub fn into_inner(self) -> R {
        self.packets.into_inner()
    }

    /// Decode into `out` as interleaved frames and return how many were
    /// written; zero at the end of the stream. `out` takes whole frames
    /// (a remainder shorter than a frame is left untouched).
    ///
    /// # Errors
    ///
    /// [`VorbisError::Io`] when the source fails.
    pub fn read(&mut self, out: &mut [f32]) -> Result<usize, VorbisError> {
        let channels = usize::from(self.decoder.info().channels);
        if out.len() < channels {
            return Err(VorbisError::OutputTooSmall {
                needed: channels,
                got: out.len(),
            });
        }
        let want = out.len() / channels;
        let mut done = 0;
        while done < want {
            // Decoded frames first, then silence standing in for lost
            // pages, then the next packet.
            let decoded = self.decoder.frames().saturating_sub(self.cursor);
            let (at, available, silent) = if decoded > 0 {
                (
                    self.out_granule.saturating_add(self.cursor as i64),
                    decoded,
                    false,
                )
            } else if self.silence.0 < self.silence.1 {
                let left = usize::try_from(self.silence.1.saturating_sub(self.silence.0))
                    .unwrap_or(usize::MAX);
                (self.silence.0, left, true)
            } else {
                if self.finished {
                    break;
                }
                self.next_packet()?;
                continue;
            };
            if at < self.skip_until {
                let skip = available
                    .min(usize::try_from(self.skip_until.saturating_sub(at)).unwrap_or(usize::MAX));
                self.consume(skip, silent);
                continue;
            }
            let allowed = match self.end_granule {
                Some(end) => usize::try_from(end.saturating_sub(at)).unwrap_or(0),
                None => usize::MAX,
            };
            if allowed == 0 {
                self.finished = true;
                self.cursor = self.decoder.frames();
                self.silence = (0, 0);
                break;
            }
            let take = available.min(want - done).min(allowed);
            let target = &mut out[done * channels..(done + take) * channels];
            if silent {
                target.fill(0.0);
            } else {
                for c in 0..channels {
                    let samples = &self.decoder.channel(c)[self.cursor..self.cursor + take];
                    for (i, &sample) in samples.iter().enumerate() {
                        target[i * channels + c] = sample;
                    }
                }
            }
            self.consume(take, silent);
            done += take;
        }
        Ok(done)
    }

    fn consume(&mut self, frames: usize, silent: bool) {
        if silent {
            self.silence.0 += frames as i64;
        } else {
            self.cursor += frames;
        }
    }

    /// Decode the next packet, or handle a break in the page sequence.
    fn next_packet(&mut self) -> Result<(), VorbisError> {
        let Some(meta) = self.packets.next()? else {
            self.finished = true;
            return Ok(());
        };
        if self.packets.gaps() != self.seen_gaps {
            return self.recover(self.packets.gap_offset());
        }
        let frames = self.decoder.decode(self.packets.data());
        self.out_granule = self.next_granule;
        self.next_granule = self.next_granule.saturating_add(frames as i64);
        self.cursor = 0;
        // What a page carries bounds what a lost one may stand for.
        self.page_frames = self.page_frames.saturating_add(frames as i64);
        if meta.granule.is_some() {
            self.max_page_frames = self.max_page_frames.max(self.page_frames);
            self.page_frames = 0;
        }
        Ok(())
    }

    /// Pages were lost before the page at `offset`: the overlap with what
    /// came before is gone, so decoding restarts there, primed afresh,
    /// and the frames that were lost become silence so positions and the
    /// length stay those the stream declares.
    fn recover(&mut self, offset: u64) -> Result<(), VorbisError> {
        let lost_pages = i64::from(self.packets.gap_pages().max(1));
        self.decoder.reset();
        self.cursor = 0;
        self.page_frames = 0;
        let resume = self.priming_end(offset, true)?;
        self.packets.seek_to(offset)?;
        self.seen_gaps = self.packets.gaps();
        // Silence stands in for what the lost pages could have carried,
        // judged by this stream's own pages (and at least a long block
        // each), up to a minute: granules claiming more are not believed,
        // so a small file cannot be made to decode to hours of silence.
        let info = self.decoder.info();
        let per_page = self
            .max_page_frames
            .max(i64::from(info.blocksize_long) / 2)
            .max(resume.map_or(0, |(_, carried)| carried));
        let limit = (i64::from(info.sample_rate) * MAX_GAP_SECONDS).min(
            lost_pages
                .saturating_mul(GAP_PAGE_ALLOWANCE)
                .saturating_mul(per_page),
        );
        if let Some((resume, _)) = resume {
            let lost = resume.saturating_sub(self.next_granule);
            if (0..=limit).contains(&lost) {
                self.silence = (self.next_granule, resume);
                self.next_granule = resume;
                self.out_granule = resume;
            }
        }
        Ok(())
    }

    /// Move so that the next [`read`](Self::read) starts at `frame`. A
    /// frame at or past the end leaves the reader at the end.
    ///
    /// # Errors
    ///
    /// [`VorbisError::Io`] when the source fails.
    pub fn seek(&mut self, frame: u64) -> Result<(), VorbisError> {
        let target = self
            .base
            .saturating_add(i64::try_from(frame).unwrap_or(i64::MAX));
        if let Some(end) = self.end_granule.filter(|&end| target >= end) {
            self.restart_at_end(end);
            return Ok(());
        }
        let (offset, granule) = self.find_restart(target)?;
        if offset == self.data_start {
            self.packets
                .seek_to_sequence(self.data_start, self.first_sequence)?;
        } else {
            self.packets.seek_to(offset)?;
        }
        self.page_frames = 0;
        self.seen_gaps = self.packets.gaps();
        self.silence = (0, 0);
        self.decoder.reset();
        self.next_granule = granule;
        self.out_granule = granule;
        self.cursor = 0;
        self.skip_until = target.max(self.base);
        self.finished = false;
        Ok(())
    }

    fn restart_at_end(&mut self, end: i64) {
        self.silence = (0, 0);
        self.decoder.reset();
        self.cursor = 0;
        self.next_granule = end;
        self.out_granule = end;
        self.skip_until = end;
        self.finished = true;
    }

    /// Decode from the first audio page, returning frames from `skip`.
    fn restart(&mut self, skip: i64) -> Result<(), VorbisError> {
        self.packets
            .seek_to_sequence(self.data_start, self.first_sequence)?;
        self.page_frames = 0;
        self.seen_gaps = self.packets.gaps();
        self.silence = (0, 0);
        self.decoder.reset();
        self.next_granule = self.start_granule;
        self.out_granule = self.start_granule;
        self.cursor = 0;
        self.skip_until = skip.max(self.base);
        self.finished = false;
        Ok(())
    }

    /// The granule of the first sample: the first granule on an audio
    /// page, less what the packets up to it produce.
    fn find_start_granule(&mut self) -> Result<i64, VorbisError> {
        self.packets
            .seek_to_sequence(self.data_start, self.first_sequence)?;
        let gaps = self.packets.gaps();
        let mut previous: Option<u16> = None;
        let mut produced: i64 = 0;
        for _ in 0..MAX_SCAN_PACKETS {
            let Some(meta) = self.packets.next()? else {
                return Ok(0);
            };
            if self.packets.gaps() != gaps {
                // The first audio pages are lost: the start cannot be
                // measured from what follows, so the stream is taken to
                // start at zero and the loss becomes silence.
                return Ok(0);
            }
            if let Some(size) = self.decoder.packet_blocksize(self.packets.data()) {
                if let Some(previous) = previous {
                    produced += PacketDecoder::frames_between(previous, size) as i64;
                }
                previous = Some(size);
            }
            if let Some(granule) = meta.granule.and_then(granule_position) {
                // On the last page a short granule marks samples to drop
                // at the end, not the start.
                if meta.last && granule < produced {
                    return Ok(0);
                }
                return Ok(granule - produced);
            }
        }
        Ok(0)
    }

    /// The last granule of the stream, searching backwards from the end.
    ///
    /// Each chunk is searched only for pages that start inside it, so no
    /// byte is searched twice, and the search gives up
    /// [`MAX_TAIL_SCAN_BYTES`] before the end, or once it has checksummed
    /// that much without finding a page of the stream.
    fn find_end_granule(&mut self) -> Result<Option<i64>, VorbisError> {
        let floor = self
            .source_end
            .saturating_sub(MAX_TAIL_SCAN_BYTES)
            .max(self.data_start);
        let mut chunk_end = self.source_end;
        let mut found = None;
        let checksummed = self.packets.pages_mut().checksummed();
        while chunk_end > floor && found.is_none() {
            let chunk_start = chunk_end.saturating_sub(TAIL_CHUNK_BYTES).max(floor);
            let pages = self.packets.pages_mut();
            pages.seek_to(chunk_start)?;
            pages.limit_search(chunk_end);
            while let Some(span) = pages.next_span()? {
                if span.offset >= chunk_end {
                    break;
                }
                if span.header.serial == self.serial {
                    found = granule_position(span.header.granule).or(found);
                }
            }
            pages.limit_search(u64::MAX);
            if pages.checksummed() - checksummed > MAX_TAIL_CHECKSUM_BYTES {
                break;
            }
            chunk_end = chunk_start;
        }
        Ok(found)
    }

    /// The first page of this stream carrying a granule that starts at
    /// or after `from` and before `limit`: its offset, length and granule.
    fn granule_page_after(
        &mut self,
        from: u64,
        limit: u64,
    ) -> Result<Option<(u64, u64, i64)>, VorbisError> {
        let serial = self.serial;
        let pages = self.packets.pages_mut();
        pages.seek_to(from)?;
        while let Some(span) = pages.next_span()? {
            if span.offset >= limit {
                return Ok(None);
            }
            if span.header.serial != serial {
                continue;
            }
            if let Some(granule) = granule_position(span.header.granule) {
                return Ok(Some((span.offset, span.len as u64, granule)));
            }
        }
        Ok(None)
    }

    /// The last page of this stream, after the headers, whose granule is
    /// at most `upper`: its offset and granule.
    fn bisect(&mut self, upper: i64) -> Result<Option<(u64, i64)>, VorbisError> {
        let mut low = self.data_start;
        let mut high = self.source_end;
        let mut best = None;
        // A page found near the top can end past `high`; the interval is
        // then empty.
        while high.saturating_sub(low) > BISECT_LINEAR_BYTES {
            let middle = low + (high - low) / 2;
            match self.granule_page_after(middle, high)? {
                Some((offset, len, granule)) if granule <= upper => {
                    best = Some((offset, granule));
                    low = offset + len;
                }
                _ => high = middle,
            }
        }
        // Scan what is left page by page.
        let serial = self.serial;
        let pages = self.packets.pages_mut();
        pages.seek_to(low)?;
        while let Some(span) = pages.next_span()? {
            if span.offset >= high {
                break;
            }
            if span.header.serial != serial {
                continue;
            }
            match granule_position(span.header.granule) {
                Some(granule) if granule <= upper => best = Some((span.offset, granule)),
                Some(_) => break,
                None => {}
            }
        }
        Ok(best)
    }

    /// The granule at the end of the first decodable packet read from
    /// the page at `offset`, worked back from the first granule after it;
    /// `None` when it cannot be determined from there.
    ///
    /// Also returns the frames the packets read after the first one
    /// produce up to that granule. The last page's granule may mark frames
    /// to drop at the end, so it places packets only to within one packet;
    /// it is used only when `allow_last` is set.
    fn priming_end(
        &mut self,
        offset: u64,
        allow_last: bool,
    ) -> Result<Option<(i64, i64)>, VorbisError> {
        self.packets.seek_to(offset)?;
        let mut previous: Option<u16> = None;
        // Frames produced after the first decodable packet.
        let mut produced: i64 = 0;
        for _ in 0..MAX_SCAN_PACKETS {
            let Some(meta) = self.packets.next()? else {
                return Ok(None);
            };
            if let Some(size) = self.decoder.packet_blocksize(self.packets.data()) {
                if let Some(previous) = previous {
                    produced += PacketDecoder::frames_between(previous, size) as i64;
                }
                previous = Some(size);
            }
            if let Some(granule) = meta.granule.and_then(granule_position) {
                if meta.last && !allow_last {
                    return Ok(None);
                }
                if previous.is_some() {
                    return Ok(Some((granule - produced, produced)));
                }
            }
        }
        Ok(None)
    }

    /// Where to start decoding so that `target` is reached: a page offset
    /// and the granule of the first frame produced from there.
    fn find_restart(&mut self, target: i64) -> Result<(u64, i64), VorbisError> {
        let from_start = (self.data_start, self.start_granule);
        let mut upper = target;
        for _ in 0..64 {
            let Some((offset, granule)) = self.bisect(upper)? else {
                return Ok(from_start);
            };
            if offset <= self.data_start {
                return Ok(from_start);
            }
            match self.priming_end(offset, false)?.map(|(end, _)| end) {
                Some(end) if end <= target && end >= self.start_granule => {
                    return Ok((offset, end));
                }
                _ => {
                    if granule <= 0 {
                        return Ok(from_start);
                    }
                    upper = granule - 1;
                }
            }
        }
        Ok(from_start)
    }
}

/// Find the first logical stream whose first page carries a Vorbis
/// identification header: its serial and the offset of that page.
fn find_vorbis_stream<R: Read + Seek>(
    pages: &mut PageReader<R>,
    origin: u64,
) -> Result<(u32, u64), VorbisError> {
    // The first page must begin near the start; later ones follow it.
    pages.limit_search(origin + MAX_LEADING_BYTES);
    let mut seen_page = false;
    while let Some(span) = pages.next_span()? {
        seen_page = true;
        pages.limit_search(u64::MAX);
        if !span.header.first {
            // Every stream of a group starts before any data page.
            return Err(VorbisError::NoVorbisStream);
        }
        let (_, body) = pages.span_bytes(&span);
        if body.starts_with(b"\x01vorbis") {
            return Ok((span.header.serial, span.offset));
        }
    }
    Err(if seen_page {
        VorbisError::NoVorbisStream
    } else {
        VorbisError::NotOgg
    })
}

impl<R> core::fmt::Debug for VorbisReader<R> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("VorbisReader")
            .field("info", self.decoder.info())
            .field("serial", &self.serial)
            .finish_non_exhaustive()
    }
}
