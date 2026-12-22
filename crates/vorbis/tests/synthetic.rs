//! Streams built in code: a small but complete Vorbis setup (floor 1,
//! residue 2, coupling, short and long blocks) packed into Ogg pages, to
//! check lengths, trimming, seeking and resilience without any files.

// Test streams are small by construction; helpers fail loudly; decoded
// samples are compared bit for bit on purpose.
#![allow(
    clippy::cast_possible_truncation,
    clippy::expect_used,
    clippy::too_many_lines,
    clippy::float_cmp,
    clippy::similar_names
)]

use std::io::Cursor;

mod common;

use common::{Bits, Lcg, page, reseal};
use renew_vorbis::{Header, VorbisError, VorbisReader};

const SHORT: u64 = 64;
const LONG: u64 = 256;

fn identification() -> Vec<u8> {
    let mut p = vec![1];
    p.extend_from_slice(b"vorbis");
    p.extend_from_slice(&0_u32.to_le_bytes());
    p.push(2);
    p.extend_from_slice(&8000_u32.to_le_bytes());
    p.extend_from_slice(&[0; 12]);
    p.push(0x86); // short 2^6, long 2^8
    p.push(1);
    p
}

fn comment() -> Vec<u8> {
    let mut p = vec![3];
    p.extend_from_slice(b"vorbis");
    p.extend_from_slice(&9_u32.to_le_bytes());
    p.extend_from_slice(b"synthetic");
    p.extend_from_slice(&1_u32.to_le_bytes());
    p.extend_from_slice(&10_u32.to_le_bytes());
    p.extend_from_slice(b"TITLE=test");
    p.push(1);
    p
}

fn float32(sign: bool, mantissa: u32, exponent: u32) -> u32 {
    (u32::from(sign) << 31) | (exponent << 21) | mantissa
}

fn setup_prefix() -> Bits {
    let mut b = Bits::new();
    for byte in b"\x05vorbis" {
        b.put(u32::from(*byte), 8);
    }
    b.put(2, 8); // three codebooks
    // Book 0: two scalar entries of length 1.
    b.put(0x56_4342, 24);
    b.put(1, 16);
    b.put(2, 24);
    b.put(0, 1);
    b.put(0, 1);
    b.put(0, 5);
    b.put(0, 5);
    b.put(0, 4);
    // Book 1: a one-dimensional lattice giving -0.25 and +0.25.
    b.put(0x56_4342, 24);
    b.put(1, 16);
    b.put(2, 24);
    b.put(0, 1);
    b.put(0, 1);
    b.put(0, 5);
    b.put(0, 5);
    b.put(1, 4);
    b.put(float32(true, 1, 786), 32);
    b.put(float32(false, 1, 787), 32);
    b.put(0, 4); // one bit per value
    b.put(0, 1);
    b.put(0, 1);
    b.put(1, 1);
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
    // One time-domain placeholder.
    b.put(0, 6);
    b.put(0, 16);
    // One floor 1: one partition of class 0 (two values from book 2).
    b.put(0, 6);
    b.put(1, 16);
    b.put(1, 5);
    b.put(0, 4);
    b.put(1, 3);
    b.put(0, 2);
    b.put(3, 8);
    b.put(0, 2); // multiplier 1
    b.put(5, 4); // range bits
    b.put(8, 5);
    b.put(20, 5);
    // One residue 2 over 256 values in partitions of 16.
    b.put(0, 6);
    b.put(2, 16);
    b.put(0, 24);
    b.put(256, 24);
    b.put(15, 24);
    b.put(0, 6);
    b.put(0, 8);
    b.put(1, 3);
    b.put(0, 1);
    b.put(1, 8);
    b
}

fn setup() -> Vec<u8> {
    let mut b = setup_prefix();
    // One mapping coupling channel 1 to channel 0.
    b.put(0, 6);
    b.put(0, 16);
    b.put(0, 1);
    b.put(1, 1);
    b.put(0, 8);
    b.put(0, 1);
    b.put(1, 1);
    b.put(0, 2);
    b.put(0, 8);
    b.put(0, 8);
    b.put(0, 8);
    // Two modes: short and long.
    b.put(1, 6);
    for long in [0, 1] {
        b.put(long, 1);
        b.put(0, 16);
        b.put(0, 16);
        b.put(0, 8);
    }
    b.put(1, 1);
    b.bytes
}

