//! The Ogg container (RFC 3533): checksummed pages carrying the packets
//! of one or more logical streams.
//!
//! [`PageReader`] finds pages in a byte source, verifies each page's
//! CRC and resynchronises after damage by searching for the next capture
//! pattern. [`PacketReader`] reassembles the packets of one logical
//! stream across pages, dropping a packet whose pages were lost rather
//! than splicing unrelated data together.

use std::io::{ErrorKind, Read, Seek, SeekFrom};

use crate::error::VorbisError;

/// The longest page: a 27-byte header, 255 lacing values and 255
/// segments of 255 bytes.
pub const MAX_PAGE_BYTES: usize = 27 + 255 + 255 * 255;

/// The longest packet a [`PacketReader`] assembles; longer packets are
/// dropped. Vorbis audio packets are a few kilobytes; setup headers
/// rarely exceed a few hundred.
pub const MAX_PACKET_BYTES: usize = 8 << 20;

/// The granule position a page carries when no packet ends on it.
pub const NO_GRANULE: u64 = u64::MAX;

const BUFFER_BYTES: usize = 2 * MAX_PAGE_BYTES;

/// Checksum tables: `CRC_TABLES[0][b]` is the checksum of the byte `b`,
/// and `CRC_TABLES[k][b]` that of `b` followed by `k` zero bytes, so eight
/// bytes are folded in at a time.
const CRC_TABLES: [[u32; 256]; 8] = {
    let mut tables = [[0_u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut value = (i as u32) << 24;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 0x8000_0000 != 0 {
                (value << 1) ^ 0x04c1_1db7
            } else {
                value << 1
            };
            bit += 1;
        }
        tables[0][i] = value;
        i += 1;
    }
    let mut k = 1;
    while k < 8 {
        let mut i = 0;
        while i < 256 {
            let previous = tables[k - 1][i];
            tables[k][i] = (previous << 8) ^ tables[0][(previous >> 24) as usize];
            i += 1;
        }
        k += 1;
    }
    tables
};

/// The Ogg page checksum: CRC-32 with polynomial `0x04c11db7`, no
/// reflection, initial value and final XOR zero.
#[must_use]
pub fn crc32(bytes: &[u8]) -> u32 {
    crc_update(0, bytes)
}

fn crc_update(mut crc: u32, bytes: &[u8]) -> u32 {
    let t = &CRC_TABLES;
    let (blocks, rest) = bytes.as_chunks::<8>();
    for block in blocks {
        let high = crc ^ u32::from_be_bytes([block[0], block[1], block[2], block[3]]);
        crc = t[7][(high >> 24) as usize]
            ^ t[6][((high >> 16) & 0xff) as usize]
            ^ t[5][((high >> 8) & 0xff) as usize]
            ^ t[4][(high & 0xff) as usize]
            ^ t[3][usize::from(block[4])]
            ^ t[2][usize::from(block[5])]
            ^ t[1][usize::from(block[6])]
            ^ t[0][usize::from(block[7])];
    }
    for &byte in rest {
        crc = (crc << 8) ^ t[0][((crc >> 24) as u8 ^ byte) as usize];
    }
    crc
}

/// The fixed fields of a page header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageHeader {
    /// The page starts with the continuation of a packet from the
    /// previous page.
    pub continued: bool,
    /// The first page of a logical stream.
    pub first: bool,
    /// The last page of a logical stream.
    pub last: bool,
    /// The codec-defined position at the end of the last packet
    /// completed on this page; [`NO_GRANULE`] when none completes.
    pub granule: u64,
    /// The logical stream this page belongs to.
    pub serial: u32,
    /// The page's sequence number within its logical stream.
    pub sequence: u32,
    /// The number of lacing values.
    pub segments: u8,
}

/// A page as found in the source.
#[derive(Debug, Clone, Copy)]
pub struct Page<'a> {
    /// The header fields.
    pub header: PageHeader,
    /// The byte offset of the page in the source.
    pub offset: u64,
    /// The lacing values: each segment's length.
    pub lacing: &'a [u8],
    /// The page body: the segments back to back.
    pub body: &'a [u8],
}

