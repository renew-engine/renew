# renew-image

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/image) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Images in memory: decoding, encoding, conversion, resizing and mip chains,
the image half of a texture pipeline. Bytes in, pixels or bytes out; nothing
here touches the filesystem, reads a clock or keeps state between calls.

**At a glance**

- Decoders chosen by content: PNG, JPEG, TGA and more (the full table is below)
- Encoders, pixel-format conversion, resizing and mip chains
- Atlas packing and BC1, BC3, BC4 and BC5 block compression

```rust
use renew_image::{decode, encode_png, ops};

let image = decode(&bytes)?;                                  // any supported file
let mips = ops::mip_chain(&image, &ops::MipOptions::default())?;
let png = encode_png(&mips[1])?;
```

## What exists

**`Image`** — width, height, a `PixelFormat` (`R8`, `Rg8`, `Rgba8`, `R16`,
`Rgba16`, `Rgba32F`), an sRGB flag, and bytes row-major from the top.
`ImageView` borrows a rectangle; `row`, `rows` and `pixel` read it.

**Decoding by content** (`decode`, `decode_with`, `sniff`):

| Format | Reads | Result |
|---|---|---|
| PNG | every colour type and depth, Adam7, `tRNS`, `gAMA`/`sRGB`, `pHYs` density | `R8`, `Rg8` (grey + alpha), `Rgba8`, `R16`, `Rgba16` |
| JPEG | baseline, extended, progressive; 8-bit and 12-bit; grey, YCbCr, RGB, CMYK/YCCK | `R8` or `Rgba8` (`R16`/`Rgba16` for 12-bit), with orientation and density |
| TGA | types 1, 2, 3, 9, 10, 11; 8/15/16/24/32 bits; colour maps; both origins | `R8`, `Rg8` or `Rgba8` |
| BMP | 1/4/8-bit palettes, RLE4/RLE8, 16/24/32-bit, bit masks, top-down | `Rgba8` |
| Radiance HDR | flat, old and new run-length scanlines, all eight orientations | `Rgba32F` |
| OpenEXR | single-part scanline files; uncompressed, RLE, ZIPS, ZIP; half, float and uint channels | `Rgba32F` |
| QOI | the whole format | `Rgba8` |
| WebP | lossy (VP8 key frames, both loop filters, segments) and lossless (VP8L), with alpha; an animation reads as its first frame | `Rgba8` |
| DDS | masks, FourCC and DX10 headers; mips, arrays, cubes; BC1–BC5 decompressed | first surface as an image |
| KTX2 | uncompressed and BC formats without supercompression | first surface as an image |

**Encoding**: `encode_png`, `encode_tga` (optionally run-length),
`encode_bmp`, `encode_hdr`, `encode_exr` (float, ZIP), `encode_qoi`,
`texture::encode_dds`.

**`texture`** — `Texture` keeps what a GPU file holds: the format (plain
pixels or BC1/2/3/4/5/7 blocks carried untouched), mip levels, array layers
and cube faces. `decode_texture` reads DDS and KTX2 whole.

**`ops`**:
- `convert` between formats and transfer curves; `to_linear`, `to_srgb`;
  `premultiply`, `unpremultiply` (in linear light).
- `swizzle`, `pack_channels` (occlusion / roughness / metallic into one
  texture), with inverted channels.
- `flip_horizontal`, `flip_vertical`, `rotate90/180/270`, `orient` (undo an
  Exif orientation), `crop`, `blit`.
- `resize`: box (an exact area average at every ratio), bilinear, bicubic
  (Catmull–Rom), Lanczos-3; filters widen when shrinking; in linear light,
  colour weighted by alpha — where everything a filter reads is fully
  transparent, colour is the unweighted average, so colour kept under zero
  alpha survives, and where bicubic or Lanczos lobes cancel most of the
  alpha the colour overshoots no more than the same filter does on an
  opaque picture; clamp or wrap. Those corrections are computed only for
  the pixels that need them.
- `mip_chain`: colour, normal-map (renormalised, two- or three-channel) and
  data modes; alpha weighting as `resize` (switchable); alpha-coverage
  preservation for cut-outs.
- `normal_from_height`.
- `equirect_to_cube`, `cube_to_equirect`; `sh9_from_equirect`,
  `sh9_irradiance`, `sh9_radiance` for ambient light.

**`atlas`** — `pack_rects` (skyline bottom-left) and `build_atlas`, with
padding and edge extrusion.

**`bc`** — encoders for BC1 (with punch-through alpha), BC3, BC4 and BC5;
decoders for BC1 to BC5; `compress_chain` from a mip chain to a `Texture`.

## Contract