fn audio_packet(
    rng: &mut Lcg,
    long: bool,
    previous_long: bool,
    next_long: bool,
    pad: usize,
) -> Vec<u8> {
    let mut b = Bits::new();
    b.put(0, 1);
    b.put(u32::from(long), 1);
    if long {
        b.put(u32::from(previous_long), 1);
        b.put(u32::from(next_long), 1);
    }
    for _ in 0..2 {
        b.put(1, 1);
        b.put(120 + rng.below(100), 8);
        b.put(120 + rng.below(100), 8);
        for _ in 0..2 {
            let entry = rng.below(4);
            b.put(entry >> 1, 1);
            b.put(entry & 1, 1);
        }
    }
    let half = if long { LONG / 2 } else { SHORT / 2 };
    for _ in 0..(half * 2 / 16) {
        b.put(0, 1);
        for _ in 0..16 {
            b.put(rng.below(2), 1);
        }
    }
    let mut bytes = b.bytes;
    bytes.resize(bytes.len() + pad, 0);
    bytes
}

struct Built {
    bytes: Vec<u8>,
    /// Frames the stream should yield.
    frames: u64,
}

/// A stream of `count` audio packets. `start_trim` frames are marked for
/// discarding at the start and `end_trim` at the end. Every seventh
/// packet is padded past 255 bytes and split across two pages.
fn build(count: usize, start_trim: u64, end_trim: u64, seed: u64) -> Built {
    let serial = 0x5eed;
    let mut rng = Lcg(seed);
    let pattern = |i: usize| (i / 3) % 3 != 1;
    let mut out = page(2, 0, serial, 0, &[(&identification(), true)]);
    let mut sequence = 1;
    let headers = [comment(), setup()];
    out.extend(page(
        0,
        0,
        serial,
        sequence,
        &[(&headers[0], true), (&headers[1], true)],
    ));
    sequence += 1;

    // Positions: the first packet ends at frame 0.
    let mut ends = Vec::with_capacity(count);
    let mut position: u64 = 0;
    for i in 0..count {
        if i > 0 {
            let previous = if pattern(i - 1) { LONG } else { SHORT };
            let current = if pattern(i) { LONG } else { SHORT };
            position += previous / 4 + current / 4;
        }
        ends.push(position);
    }
    let total = position;
    let mut on_page: Vec<(Vec<u8>, bool)> = Vec::new();
    let flush = |out: &mut Vec<u8>,
                 on_page: &mut Vec<(Vec<u8>, bool)>,
                 granule: u64,
                 flags: u8,
                 sequence: &mut u32| {
        let pieces: Vec<(&[u8], bool)> = on_page.iter().map(|(b, e)| (&b[..], *e)).collect();
        out.extend(page(flags, granule, serial, *sequence, &pieces));
        *sequence += 1;
        on_page.clear();
    };
    let mut continued = false;
    for i in 0..count {
        let long = pattern(i);
        let previous_long = i > 0 && pattern(i - 1);
        let next_long = i + 1 < count && pattern(i + 1);
        let pad = if i % 7 == 3 { 600 } else { 0 };
        let packet = audio_packet(&mut rng, long, previous_long, next_long, pad);
        let granule_here = ends[i].saturating_sub(start_trim);
        if pad > 0 {
            // Split: the first 510 bytes end this page unfinished.
            on_page.push((packet[..510].to_vec(), false));
            let flags = u8::from(continued);
            let granule = on_page
                .iter()
                .rposition(|(_, e)| *e)
                .map_or(u64::MAX, |_| granule_here_before(&ends, i, start_trim));
            flush(&mut out, &mut on_page, granule, flags, &mut sequence);
            continued = true;
            on_page.push((packet[510..].to_vec(), true));
        } else {
            on_page.push((packet, true));
        }
        let last = i + 1 == count;
        if on_page.len() >= 6 || last {
            let flags = u8::from(continued) | if last { 4 } else { 0 };
            let granule = if last {
                total - start_trim - end_trim
            } else {
                granule_here
            };
            flush(&mut out, &mut on_page, granule, flags, &mut sequence);
            continued = false;
        }
    }
    Built {
        bytes: out,
        frames: total - start_trim - end_trim,
    }
}

