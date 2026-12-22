//! Streams built in code: tags, information frames, gapless trimming,
//! junk, mid-stream changes, free format, and a seeded sweep of damaged
//! input that must never panic.

// Helpers outside the test functions fail loudly on a malformed fixture,
// and byte assembly truncates on purpose.
#![allow(clippy::expect_used, clippy::cast_possible_truncation)]

use std::io::Cursor;

use renew_mp3::{FrameDecoder, Mp3Error, Mp3Reader, MpegVersion, decode};

/// MPEG-1 Layer III, 128 kbit/s, 44.1 kHz, no CRC, unpadded: 417 bytes.
const STEREO_128: [u8; 4] = [0xFF, 0xFB, 0x90, 0x04];
/// The same in mono.
const MONO_128: [u8; 4] = [0xFF, 0xFB, 0x90, 0xC4];
/// MPEG-1 at 48 kHz, 128 kbit/s, stereo: 384 bytes.
const STEREO_48K: [u8; 4] = [0xFF, 0xFB, 0x94, 0x04];
/// MPEG-2 Layer III, 64 kbit/s, 22.05 kHz, mono.
const LSF_MONO: [u8; 4] = [0xFF, 0xF3, 0x80, 0xC4];

/// A frame whose side information and main data are all zero: silence.
fn silent(header: [u8; 4]) -> Vec<u8> {
    let len = renew_mp3::FrameHeader::parse(header)
        .and_then(|h| h.frame_bytes())
        .expect("fixed-rate header");
    let mut frame = vec![0u8; len];
    frame[..4].copy_from_slice(&header);
    frame
}

fn frames(header: [u8; 4], n: usize) -> Vec<u8> {
    (0..n).flat_map(|_| silent(header)).collect()
}

/// An "Info" frame with a LAME tag giving `count` frames, delay and padding.
fn info_frame(count: u32, delay: u16, padding: u16) -> Vec<u8> {
    let mut frame = silent(STEREO_128);
    let at = 4 + 32;
    frame[at..at + 4].copy_from_slice(b"Info");
    frame[at + 4..at + 8].copy_from_slice(&1u32.to_be_bytes());
    frame[at + 8..at + 12].copy_from_slice(&count.to_be_bytes());
    let lame = at + 12;
    frame[lame..lame + 9].copy_from_slice(b"LAME3.100");
    frame[lame + 21] = (delay >> 4) as u8;
    frame[lame + 22] = ((delay & 15) << 4) as u8 | (padding >> 8) as u8;
    frame[lame + 23] = (padding & 0xFF) as u8;
    frame
}

fn id3v2(body: usize, footer: bool) -> Vec<u8> {
    let mut tag = vec![b'I', b'D', b'3', 4, 0, if footer { 0x10 } else { 0 }];
    tag.extend([
        (body >> 21) as u8 & 0x7F,
        (body >> 14) as u8 & 0x7F,
        (body >> 7) as u8 & 0x7F,
        body as u8 & 0x7F,
    ]);
    tag.extend(std::iter::repeat_n(0xFFu8, body));
    if footer {
        tag.extend([b'3', b'D', b'I', 4, 0, 0x10]);
        tag.extend([
            (body >> 21) as u8 & 0x7F,
            (body >> 14) as u8 & 0x7F,
            (body >> 7) as u8 & 0x7F,
            body as u8 & 0x7F,
        ]);
    }
    tag
}

#[test]
fn tags_at_both_ends_and_in_the_middle_are_skipped() {
    let mut stream = id3v2(300, true);
    stream.extend(frames(STEREO_128, 4));
    stream.extend(id3v2(50, false));
    stream.extend(frames(STEREO_128, 3));
    let mut ape = Vec::new();
    for _ in 0..2 {
        // Header and footer of an APEv2 tag with no items.
        ape.extend(b"APETAGEX");
        ape.extend(2000u32.to_le_bytes());
        ape.extend(32u32.to_le_bytes());
        ape.extend(0u32.to_le_bytes());
        ape.extend((1u32 << 31).to_le_bytes());
        ape.extend([0u8; 8]);
    }
    stream.extend(ape);
    let mut id3v1 = vec![0xFFu8; 128];
    id3v1[..3].copy_from_slice(b"TAG");
    stream.extend(id3v1);
    let decoded = decode(&stream).expect("decodes");
    assert_eq!(decoded.info.channels, 2);
    assert_eq!(decoded.info.sample_rate, 44_100);
    assert_eq!(decoded.info.total_frames, Some(7 * 1152));
    assert_eq!(decoded.samples.len(), 7 * 1152 * 2);
    assert!(decoded.samples.iter().all(|&x| x == 0.0));
}

