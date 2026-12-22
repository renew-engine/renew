//! Ogg Vorbis and MP3 through the engine's loading and streaming paths.
//!
//! The refusals are checked on bytes built here. The real files come
//! from `$RENEW_CODEC_CORPUS` (folders `ogg` and `mp3`, each file with an
//! optional reference decode beside it as `<file>.f32`, interleaved
//! little-endian `f32` in the WAV channel order); the corpus test skips
//! when the variable is unset, since the files are not part of the
//! repository.

// Reading the corpus is the point of the corpus test; helpers fail
// loudly; measuring is arithmetic between counts and floats.
#![allow(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    clippy::expect_used,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]

mod support;

use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use renew_audio::{
    AudioError, AudioFormat, Decoder, EngineConfig, OggVorbisDecoder, PlayParams, SoundData,
    decode_encoded, decode_ogg, engine, open_stream, sniff,
};

#[test]
fn bytes_in_no_known_format_are_refused_by_name() {
    let (mut audio, _renderer) = engine(EngineConfig::new(2, 48_000));
    assert_eq!(
        audio.load_encoded(b"plain text"),
        Err(AudioError::UnknownFormat)
    );
    assert!(matches!(
        audio.load_ogg(b"OggS but no pages"),
        Err(AudioError::Vorbis(_))
    ));
    assert!(matches!(
        audio.load_mp3(&[0_u8; 4096]),
        Err(AudioError::Mp3(_))
    ));
    assert!(matches!(
        audio.load_encoded(b"OggS but no pages"),
        Err(AudioError::Vorbis(_))
    ));
    assert!(open_stream(Arc::from(&b"ID3"[..])).is_err());
    // The error says what it is.
    let message = AudioError::UnknownFormat.to_string();
    assert!(message.contains("Ogg Vorbis"), "{message}");
}

/// A corpus file: its path, its bytes and its reference decode, if any.
type Entry = (PathBuf, Vec<u8>, Option<Vec<f32>>);

use support::silent_mp3;

#[test]
fn multichannel_vorbis_loads_and_streams_as_stereo_folded_by_layout() {
    let bytes = support::ogg_vorbis(6, 40);
    let whole = decode_ogg(&bytes).expect("decodes");
    assert_eq!(whole.channels, 6);
    let frames = whole.frames();
    assert_eq!(frames, 39 * 128);
    // Loaded: folded to stereo at the file's own rate.
    let mut config = EngineConfig::new(2, 48_000);
    config.convert_on_load = false;
    let (mut audio, _renderer) = engine(config);
    let handle = audio.load_ogg(&bytes).expect("loads");
    let loaded = audio.sound(handle).expect("loaded").clone();
    assert_eq!((loaded.channels, loaded.frames()), (2, frames));
    assert!(whole.samples.iter().any(|&s| s != 0.0));
    // Streamed: the same frames as loaded, from bytes or any reader.
    let mut from_bytes = OggVorbisDecoder::new(Arc::from(&bytes[..])).expect("opens");
    let mut from_reader = OggVorbisDecoder::from_reader(Cursor::new(bytes.clone())).expect("opens");
    assert_eq!(from_bytes.channels(), 2);
    let a = stream_all(&mut from_bytes);
    let b = stream_all(&mut from_reader);
    assert_eq!(a, b);
    assert_eq!(a.len(), loaded.samples.len());
    assert!(max_error(&a, &loaded.samples) < 1e-6);
}

#[test]
fn mp3_without_a_signature_up_front_is_still_recognised() {
    // Some rippers write leading zeros before the first frame.
    let mut padded = vec![0_u8; 1024];
    padded.extend(silent_mp3(8));
    let sound = decode_encoded(&padded).expect("MP3 after leading zeros");
    assert_eq!(sound.frames(), 8 * 1152);
    assert!(open_stream(Arc::from(&padded[..])).is_ok());
    // MP3 inside RIFF/WAVE (format tag 0x55) is MP3.
    let frames = silent_mp3(8);
    let mut riff = b"RIFF".to_vec();
    riff.extend_from_slice(&(4 + 8 + 30 + 8 + frames.len() as u32).to_le_bytes());
    riff.extend_from_slice(b"WAVEfmt ");
    riff.extend_from_slice(&30_u32.to_le_bytes());
    riff.extend_from_slice(&0x55_u16.to_le_bytes());
    riff.extend_from_slice(&2_u16.to_le_bytes());
    riff.extend_from_slice(&44_100_u32.to_le_bytes());
    riff.extend_from_slice(&16_000_u32.to_le_bytes());
    riff.extend_from_slice(&1_u16.to_le_bytes());
    riff.extend_from_slice(&0_u16.to_le_bytes());
    riff.extend_from_slice(&12_u16.to_le_bytes());
    riff.extend_from_slice(&[1, 0, 2, 0, 0, 0, 0x01, 0xA1, 1, 0, 0x71, 5]);
    riff.extend_from_slice(b"data");
    riff.extend_from_slice(&(frames.len() as u32).to_le_bytes());
    riff.extend_from_slice(&frames);
    assert_eq!(sniff(&riff), Some(AudioFormat::Wav));
    let sound = decode_encoded(&riff).expect("MP3 inside RIFF/WAVE");
    assert_eq!(sound.frames(), 8 * 1152);
    assert!(open_stream(Arc::from(&riff[..])).is_ok());
}