/// The granule after packet `i - 1`, shifted for a start trim.
fn granule_here_before(ends: &[u64], i: usize, start_trim: u64) -> u64 {
    ends[i - 1] - start_trim
}

fn decode(bytes: &[u8]) -> (Vec<f32>, Option<u64>) {
    let mut reader = VorbisReader::new(Cursor::new(bytes)).expect("the stream opens");
    let total = reader.total_frames();
    let mut out = Vec::new();
    let mut block = [0.0_f32; 2 * 333];
    loop {
        let frames = reader.read(&mut block).expect("the stream reads");
        if frames == 0 {
            return (out, total);
        }
        out.extend_from_slice(&block[..frames * 2]);
    }
}

#[test]
fn lengths_follow_the_granule_positions() {
    for (start_trim, end_trim) in [(0, 0), (0, 37), (20, 0), (13, 5)] {
        let built = build(200, start_trim, end_trim, 7);
        let (samples, total) = decode(&built.bytes);
        assert_eq!(total, Some(built.frames), "trims {start_trim} {end_trim}");
        assert_eq!(
            samples.len() as u64,
            built.frames * 2,
            "trims {start_trim} {end_trim}"
        );
        assert!(samples.iter().all(|s| s.is_finite()));
        assert!(
            samples.iter().any(|&s| s != 0.0),
            "the stream is not silent"
        );
    }
}

#[test]
fn trimming_the_start_drops_exactly_the_marked_frames() {
    let untrimmed = decode(&build(60, 0, 0, 3).bytes).0;
    let trimmed = decode(&build(60, 20, 0, 3).bytes).0;
    assert_eq!(&untrimmed[40..], &trimmed[..]);
}

#[test]
fn seeking_lands_on_the_same_frames_as_a_linear_decode() {
    // Large enough that seeking bisects rather than scanning.
    let built = build(3000, 0, 11, 11);
    assert!(built.bytes.len() > 100_000);
    let (linear, _) = decode(&built.bytes);
    let mut reader = VorbisReader::new(Cursor::new(&built.bytes[..])).expect("opens");
    let frames = built.frames as usize;
    let mut rng = Lcg(99);
    let mut targets: Vec<usize> = (0..40).map(|_| rng.below(frames as u32) as usize).collect();
    targets.extend([0, 1, 47, frames - 1, frames / 2]);
    for target in targets {
        reader.seek(target as u64).expect("seeks");
        assert_eq!(reader.position(), target as u64);
        let mut block = [0.0_f32; 2 * 100];
        let got = reader.read(&mut block).expect("reads");
        let want = (frames - target).min(100);
        assert_eq!(got, want, "frames read after seeking to {target}");
        assert_eq!(
            &block[..got * 2],
            &linear[target * 2..(target + got) * 2],
            "seek to {target}"
        );
    }
    reader.seek(frames as u64 + 10).expect("seeks past the end");
    assert_eq!(reader.position(), frames as u64);
    assert_eq!(reader.read(&mut [0.0; 8]).expect("reads"), 0);
}

#[test]
fn tags_and_format_are_reported() {
    let built = build(10, 0, 0, 1);
    let reader = VorbisReader::new(Cursor::new(&built.bytes[..])).expect("opens");
    assert_eq!(reader.info().channels, 2);
    assert_eq!(reader.info().sample_rate, 8000);
    assert_eq!(reader.info().blocksize_short, 64);
    assert_eq!(reader.info().blocksize_long, 256);
    assert_eq!(reader.comments().vendor, "synthetic");
    assert_eq!(reader.comments().get("title"), Some("test"));
}