#[test]
fn gapless_trims_come_from_the_lame_tag() {
    let mut stream = info_frame(10, 576, 1500);
    stream.extend(frames(STEREO_128, 10));
    let mut reader = Mp3Reader::new(Cursor::new(stream)).expect("opens");
    let info = *reader.info();
    assert_eq!((info.encoder_delay, info.encoder_padding), (576, 1500));
    // 10 frames, minus delay + 529 at the start and padding - 529 at the end.
    let total = 10 * 1152 - 576 - 1500;
    assert_eq!(reader.total_frames(), Some(total));
    let mut buf = vec![0.0f32; 20_000 * 2];
    assert_eq!(reader.read(&mut buf), Ok(total as usize));
    assert_eq!(reader.read(&mut buf), Ok(0));
    assert_eq!(reader.position(), total);
    reader.seek(total - 10).expect("seek near the end");
    assert_eq!(reader.read(&mut buf), Ok(10));
}

#[test]
fn junk_and_frames_of_another_rate_are_skipped() {
    let mut stream = frames(STEREO_128, 3);
    stream.extend([0x12, 0xFF, 0x00, 0xFF, 0xFB, 0x13, 0x55]);
    stream.extend(frames(STEREO_48K, 2));
    stream.extend(frames(STEREO_128, 2));
    let decoded = decode(&stream).expect("decodes");
    assert_eq!(decoded.info.total_frames, Some(5 * 1152));
    assert_eq!(decoded.samples.len(), 5 * 1152 * 2);
}

#[test]
fn channel_count_changes_are_converted() {
    let mut stream = frames(STEREO_128, 2);
    stream.extend(frames(MONO_128, 2));
    let decoded = decode(&stream).expect("decodes");
    assert_eq!(decoded.info.channels, 2);
    assert_eq!(decoded.samples.len(), 4 * 1152 * 2);
    // A stereo frame anywhere makes the stream stereo, so no frame loses
    // its image: mono frames are duplicated.
    let mut stream = frames(MONO_128, 2);
    stream.extend(frames(STEREO_128, 2));
    stream.extend(frames(MONO_128, 2));
    let decoded = decode(&stream).expect("decodes");
    assert_eq!(decoded.info.channels, 2);
    assert_eq!(decoded.samples.len(), 6 * 1152 * 2);
}

#[test]
fn free_format_length_comes_from_the_next_sync() {
    let mut frame = vec![0u8; 300];
    frame[..4].copy_from_slice(&[0xFF, 0xFB, 0x00, 0x04]);
    let stream: Vec<u8> = (0..6).flat_map(|_| frame.clone()).collect();
    let decoded = decode(&stream).expect("decodes");
    assert!(decoded.info.free_format);
    assert_eq!(decoded.info.bitrate_kbps, 300 * 44_100 / 144_000);
    assert_eq!(decoded.samples.len(), 6 * 1152 * 2);
}

#[test]
fn lower_sampling_frequencies_decode() {
    let decoded = decode(&frames(LSF_MONO, 5)).expect("decodes");
    assert_eq!(decoded.info.version, MpegVersion::Mpeg2);
    assert_eq!(decoded.info.sample_rate, 22_050);
    assert_eq!(decoded.samples.len(), 5 * 576);
}

#[test]
fn streams_without_layer_iii_audio_are_refused() {
    assert_eq!(decode(&[]), Err(Mp3Error::NoAudioFrames { searched: 0 }));
    assert_eq!(
        decode(&[0u8; 1000]),
        Err(Mp3Error::NoAudioFrames { searched: 1000 })
    );
    // Layer II frames: 128 kbit/s at 44.1 kHz is 417 bytes as well.
    let mut layer2 = vec![0u8; 417 * 3];
    for f in 0..3 {
        layer2[f * 417..f * 417 + 4].copy_from_slice(&[0xFF, 0xFD, 0x90, 0x04]);
    }
    assert_eq!(
        decode(&layer2),
        Err(Mp3Error::UnsupportedLayer { layer: 2 })
    );
}

