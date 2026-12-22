//! Decodes a corpus of MP3 files and compares with reference PCM.
//!
//! `$RENEW_CODEC_CORPUS/mp3/` holds `*.mp3` files, each with a sibling
//! `*.mp3.f32` (interleaved little-endian `f32`, gapless trims applied) made
//! by an independent decoder. `$RENEW_CODEC_CORPUS/mp3-iso/` may hold the
//! ISO/IEC 11172-4 and 13818-4 compliance streams (`*.bit`) with their
//! 16-bit reference output (`*.pcm`). The tests skip when the variable is
//! unset.

// The crate bans filesystem access to keep the decoder pure; reading the
// corpus is this harness's whole job.
#![allow(clippy::disallowed_methods)]
// Harness helpers outside the test functions fail loudly on unreadable
// corpus files, and sample arithmetic converts between counts freely.
#![allow(clippy::expect_used, clippy::cast_possible_truncation)]

use std::collections::BTreeMap;
use std::io::Cursor;
use std::path::{Path, PathBuf};

use renew_mp3::Mp3Reader;

/// Largest absolute sample difference accepted against the reference.
const MAX_ERROR: f32 = 1e-4;

fn corpus(sub: &str) -> Option<PathBuf> {
    let Some(root) = std::env::var_os("RENEW_CODEC_CORPUS") else {
        eprintln!("skipping: RENEW_CODEC_CORPUS is not set");
        return None;
    };
    let dir = PathBuf::from(root).join(sub);
    if dir.is_dir() {
        Some(dir)
    } else {
        eprintln!("skipping: {} does not exist", dir.display());
        None
    }
}

fn files_with(dir: &Path, ext: &str, sibling: &str) -> Vec<(PathBuf, PathBuf)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).expect("corpus directory is readable") {
        let path = entry.expect("corpus entry is readable").path();
        if path.extension().and_then(|e| e.to_str()) != Some(ext) {
            continue;
        }
        let reference = PathBuf::from(format!("{}{sibling}", path.with_extension("").display()));
        if reference.is_file() {
            out.push((path, reference));
        }
    }
    out.sort();
    out
}

fn read_f32(path: &Path) -> Vec<f32> {
    std::fs::read(path)
        .expect("reference is readable")
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&b| f32::from_le_bytes(b))
        .collect()
}

fn max_error(a: &[f32], b: &[f32]) -> f32 {
    a.iter()
        .zip(b)
        .fold(0.0f32, |m, (x, y)| m.max((x - y).abs()))
}

/// File family for reporting: the name up to its second underscore.
fn family(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    name.split('_').take(2).collect::<Vec<_>>().join("_")
}

#[test]
fn decodes_like_the_reference() {
    let Some(dir) = corpus("mp3") else {
        return;
    };
    let files = files_with(&dir, "mp3", ".mp3.f32");
    assert!(
        !files.is_empty(),
        "the corpus at {} has files",
        dir.display()
    );
    let mut families: BTreeMap<String, f32> = BTreeMap::new();
    let mut failures = Vec::new();
    for (path, reference_path) in &files {
        let bytes = std::fs::read(path).expect("corpus file is readable");
        let reference = read_f32(reference_path);
        let decoded =
            renew_mp3::decode(&bytes).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let channels = usize::from(decoded.info.channels);
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        let error = max_error(&decoded.samples, &reference);
        let entry = families.entry(family(path)).or_insert(0.0);
        *entry = entry.max(error);
        eprintln!(
            "{name}: {} frames (reference {}), total_frames {:?}, max error {error:.2e}",
            decoded.samples.len() / channels,
            reference.len() / channels,
            decoded.info.total_frames,
        );
        if decoded.samples.len() != reference.len() {
            failures.push(format!(
                "{name}: {} samples, reference {}",
                decoded.samples.len(),
                reference.len()
            ));
        } else if decoded.info.total_frames != Some((reference.len() / channels) as u64) {
            failures.push(format!(
                "{name}: total_frames {:?}",
                decoded.info.total_frames
            ));
        }
        if error >= MAX_ERROR {
            failures.push(format!("{name}: max error {error:.3e}"));
        }
    }
    for (family, error) in &families {
        eprintln!("family {family}: max error {error:.2e}");
    }
    assert!(
        failures.is_empty(),
        "{} of {} files differ:\n{}",
        failures.len(),
        files.len(),
        failures.join("\n")
    );
}