/// Where a page found by [`PageReader::next_page`] sits in the buffer.
#[derive(Debug, Clone, Copy)]
pub(crate) struct PageSpan {
    pub(crate) header: PageHeader,
    pub(crate) offset: u64,
    /// Total bytes of the page.
    pub(crate) len: usize,
    lacing: usize,
    body: usize,
}

/// Finds checksummed pages in a byte source.
pub struct PageReader<R> {
    source: R,
    buf: Vec<u8>,
    start: usize,
    end: usize,
    /// The source offset of `buf[0]`.
    base: u64,
    eof: bool,
    /// No page is searched for past this source offset.
    search_limit: u64,
    /// Pages of other logical streams are passed over without their
    /// checksum being computed.
    serial_filter: Option<u32>,
    /// Bytes checksummed so far, pages that failed included.
    checksummed: u64,
}

impl<R: Read> PageReader<R> {
    /// A reader that starts at the source's current position.
    pub fn new(source: R) -> Self {
        Self::at(source, 0)
    }

    pub(crate) fn at(source: R, offset: u64) -> Self {
        Self {
            source,
            buf: vec![0; BUFFER_BYTES],
            start: 0,
            end: 0,
            base: offset,
            eof: false,
            search_limit: u64::MAX,
            serial_filter: None,
            checksummed: 0,
        }
    }

    /// Bytes checksummed so far, pages that failed included: the work
    /// damage and junk have cost.
    pub(crate) fn checksummed(&self) -> u64 {
        self.checksummed
    }

    /// Only look for pages of logical stream `serial` (`None` for any):
    /// others are passed over like damage, without their checksum being
    /// computed, so junk claiming to be pages of another stream costs
    /// almost nothing.
    pub(crate) fn filter_serial(&mut self, serial: Option<u32>) {
        self.serial_filter = serial;
    }

    /// Stop looking for a page once the search passes source offset
    /// `limit` (`u64::MAX` to search to the end).
    pub(crate) fn limit_search(&mut self, limit: u64) {
        self.search_limit = limit;
    }

    /// The source, positioned somewhere after the last page returned.
    pub fn into_inner(self) -> R {
        self.source
    }

