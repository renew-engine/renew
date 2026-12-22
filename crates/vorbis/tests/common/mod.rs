//! Helpers shared by the stream tests: a bit writer, a seeded
//! generator, and Ogg page building.

#![allow(dead_code)]

use renew_vorbis::ogg::crc32;

/// Packs values least significant bit first, as Vorbis does.
pub struct Bits {
    pub bytes: Vec<u8>,
    bit: u32,
}

impl Bits {
    pub fn new() -> Self {
        Self {
            bytes: Vec::new(),
            bit: 0,
        }
    }

    pub fn put(&mut self, value: u32, bits: u32) {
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

/// Seeded generator for packet contents and mutations.
pub struct Lcg(pub u64);

impl Lcg {
    pub fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as u32
    }

    pub fn below(&mut self, n: u32) -> u32 {
        self.next() % n.max(1)
    }
}

/// One Ogg page: each entry is a slice of a packet and whether the
/// packet ends on this page.
pub fn page(
    flags: u8,
    granule: u64,
    serial: u32,
    sequence: u32,
    packets: &[(&[u8], bool)],
) -> Vec<u8> {
    let mut lacing = Vec::new();
    let mut body = Vec::new();
    for (bytes, ends) in packets {
        let mut left = bytes.len();
        while left >= 255 {
            lacing.push(255);
            left -= 255;
        }
        if *ends {
            lacing.push(left as u8);
        } else {
            assert_eq!(left, 0, "a continued piece must be a multiple of 255 bytes");
        }
        body.extend_from_slice(bytes);
    }
    let mut out = b"OggS".to_vec();
    out.push(0);
    out.push(flags);
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&serial.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.push(lacing.len() as u8);
    out.extend_from_slice(&lacing);
    out.extend_from_slice(&body);
    let crc = crc32(&out);
    out[22..26].copy_from_slice(&crc.to_le_bytes());
    out
}

/// Recompute the checksum of every page whose capture pattern is intact,
/// so damage inside pages reaches the decoder instead of being skipped.
pub fn reseal(bytes: &mut [u8]) {
    let mut at = 0;
    while let Some(found) = bytes[at..].windows(4).position(|w| w == b"OggS") {
        let start = at + found;
        if start + 27 > bytes.len() {
            break;
        }
        let segments = usize::from(bytes[start + 26]);
        let Some(lacing) = bytes.get(start + 27..start + 27 + segments) else {
            break;
        };
        let len = 27 + segments + lacing.iter().map(|&l| usize::from(l)).sum::<usize>();
        if start + len > bytes.len() {
            break;
        }
        bytes[start + 22..start + 26].fill(0);
        let crc = crc32(&bytes[start..start + len]);
        bytes[start + 22..start + 26].copy_from_slice(&crc.to_le_bytes());
        at = start + len;
    }
}

/// An identification header.
pub fn identification(channels: u8, rate: u32, short_exponent: u8, long_exponent: u8) -> Vec<u8> {
    let mut p = vec![1];
    p.extend_from_slice(b"vorbis");
    p.extend_from_slice(&0_u32.to_le_bytes());
    p.push(channels);
    p.extend_from_slice(&rate.to_le_bytes());
    p.extend_from_slice(&[0; 12]);
    p.push((long_exponent << 4) | short_exponent);
    p.push(1);
    p
}

/// A comment header with no comments.
pub fn empty_comment() -> Vec<u8> {
    let mut p = vec![3];
    p.extend_from_slice(b"vorbis");
    p.extend_from_slice(&4_u32.to_le_bytes());
    p.extend_from_slice(b"test");
    p.extend_from_slice(&0_u32.to_le_bytes());
    p.push(1);
    p
}

/// Header packets laid out on pages from `sequence` on, split across
/// pages as needed; returns the bytes and the next sequence number.
pub fn header_pages(serial: u32, mut sequence: u32, packets: &[&[u8]]) -> (Vec<u8>, u32) {
    let mut segments: Vec<(&[u8], bool)> = Vec::new();
    for packet in packets {
        let mut rest: &[u8] = packet;
        loop {
            let take = rest.len().min(255);
            let (head, tail) = rest.split_at(take);
            segments.push((head, take < 255));
            rest = tail;
            if take < 255 {
                break;
            }
        }
    }
    let mut out = Vec::new();
    let mut continued = false;
    for chunk in segments.chunks(255) {
        let mut bytes = b"OggS".to_vec();
        bytes.push(0);
        bytes.push(u8::from(continued));
        let granule: u64 = if chunk.iter().any(|s| s.1) {
            0
        } else {
            u64::MAX
        };
        bytes.extend_from_slice(&granule.to_le_bytes());
        bytes.extend_from_slice(&serial.to_le_bytes());
        bytes.extend_from_slice(&sequence.to_le_bytes());
        bytes.extend_from_slice(&[0; 4]);
        bytes.push(chunk.len() as u8);
        for segment in chunk {
            bytes.push(segment.0.len() as u8);
        }
        for segment in chunk {
            bytes.extend_from_slice(segment.0);
        }
        let crc = crc32(&bytes);
        bytes[22..26].copy_from_slice(&crc.to_le_bytes());
        out.extend(bytes);
        continued = !chunk.last().is_some_and(|s| s.1);
        sequence += 1;
    }
    (out, sequence)
}