#[test]
fn loads_longer_than_the_configured_limit_are_refused_by_name() {
    let mut config = EngineConfig::new(2, 48_000);
    config.max_load_seconds = 0.1;
    let (mut audio, _renderer) = engine(config);
    let long = silent_mp3(8); // 0.21 s
    assert!(matches!(
        audio.load_mp3(&long),
        Err(AudioError::Mp3(renew_mp3::Mp3Error::TooLong { .. }))
    ));
    assert!(audio.load_mp3(&silent_mp3(3)).is_ok()); // 0.08 s
}

fn corpus_files() -> Option<Vec<Entry>> {
    let Some(root) = std::env::var_os("RENEW_CODEC_CORPUS") else {
        eprintln!("RENEW_CODEC_CORPUS is not set; skipping the corpus check");
        return None;
    };
    let mut files = Vec::new();
    for (folder, extension) in [("ogg", "ogg"), ("mp3", "mp3")] {
        let dir = PathBuf::from(&root).join(folder);
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries {
            let path = entry.expect("directory entries are readable").path();
            if path.extension().and_then(|e| e.to_str()) != Some(extension) {
                continue;
            }
            let bytes = std::fs::read(&path).expect("corpus files are readable");
            let reference = std::fs::read(path.with_extension(format!("{extension}.f32")))
                .ok()
                .map(|raw| {
                    raw.as_chunks::<4>()
                        .0
                        .iter()
                        .map(|&b| f32::from_le_bytes(b))
                        .collect()
                });
            files.push((path, bytes, reference));
        }
    }
    files.sort_by(|a, b| a.0.cmp(&b.0));
    Some(files)
}

fn stream_all(decoder: &mut dyn Decoder) -> Vec<f32> {
    let channels = usize::from(decoder.channels());
    let mut out = Vec::new();
    let mut block = vec![0.0; 777 * channels];
    loop {
        let frames = decoder.read(&mut block);
        if frames == 0 {
            return out;
        }
        out.extend_from_slice(&block[..frames * channels]);
    }
}

fn max_error(a: &[f32], b: &[f32]) -> f32 {
    a.iter()
        .zip(b)
        .map(|(x, y)| (x - y).abs())
        .fold(0.0, f32::max)
}

