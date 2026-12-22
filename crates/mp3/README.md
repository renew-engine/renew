# renew-mp3

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/mp3) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

MPEG-1, MPEG-2 and MPEG-2.5 Layer III audio decoding, written from ISO/IEC 11172-3 and ISO/IEC 13818-3. No dependencies.

## What exists

- `Mp3Reader<R: Read + Seek>`: streams a file into caller buffers as interleaved `f32`, full scale at ±1 and not clamped (material encoded hot can exceed it). Reports `info()` (channels, rate, version, bitrate, VBR, encoder delay and padding), `total_frames()`, `position()`; `read()` returns whole PCM frames (0 at the end); `seek()` is sample exact.
- `decode(&[u8])`: a whole file in one call, up to `MAX_DECODE_SAMPLES`
  (2^27 samples, refused past it with `TooLong`); `decode_limited` takes
  the limit as an argument. The stated length reserves at most a
  megasample up front.
- `FrameDecoder`: one frame at a time for callers that find frames themselves, with `prime()` to refill the bit reservoir, `reset()`, optional CRC checking, and `damage()` to report what was wrong with a frame.
- `FrameHeader::parse` for the 32-bit header.
- Decoding: side information, the bit reservoir, MPEG-1 and MPEG-2 scale factors (scfsi, the intensity-stereo right-channel tables), Huffman tables 0 to 31 with linbits and count1 tables A and B, requantisation with preemphasis and subblock gain, mid-side and intensity stereo (MPEG-1 and MPEG-2 forms, long, short and mixed blocks, illegal positions), short-block reordering, alias reduction, IMDCT 36 and 12 with all four windows, overlap-add, frequency inversion and the polyphase synthesis filter bank.
- Streams: frame sync with resync after junk, free format, a last frame cut short, ID3v2 anywhere, ID3v1 and APEv2 at the end, Xing/Info with the LAME tag (gapless trimming), VBRI.

## Contract

- Every input is hostile. Nothing panics, every count read from the bitstream is bounded, and memory is fixed at open plus a frame index capped at 16384 entries. Reading allocates nothing.
- Damage inside a frame is concealed: the frame still yields its full length (silence where data is missing, for example when the bit reservoir is not available), so the timeline stays exact.
- The rate comes from the first audio frame; a frame at another rate is junk. The stream is stereo when any frame is (all of them are checked when the headers are walked, the first 16 otherwise), and mono frames are then duplicated, so no frame loses its stereo image.
- An information frame's frame count is a hint. It is believed only when the frame's byte count matches the bytes actually present (within two frames) and that many frames of the stream's smallest and largest legal size could fill them; a count of zero, a placeholder, or a tag left from before the file was cut or joined is replaced by walking the frame headers, so the data present is what plays, as in reference decoders.
- With a LAME tag, `delay + 529` samples are trimmed from the start, and `padding - 529` from the end when the stream really ends at the counted frame. The information frame is not audio.
- `read` needs room for one PCM frame (`OutputTooSmall` otherwise); a seek past the end leaves the reader at the end.
- Output after `seek(n)` equals a linear decode from position `n`: the reservoir is refilled from earlier frames and the filter banks are run over the granules just before the target.
- `total_frames()` comes from the information frame when it is believed, otherwise from walking every frame header at open; either way it is the length `read` delivers.
- No clocks, files or threads.

## Verification

Checked against an independent float decoder on files encoded at every MPEG-1, MPEG-2 and MPEG-2.5 rate, mono, stereo and mid-side, CBR 8 to 320 kbit/s, VBR and ABR, with and without information frames and tags: equal lengths and a maximum sample difference below 1e-5. The ISO/IEC 11172-4 and 13818-4 Layer III compliance streams match their reference output to 1 LSB of 16-bit. The tests that need these files read them from `$RENEW_CODEC_CORPUS` and skip when it is unset. Without them, a digest pins every standard table (any edited entry fails it), output decoded from seeded noise frames is compared with figures recorded from the verified decoder, and streams built in code cover tags, information frames, gapless trimming, joined and cut files, junk and damage.

## Not here

Layers I and II, the MPEG-2 multichannel extension, encoding, de-emphasis (the header field is reported, not applied), and reading tag contents.

## Using renew-mp3 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-mp3 = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-mp3 --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