    /// The next valid page, or `None` at the end of the source. Bytes
    /// that do not form a page with a correct checksum are skipped.
    ///
    /// # Errors
    ///
    /// [`VorbisError::Io`] when the source fails.
    pub fn next_page(&mut self) -> Result<Option<Page<'_>>, VorbisError> {
        let Some(span) = self.next_span()? else {
            return Ok(None);
        };
        let (lacing, body) = self.span_bytes(&span);
        Ok(Some(Page {
            header: span.header,
            offset: span.offset,
            lacing,
            body,
        }))
    }

    /// The lacing values and body of the page `span` describes; valid
    /// until the next call that reads.
    pub(crate) fn span_bytes(&self, span: &PageSpan) -> (&[u8], &[u8]) {
        let segments = usize::from(span.header.segments);
        let lacing = self
            .buf
            .get(span.lacing..span.lacing + segments)
            .unwrap_or(&[]);
        let body = self
            .buf
            .get(span.body..span.lacing - 27 + span.len)
            .unwrap_or(&[]);
        (lacing, body)
    }

    /// Make `need` bytes available from `self.start`, reading more as
    /// needed. Returns whether they are there.
    fn fill(&mut self, need: usize) -> Result<bool, VorbisError> {
        if self.end - self.start >= need {
            return Ok(true);
        }
        if self.start > 0 {
            self.buf.copy_within(self.start..self.end, 0);
            self.base += self.start as u64;
            self.end -= self.start;
            self.start = 0;
        }
        while self.end < need && !self.eof {
            match self.source.read(&mut self.buf[self.end..]) {
                Ok(0) => self.eof = true,
                Ok(read) => self.end += read,
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(self.end >= need)
    }

    pub(crate) fn next_span(&mut self) -> Result<Option<PageSpan>, VorbisError> {
        loop {
            if self.base + self.start as u64 > self.search_limit {
                return Ok(None);
            }
            if !self.fill(27)? {
                // Fewer than a header's bytes remain: no further page.
                self.start = self.end;
                return Ok(None);
            }
            let window = &self.buf[self.start..self.end];
            let Some(found) = window.windows(4).position(|w| w == b"OggS") else {
                // Keep a tail that may hold the start of a capture pattern.
                self.start = self.end - 3;
                if self.eof {
                    self.start = self.end;
                    return Ok(None);
                }
                // Force a read past what is buffered.
                let have = self.end - self.start;
                if !self.fill(have + 1)? {
                    self.start = self.end;
                    return Ok(None);
                }
                continue;
            };
            self.start += found;
            if !self.fill(27)? {
                self.start = self.end;
                return Ok(None);
            }
            let s = self.start;
            let head = &self.buf[s..s + 27];
            let version = head[4];
            let flags = head[5];
            let segments = head[26];
            let serial = u32::from_le_bytes([head[14], head[15], head[16], head[17]]);
            if version != 0
                || flags & !0x07 != 0
                || self.serial_filter.is_some_and(|wanted| wanted != serial)
            {
                self.start += 1;
                continue;
            }
            if !self.fill(27 + usize::from(segments))? {
                // A capture pattern too close to the end to be a page.
                self.start += 1;
                continue;
            }
            let s = self.start;
            let body_len: usize = self.buf[s + 27..s + 27 + usize::from(segments)]
                .iter()
                .map(|&l| usize::from(l))
                .sum();
            let len = 27 + usize::from(segments) + body_len;
            if !self.fill(len)? {
                self.start += 1;
                continue;
            }
            let s = self.start;
            let page = &self.buf[s..s + len];
            self.checksummed += len as u64;
            let stored = u32::from_le_bytes([page[22], page[23], page[24], page[25]]);
            let mut crc = crc_update(0, &page[..22]);
            crc = crc_update(crc, &[0; 4]);
            crc = crc_update(crc, &page[26..]);
            if crc != stored {
                self.start += 1;
                continue;
            }
            let le64 = |at: usize| {
                let mut bytes = [0; 8];
                bytes.copy_from_slice(&page[at..at + 8]);
                u64::from_le_bytes(bytes)
            };
            let le32 = |at: usize| {
                u32::from_le_bytes([page[at], page[at + 1], page[at + 2], page[at + 3]])
            };
            let header = PageHeader {
                continued: flags & 1 != 0,
                first: flags & 2 != 0,
                last: flags & 4 != 0,
                granule: le64(6),
                serial: le32(14),
                sequence: le32(18),
                segments,
            };
            let span = PageSpan {
                header,
                offset: self.base + s as u64,
                len,
                lacing: s + 27,
                body: s + 27 + usize::from(segments),
            };
            self.start += len;
            return Ok(Some(span));
        }
    }
}

impl<R: Read + Seek> PageReader<R> {
    /// Continue reading at `offset` in the source.
    pub(crate) fn seek_to(&mut self, offset: u64) -> Result<(), VorbisError> {
        self.source.seek(SeekFrom::Start(offset))?;
        self.base = offset;
        self.start = 0;
        self.end = 0;
        self.eof = false;
        Ok(())
    }

    /// The length of the source in bytes.
    pub(crate) fn source_len(&mut self) -> Result<u64, VorbisError> {
        Ok(self.source.seek(SeekFrom::End(0))?)
    }
}

/// What is known about a packet [`PacketReader`] returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PacketMeta {
    /// The page granule, when this is the last packet completed on its
    /// page and the page carries one.
    pub(crate) granule: Option<u64>,
    /// This is the last packet completed on the last page of the stream.
    pub(crate) last: bool,
    /// The offset just past the page the packet completed on.
    pub(crate) page_end: u64,
    /// The sequence number of the page the packet completed on.
    pub(crate) sequence: u32,
}