#[test]
fn an_information_frame_alone_is_an_empty_stream() {
    let decoded = decode(&info_frame(0, 0, 0)).expect("decodes");
    assert_eq!(decoded.info.total_frames, Some(0));
    assert_eq!(decoded.samples, Vec::<f32>::new());
}

#[test]
fn a_lying_frame_count_does_not_force_a_huge_allocation() {
    let mut stream = info_frame(u32::MAX, 0, 0);
    stream.extend(frames(STEREO_128, 2));
    let decoded = decode(&stream).expect("decodes");
    // Two frames, less the 529-sample decoder delay the LAME tag implies.
    assert_eq!(decoded.samples.len(), (2 * 1152 - 529) * 2);
}

/// xorshift64*, for reproducible damage.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// A stream of frames with random side information and main data: every
/// header is valid, everything after it is noise the decoder must survive.
fn noisy_stream(rng: &mut Rng, header: [u8; 4], count: usize) -> Vec<u8> {
    let mut stream = Vec::new();
    for _ in 0..count {
        let mut frame = silent(header);
        for byte in &mut frame[4..] {
            *byte = rng.next() as u8;
        }
        // Keep main_data_begin small half the time so granules decode.
        if rng.next().is_multiple_of(2) {
            frame[4] = 0;
        }
        stream.extend(frame);
    }
    stream
}

#[test]
fn damaged_input_never_panics_and_output_stays_bounded() {
    let headers = [
        STEREO_128,
        MONO_128,
        LSF_MONO,
        [0xFF, 0xFB, 0x90, 0x64],
        [0xFF, 0xFA, 0x90, 0x54],
        [0xFF, 0xE3, 0x48, 0x44],
        [0xFF, 0xF3, 0x88, 0x14],
    ];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut decoder = FrameDecoder::new();
    decoder.set_check_crc(true);
    let mut out = vec![0.0f32; 2304];
    let mut decoded_streams = 0;
    for round in 0..300 {
        let header = headers[round % headers.len()];
        let mut stream = noisy_stream(&mut rng, header, 12);
        if round % 3 == 0 {
            let mut with_info = info_frame(
                rng.next() as u32,
                rng.next() as u16 & 0xFFF,
                rng.next() as u16 & 0xFFF,
            );
            with_info.extend(stream);
            stream = with_info;
        }
        for _ in 0..rng.below(20) {
            match rng.below(4) {
                0 => {
                    let at = rng.below(stream.len());
                    stream[at] ^= 1 << rng.below(8);
                }
                1 => {
                    let at = rng.below(stream.len());
                    stream[at] = rng.next() as u8;
                }
                2 => {
                    let at = rng.below(stream.len());
                    let junk: Vec<u8> = (0..rng.below(64)).map(|_| rng.next() as u8).collect();
                    stream.splice(at..at, junk);
                }
                _ => {
                    let at = rng.below(stream.len());
                    stream.truncate(at.max(1));
                }
            }
        }
        // Every frame candidate through the frame decoder.
        for start in 0..stream.len().saturating_sub(4) {
            if stream[start] == 0xFF && stream[start + 1] & 0xE0 == 0xE0 {
                let _ = decoder.decode(&stream[start..], &mut out);
            }
        }
        // The whole stream through the reader, with seeks.
        if let Ok(decoded) = decode(&stream) {
            decoded_streams += 1;
            let bound = (stream.len() / 13 + 1) * 1152 * 2;
            assert!(
                decoded.samples.len() <= bound,
                "round {round}: {} samples from {} bytes",
                decoded.samples.len(),
                stream.len()
            );
            assert!(
                decoded.samples.iter().all(|x| x.is_finite()),
                "round {round}: samples are finite"
            );
        }
        if let Ok(mut reader) = Mp3Reader::new(Cursor::new(&stream)) {
            let total = reader.total_frames().unwrap_or(0);
            let mut buf = vec![0.0f32; 4096];
            for _ in 0..4 {
                let target = rng.next() % (total.min(1 << 40) + 2);
                // In memory a seek cannot fail; past the end is the end.
                assert_eq!(reader.seek(target), Ok(()));
                assert_eq!(reader.position(), target.min(total));
                let _ = reader.read(&mut buf);
            }
        }
    }
    assert!(
        decoded_streams > 100,
        "most damaged streams still decode ({decoded_streams})"
    );
}

