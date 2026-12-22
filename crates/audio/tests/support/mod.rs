//! Streams built in code for the codec tests: small Ogg Vorbis files of
//! any channel count (floor 1, residue 1, long blocks of 256 samples)
//! and silent MP3 frames.

#![allow(dead_code, clippy::cast_possible_truncation)]

/// Packs values least significant bit first, as Vorbis does.
struct Bits {
    bytes: Vec<u8>,
    bit: u32,
}

impl Bits {
    fn new() -> Self {
        Self {
            bytes: Vec::new(),
            bit: 0,
        }
    }

    fn put(&mut self, value: u32, bits: u32) {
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

/// The Ogg page checksum.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0_u32;
    for &byte in bytes {
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = if crc & 0x8000_0000 != 0 {
                (crc << 1) ^ 0x04c1_1db7
            } else {
                crc << 1
            };
        }
    }
    crc
}

fn page(flags: u8, granule: u64, sequence: u32, packets: &[&[u8]]) -> Vec<u8> {
    let mut lacing = Vec::new();
    let mut body = Vec::new();
    for packet in packets {
        let mut left = packet.len();
        while left >= 255 {
            lacing.push(255);
            left -= 255;
        }
        lacing.push(left as u8);
        body.extend_from_slice(packet);
    }
    let mut out = b"OggS".to_vec();
    out.push(0);
    out.push(flags);
    out.extend_from_slice(&granule.to_le_bytes());
    out.extend_from_slice(&0x5eed_u32.to_le_bytes());
    out.extend_from_slice(&sequence.to_le_bytes());
    out.extend_from_slice(&[0; 4]);
    out.push(lacing.len() as u8);
    out.extend_from_slice(&lacing);
    out.extend_from_slice(&body);
    let crc = crc32(&out);
    out[22..26].copy_from_slice(&crc.to_le_bytes());
    out
}

fn setup() -> Vec<u8> {
    let mut b = Bits::new();
    for byte in b"\x05vorbis" {
        b.put(u32::from(*byte), 8);
    }
    b.put(2, 8);
    // Book 0: two scalar entries of length 1.
    for (dims, lattice) in [(1, false), (1, true)] {
        b.put(0x56_4342, 24);
        b.put(dims, 16);
        b.put(2, 24);
        b.put(0, 1);
        b.put(0, 1);
        b.put(0, 5);
        b.put(0, 5);
        if lattice {
            // Book 1: -0.25 and +0.25.
            b.put(1, 4);
            b.put((1 << 31) | (786 << 21) | 1, 32);
            b.put((787 << 21) | 1, 32);
            b.put(0, 4);
            b.put(0, 1);
            b.put(0, 1);
            b.put(1, 1);
        } else {
            b.put(0, 4);
        }
    }
    // Book 2: four scalar entries of length 2.
    b.put(0x56_4342, 24);
    b.put(1, 16);
    b.put(4, 24);
    b.put(0, 1);
    b.put(0, 1);
    for _ in 0..4 {
        b.put(1, 5);
    }
    b.put(0, 4);
    b.put(0, 6);
    b.put(0, 16);
    // Floor 1: one partition of two values from book 2.
    b.put(0, 6);
    b.put(1, 16);
    b.put(1, 5);
    b.put(0, 4);
    b.put(1, 3);
    b.put(0, 2);
    b.put(3, 8);
    b.put(0, 2);
    b.put(5, 4);
    b.put(8, 5);
    b.put(20, 5);
    // Residue 1 over 128 values in partitions of 16.
    b.put(0, 6);
    b.put(1, 16);
    b.put(0, 24);
    b.put(128, 24);
    b.put(15, 24);
    b.put(0, 6);
    b.put(0, 8);
    b.put(1, 3);
    b.put(0, 1);
    b.put(1, 8);
    // One mapping, no coupling.
    b.put(0, 6);
    b.put(0, 16);
    b.put(0, 1);
    b.put(0, 1);
    b.put(0, 2);
    b.put(0, 8);
    b.put(0, 8);
    b.put(0, 8);
    // One long mode.
    b.put(0, 6);
    b.put(1, 1);
    b.put(0, 16);
    b.put(0, 16);
    b.put(0, 8);
    b.put(1, 1);
    b.bytes
}

/// An Ogg Vorbis stream of `channels` channels at 48 kHz: `packets` long
/// blocks (128 frames each after the first), every channel with its own
/// floor and residue values.
pub fn ogg_vorbis(channels: u8, packets: usize) -> Vec<u8> {
    let mut ident = vec![1];
    ident.extend_from_slice(b"vorbis");
    ident.extend_from_slice(&0_u32.to_le_bytes());
    ident.push(channels);
    ident.extend_from_slice(&48_000_u32.to_le_bytes());
    ident.extend_from_slice(&[0; 12]);
    ident.push(0x88);
    ident.push(1);
    let mut comment = vec![3];
    comment.extend_from_slice(b"vorbis");
    comment.extend_from_slice(&0_u32.to_le_bytes());
    comment.extend_from_slice(&0_u32.to_le_bytes());
    comment.push(1);
    let mut out = page(2, 0, 0, &[&ident]);
    out.extend(page(0, 0, 1, &[&comment, &setup()]));
    let mut seed = 0x1234_5678_u32;
    let mut random = move |n: u32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) % n
    };
    let mut pending: Vec<Vec<u8>> = Vec::new();
    let mut sequence = 2;
    for i in 0..packets {
        let mut b = Bits::new();
        b.put(0, 1);
        b.put(1, 1);
        b.put(1, 1);
        for _ in 0..channels {
            b.put(1, 1);
            b.put(120 + random(100), 8);
            b.put(120 + random(100), 8);
            for _ in 0..2 {
                let entry = random(4);
                b.put(entry >> 1, 1);
                b.put(entry & 1, 1);
            }
        }
        for _ in 0..8 {
            for _ in 0..channels {
                b.put(0, 1);
            }
            for _ in 0..channels {
                for _ in 0..16 {
                    b.put(random(2), 1);
                }
            }
        }
        pending.push(b.bytes);
        let last = i + 1 == packets;
        if pending.len() == 8 || last {
            let refs: Vec<&[u8]> = pending.iter().map(|p| &p[..]).collect();
            let granule = 128 * i as u64;
            out.extend(page(if last { 4 } else { 0 }, granule, sequence, &refs));
            sequence += 1;
            pending.clear();
        }
    }
    out
}

/// `count` silent MPEG-1 Layer III frames: 128 kbit/s, 44.1 kHz, stereo.
pub fn silent_mp3(count: usize) -> Vec<u8> {
    let mut frame = vec![0_u8; 417];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x90, 0x04]);
    frame.repeat(count)
}
