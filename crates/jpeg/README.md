# renew-jpeg

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/jpeg) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

A JPEG decoder that answers for every byte string. Bytes in, pixels out; no
dependencies, no filesystem, no state between calls.

**At a glance**

- Baseline, extended sequential and progressive JPEG, 8-bit and 12-bit
- Greyscale, YCbCr, RGB and CMYK; every sampling factor from 1 to 4
- Restart intervals with resynchronisation, Exif orientation and density
- Caps on dimensions and working memory, checked before anything is allocated

```rust
let decoded = renew_jpeg::decode(&bytes)?;
// decoded.pixels: width * height * channels * bytes-per-sample bytes, top row first
// decoded.info:   size, coding process, colour model, sampling, Exif orientation, density
```

## What exists

- **Processes**: baseline (SOF0), extended sequential (SOF1) and progressive
  (SOF2) DCT with Huffman coding. Samples are 8-bit, or 12-bit in the
  extended and progressive processes; 12-bit files come back as 16-bit
  samples (`Gray16`, `Rgb16`, little-endian) widened to the full range.
- **Colour**: greyscale, YCbCr, RGB (Adobe transform 0 or `R`,`G`,`B`
  component ids), and CMYK / YCCK as Adobe writes them. Output is grey for
  one component and RGB for everything else; inks are converted to RGB by
  multiplication, without a colour profile.
- **Sampling**: every factor from 1 to 4 in each direction (4:4:4, 4:2:2,
  4:2:0, 4:4:0, 4:1:1 and the rest). Chroma is brought to full size by linear
  interpolation between sample centres, vertical and horizontal in one step
  at 16-bit precision.
- **Restart intervals**, with resynchronisation: a damaged interval costs
  only itself, because the next restart marker's number says where decoding
  resumes.
- **Inverse DCT**: the Loeffler–Ligtenberg–Moschytz integer transform in
  13-bit fixed point. Output is bit-identical to the reference decoder's
  accurate integer path wherever no chroma upsampling is involved.
- **Metadata**: JFIF density; Exif orientation and resolution (both byte
  orders); the Adobe colour transform. `read_info` reads headers only.
- **Limits**: `Limits` caps width, height and working memory before anything
  is allocated (defaults: 16384 × 16384, 512 MiB), and the entropy-decoding
  work of all scans together (`max_passes`, default 16 passes over the
  frame). Each scan is charged, per block it covers, its band's
  coefficients plus 64 for visiting the block at all — a block an
  end-of-band run skips still costs time. A baseline file needs one pass,
  the usual progressive scripts three to five (five at most among 246 real
  files). A scan past the budget is not decoded; the result is flagged
  damaged. Decode time is therefore within about twice what `max_passes`
  full passes over the largest admitted frame cost, whatever the number or
  shape of the scans: measured on a busy desktop, the worst scan shapes
  take under 0.5 s for a 4096 × 4096 grey frame and 4–9 s for a
  16384 × 16384 one (which needs a 1 GiB memory limit) at the default
  budget. Lower the limits to bound it further.

## Contract

- No input panics, overflows, allocates past the limits or works past
  them. Structural faults —
  a segment that overruns the file, a Huffman table that is not a prefix
  code, a scan naming a component the frame lacks — are a named `Error`.
- Once a frame header and one scan have been read, missing or corrupt
  entropy-coded data does **not** fail the decode. What is there is decoded;
  the rest stays mid-grey, or at the coarser quality a progressive file had
  reached. `Decoded::truncated` and `Decoded::damaged` report it, and
  `Options::strict` turns both into errors.
- Pixels are returned as stored. The Exif orientation is reported, not
  applied.
- Decoding is a pure function of the bytes and the options.

## What is not there

- 16-bit precision, arithmetic coding, lossless and hierarchical processes:
  refused by name (`UnsupportedPrecision`, `UnsupportedCoding`).
- An encoder.
- Reduced-size decoding (DCT scaling) and colour management (ICC profiles are
  skipped).
- DNL-defined heights (a frame height of zero is `ZeroExtent`).

## How it was checked

The unit tests cover the bit reader, Huffman tables, the inverse transform
against its floating-point definition, Exif parsing and each structural
error. Four sub-kilobyte files drawn from formulas are committed in
`tests/fixtures` — 4:2:0 baseline, 4:2:0 progressive, 4:4:4 baseline and a
grey file with a restart marker every two MCUs — and decoded against the
formula; they also carry the truncation and corruption tests, the
restart-recovery test (a destroyed interval costs only itself) and the
work-budget test (files of thousands of cheap scans of every band width,
the blocks visited counted against the budget). The directory in
`RENEW_TEST_IMAGE_DIR`, when set, adds real files: the decoded mean colour is
compared with the mean the DC coefficients imply. Two small 12-bit files are
embedded too, since no common tool writes them; 12-bit progressive files
have not been exercised.

## Using renew-jpeg 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-jpeg = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-jpeg --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