/// An "Info" frame with a byte count as well: `bytes` is the length of
/// the audio from this frame to the end, as the LAME tag records it.
fn info_frame_with_bytes(count: u32, bytes: u32, delay: u16, padding: u16) -> Vec<u8> {
    let mut frame = info_frame(count, delay, padding);
    let at = 4 + 32;
    frame[at + 4..at + 8].copy_from_slice(&3u32.to_be_bytes());
    // The byte count follows the frame count; the LAME tag moves along.
    let lame: Vec<u8> = frame[at + 12..at + 12 + 24].to_vec();
    frame[at + 12..at + 16].copy_from_slice(&bytes.to_be_bytes());
    frame[at + 16..at + 16 + 24].copy_from_slice(&lame);
    frame
}

fn read_all(stream: &[u8]) -> (u64, Option<u64>) {
    let mut reader = Mp3Reader::new(Cursor::new(stream)).expect("opens");
    let mut buf = vec![0.0f32; 4096 * 2];
    let mut frames = 0;
    loop {
        let got = reader.read(&mut buf).expect("reads");
        if got == 0 {
            return (frames, reader.total_frames());
        }
        frames += got as u64;
    }
}

#[test]
fn a_zero_or_stale_frame_count_does_not_hide_the_audio() {
    let frame_len = silent(STEREO_128).len() as u32;
    let (delay, padding) = (576u16, 1500u16);
    let start_trim = u64::from(delay) + 529;
    // A placeholder count of zero, and counts far below the frames present.
    for count in [0, 1, 3] {
        let mut stream = info_frame(count, delay, padding);
        stream.extend(frames(STEREO_128, 10));
        let (got, total) = read_all(&stream);
        assert_eq!(got, 10 * 1152 - start_trim, "count {count}");
        assert_eq!(total, Some(got), "count {count}");
    }
    // A byte count that matches, beside a frame count that cannot fill
    // those bytes: the count is not believed.
    for count in [1, 3] {
        let mut stream = info_frame_with_bytes(count, 11 * frame_len, delay, padding);
        stream.extend(frames(STEREO_128, 10));
        let (got, total) = read_all(&stream);
        assert_eq!(
            got,
            10 * 1152 - start_trim,
            "count {count} with a matching byte count"
        );
        assert_eq!(total, Some(got));
    }
    let mut stream = info_frame_with_bytes(u32::MAX, 11 * frame_len, delay, padding);
    stream.extend(frames(STEREO_128, 10));
    assert_eq!(read_all(&stream).0, 10 * 1152 - start_trim);
    // A faithful tag: delay and padding both trimmed.
    let mut stream = info_frame_with_bytes(10, 11 * frame_len, delay, padding);
    stream.extend(frames(STEREO_128, 10));
    let (got, total) = read_all(&stream);
    assert_eq!(got, 10 * 1152 - start_trim - (u64::from(padding) - 529));
    assert_eq!(total, Some(got));
    // Two files joined without rewriting the tag: everything plays, and
    // the first file's padding is not cut from the end of the second.
    let mut joined = info_frame_with_bytes(10, 11 * frame_len, delay, padding);
    joined.extend(frames(STEREO_128, 20));
    let (got, total) = read_all(&joined);
    assert_eq!(got, 20 * 1152 - start_trim);
    assert_eq!(total, Some(got));
    // A download cut short: the length is what is there.
    let mut cut = info_frame_with_bytes(10, 11 * frame_len, delay, padding);
    cut.extend(frames(STEREO_128, 6));
    let (got, total) = read_all(&cut);
    assert_eq!(got, 6 * 1152 - start_trim);
    assert_eq!(total, Some(got));
}