#[test]
fn streams_that_are_not_vorbis_are_refused_by_name() {
    assert_eq!(
        VorbisReader::new(Cursor::new(&[0_u8; 1000][..])).unwrap_err(),
        VorbisError::NotOgg
    );
    let other = page(2, 0, 1, 0, &[(b"OpusHead....", true)]);
    let mut bytes = other.clone();
    bytes.extend(page(0, 100, 1, 1, &[(b"data", true)]));
    assert_eq!(
        VorbisReader::new(Cursor::new(&bytes[..])).unwrap_err(),
        VorbisError::NoVorbisStream
    );
    let only_identification = page(2, 0, 5, 0, &[(&identification(), true)]);
    assert_eq!(
        VorbisReader::new(Cursor::new(&only_identification[..])).unwrap_err(),
        VorbisError::MissingHeader {
            header: Header::Comment
        }
    );
    let mut bad_setup = page(2, 0, 5, 0, &[(&identification(), true)]);
    let mut setup = setup();
    setup[9] ^= 0xff; // break the first codebook's sync pattern
    bad_setup.extend(page(0, 0, 5, 1, &[(&comment(), true), (&setup, true)]));
    assert_eq!(
        VorbisReader::new(Cursor::new(&bad_setup[..])).unwrap_err(),
        VorbisError::CodebookSync { book: 0 }
    );
}

#[test]
fn damaged_streams_never_panic_and_stay_bounded() {
    let built = build(120, 0, 0, 5);
    // The header pages: identification, then comment and setup.
    let headers_end = built
        .bytes
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"OggS")
        .nth(2)
        .map_or(built.bytes.len(), |(i, _)| i);
    let rounds = std::env::var("RENEW_FUZZ_ROUNDS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(600_u32);
    let mut rng = Lcg(2024);
    for round in 0..rounds {
        let mut bytes = built.bytes.clone();
        let edits = 1 + rng.below(8);
        // A third of the rounds damage only the headers.
        let span = if round % 3 == 1 {
            headers_end
        } else {
            bytes.len()
        };
        for _ in 0..edits {
            let at = rng.below(span.min(bytes.len()) as u32) as usize;
            match rng.below(4) {
                0 => bytes[at] ^= 1 << rng.below(8),
                1 => bytes[at] = rng.next() as u8,
                2 => bytes.truncate(at.max(1)),
                _ => {
                    let junk: Vec<u8> = (0..rng.below(64)).map(|_| rng.next() as u8).collect();
                    bytes.splice(at..at, junk);
                }
            }
            if bytes.is_empty() {
                break;
            }
        }
        if round % 3 != 2 {
            reseal(&mut bytes);
        }
        let Ok(mut reader) = VorbisReader::new(Cursor::new(&bytes[..])) else {
            continue;
        };
        let mut block = [0.0_f32; 512];
        let mut total = 0_u64;
        loop {
            let frames = reader
                .read(&mut block)
                .expect("in-memory reads do not fail");
            assert!(
                block[..frames * usize::from(reader.info().channels)]
                    .iter()
                    .all(|s| s.is_finite())
            );
            total += frames as u64;
            if frames == 0 {
                break;
            }
            assert!(total < 10_000_000, "round {round}: output does not end");
        }
        for _ in 0..3 {
            let target = u64::from(rng.below(40_000));
            reader.seek(target).expect("in-memory seeks do not fail");
            let _ = reader
                .read(&mut block)
                .expect("in-memory reads do not fail");
        }
    }
}