/// A packet of one logical stream.
#[derive(Debug, Clone, Copy)]
pub struct Packet<'a> {
    /// The packet's bytes.
    pub data: &'a [u8],
    /// The granule position of the page this packet completed on, when it
    /// is the last packet completed there and the page carries one.
    pub granule: Option<u64>,
    /// This is the last packet of the logical stream.
    pub last: bool,
}

/// Reassembles the packets of one logical stream from its pages.
pub struct PacketReader<R> {
    pages: PageReader<R>,
    serial: Option<u32>,
    current: Option<PageSpan>,
    segment: usize,
    body_pos: usize,
    /// Index of the last segment on the current page that ends a packet.
    last_end: Option<usize>,
    packet: Vec<u8>,
    /// A packet is continuing onto the next page.
    partial: bool,
    /// The packet being read is being discarded.
    dropping: bool,
    last_sequence: Option<u32>,
    finished: bool,
    oversized: u64,
    /// Breaks in the page sequence seen so far.
    gaps: u64,
    /// The offset of the page after the latest break.
    gap_offset: u64,
    /// Pages missing at the latest break.
    gap_pages: u32,
    /// The sequence number the next page is expected to carry, when known
    /// before any page is read (after repositioning to a known page).
    expected: Option<u32>,
}

impl<R: Read> PacketReader<R> {
    /// A reader that follows the logical stream of the first page it
    /// finds.
    pub fn new(source: R) -> Self {
        Self::from_pages(PageReader::new(source), None)
    }

    /// A reader that follows the logical stream `serial` and skips pages
    /// of any other.
    pub fn with_serial(source: R, serial: u32) -> Self {
        Self::from_pages(PageReader::new(source), Some(serial))
    }

    pub(crate) fn from_pages(pages: PageReader<R>, serial: Option<u32>) -> Self {
        Self {
            pages,
            serial,
            current: None,
            segment: 0,
            body_pos: 0,
            last_end: None,
            // Room for any packet that fits one page, so decoding does
            // not grow it as packets arrive.
            packet: Vec::with_capacity(MAX_PAGE_BYTES),
            partial: false,
            dropping: false,
            last_sequence: None,
            finished: false,
            oversized: 0,
            gaps: 0,
            gap_offset: 0,
            gap_pages: 0,
            expected: None,
        }
    }

    /// The serial number of the logical stream being followed, once known.
    #[must_use]
    pub fn serial(&self) -> Option<u32> {
        self.serial
    }

    /// The source, positioned somewhere after the last page read.
    pub fn into_inner(self) -> R {
        self.pages.into_inner()
    }

