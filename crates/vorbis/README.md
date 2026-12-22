# renew-vorbis

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/vorbis) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Ogg container and Vorbis audio decoding, written from the Vorbis I
specification and RFC 3533. No dependencies.

## What is here

- `VorbisReader<R: Read + Seek>`: opens a stream from a file or bytes in
  memory, finds the Vorbis logical stream among multiplexed ones, reports
  format (`VorbisInfo`) and tags (`Comments`), decodes into caller buffers
  as interleaved `f32`, and seeks to any frame.
- `decode(&[u8])`: a whole stream at once, up to `MAX_DECODE_SAMPLES`
  (2^27 samples); `decode_limited` takes the limit as an argument.
- `PacketDecoder`: the codec without the container, for Vorbis carried in
  something other than Ogg.
- `ogg`: the container on its own: `PageReader` (checksummed pages,
  resynchronisation after damage) and `PacketReader` (packets of one
  logical stream reassembled across pages).
- The complete Vorbis I decode: identification, comment and setup
  headers; codebooks with lattice (type 1) and explicit (type 2) vector
  lookup; floor 0 and floor 1; residue types 0, 1 and 2; channel
  coupling; the inverse MDCT (through a complex FFT of a quarter block);
  windowing and overlap-add for any mix of short and long blocks.

## Contract

- **Every input is hostile.** No input makes the decoder panic, loop
  without end or allocate without bound. Header fields are checked
  against the specification and every count against the bytes present;
  codebooks share a budget of `MAX_CODEBOOK_ENTRIES` entries and of
  listed and expanded vector values (about 30 MiB of tables at most);
  packets are capped at `MAX_PACKET_BYTES`.
- **Work follows output.** A vector is read only as far as the
  partition (or floor order) it fills, so a codebook of many dimensions
  cannot make a small packet expensive: a packet costs at most a few
  passes over the values it decodes. Opening searches back from the end
  for the last page, each byte once and at most `MAX_TAIL_SCAN_BYTES`
  (64 MiB) back, without checksumming pages of other streams, and gives
  up after checksumming 64 MiB of failed candidates: junk after the last
  page costs a few milliseconds, not time that grows with its square.
- **Whole-stream decoding is bounded.** `decode` refuses a stream of more
  than `MAX_DECODE_SAMPLES` samples with `TooLong` (stream it instead);
  the stated length reserves at most a megasample up front.
- **Damage is not an error.** A page with a bad checksum is skipped and
  the reader resynchronises; a packet whose pages were lost is dropped; a
  packet that ends early decodes as the specification says. Lost pages
  (a break in the page sequence, including the first audio page) become
  silence up to the next granule, so positions and the length stay the
  declared ones, as long as the claimed gap is believable: at most twice
  what this stream's own pages carry per lost page, and at most a
  minute. A larger claim is not filled, so a small file cannot decode
  to hours of silence. After a lost next-to-last page the end is placed
  by the last page's granule, which may be early by the end trim (less
  than one packet). Errors
  (`VorbisError`) are for streams that cannot be decoded at all and for
  failures of the byte source.
- **Exact length.** Granule positions decide the length: samples a stream
  marks for trimming at its start or end are never returned, so
  `total_frames` is exact and a file decodes to the clip that was encoded.
- **Sample-exact seeking.** `seek` bisects over pages to a point before
  the target, primes the decoder and discards up to the target: the
  frames after a seek equal those a decode from the start gives there.
- **No allocation per packet.** Decoding memory is sized when a stream is
  opened; reading and seeking allocate nothing. `read` refuses a buffer
  shorter than one frame (`OutputTooSmall`) rather than returning 0, and
  a seek past the end leaves the reader at the end.
- **No clocks, files or threads.** The caller supplies the bytes.
- Channels come in the Vorbis order (see the crate documentation).

## What is not here

- Chained streams: only the first Vorbis link of a file is decoded.
- A stream whose last page lies more than `MAX_TAIL_SCAN_BYTES` before
  the end of the source, or behind more junk of fake pages than the
  search checksums, reports no length; it still decodes.
- Encoding.
- Floor 0 is implemented from the specification but no current encoder
  writes it, so it is checked by construction only, not against a
  reference decoder.

## Testing

Unit tests cover the bit reader, codeword assignment and lookup, floor 1
line drawing, the inverse MDCT against its definition, and the headers.
`tests/synthetic.rs` builds complete streams in code (floor 1, residue 2,
coupling, short and long blocks, packets across pages) to check lengths,
start and end trimming, seeking by bisection against a linear decode, lost
pages, output recorded from the verified decoder, and thousands of damaged
streams for panics and runaway output. `tests/hostile.rs` builds streams
crafted to cost time or memory (codebooks of 65,535 dimensions, pages
claiming lost hours, junk tails of fake pages, oversized value tables) and
holds each to its bound.
`tests/corpus.rs` compares real files in `$RENEW_CODEC_CORPUS/ogg` with a
reference decode beside each (`<file>.f32`, interleaved little-endian
`f32` in the WAV channel order) and skips when the variable is unset; the
files are not part of the repository.

## Manifest

Machine-readable fields (maturity, dependencies, core status) live in
`Cargo.toml` under `[package.metadata.renew]`, which is authoritative.

## Using renew-vorbis 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-vorbis = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-vorbis --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