#[test]
fn a_lost_page_becomes_silence_and_the_timeline_holds() {
    let built = build(400, 0, 9, 21);
    let pages: Vec<usize> = built
        .bytes
        .windows(4)
        .enumerate()
        .filter(|(_, w)| *w == b"OggS")
        .map(|(i, _)| i)
        .collect();
    let lost = pages.len() / 2;
    let mut damaged = built.bytes[..pages[lost]].to_vec();
    damaged.extend_from_slice(&built.bytes[pages[lost + 1]..]);

    let (original, total) = decode(&built.bytes);
    let (recovered, recovered_total) = decode(&damaged);
    assert_eq!(recovered_total, total);
    assert_eq!(
        recovered.len(),
        original.len(),
        "the length survives the loss"
    );
    let first = original
        .iter()
        .zip(&recovered)
        .position(|(a, b)| a != b)
        .expect("something was lost");
    let last = original
        .iter()
        .zip(&recovered)
        .rposition(|(a, b)| a != b)
        .expect("something was lost");
    assert!(
        recovered[first..=last].iter().all(|&s| s == 0.0),
        "the gap is silent"
    );
    assert!(last - first < 2 * 2000, "the gap spans about the lost page");

    // Seeking into and past the gap lands on the same timeline.
    let mut reader = VorbisReader::new(Cursor::new(&damaged[..])).expect("opens");
    for target in [first / 2 - 10, first / 2 + 5, last / 2 + 40] {
        reader.seek(target as u64).expect("seeks");
        let mut block = [0.0_f32; 2 * 64];
        let got = reader.read(&mut block).expect("reads");
        assert_eq!(got, 64);
        let expected = &recovered[target * 2..target * 2 + 128];
        // Before the gap and after it the seek agrees with the linear
        // decode; inside it, both are silence or the seek primes from a
        // page after the gap.
        if target * 2 + 128 < first || target * 2 > last {
            assert_eq!(&block[..], expected, "seek to {target}");
        }
    }
}

/// The synthetic stream's decoded output, recorded once the decoder
/// matched reference decodes of real files: this pins floor 1, residue 2,
/// coupling, the transform and the windows without any files.
#[test]
fn the_synthetic_stream_decodes_to_the_recorded_output() {
    let (samples, _) = decode(&build(60, 0, 0, 3).bytes);
    let energy: f64 = samples.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
    let checksum: f64 = samples
        .iter()
        .enumerate()
        .map(|(i, &x)| f64::from(x) * (f64::from((i % 89) as u32) + 1.0))
        .sum();
    let expected = (1.738_329_326_970_581_3e1, -3.193_680_087_106_622_5e2);
    let close = |a: f64, b: f64| (a - b).abs() <= 1e-5 * b.abs().max(1e-3);
    assert!(
        close(energy, expected.0) && close(checksum, expected.1),
        "energy {energy:e}, checksum {checksum:e}"
    );
}

#[test]
fn packet_decoder_checks_the_mapping_and_honours_separate_submaps() {
    use renew_vorbis::PacketDecoder;
    let open = |kind, angle, reserved, assigned, floor, residue, framing| {
        let mut b = setup_prefix();
        b.put(0, 6); // one mapping
        b.put(kind, 16);
        b.put(1, 1);
        b.put(1, 4); // two submaps
        b.put(1, 1); // coupling
        b.put(0, 8);
        b.put(0, 1);
        b.put(angle, 1);
        b.put(reserved, 2);
        b.put(0, 4);
        b.put(assigned, 4);
        for _ in 0..2 {
            b.put(0, 8);
            b.put(floor, 8);
            b.put(residue, 8);
        }
        b.put(0, 6); // one short mode
        b.put(0, 1);
        b.put(0, 16);
        b.put(0, 16);
        b.put(0, 8);
        b.put(framing, 1);
        PacketDecoder::new(&identification(), &comment(), &b.bytes)
    };
    for (fields, reason) in [
        ([1, 1, 0, 1, 0, 0], "mapping type"),
        ([0, 0, 0, 1, 0, 0], "coupling"),
        ([0, 1, 1, 1, 0, 0], "reserved"),
        ([0, 1, 0, 2, 0, 0], "missing submap"),
        ([0, 1, 0, 1, 1, 0], "missing floor"),
        ([0, 1, 0, 1, 0, 1], "missing residue"),
    ] {
        let [kind, angle, reserved, assigned, floor, residue] = fields;
        let error = open(kind, angle, reserved, assigned, floor, residue, 1).unwrap_err();
        assert!(
            matches!(error,VorbisError::InvalidMapping{mapping:0,reason:msg} if msg.contains(reason)),
            "{error}"
        );
    }
    assert_eq!(
        open(0, 1, 0, 1, 0, 0, 0).unwrap_err(),
        VorbisError::FramingBit {
            header: Header::Setup
        }
    );
    let mut decoder = open(0, 1, 0, 1, 0, 0, 1).expect("two submaps");
    assert_eq!(decoder.decode(&[0]), 0);
    assert_eq!(decoder.decode(&[0]), 32);
    assert!(format!("{decoder:?}").contains("frames: 32"));
    assert_eq!(decoder.channel(0), &[0.0; 32]);
    assert_eq!(decoder.channel(1), &[0.0; 32]);
}

