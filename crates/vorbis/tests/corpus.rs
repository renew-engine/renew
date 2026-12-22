//! Decodes every `*.ogg` in `$RENEW_CODEC_CORPUS/ogg` that has a
//! reference decode beside it (`*.ogg.f32`, interleaved little-endian
//! `f32`) and compares length and samples, linearly and after seeks.
//! Skips when the variable is unset: the files are not part of the
//! repository.

// Reading the corpus is this test's whole purpose; the library itself
// never touches the filesystem.
#![allow(clippy::disallowed_methods)]
// Test helpers outside `#[test]` functions fail loudly by design.
#![allow(clippy::expect_used, clippy::cast_precision_loss)]

use std::io::Cursor;
use std::path::PathBuf;

use renew_vorbis::VorbisReader;

/// Largest sample difference accepted against the reference decoder.
const TOLERANCE: f32 = 1e-4;

/// A corpus file: its path, its bytes and its reference decode, if any.
type Entry = (PathBuf, Vec<u8>, Option<Vec<f32>>);

/// Every `.ogg` in the corpus with its reference decode, when it has one.
fn corpus() -> Option<Vec<Entry>> {
    let Some(dir) = std::env::var_os("RENEW_CODEC_CORPUS") else {
        eprintln!("RENEW_CODEC_CORPUS is not set; skipping the corpus comparison");
        return None;
    };
    let dir = PathBuf::from(dir).join("ogg");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&dir).expect("the corpus directory is readable") {
        let path = entry.expect("directory entries are readable").path();
        if path.extension().and_then(|e| e.to_str()) != Some("ogg") {
            continue;
        }
        let reference = path.with_extension("ogg.f32");
        let samples = std::fs::read(&reference).ok().map(|raw| {
            raw.as_chunks::<4>()
                .0
                .iter()
                .map(|&b| f32::from_le_bytes(b))
                .collect()
        });
        let bytes = std::fs::read(&path).expect("corpus files are readable");
        files.push((path, bytes, samples));
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Some(files)
}

fn decode_all(reader: &mut VorbisReader<Cursor<&[u8]>>) -> Vec<f32> {
    let channels = usize::from(reader.info().channels);
    let mut out = Vec::new();
    let mut block = vec![0.0; 1000 * channels];
    loop {
        let frames = reader.read(&mut block).expect("the corpus reads");
        if frames == 0 {
            return out;
        }
        out.extend_from_slice(&block[..frames * channels]);
    }
}

/// The reference decoder delivers more than two channels in the WAV
/// order; slot `k` of that order holds this Vorbis channel.
fn wav_slot_source(channels: usize) -> Vec<usize> {
    match channels {
        3 => vec![0, 2, 1],
        5 => vec![0, 2, 1, 3, 4],
        6 => vec![0, 2, 1, 5, 3, 4],
        7 => vec![0, 2, 1, 6, 5, 3, 4],
        8 => vec![0, 2, 1, 7, 5, 6, 3, 4],
        n => (0..n).collect(),
    }
}

fn to_wav_order(samples: &[f32], channels: usize) -> Vec<f32> {
    let map = wav_slot_source(channels);
    samples
        .chunks_exact(channels)
        .flat_map(|frame| map.iter().map(move |&c| frame[c]))
        .collect()
}

fn max_error(a: &[f32], b: &[f32]) -> f32 {
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f32::max)
}

#[test]
fn the_corpus_decodes_like_the_reference() {
    let Some(files) = corpus() else {
        return;
    };
    let mut failures = Vec::new();
    for (path, bytes, reference) in files {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let mut reader = match VorbisReader::new(Cursor::new(&bytes[..])) {
            Ok(reader) => reader,
            Err(error) => {
                failures.push(format!("{name}: open failed: {error}"));
                continue;
            }
        };
        let channels = usize::from(reader.info().channels);
        let total = reader.total_frames();
        let started = std::time::Instant::now();
        let decoded = decode_all(&mut reader);
        let seconds = started.elapsed().as_secs_f64();
        let speed = decoded.len() as f64
            / channels as f64
            / f64::from(reader.info().sample_rate)
            / seconds.max(1e-9);
        let decoded = to_wav_order(&decoded, channels);
        // Without a reference, the stream is held to its own word: the
        // stated length, and seeks that land on the linear decode.
        let (reference, has_reference) = match reference {
            Some(reference) => (reference, true),
            None => (decoded.clone(), false),
        };
        let error = max_error(&decoded, &reference);
        eprintln!(
            "{name}: {} ch {} Hz, {} frames (stated {:?}, reference {}), max error {error:e}, {speed:.0}x real time{}",
            channels,
            reader.info().sample_rate,
            decoded.len() / channels,
            total,
            reference.len() / channels,
            if has_reference {
                ""
            } else {
                " (no reference: self-consistency only)"
            },
        );
        if decoded.len() != reference.len() {
            failures.push(format!(
                "{name}: {} frames, reference has {}",
                decoded.len() / channels,
                reference.len() / channels
            ));
        }
        if error > TOLERANCE {
            failures.push(format!("{name}: max error {error:e}"));
        }
        if total != Some((decoded.len() / channels) as u64) {
            failures.push(format!(
                "{name}: stated length {total:?} differs from decoded"
            ));
        }
        // Seeks: the frames after a seek match the reference there.
        let frames = reference.len() / channels;
        for target in [
            frames / 2,
            frames / 7,
            frames.saturating_sub(300),
            1,
            0,
            frames / 3 + 77,
        ] {
            reader.seek(target as u64).expect("seeking works");
            assert_eq!(
                reader.position(),
                target as u64,
                "{name}: position after seek"
            );
            let mut block = vec![0.0; 256 * channels];
            let got = reader.read(&mut block).expect("the corpus reads");
            let want = (frames - target).min(256);
            let expected = &reference[target * channels..(target + want) * channels];
            if got != want {
                failures.push(format!(
                    "{name}: seek to {target} read {got} frames, wanted {want}"
                ));
                continue;
            }
            let error = max_error(&to_wav_order(&block[..got * channels], channels), expected);
            if error > TOLERANCE {
                failures.push(format!("{name}: seek to {target}: max error {error:e}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
