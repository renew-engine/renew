//! Hostile streams built in code: inputs crafted to cost CPU, memory or
//! time out of proportion to their size, or to move the timeline. Each
//! test pins a bound the decoder must keep.

// Test streams are small by construction; helpers fail loudly; timing
// a decode is the point of the cost tests.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::expect_used,
    clippy::disallowed_methods
)]

mod common;

use std::io::Cursor;
use std::time::{Duration, Instant};

use common::{Bits, Lcg, empty_comment, header_pages, identification, page};
use renew_vorbis::{VorbisError, VorbisReader};

const SERIAL: u32 = 7;

fn setup_start(b: &mut Bits) {
    for byte in b"\x05vorbis" {
        b.put(u32::from(*byte), 8);
    }
}

/// A codebook of `entries` entries of length `len` (complete when
/// `entries == 2^len`), with a one-bit lattice when `lattice` is set.
fn codebook(b: &mut Bits, dims: u32, entries: u32, len: u32, lattice: bool) {
    b.put(0x56_4342, 24);
    b.put(dims, 16);
    b.put(entries, 24);
    b.put(0, 1);
    b.put(0, 1);
    for _ in 0..entries {
        b.put(len - 1, 5);
    }
    if lattice {
        b.put(1, 4);
        b.put(0, 32);
        b.put(0, 32);
        b.put(0, 4);
        b.put(0, 1);
        let mut r = 1_u32;
        while u64::from(r + 1)
            .checked_pow(dims)
            .is_some_and(|p| p <= u64::from(entries))
        {
            r += 1;
        }
        for _ in 0..r {
            b.put(0, 1);
        }
    } else {
        b.put(0, 4);
    }
}

/// The rest of a setup: floor 1 with no partitions, one residue of
/// `kind` over everything in partitions of `partition`, one long mode.
fn setup_tail(b: &mut Bits, kind: u32, partition: u32, classbook: u32, book: u32) {
    b.put(0, 6);
    b.put(0, 16);
    b.put(0, 6);
    b.put(1, 16);
    b.put(0, 5);
    b.put(0, 2);
    b.put(8, 4);
    b.put(0, 6);
    b.put(kind, 16);
    b.put(0, 24);
    b.put(0xff_ffff, 24);
    b.put(partition - 1, 24);
    b.put(0, 6);
    b.put(classbook, 8);
    b.put(1, 3);
    b.put(0, 1);
    b.put(book, 8);
    b.put(0, 6);
    b.put(0, 16);
    b.put(0, 1);
    b.put(0, 1);
    b.put(0, 2);
    b.put(0, 8);
    b.put(0, 8);
    b.put(0, 8);
    b.put(0, 6);
    b.put(1, 1);
    b.put(0, 16);
    b.put(0, 16);
    b.put(0, 8);
    b.put(1, 1);
}

/// A setup with one codebook of `dims` dimensions (two one-bit entries,
/// a lattice) used for classification and values.
fn setup_with_dims(dims: u32, kind: u32, partition: u32) -> Vec<u8> {
    let mut b = Bits::new();
    setup_start(&mut b);
    b.put(0, 8);
    codebook(&mut b, dims, 2, 1, true);
    setup_tail(&mut b, kind, partition, 0, 0);
    b.bytes
}

/// Headers for `channels` channels with blocks of 256 and `2^long_exponent`.
fn headers(channels: u8, long_exponent: u8, setup: &[u8]) -> (Vec<u8>, u32) {
    let mut out = page(
        2,
        0,
        SERIAL,
        0,
        &[(&identification(channels, 44_100, 8, long_exponent), true)],
    );
    let (rest, sequence) = header_pages(SERIAL, 1, &[&empty_comment(), setup]);
    out.extend(rest);
    (out, sequence)
}

/// Long-block audio packets of `bytes` bytes each (random after a first
/// byte saying: audio, long window both sides, floor in use), packed
/// into pages with correct granules.
fn audio(
    channels: u8,
    long_exponent: u8,
    setup: &[u8],
    packets: usize,
    bytes: usize,
    first: u8,
) -> Vec<u8> {
    let (mut out, mut sequence) = headers(channels, long_exponent, setup);
    let mut rng = Lcg(99);
    let per_packet = 1_u64 << (long_exponent - 1);
    let mut granule = 0;
    let mut pending: Vec<Vec<u8>> = Vec::new();
    for i in 0..packets {
        let mut packet: Vec<u8> = (0..bytes).map(|_| rng.next() as u8).collect();
        packet[0] = first;
        if i > 0 {
            granule += per_packet;
        }
        pending.push(packet);
        let lacing: usize = pending.iter().map(|p| p.len() / 255 + 1).sum();
        if lacing + bytes / 255 + 1 > 250 || i + 1 == packets {
            let pieces: Vec<(&[u8], bool)> = pending.iter().map(|p| (&p[..], true)).collect();
            let flags = if i + 1 == packets { 4 } else { 0 };
            out.extend(page(flags, granule, SERIAL, sequence, &pieces));
            sequence += 1;
            pending.clear();
        }
    }
    out
}

