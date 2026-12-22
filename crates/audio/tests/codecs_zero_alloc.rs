//! The streaming codecs keep the allocation contract: once a stream is
//! open and warmed up, reading it (and seeking it) touches no heap.
//!
//! Measured on streams built in code (stereo and six-channel Ogg Vorbis,
//! MP3), and also on the first long-enough files of each kind in
//! `$RENEW_CODEC_CORPUS` when that is set. Own process on purpose: the
//! counters are process-wide.

// Reading the corpus is optional; helpers fail loudly.
#![allow(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    clippy::expect_used
)]

mod support;

use std::path::PathBuf;
use std::sync::Arc;

use renew_audio::{Decoder, open_stream};
use renew_memory::CountingAllocator;
use renew_memory::counters::quiet_window;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn corpus_pick(
    folder: &str,
    extension: &str,
    channels_wanted: impl Fn(u16) -> bool,
) -> Option<Arc<[u8]>> {
    let root = std::env::var_os("RENEW_CODEC_CORPUS")?;
    let mut paths: Vec<PathBuf> = std::fs::read_dir(PathBuf::from(root).join(folder))
        .ok()?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().and_then(|e| e.to_str()) == Some(extension))
        .collect();
    paths.sort();
    for path in paths {
        let bytes: Arc<[u8]> = Arc::from(std::fs::read(&path).expect("corpus files are readable"));
        let Ok(decoder) = open_stream(Arc::clone(&bytes)) else {
            continue;
        };
        let channels = declared_vorbis_channels(&bytes).unwrap_or(decoder.channels());
        if channels_wanted(channels) && decoder.total_frames().unwrap_or(0) > 60_000 {
            return Some(bytes);
        }
    }
    None
}

/// The channel count a Vorbis file declares (before any fold-down).
fn declared_vorbis_channels(bytes: &[u8]) -> Option<u16> {
    let at = bytes.windows(7).position(|w| w == b"\x01vorbis")?;
    bytes.get(at + 11).map(|&c| u16::from(c))
}

fn measure(kind: &str, bytes: Arc<[u8]>) {
    let mut decoder: Box<dyn Decoder> = open_stream(bytes).expect("opens");
    let channels = usize::from(decoder.channels());
    let total = decoder
        .total_frames()
        .expect("the stream states its length");
    let mut block = vec![0.0_f32; 256 * channels];
    // Warm-up: a stretch of decoding and one seek.
    for _ in 0..4 {
        decoder.read(&mut block);
    }
    assert!(decoder.seek(total / 2));
    decoder.read(&mut block);
    assert!(decoder.seek(0));

    let mut produced = 0;
    let reads = quiet_window(5, || {
        for _ in 0..8 {
            produced += decoder.read(&mut block);
            if produced as u64 >= total {
                assert!(decoder.seek(0));
                produced = 0;
            }
        }
    });
    assert!(
        reads.is_ok(),
        "{kind}: reading allocated in every window: {reads:?}"
    );

    let mut step = 0_u64;
    let seeks = quiet_window(5, || {
        for _ in 0..8 {
            step = (step + total / 7 + 1) % total;
            assert!(decoder.seek(step));
            decoder.read(&mut block);
        }
    });
    assert!(
        seeks.is_ok(),
        "{kind}: seeking allocated in every window: {seeks:?}"
    );
    assert!(
        block.iter().all(|s| s.is_finite()),
        "{kind}: the measured path produced samples"
    );
}

#[test]
#[cfg_attr(
    feature = "sanitized",
    ignore = "allocation counting is invalid under instrumented allocators"
)]
fn open_streams_read_and_seek_without_touching_the_heap() {
    measure("stereo Ogg Vorbis", Arc::from(support::ogg_vorbis(2, 400)));
    measure(
        "six-channel Ogg Vorbis",
        Arc::from(support::ogg_vorbis(6, 400)),
    );
    measure("MP3", Arc::from(support::silent_mp3(60)));
    let corpus = [
        (
            "stereo Ogg Vorbis file",
            corpus_pick("ogg", "ogg", |c| c == 2),
        ),
        (
            "multichannel Ogg Vorbis file",
            corpus_pick("ogg", "ogg", |c| c > 2),
        ),
        ("MP3 file", corpus_pick("mp3", "mp3", |_| true)),
    ];
    for (kind, bytes) in corpus {
        if let Some(bytes) = bytes {
            measure(kind, bytes);
        }
    }
}