    /// The next complete packet, or `None` after the stream's last page
    /// or at the end of the source.
    ///
    /// # Errors
    ///
    /// [`VorbisError::Io`] when the source fails.
    pub fn next_packet(&mut self) -> Result<Option<Packet<'_>>, VorbisError> {
        match self.next()? {
            Some(meta) => Ok(Some(Packet {
                data: &self.packet,
                granule: meta.granule,
                last: meta.last,
            })),
            None => Ok(None),
        }
    }

    /// The bytes of the packet last returned by [`next`](Self::next).
    pub(crate) fn data(&self) -> &[u8] {
        &self.packet
    }

    /// Packets dropped so far for exceeding [`MAX_PACKET_BYTES`].
    pub(crate) fn oversized(&self) -> u64 {
        self.oversized
    }

    /// Breaks in the page sequence (pages lost to damage) seen so far.
    pub(crate) fn gaps(&self) -> u64 {
        self.gaps
    }

    /// The offset of the first page after the latest break.
    pub(crate) fn gap_offset(&self) -> u64 {
        self.gap_offset
    }

    /// How many pages the latest break skipped.
    pub(crate) fn gap_pages(&self) -> u32 {
        self.gap_pages
    }

    /// Page scans follow the same logical stream as packet assembly.
    /// Filter before checksumming so other streams cost no CRC work.
    pub(crate) fn pages_mut(&mut self) -> &mut PageReader<R> {
        self.pages.filter_serial(self.serial);
        &mut self.pages
    }

    /// Forget all assembly state, as after repositioning the source.
    pub(crate) fn reset(&mut self) {
        self.current = None;
        self.segment = 0;
        self.body_pos = 0;
        self.last_end = None;
        self.packet.clear();
        self.partial = false;
        self.dropping = false;
        self.last_sequence = self.expected.take().map(|next| next.wrapping_sub(1));
        self.finished = false;
    }

    /// Assemble the next packet into the internal buffer.
    pub(crate) fn next(&mut self) -> Result<Option<PacketMeta>, VorbisError> {
        // The previous packet was returned whole; start a new one.
        if !self.partial {
            self.packet.clear();
        }
        loop {
            if let Some(span) = self.current {
                if let Some(meta) = self.continue_page(&span) {
                    return Ok(Some(meta));
                }
                self.current = None;
                if span.header.last {
                    self.finished = true;
                }
            }
            if self.finished {
                return Ok(None);
            }
            let Some(span) = self.pages.next_span()? else {
                self.finished = true;
                return Ok(None);
            };
            let serial = *self.serial.get_or_insert(span.header.serial);
            self.pages.filter_serial(Some(serial));
            if span.header.serial != serial {
                continue;
            }
            if let Some(last) = self
                .last_sequence
                .filter(|last| span.header.sequence != last.wrapping_add(1))
            {
                // Pages were lost: a packet in progress is incomplete.
                self.packet.clear();
                self.partial = false;
                self.dropping = false;
                self.gaps += 1;
                self.gap_offset = span.offset;
                self.gap_pages = span.header.sequence.wrapping_sub(last).wrapping_sub(1);
            }
            self.last_sequence = Some(span.header.sequence);
            if span.header.continued {
                if !self.partial {
                    // The packet's start is not here: drop its remainder.
                    self.dropping = true;
                }
            } else if self.partial {
                self.packet.clear();
                self.partial = false;
                self.dropping = false;
            }
            let (lacing, _) = self.pages.span_bytes(&span);
            self.last_end = lacing.iter().rposition(|&l| l < 255);
            self.segment = 0;
            self.body_pos = 0;
            self.current = Some(span);
        }
    }

    /// Read segments of the current page until a packet completes.
    fn continue_page(&mut self, span: &PageSpan) -> Option<PacketMeta> {
        let (lacing, body) = self.pages.span_bytes(span);
        while self.segment < lacing.len() {
            let len = usize::from(lacing[self.segment]);
            let index = self.segment;
            let bytes = body.get(self.body_pos..self.body_pos + len).unwrap_or(&[]);
            self.segment += 1;
            self.body_pos += len;
            if !self.dropping {
                if self.packet.len() + len > MAX_PACKET_BYTES {
                    self.packet.clear();
                    self.dropping = true;
                    self.oversized += 1;
                } else {
                    self.packet.extend_from_slice(bytes);
                }
            }
            if len < 255 {
                let complete = !self.dropping;
                self.dropping = false;
                self.partial = false;
                if complete {
                    let is_last = self.last_end == Some(index);
                    return Some(PacketMeta {
                        granule: (is_last && span.header.granule != NO_GRANULE)
                            .then_some(span.header.granule),
                        last: is_last && span.header.last,
                        page_end: span.offset + span.len as u64,
                        sequence: span.header.sequence,
                    });
                }
                self.packet.clear();
            } else {
                self.partial = true;
            }
        }
        None
    }
}

impl<R: Read + Seek> PacketReader<R> {
    /// Continue at the page starting at `offset`, with no packet in
    /// progress.
    pub(crate) fn seek_to(&mut self, offset: u64) -> Result<(), VorbisError> {
        self.reset();
        self.pages.seek_to(offset)
    }