#[test]
fn seeking_matches_the_linear_decode() {
    let Some(dir) = corpus("mp3") else {
        return;
    };
    let mut failures = Vec::new();
    let mut checked = 0;
    for (path, reference_path) in files_with(&dir, "mp3", ".mp3.f32") {
        let bytes = std::fs::read(&path).expect("corpus file is readable");
        let reference = read_f32(&reference_path);
        let mut reader = Mp3Reader::new(Cursor::new(bytes)).expect("corpus file opens");
        let channels = usize::from(reader.info().channels);
        let total = reader.total_frames().expect("total is known");
        let targets = [
            total / 2 + 123,
            1,
            total / 3,
            0,
            577,
            total.saturating_sub(700),
            2 * total / 3 + 1151,
        ];
        let mut buf = vec![0.0f32; 1500 * channels];
        for &target in &targets {
            let target = target.min(total);
            reader.seek(target).expect("seek inside the stream");
            assert_eq!(reader.position(), target);
            let frames = reader.read(&mut buf).expect("read after seek");
            let start = target as usize * channels;
            let expected = &reference[start..(start + frames * channels).min(reference.len())];
            let got = &buf[..expected.len()];
            let error = max_error(got, expected);
            checked += 1;
            if frames * channels != expected.len() || error >= MAX_ERROR {
                failures.push(format!(
                    "{}: seek to {target}: {frames} frames, max error {error:.3e}",
                    path.display()
                ));
            }
        }
        // Past the end is the end.
        assert_eq!(reader.seek(total + 1), Ok(()));
        assert_eq!(reader.position(), total);
    }
    eprintln!("{checked} seeks checked");
    assert!(
        failures.is_empty(),
        "seeks differ:\n{}",
        failures.join("\n")
    );
}

/// Splits a fixed-bitrate stream into frames by walking headers.
fn split_frames(bytes: &[u8]) -> Vec<&[u8]> {
    let mut frames = Vec::new();
    let mut p = 0;
    while let Some(&[a, b, c, d]) = bytes.get(p..p + 4) {
        let Some(len) = renew_mp3::FrameHeader::parse([a, b, c, d]).and_then(|h| h.frame_bytes())
        else {
            break;
        };
        let Some(frame) = bytes.get(p..p + len) else {
            break;
        };
        frames.push(frame);
        p += len;
    }
    frames
}

/// The decoder's output as the reference decoder writes it: 16-bit, clipped.
fn to_i16(x: f32) -> i16 {
    (x * 32768.0).round().clamp(-32768.0, 32767.0) as i16
}

#[test]
fn matches_the_iso_compliance_references() {
    let Some(dir) = corpus("mp3-iso") else {
        return;
    };
    let files = files_with(&dir, "bit", ".pcm");
    let mut failures = Vec::new();
    for (path, reference_path) in &files {
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_owned();
        let bytes = std::fs::read(path).expect("stream is readable");
        let reference: Vec<i16> = std::fs::read(reference_path)
            .expect("reference is readable")
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&b| i16::from_le_bytes(b))
            .collect();
        // The stream that switches between mono and stereo is compared frame
        // by frame, each frame in its own channel count, as the reference has it.
        let (ours, channels) = if name.contains("he_mode") {
            let mut decoder = renew_mp3::FrameDecoder::new();
            let mut out = vec![0.0f32; 2304];
            let mut all = Vec::new();
            for frame in split_frames(&bytes) {
                let channels = usize::from(
                    renew_mp3::FrameHeader::parse([frame[0], frame[1], frame[2], frame[3]])
                        .map_or(2, |h| h.channels()),
                );
                let n = decoder.decode(frame, &mut out).expect("frame decodes");
                all.extend(out[..n * channels].iter().map(|&x| to_i16(x)));
            }
            (all, 1)
        } else {
            let decoded = renew_mp3::decode(&bytes).expect("stream decodes");
            let channels = usize::from(decoded.info.channels);
            (
                decoded.samples.iter().map(|&x| to_i16(x)).collect(),
                channels,
            )
        };
        // The reference omits frames the reference decoder could not start
        // with and the final frame; find the alignment in granule steps.
        let step = 576 * channels;
        let mut best: Option<(i32, i64, usize)> = None;
        for shift in -8i64..=8 {
            let s = shift.unsigned_abs() as usize * step;
            let (a, b) = if shift >= 0 {
                (&ours[..], reference.get(s..).unwrap_or(&[]))
            } else {
                (ours.get(s..).unwrap_or(&[]), &reference[..])
            };
            let n = a.len().min(b.len());
            if n == 0 {
                continue;
            }
            let error = a[..n]
                .iter()
                .zip(&b[..n])
                .map(|(&x, &y)| (i32::from(x) - i32::from(y)).abs())
                .max()
                .unwrap_or(0);
            if best.is_none_or(|(e, _, _)| error < e) {
                best = Some((error, shift, n));
            }
        }
        let (error, shift, overlap) = best.expect("some overlap");
        eprintln!(
            "{name}: {} samples, reference {}, aligned at {shift} granules, max difference {error} LSB over {overlap} samples",
            ours.len(),
            reference.len()
        );
        if error > 1 || overlap + 2 * 1152 * channels < reference.len() {
            failures.push(format!(
                "{name}: max difference {error} LSB, overlap {overlap} of {}",
                reference.len()
            ));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} streams differ:\n{}",
        failures.len(),
        files.len(),
        failures.join("\n")
    );
}