#[test]
fn seeking_past_the_end_lands_at_the_end() {
    let stream = frames(STEREO_128, 4);
    let mut reader = Mp3Reader::new(Cursor::new(&stream)).expect("opens");
    let total = reader.total_frames().expect("counted");
    assert_eq!(reader.seek(total + 100), Ok(()));
    assert_eq!(reader.position(), total);
    assert_eq!(reader.read(&mut [0.0; 64]), Ok(0));
    assert_eq!(reader.seek(0), Ok(()));
    assert_eq!(reader.read(&mut [0.0; 64]), Ok(32));
}

#[test]
fn whole_file_decoding_refuses_past_its_limit_by_name() {
    let stream = frames(STEREO_128, 8);
    assert!(renew_mp3::decode_limited(&stream, 8 * 1152 * 2).is_ok());
    assert_eq!(
        renew_mp3::decode_limited(&stream, 1000).err(),
        Some(Mp3Error::TooLong { limit: 1000 })
    );
}

/// Decoding random side information and main data drives every Huffman
/// table, the requantiser, the stereo tools and the filter banks. The
/// figures were recorded from the decoder once it matched the ISO
/// compliance streams; they pin that behaviour without the files.
#[test]
fn noisy_frames_decode_to_the_recorded_output() {
    let mut rng = Rng(0x0005_EED0_FA11);
    let mut decoder = FrameDecoder::new();
    let mut out = vec![0.0f32; 2304];
    let mut energy = 0.0f64;
    let mut checksum = 0.0f64;
    for (round, header) in [STEREO_128, MONO_128, LSF_MONO]
        .iter()
        .cycle()
        .take(60)
        .enumerate()
    {
        for frame in noisy_stream(&mut rng, *header, 1).chunks(4096) {
            let frames = decoder.decode(frame, &mut out).unwrap_or(0);
            for (i, &x) in out[..frames * 2].iter().enumerate() {
                if x.is_finite() {
                    energy += f64::from(x) * f64::from(x);
                    checksum += f64::from(x) * f64::from((i % 97) as u32 + round as u32);
                }
            }
        }
    }
    let expected = (3.158_825_202_267_182e16, 3.913_625_550_690_803e11);
    let close = |a: f64, b: f64| (a - b).abs() <= 1e-4 * b.abs().max(1.0);
    assert!(
        close(energy, expected.0) && close(checksum, expected.1),
        "energy {energy:e}, checksum {checksum:e}"
    );
}

#[test]
fn short_headers_and_oversized_free_frames_fail_before_writing_samples() {
    let mut decoder = FrameDecoder::default();
    let mut out = [3.0; 2304];
    assert_eq!(
        decoder.decode(&[0xff, 0xfb], &mut out),
        Err(Mp3Error::FrameTruncated { needed: 4, got: 2 })
    );
    let max = renew_mp3::MAX_FRAME_BYTES;
    let mut free = vec![0; max + 1];
    free[..4].copy_from_slice(&[0xff, 0xfb, 0, 0]);
    assert_eq!(
        decoder.decode(&free, &mut out),
        Err(Mp3Error::FrameTooLarge {
            bytes: max + 1,
            max
        })
    );
    assert!(out.iter().all(|x| x.to_bits() == 3.0_f32.to_bits()));
    let single = decode(&free[..120]).expect("single free-format frame");
    assert_eq!(single.info.total_frames, Some(1152));
}

#[test]
fn only_crc_failures_count_when_checking_is_enabled() {
    let mut frame = silent([0xff, 0xfa, 0x90, 0]);
    frame[6] = 0xff; // Reservoir underflow, in addition to the bad CRC.
    let mut decoder = FrameDecoder::default();
    decoder.set_check_crc(true);
    let mut samples = [0.; 2304];
    decoder.decode(&frame, &mut samples).expect("concealed");
    assert!(matches!(
        decoder.damage(),
        Some(Mp3Error::CrcMismatch { .. })
    ));
    frame[6] = 0;
    let mut stream = frame.repeat(2);
    // A correct CRC over the protected header and 32 zero bytes.
    let mut crc = 0xffff_u16;
    for &byte in stream[2..4].iter().chain(&stream[6..38]) {
        crc ^= u16::from(byte) << 8;
        for _ in 0..8 {
            crc = if crc & 0x8000 == 0 {
                crc << 1
            } else {
                (crc << 1) ^ 0x8005
            };
        }
    }
    stream[4..6].copy_from_slice(&crc.to_be_bytes());
    let mut reader = Mp3Reader::new(Cursor::new(&stream)).expect("opens");
    reader.set_check_crc(true);
    assert_eq!(
        reader.read(&mut [0.0]),
        Err(Mp3Error::OutputTooSmall { needed: 2, got: 1 })
    );
    assert_eq!(reader.read(&mut samples), Ok(1152));
    assert_eq!(reader.damaged_frames(), 0);
    assert_eq!(reader.read(&mut samples), Ok(1152));
    assert_eq!(reader.damaged_frames(), 1);
    assert_eq!(reader.into_inner().into_inner(), &stream);
}