fn decode_all(bytes: &[u8], cap: u64) -> (u64, Option<u64>) {
    let mut reader = VorbisReader::new(Cursor::new(bytes)).expect("the stream opens");
    let channels = usize::from(reader.info().channels);
    let mut block = vec![0.0_f32; 4096 * channels];
    let mut frames = 0;
    loop {
        let got = reader
            .read(&mut block)
            .expect("in-memory reads do not fail");
        if got == 0 || frames > cap {
            return (frames, reader.total_frames());
        }
        frames += got as u64;
    }
}

#[test]
fn huge_codebook_dimensions_cost_no_more_than_the_values_they_fill() {
    // Partitions of one value read with a 65,535-dimension book: each
    // codeword may only fill the one value its partition has room for.
    let cheap = audio(2, 13, &setup_with_dims(1, 2, 1), 6, 1100, 0b1110);
    let hostile = audio(2, 13, &setup_with_dims(65_535, 2, 1), 6, 1100, 0b1110);
    let time = |bytes: &[u8]| {
        let started = Instant::now();
        let (frames, total) = decode_all(bytes, u64::MAX);
        assert_eq!(Some(frames), total);
        started.elapsed()
    };
    let baseline = time(&cheap);
    let hostile_time = time(&hostile);
    assert!(
        hostile_time < baseline * 20 + Duration::from_millis(200),
        "a {} byte stream took {hostile_time:?} (the same stream with a one-dimension book: {baseline:?})",
        hostile.len()
    );
}

#[test]
fn pages_claiming_lost_audio_cannot_multiply_the_output() {
    // Every page skips a sequence number and claims a minute more audio,
    // though no bytes were lost between them.
    let setup = setup_with_dims(1, 1, 16);
    let (mut bytes, _) = headers(2, 13, &setup);
    let packet = [0b0110_u8];
    let mut granule = 0;
    let mut sequence = 2;
    for _ in 0..40 {
        granule += 44_100 * 60;
        bytes.extend(page(
            0,
            granule,
            SERIAL,
            sequence,
            &[(&packet, true), (&packet, true)],
        ));
        sequence += 2;
    }
    let (frames, _) = decode_all(&bytes, u64::MAX);
    // Real Vorbis tops out near 2,000 frames per byte (one-byte packets of
    // long blocks); silence for lost pages may not exceed what the lost
    // bytes could have held.
    assert!(
        frames <= 2048 * bytes.len() as u64,
        "{} bytes decoded to {frames} frames",
        bytes.len()
    );
}

#[test]
fn whole_stream_decoding_refuses_past_its_limit_by_name() {
    // One-byte packets of 8192-sample blocks: about 4,096 frames each.
    let setup = setup_with_dims(1, 1, 16);
    let bytes = audio(2, 13, &setup, 300, 1, 0b0110);
    let decoded = renew_vorbis::decode(&bytes).expect("well within the default limit");
    let frames = decoded.samples.len() / 2;
    assert!(frames > 1_000_000);
    assert_eq!(
        renew_vorbis::decode_limited(&bytes, 100_000).err(),
        Some(VorbisError::TooLong { limit: 100_000 })
    );
    assert!(renew_vorbis::decode_limited(&bytes, decoded.samples.len()).is_ok());
}

#[test]
fn junk_after_the_last_page_costs_time_in_proportion_to_its_size() {
    let setup = setup_with_dims(1, 1, 16);
    let base = audio(2, 13, &setup, 10, 1, 0b0110);
    // Fake page headers claiming full pages, failing their checksums.
    let mut fake = b"OggS".to_vec();
    fake.extend_from_slice(&[0; 22]);
    fake.push(255);
    fake.extend_from_slice(&[255; 255]);
    let open = |kib: usize| {
        let mut bytes = base.clone();
        while bytes.len() < base.len() + kib * 1024 {
            bytes.extend_from_slice(&fake);
        }
        let started = Instant::now();
        let reader = VorbisReader::new(Cursor::new(&bytes[..])).expect("opens");
        assert_eq!(reader.total_frames(), Some(36_864));
        started.elapsed()
    };
    let small = open(64);
    let large = open(512);
    // Eight times the junk may cost about eight times as long, not 64.
    assert!(
        large < small * 24 + Duration::from_millis(250),
        "64 KiB of junk: {small:?}; 512 KiB: {large:?}"
    );
}