#[test]
fn the_corpus_loads_and_streams_like_the_reference() {
    let Some(files) = corpus_files() else {
        return;
    };
    let mut failures = Vec::new();
    for (path, bytes, reference) in files {
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some(format) = sniff(&bytes) else {
            failures.push(format!("{name}: not recognised"));
            continue;
        };
        assert!(matches!(format, AudioFormat::OggVorbis | AudioFormat::Mp3));
        let sound = match decode_encoded(&bytes) {
            Ok(sound) => sound,
            Err(error) => {
                failures.push(format!("{name}: {error}"));
                continue;
            }
        };
        if let Some(reference) = &reference {
            if sound.samples.len() != reference.len() {
                failures.push(format!(
                    "{name}: {} samples, the reference has {}",
                    sound.samples.len(),
                    reference.len()
                ));
            }
            let error = max_error(&sound.samples, reference);
            if error > 1e-4 {
                failures.push(format!("{name}: max error {error:e} against the reference"));
            }
        }
        // The stream path gives the same frames, folded to stereo when
        // the file has more channels.
        let mut stream = open_stream(Arc::from(&bytes[..])).expect("a decodable file streams");
        let streamed = stream_all(stream.as_mut());
        // More than two channels fold by layout, the same way for a stream
        // and for a loaded sound: the loader's result is the reference.
        let expected: SoundData = if sound.channels > 2 {
            let mut config = EngineConfig::new(2, sound.sample_rate);
            config.convert_on_load = false;
            let (mut audio, _renderer) = engine(config);
            let handle = audio.load_encoded(&bytes).expect("loads");
            audio.sound(handle).expect("loaded").clone()
        } else {
            sound.clone()
        };
        if stream.total_frames() != Some(expected.frames()) {
            failures.push(format!(
                "{name}: stream says {:?} frames, decoding gave {}",
                stream.total_frames(),
                expected.frames()
            ));
        }
        if streamed.len() != expected.samples.len()
            || max_error(&streamed, &expected.samples) > 1e-6
        {
            failures.push(format!("{name}: the stream differs from the decoded sound"));
        }
        // Seeking the stream lands on the decoded frames.
        let channels = usize::from(stream.channels());
        let target = expected.frames() / 3;
        assert!(stream.seek(target));
        let mut block = vec![0.0; 64 * channels];
        let got = stream.read(&mut block);
        let start = target as usize * channels;
        if max_error(
            &block[..got * channels],
            &expected.samples[start..start + got * channels],
        ) > 1e-6
        {
            failures.push(format!("{name}: a seek did not land on frame {target}"));
        }
        // Past the end is the end.
        assert!(
            stream.seek(expected.frames() + 1000),
            "{name}: seek past the end"
        );
        assert_eq!(stream.read(&mut block), 0, "{name}: frames past the end");
        // Loaded and streamed through the engine, it is heard.
        let (mut audio, mut renderer) = engine(EngineConfig::new(2, 48_000));
        let loaded = audio.load_encoded(&bytes).expect("the engine loads it");
        audio.play(loaded, &PlayParams::new());
        let stream = open_stream(Arc::from(&bytes[..])).expect("streams");
        audio.play_stream(stream, &PlayParams::new());
        audio.update();
        let mut heard = 0.0_f32;
        for _ in 0..20 {
            audio.update();
            let block = renderer.render_to_vec(1024);
            assert!(block.iter().all(|s| s.is_finite() && s.abs() <= 1.0));
            heard = block.iter().fold(heard, |m, s| m.max(s.abs()));
        }
        if heard < 1e-3 {
            failures.push(format!("{name}: the engine played silence"));
        }
        eprintln!(
            "{name}: {} ch {} Hz {} frames: loads, streams, seeks, plays",
            sound.channels,
            sound.sample_rate,
            sound.frames()
        );
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn signed_files_have_the_same_lengths_and_samples_through_every_loader() {
    let mut config = EngineConfig::new(2, 48_000);
    config.convert_on_load = false;
    let (mut audio, _renderer) = engine(config);
    let mp3 = silent_mp3(3);
    let stereo = support::ogg_vorbis(2, 6);
    let direct = renew_audio::decode_mp3(&mp3).expect("three frames");
    assert_eq!(direct.frames(), 3 * 1152);
    assert_eq!(direct, decode_encoded(&mp3).expect("recognised"));
    let ogg = OggVorbisDecoder::new(Arc::from(&stereo[..])).expect("ogg");
    assert_eq!(ogg.sample_rate(), 48_000);
    assert_eq!(ogg.loop_region(), None);
    assert_eq!(ogg.comments(), &renew_vorbis::Comments::default());
    assert!(format!("{ogg:?}").contains("loop_region: None"));
    for bytes in [
        mp3,
        stereo,
        support::ogg_vorbis(3, 5),
        support::ogg_vorbis(5, 5),
        support::ogg_vorbis(7, 5),
        support::ogg_vorbis(8, 5),
        support::ogg_vorbis(9, 5),
    ] {
        let handle = audio.load_encoded(&bytes).expect("loads");
        let loaded = audio.sound(handle).expect("sound");
        let mut stream = open_stream(Arc::from(bytes)).expect("opens");
        assert_eq!(stream.channels(), 2);
        assert_eq!(stream.total_frames(), Some(loaded.frames()));
        assert_eq!(stream.sample_rate(), loaded.sample_rate);
        let streamed = stream_all(&mut *stream);
        assert_eq!(streamed.len(), loaded.samples.len());
        assert!(max_error(&streamed, &loaded.samples) < 1e-6);
    }
}

#[test]
fn the_shared_loader_preserves_pcm_and_reports_format_specific_errors() {
    let samples = [-0.5, 0.25, 0.0, 0.5];
    let wav = renew_audio::wave::encode_f32(&samples, 1, 16_000);
    assert_eq!(decode_encoded(&wav).expect("wav").samples, samples);
    let mut stream = open_stream(Arc::from(wav)).expect("wav");
    assert_eq!(stream_all(&mut *stream), samples);
    for (data, message) in [
        (b"OggS".as_slice(), "Ogg page"),
        (b"ID3".as_slice(), "Layer III frame"),
    ] {
        let refusal = decode_encoded(data).expect_err("signature only");
        assert!(refusal.to_string().contains(message), "{refusal}");
    }
}

#[test]
fn padded_mp3_reports_the_same_duration_limit_as_a_signed_stream() {
    let mut config = EngineConfig::new(2, 44_100);
    config.max_load_seconds = 0.1;
    let (mut audio, _renderer) = engine(config);
    let sound = silent_mp3(6);
    let mut padded = vec![0; 128];
    padded.extend_from_slice(&sound);
    let error = audio.load_encoded(&padded).expect_err("over duration");
    assert!(matches!(
        error,
        AudioError::Mp3(renew_mp3::Mp3Error::TooLong { .. })
    ));
    assert_eq!(error, audio.load_mp3(&sound).expect_err("over duration"));
}