fn headers() -> Vec<u8> {
    let mut bytes = page(2, 0, 42, 0, &[(&identification(), true)]);
    bytes.extend(page(0, 0, 42, 1, &[(&comment(), true), (&setup(), true)]));
    bytes
}

#[test]
fn single_audio_page_trims_at_the_end_and_keeps_the_reader_position() {
    let mut bytes = headers();
    bytes.extend(page(4, 17, 42, 2, &[(&[0], true), (&[0], true)]));
    let mut reader = VorbisReader::new(Cursor::new(&bytes)).expect("opens");
    assert_eq!(reader.serial(), 42);
    assert!(format!("{reader:?}").contains("serial: 42"));
    assert_eq!(reader.total_frames(), Some(17));
    assert_eq!(reader.read(&mut [0.; 6]), Ok(3));
    assert_eq!(reader.position(), 3);
    assert_eq!(reader.read(&mut [0.; 64]), Ok(14));
    assert_eq!(reader.position(), 17);
    assert_eq!(reader.into_inner().into_inner(), &bytes);
}

#[test]
fn lost_audio_is_seekable_and_position_advances_through_silence() {
    let mut bytes = headers();
    bytes.extend(page(4, 64, 42, 3, &[(&[0], true), (&[0], true)]));
    let mut reader = VorbisReader::new(Cursor::new(&bytes)).expect("opens");
    let mut samples = [1.; 12];
    assert_eq!(reader.read(&mut samples), Ok(6));
    assert_eq!(samples, [0.; 12]);
    assert_eq!(reader.position(), 6);
    reader.seek(28).expect("into missing audio");
    assert_eq!(reader.position(), 28);
    assert_eq!(reader.read(&mut samples), Ok(6));
    assert_eq!(reader.position(), 34);
}

#[test]
fn absent_granules_do_not_bypass_the_whole_decode_limit() {
    let mut bytes = headers();
    bytes.extend(page(4, u64::MAX, 42, 2, &[(&[0], true), (&[0], true)]));
    let mut reader = VorbisReader::new(Cursor::new(&bytes)).expect("opens");
    assert_eq!(reader.total_frames(), None);
    assert_eq!(reader.position(), 0);
    assert_eq!(reader.read(&mut [0.; 128]), Ok(32));
    assert_eq!(reader.position(), 32);
    assert_eq!(
        renew_vorbis::decode_limited(&bytes, 63).unwrap_err(),
        VorbisError::TooLong { limit: 63 }
    );
}

#[test]
fn missing_and_oversized_headers_are_distinct_even_with_another_packet_after() {
    let id = page(2, 0, 42, 0, &[(&identification(), true)]);
    let mut bytes = id.clone();
    bytes.extend(page(0, 0, 42, 1, &[(&comment(), true)]));
    let error = |bytes: &[u8]| VorbisReader::new(Cursor::new(bytes)).unwrap_err();
    assert_eq!(
        error(&bytes),
        VorbisError::MissingHeader {
            header: Header::Setup
        }
    );
    let body = vec![0; 255 * 255];
    let count = renew_vorbis::MAX_PACKET_BYTES / body.len() + 1;
    let mut oversized = Vec::new();
    for i in 0..count {
        oversized.extend(page(
            u8::from(i > 0),
            u64::MAX,
            42,
            2 + i as u32,
            &[(&body, false)],
        ));
    }
    bytes.extend_from_slice(&oversized);
    assert_eq!(error(&bytes), VorbisError::PacketTooLarge);
    let tail = page(1, 0, 42, 2 + count as u32, &[(&[], true), (&setup(), true)]);
    bytes.extend_from_slice(&tail);
    assert_eq!(error(&bytes), VorbisError::PacketTooLarge);
    let mut long_comment = id;
    long_comment.extend_from_slice(&oversized);
    long_comment.extend_from_slice(&tail);
    assert_eq!(error(&long_comment), VorbisError::PacketTooLarge);
}