    /// Continue at `offset`, where the page with sequence number
    /// `sequence` is expected: if pages there were lost, the break counts.
    pub(crate) fn seek_to_sequence(
        &mut self,
        offset: u64,
        sequence: u32,
    ) -> Result<(), VorbisError> {
        self.expected = Some(sequence);
        self.seek_to(offset)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Build one page.
    pub(crate) fn page(
        flags: u8,
        granule: u64,
        serial: u32,
        sequence: u32,
        lacing: &[u8],
        body: &[u8],
    ) -> Vec<u8> {
        let mut bytes = b"OggS".to_vec();
        bytes.push(0);
        bytes.push(flags);
        bytes.extend_from_slice(&granule.to_le_bytes());
        bytes.extend_from_slice(&serial.to_le_bytes());
        bytes.extend_from_slice(&sequence.to_le_bytes());
        bytes.extend_from_slice(&[0; 4]);
        bytes.push(lacing.len() as u8);
        bytes.extend_from_slice(lacing);
        bytes.extend_from_slice(body);
        let crc = crc32(&bytes);
        bytes[22..26].copy_from_slice(&crc.to_le_bytes());
        bytes
    }

    #[test]
    fn the_checksum_matches_a_known_value() {
        // CRC-32/MPEG-2 style parameters without reflection or final XOR.
        assert_eq!(crc32(b"123456789"), 0x89a1_897f);
        // Eight bytes at a time agrees with one bit at a time, at every
        // length and alignment.
        let bytes: Vec<u8> = (0..300_u32)
            .map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8)
            .collect();
        for start in 0..9 {
            for end in start..bytes.len() {
                let mut slow = 0_u32;
                for &byte in &bytes[start..end] {
                    slow ^= u32::from(byte) << 24;
                    for _ in 0..8 {
                        slow = if slow & 0x8000_0000 != 0 {
                            (slow << 1) ^ 0x04c1_1db7
                        } else {
                            slow << 1
                        };
                    }
                }
                assert_eq!(crc32(&bytes[start..end]), slow, "bytes {start}..{end}");
            }
        }
    }

    #[test]
    fn packets_span_pages_and_damage_is_skipped() {
        let long: Vec<u8> = (0..600_u32).map(|i| i as u8).collect();
        let mut lacing_one = vec![3];
        lacing_one.extend_from_slice(&[255, 255]);
        let mut body_one = vec![1, 2, 3];
        body_one.extend_from_slice(&long[..510]);
        let mut file = page(2, 0, 7, 0, &lacing_one, &body_one);
        // Another stream interleaved, then damage.
        file.extend(page(2, 0, 9, 0, &[2], &[9, 9]));
        file.extend_from_slice(b"OggS garbage that is not a page");
        let mut body_two = long[510..].to_vec();
        body_two.extend_from_slice(&[4, 5]);
        file.extend(page(1 | 4, 1234, 7, 1, &[90, 2], &body_two));

        let mut reader = PacketReader::with_serial(&file[..], 7);
        let first = reader.next_packet().unwrap().unwrap();
        assert_eq!(first.data, &[1, 2, 3]);
        assert_eq!(first.granule, Some(0));
        let second = reader.next_packet().unwrap().unwrap();
        assert_eq!(second.data, &long[..]);
        assert_eq!(second.granule, None);
        let third = reader.next_packet().unwrap().unwrap();
        assert_eq!(third.data, &[4, 5]);
        assert_eq!(third.granule, Some(1234));
        assert!(third.last);
        assert!(reader.next_packet().unwrap().is_none());
    }

    #[test]
    fn a_lost_page_drops_the_packet_it_carried_part_of() {
        let mut file = page(2, 0, 1, 0, &[255], &[7; 255]);
        // Sequence 1 is missing; page 2 continues a packet.
        file.extend(page(1, 10, 1, 2, &[5, 1], &[8, 8, 8, 8, 8, 6]));
        let mut corrupted = page(0, 20, 1, 3, &[1], &[3]);
        corrupted[28] ^= 0xff;
        file.extend(corrupted);
        file.extend(page(0, 30, 1, 4, &[1], &[4]));
        let mut reader = PacketReader::new(&file[..]);
        let packet = reader.next_packet().unwrap().unwrap();
        assert_eq!(packet.data, &[6]);
        assert_eq!(packet.granule, Some(10));
        // The corrupted page fails its checksum; the gap drops nothing
        // more, and the next page's packet arrives whole.
        let packet = reader.next_packet().unwrap().unwrap();
        assert_eq!(packet.data, &[4]);
        assert!(reader.next_packet().unwrap().is_none());
    }