- Every decoder validates exhaustively: malformed bytes are a named `Error`,
  never a panic, in time and memory bounded by `Limits` (default 16384 ×
  16384, 1 GiB). The limits are checked on the real header — a PNG whose
  first chunk is not `IHDR` is refused — and in the format the image is
  returned in, before a decoder allocates. No decoder sizes anything from a
  count the file is too short to hold, except where the format names many
  pixels in a few bytes (an end-of-bitmap code in run-length BMP, a deflate
  or run-length stream in HDR, EXR, PNG and WebP); those allocate one
  picture within the limits, and only once the file holds at least the
  shortest data that could produce it (a compressed EXR, for one, needs a
  64th of its samples for run-length chunks and a 1032nd for deflate).
  Working memory peaks near twice `max_bytes`, plus the file (HDR: 1.25×
  the picture, whatever its orientation), and the returned image keeps a
  buffer exactly its size. A buffer the limits admit but the system cannot
  allocate is `TooLarge`, as is an operation's output of that kind
  (`Image::new`, `resize`, `mip_chain`, the cube-map conversions), and so
  is any single buffer past 16 GiB, refused before the system is asked
  because some systems grant any size and fail only when it is used. JPEG
  decode time is bounded by `Limits::max_passes`, a work budget over all
  scans that charges every block a scan visits (measured on a busy
  desktop, the worst scan shapes take 4–9 s for a 16384 × 16384 grey frame
  at the default budget and under half a second at 4096 × 4096; lower
  `max_passes` or the size limits to bound it further); OpenEXR counts every stored channel against `max_bytes`,
  and decodes each chunk of lines once; every other format does work
  linear in the picture and the file.
- Only JPEG decodes past truncation or damage, and says so in
  `Decoded::truncated` / `damaged`; every other format refuses.
- Rows run top to bottom. 16-bit and float channels are little-endian.
  Float images are linear light; integer images say which they are. Alpha is
  straight unless the caller premultiplies.
- Widening treats one channel as grey and two as grey + alpha; `swizzle` and
  `pack_channels` move stored channels literally. Two channels that are
  data (a BC5 or `R8G8` normal map) widen as data with
  `ops::swizzle(&image, [Channel::R, Channel::G, Channel::Zero, Channel::One], PixelFormat::Rgba8)`.
- Cube faces are ordered +X, −X, +Y, −Y, +Z, −Z with Vulkan/OpenGL
  orientation. An equirectangular image has +Y at the top and −Z at its
  centre, +X to the right of centre.
- Judgement calls, where files in the wild disagree with their own headers:
  a 32-bit BMP without an alpha mask and a 32-bit TGA that declares no
  alpha bits still use their fourth byte as alpha when any pixel has some,
  and are read as opaque when it is zero everywhere. Radiance HDR values are
  `mantissa · 2^(exponent − 136)`. Interpolated BC1–BC5 palette entries are
  rounded to nearest. Older DDS files cannot say whether they are sRGB:
  colour formats are flagged sRGB, one- and two-channel and float data
  linear; a legacy DDS mask with no bit inside the pixel (as one common
  writer emits for luminance) is read from where that channel
  conventionally sits. Run-length BMP pixels the stream never names are
  palette entry zero; a stream that stops without an end code is truncated,
  and a top-down (negative height) run-length file, which the format does
  not define, is refused by name.
- Every operation returns a new image; only `blit` writes into its target.
- Output is a pure function of the input: the same call gives the same bytes.

## What is not there

- BC7 and BC6H: BC7 blocks are carried by `Texture` but neither decoded nor
  encoded; BC6H and signed BC4/BC5 are refused by name. No BC2 encoder.
- KTX2 supercompression (Zstandard, BasisLZ) and Basis Universal payloads;
  ASTC and ETC formats; volume textures.
- WebP animation playback (only the first frame is read) and a WebP
  encoder.
- OpenEXR beyond scanline ZIP: tiled, deep and multi-part files and the
  PIZ, PXR24, B44 and DWA compressions are refused by name.
- GIF, PSD, TIFF.
- A JPEG encoder; palette output for PNG.
- Colour management beyond sRGB ↔ linear (ICC profiles are ignored; PNG
  `gAMA` is honoured only as "linear or not").
- Parallelism: every operation runs on the calling thread.

## How it was checked

Round trips for every encoder; hand-built files for the variants the
encoders never write (palettes, bit fields, run-length BMP, colour-mapped
and 16-bit TGA, legacy DDS headers, KTX2); every prefix and random
corruption of each encoded file. `tests/hostile.rs` holds the files built to
cost more than they weigh (a decoy PNG header, run-length and EXR offset
tables that name little or name one chunk many times, compressed EXR with
no data, block data sized by a lie, a JPEG of thousands of one-coefficient
scans) and every operation at NaN, infinite, zero and extreme arguments,
including sizes that fit a `usize` but not memory. WebP
is checked against small files from the reference encoder: lossless ones
against the formula that drew them, lossy ones against a hash of the
reference decoder's output, which this decoder reproduces bit for bit.
`tests/real_files.rs` reads the images in `RENEW_TEST_IMAGE_DIR` only, skips
cleanly without it, and writes pictures for a person to look at under
`CARGO_TARGET_DIR`.

## Provenance of transcribed tables

The VP8 constant tables (`src/codec/vp8_tables.rs`) are transcribed, as
numbers only, from RFC 6386 sections 11.5, 13.4, 13.5 and 14.1; the file's
header names each array, the RFC's copyright and the BSD 3-clause licence
of the reference decoder attached to it. The 120-entry distance map of the
lossless decoder (`NEAR` in `src/codec/vp8l.rs`) is transcribed from the
WebP lossless bitstream specification, RFC 9649. No code was taken from
either.

## Using renew-image 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-image = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-image --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