#[test]
fn a_long_run_without_granules_is_decodable_and_seekable() {
    let mut bytes = headers();
    // More than the 1024-packet scan limit, with no known anchor.
    // The total length is unknown, even when seeking through the tail.
    let packets = vec![(&[0_u8][..], true); 205];
    for i in 0..5 {
        bytes.extend(page(0, u64::MAX, 42, i + 2, &packets));
    }
    bytes.resize(bytes.len() + 80_000, 0);
    let mut reader = VorbisReader::new(Cursor::new(&bytes)).expect("opens");
    assert_eq!(reader.total_frames(), None);
    reader.seek(64).expect("from first page");
    assert_eq!(reader.read(&mut [0.; 64]), Ok(32));
    assert_eq!(reader.position(), 96);
}

#[test]
fn damaged_seek_anchors_fall_back_to_the_first_good_page() {
    // Packets with the header bit set cannot prime the audio decoder.
    // A chain of them must not trap a seek walking backwards, even if
    // all granule positions before the last page look usable.
    for count in [1, 68] {
        let mut bytes = headers();
        bytes.extend(page(0, 0, 42, 2, &[(&[0], true)]));
        for n in 0..count {
            bytes.extend(page(0, u64::from(n), 42, 3 + n, &[(&[1], true)]));
        }
        bytes.extend(page(4, 128, 42, 3 + count, &[(&[0_u8][..], true); 4]));
        let mut reader = VorbisReader::new(Cursor::new(&bytes)).expect("opens");
        reader.seek(80).expect("fallback");
        assert_eq!(reader.read(&mut [0.; 128]), Ok(48));
        assert_eq!(reader.position(), 128);
    }
}

#[test]
fn recovery_without_a_decodable_anchor_does_not_invent_silence() {
    for count in [1, 1025] {
        let mut bytes = headers();
        bytes.extend(page(0, u64::MAX, 42, 2, &[(&[0], true)]));
        for n in 0..count {
            bytes.extend(page(0, u64::MAX, 42, 4 + n, &[(&[1], true)]));
        }
        // Two short blocks after a gap contribute only their overlap.
        bytes.extend(page(4, u64::MAX, 42, 4 + count, &[(&[0_u8][..], true); 2]));
        let mut reader = VorbisReader::new(Cursor::new(&bytes)).expect("opens");
        assert_eq!(reader.read(&mut [0.; 128]), Ok(32));
        assert_eq!(reader.position(), 32);
    }
}

#[test]
fn tail_search_and_seeking_ignore_unanchored_pages_at_chunk_boundaries() {
    // The last 64 KiB start at an unanchored page. Its predecessor,
    // a known audio page, bounds the stream. Seeking before that page
    // must not assign the anchor to a gap in the middle.
    let mut bytes = headers();
    let start = bytes.len();
    bytes.extend(page(0, 0, 42, 2, &[(&[0], true)]));
    bytes.resize(start + 85 * 1024, 0);
    // A plausible seek point, but in another logical stream.
    bytes.extend(page(2, 48, 77, 0, &[(&[0], true)]));
    bytes.resize(start + 96 * 1024, 0);
    bytes.extend(page(0, u64::MAX, 42, 3, &[(&[1], true)]));
    bytes.extend(page(0, 128, 42, 4, &[(&[0_u8][..], true); 4]));
    let last = bytes.len();
    bytes.extend(page(4, u64::MAX, 42, 5, &[(&[1], true)]));
    bytes.extend(page(4, 9999, 77, 1, &[(&[0], true)]));
    bytes.resize(last + 65536, 0);
    let mut reader = VorbisReader::new(Cursor::new(&bytes)).expect("opens");
    assert_eq!(reader.total_frames(), Some(128));
    reader.seek(64).expect("seek before anchor");
    let mut out = [1.; 256];
    assert_eq!(reader.read(&mut out), Ok(64));
    assert_eq!(out[..128], [0.; 128]);
    assert_eq!(out[128..], [1.; 128]);
}