    #[test]
    fn an_uncontinued_page_discards_a_partial_packet_even_without_a_gap() {
        let mut file = page(2, 0, 7, 0, &[255], &[7; 255]);
        file.extend(page(4, 33, 7, 1, &[3], b"new"));
        let mut reader = PacketReader::new(&file[..]);
        assert_eq!(reader.serial(), None);
        assert_eq!(reader.next_packet().unwrap().unwrap().data, b"new");
        assert_eq!(reader.serial(), Some(7));
        assert_eq!(reader.into_inner(), &[]);
    }

    #[test]
    fn the_page_scanner_retries_interruptions_and_keeps_split_capture_patterns() {
        use std::io::{self, Read};
        struct Source<'a>(&'a [u8], Option<ErrorKind>);
        impl Read for Source<'_> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if let Some(kind) = self.1.take() {
                    return Err(kind.into());
                }
                let len = buf.len().min(30);
                self.0.read(&mut buf[..len])
            }
        }
        let mut file = vec![0; 28];
        file.extend(page(6, 15, 12, 0, &[3], b"end"));
        let mut reader = PageReader::new(Source(&file, Some(ErrorKind::Interrupted)));
        let found = reader.next_page().unwrap().unwrap();
        assert_eq!(found.offset, 28);
        assert_eq!(found.header.serial, 12);
        assert_eq!(found.lacing, &[3]);
        assert_eq!(found.body, b"end");
        assert!(reader.next_page().unwrap().is_none());
        let mut broken = PageReader::new(Source(&file, Some(ErrorKind::BrokenPipe)));
        assert!(matches!(
            broken.next_page(),
            Err(VorbisError::Io {
                kind: ErrorKind::BrokenPipe
            })
        ));
    }

    #[test]
    fn an_explicit_serial_skips_the_first_logical_stream() {
        let mut file = page(2, 0, 9, 0, &[3], b"bad");
        file.extend(page(6, 0, 7, 0, &[3], b"yes"));
        let mut reader = PacketReader::with_serial(&file[..], 7);
        assert_eq!(reader.next_packet().unwrap().unwrap().data, b"yes");
        assert!(reader.next_packet().unwrap().is_none());
    }

    #[test]
    fn retrying_after_a_read_failure_keeps_the_packet_prefix() {
        struct TwoPages {
            first: Option<Vec<u8>>,
            second: Option<Vec<u8>>,
            retry: bool,
        }
        impl Read for TwoPages {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if let Some(first) = self.first.take() {
                    buf[..first.len()].copy_from_slice(&first);
                    return Ok(first.len());
                }
                if !self.retry {
                    self.retry = true;
                    return Err(ErrorKind::WouldBlock.into());
                }
                if let Some(second) = self.second.take() {
                    buf[..second.len()].copy_from_slice(&second);
                    return Ok(second.len());
                }
                Ok(0)
            }
        }
        let mut reader = PacketReader::new(TwoPages {
            first: Some(page(2, 0, 9, 0, &[255], &[7; 255])),
            second: Some(page(1, 32, 9, 1, &[1], &[8])),
            retry: false,
        });
        assert!(matches!(
            reader.next_packet(),
            Err(VorbisError::Io {
                kind: ErrorKind::WouldBlock
            })
        ));
        let packet = reader.next_packet().unwrap().unwrap();
        assert_eq!(packet.data.len(), 256);
        assert_eq!(&packet.data[..255], &[7; 255]);
        assert_eq!(packet.data[255], 8);
        assert!(reader.next_packet().unwrap().is_none());
    }
}