#[test]
fn fake_pages_of_the_streams_own_serial_cost_a_bounded_time() {
    // The worst junk tail: page headers carrying this stream's serial and
    // claiming full bodies, so each one is checksummed before it fails.
    let setup = setup_with_dims(1, 1, 16);
    let base = audio(2, 13, &setup, 10, 1, 0b0110);
    let mut fake = b"OggS".to_vec();
    fake.extend_from_slice(&[0; 10]);
    fake.extend_from_slice(&SERIAL.to_le_bytes());
    fake.extend_from_slice(&[0; 8]);
    fake.push(255);
    fake.extend_from_slice(&[255; 255]);
    let mut bytes = base.clone();
    while bytes.len() < base.len() + 4 * 1024 * 1024 {
        bytes.extend_from_slice(&fake);
    }
    let started = Instant::now();
    let reader = VorbisReader::new(Cursor::new(&bytes[..])).expect("opens");
    let elapsed = started.elapsed();
    let _ = reader.total_frames();
    assert!(elapsed < Duration::from_secs(10), "open took {elapsed:?}");
    eprintln!("4 MiB of fake pages with the stream's serial: open took {elapsed:?}");
}

#[test]
fn explicit_value_tables_draw_on_the_table_budget() {
    // 65,536 entries of 64 dimensions with explicit values: four million
    // values, past the table budget.
    let entries = 1_u32 << 16;
    let dims = 64;
    let mut b = Bits::new();
    setup_start(&mut b);
    b.put(0, 8);
    b.put(0x56_4342, 24);
    b.put(dims, 16);
    b.put(entries, 24);
    b.put(1, 1); // ordered
    b.put(15, 5); // first length 16
    b.put(entries, 17); // every entry that length
    b.put(2, 4);
    b.put(0, 32);
    b.put(0, 32);
    b.put(0, 4);
    b.put(0, 1);
    for _ in 0..u64::from(entries) * u64::from(dims) {
        b.put(0, 1);
    }
    setup_tail(&mut b, 1, 16, 0, 0);
    let bytes = audio(1, 11, &b.bytes, 4, 4, 0b0110);
    assert_eq!(
        VorbisReader::new(Cursor::new(&bytes[..])).unwrap_err(),
        VorbisError::SetupTooLarge
    );
}

#[test]
fn a_buffer_smaller_than_a_frame_is_refused_not_mistaken_for_the_end() {
    let setup = setup_with_dims(1, 1, 16);
    let bytes = audio(2, 13, &setup, 10, 1, 0b0110);
    let mut reader = VorbisReader::new(Cursor::new(&bytes[..])).expect("opens");
    assert_eq!(
        reader.read(&mut [0.0; 1]),
        Err(VorbisError::OutputTooSmall { needed: 2, got: 1 })
    );
    assert_eq!(reader.read(&mut [0.0; 2]).expect("reads"), 1);
}

/// The byte ranges of the pages in `bytes`.
fn pages_of(bytes: &[u8]) -> Vec<(usize, usize)> {
    let starts: Vec<usize> = bytes
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"OggS")
        .map(|(i, _)| i)
        .collect();
    starts
        .iter()
        .enumerate()
        .map(|(i, &s)| (s, starts.get(i + 1).copied().unwrap_or(bytes.len())))
        .collect()
}

fn without_page(bytes: &[u8], index: usize) -> Vec<u8> {
    let (start, end) = pages_of(bytes)[index];
    let mut out = bytes[..start].to_vec();
    out.extend_from_slice(&bytes[end..]);
    out
}

#[test]
fn a_lost_first_or_next_to_last_page_keeps_the_timeline() {
    // Small pages: one packet each, so every page carries a granule.
    let setup = setup_with_dims(1, 1, 16);
    let (mut bytes, mut sequence) = headers(2, 11, &setup);
    let packets = 12;
    let mut granule = 0;
    for i in 0..packets {
        if i > 0 {
            granule += 1024;
        }
        let last = i + 1 == packets;
        bytes.extend(page(
            if last { 4 } else { 0 },
            granule,
            SERIAL,
            sequence,
            &[(&[0b0110_u8, 0x5a, 0xa5][..], true)],
        ));
        sequence += 1;
    }
    let (frames, total) = decode_all(&bytes, u64::MAX);
    assert_eq!(Some(frames), total);
    let header_pages = pages_of(&headers(2, 11, &setup).0).len();
    let all = pages_of(&bytes).len();
    for lost in [header_pages, all - 2] {
        let damaged = without_page(&bytes, lost);
        let (got, stated) = decode_all(&damaged, u64::MAX);
        assert_eq!(stated, total, "page {lost} lost: the stated length");
        assert_eq!(got, frames, "page {lost} lost: the decoded length");
    }
}