#[test]
fn free_format_false_syncs_and_wrong_format_frames_do_not_mask_real_audio() {
    let mut free = vec![0u8; renew_mp3::MAX_FRAME_BYTES + 6];
    free[..4].copy_from_slice(&[0xff, 0xfb, 0, 0]);
    let mut stream = free.repeat(66);
    stream.extend(frames(STEREO_128, 3));
    stream.extend(free);
    stream.extend(frames(STEREO_128, 2));
    assert_eq!(
        decode(&stream).expect("fixed frames").info.total_frames,
        Some(5 * 1152)
    );
}

#[test]
fn long_stream_seeks_cross_a_thinned_frame_index_in_both_directions() {
    let n = 16_450;
    let mut bytes = silent(MONO_128).repeat(n);
    bytes.extend(id3v2(456, true));
    let mut reader = Mp3Reader::new(Cursor::new(bytes)).expect("opens");
    assert_eq!(reader.total_frames(), Some(n as u64 * 1152));
    for frame in [16401, 500, 16449, 0] {
        let target = frame * 1152 + 1151;
        reader.seek(target).expect("seek");
        let mut out = [1.0; 2];
        let count = if frame == 16449 { 1 } else { 2 };
        assert_eq!(reader.read(&mut out), Ok(count));
        assert_eq!(reader.position(), target + count as u64);
        assert!(out[..count].iter().all(|&s| s == 0.0));
    }
}

#[test]
fn a_vbri_length_hint_cannot_invent_missing_audio_on_seek() {
    // The byte count is accurate, and the frame count is plausible at
    // lower bitrates, but only 32 actual frames are present.
    let mut bytes = silent(STEREO_128);
    bytes[36..40].copy_from_slice(b"VBRI");
    bytes[46..50].copy_from_slice(&(33_u32 * 417).to_be_bytes());
    bytes[50..54].copy_from_slice(&64u32.to_be_bytes());
    bytes.extend(frames(MONO_128, 16));
    bytes.extend(frames(STEREO_128, 16));
    let mut reader = Mp3Reader::new(Cursor::new(bytes)).expect("opens");
    assert!(reader.info().vbr);
    assert_eq!(reader.info().channels, 1);
    assert_eq!(reader.total_frames(), Some(64 * 1152));
    for (frame, count) in [(31, 1), (35, 0), (60, 0)] {
        reader.seek(frame * 1152).expect("seek");
        assert_eq!(reader.read(&mut [0.0; 1153]), Ok(count * 1152));
    }
}

#[test]
fn read_errors_propagate_but_interruptions_retry_and_early_eof_stops_the_scan() {
    use std::io::{self, ErrorKind, Read, Seek, SeekFrom};
    struct Source(Option<ErrorKind>);
    impl Read for Source {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            self.0.take().map_or(Ok(0), |kind| Err(kind.into()))
        }
    }
    impl Seek for Source {
        fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
            Ok(if let SeekFrom::Start(n) = pos { n } else { 500 })
        }
    }
    assert!(matches!(
        Mp3Reader::new(Source(Some(ErrorKind::BrokenPipe))),
        Err(Mp3Error::Io {
            kind: ErrorKind::BrokenPipe
        })
    ));
    assert!(matches!(
        Mp3Reader::new(Source(Some(ErrorKind::Interrupted))),
        Err(Mp3Error::NoAudioFrames { searched: 500 })
    ));
}
