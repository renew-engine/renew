# renew-font

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/font) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

From the bytes of a font file to rectangles a renderer can draw. Pure CPU, no dependencies.

**At a glance**

- A TrueType and OpenType parser that treats every font file as untrusted
- A glyph rasteriser and signed distance fields
- A glyph atlas for many faces and sizes
- Text layout: kerning, wrapping, alignment, ellipsis, rich runs, fallback, carets and selection

```
font bytes ──► Face ──► Outline ──► Rasterizer ──► GlyphAtlas (R8 or RGB image, dirty rects)
                 │                                      ▲
                 └──► TextLayout (glyphs, lines, carets) ┴──► GlyphQuad (position + UV + colour)
```

## What exists

**Face** — a parser for TrueType and OpenType files (`.ttf`, `.otf` with TrueType or PostScript
outlines, and `.ttc` collections by face index).

- Tables: `head`, `hhea`, `maxp`, `hmtx`, `cmap` (formats 0, 4, 6, 12, 13; Unicode subtables
  preferred, Windows symbol encoding handled), `loca`, `glyf` (simple glyphs; composite glyphs
  with offsets, uniform / x-y / 2x2 transforms, nested components and point-matched placement;
  an offset flagged as scaled is transformed with its component, as the OpenType specification
  says, and any other is added as it is), `CFF ` (version 1: Type 2 charstrings with local and global subroutines, hint operators
  skipped, flex operators, CID-keyed fonts with per-glyph font dictionaries),
  `kern` (format 0, Windows and Apple headers), `GPOS` pair adjustment (lookup type 2, formats 1
  and 2, through extension lookups), `GSUB` ligature substitution (lookup type 4, through
  extension lookups), `OS/2`, `name`, `post`.
- Queries: metrics in font units or pixels, character to glyph, advance, bearing, bounds,
  kerning, ligature, outline, family / style / full name, weight, bold / italic / monospace.
- Kerning comes from `GPOS` when the face has a `kern` feature there, otherwise from the `kern`
  table. The features read are `kern` and `liga` for the default language of the `DFLT`, `latn`,
  `cyrl` and `grek` scripts (the first script when none of those exist).

**Rasterizer** — outline to pixels.

- Coverage: the area of each pixel that the shape covers, computed from the edges themselves
  (each edge adds a trapezoid to the pixels it crosses and its full height to the pixels to
  their right), under the non-zero winding rule. Any size, any sub-pixel offset, either contour
  direction. The area is exact for contours that do not overlap; where two overlapping contours
  both cut through one pixel, their areas are added and capped, so that pixel can be darker
  than the true union.
- Signed distance field computed from the outline itself, with a chosen spread and texel size.
  Edges buried inside overlapping or touching contours are discarded first (every outline with
  more than one contour is checked, and lines are cut where they pass into another contour),
  so the field measures to the real boundary and stacked components leave no seams.
- Multi-channel distance field (three distances per texel, drawn through their median), which
  keeps corners sharp when a small field is drawn large. Each smooth stretch of outline between
  corners carries two of the three channels; the result is then checked against the outline at
  sixty-four points inside every block of texels the edge passes through, and wherever the
  median would land on the wrong side the texels fall back to the plain distance. Beyond two
  texels from the edge all three channels are the plain distance, so outlines, glows and
  shadows read from other levels of the field stay clean (their corners are round).

**GlyphAtlas** — one image for any number of faces and sizes: coverage or distance field in one
byte per texel, or a multi-channel distance field in three.

- Glyphs are rasterised and packed the first time they are asked for (shelves by height class,
  freed slots reused).
- Dirty rectangles say which texels to upload; `generation()` says when cached quads went stale;
  `size_generation()` says when the texture must be recreated.
- When full, the atlas optionally doubles its height up to a limit, then frees the least
  recently used glyphs that were not asked for in the current frame. Live glyphs never move.
  A glyph that still finds no room is not rasterised and not tried again until the next frame
  or eviction; `dropped_glyphs()` counts such requests, so a program can tell that its atlas is
  too small.
- The padding around every live glyph is empty whatever was there before: placing a glyph
  empties its slot and the `padding` texels around it, which no other live glyph can occupy.
  A freed glyph is not erased (that would upload it again for nothing), so the free parts of
  the image may still show old glyphs.
- A small always-opaque block (`white_uv()`) lets solid bars share the text's draw call.

**TextLayout** — UTF-8 text to positioned glyphs.

- Kerning and ligatures; letter, word, line and paragraph spacing; tab stops.
- Wrapping at a width: after spaces and hyphens, at soft hyphens (which then show a hyphen),
  between CJK characters (closing punctuation never starts a line, opening punctuation never
  ends one), never at no-break spaces, and inside a word only when the word alone is longer than
  the line. Or anywhere, or not at all.
- Alignment left / centre / right / justified; vertical alignment in a box.
- Line limit and height limit, with an ellipsis or a plain cut; an unwrapped label cut to its
  width.
- Rich text as runs, each with face, size, colour, underline, strikethrough and spacing; mixed
  sizes share a baseline.
- Font fallback per face and global, for characters a face lacks.
- Auto-size: the largest size in a range at which the text fits its box without splitting a
  word. Revealing a byte range of a finished layout (text that types itself out).
- Characters that are never drawn (joiners, direction marks and isolates, variation selectors,
  tags, the byte order mark, control characters) take no room and produce no quad, whatever
  glyph a face holds for them. Line feed, carriage return (alone or before a line feed),
  vertical tab, form feed, next line, line separator and paragraph separator all end a line.
- Measuring; caret geometry by byte index; hit testing; selection rectangles; caret movement up,
  down, to line start and end. A caret position carries an affinity, so that the end of a
  wrapped line and the start of the next are different places, and a caret never stops between
  a letter and a mark that rides on it. `next_char`, `prev_char`, `next_word`, `prev_word` and
  `word_range` move over the string itself.
- Output is plain data: `GlyphQuad` rectangles with normalised UVs and colour, and the atlas as
  `&[u8]` with its size.

## Contract

- **Font files are untrusted.** Every offset and length read from a file is bounds-checked at the
  point of use, and offset arithmetic cannot overflow (files over 1 GiB are refused, which keeps
  every sum inside a 32-bit `usize` too). Parsing and every query return an error or "no such
  thing" for malformed data; nothing panics and nothing loops without a fixed bound. Composite
  glyphs are limited to 8 levels, 512 components and 100 000 points, charstrings to 10 nested
  calls and 400 000 operators, any glyph to 50 000 segments; a glyph past that is
  `FontError::TooComplex`. A glyph whose outline has a coordinate that is not finite, or more
  than 2^20 font units from the origin, is `FontError::BadGlyph`: charstring arithmetic can
  produce such numbers, and none leaves the decoder.
- **Every call returns, whatever the numbers.** An outline built by a caller with a coordinate
  that is not finite has no bounds and draws as an empty bitmap. The rasteriser counts its work
  in whole steps (cells touched, texels visited, outline probes) against fixed budgets — two
  million cells for coverage, twenty million texel visits for a distance field, five million
  edge tests for the probes that sort a field's boundary out — and charges each step before it
  is taken, inside every loop, so no single edge can run far past a budget. When the coverage or
  texel budget runs out the bitmap comes back empty; when the probe budget does, the edges not
  yet examined are used as they are (a possible seam where contours overlap, nothing worse). A
  glyph at text sizes uses a thousandth of these budgets; the most expensive outlines found,
  from a font file or from a caller, cost under a tenth of a second in a release build (two to
  three times that with other work running on the machine). Sizes, spacings, widths and
  spreads that are not finite, negative or absurd are replaced as each item's documentation
  says; none is passed on. A multi-channel field is computed up to 1024 texels a side (past
  that, and for a glyph with so many edges and so wide a spread that three channels exceed the
  budget, all three channels hold the plain distance).
- **Memory.** A face holds its file bytes (shared between the faces of a collection loaded
  together) plus about 50 KB of lookup tables. A rasteriser's scratch buffers are sized by the
  bitmap; one that a single large glyph grew past about a million entries is freed when that
  call ends, and `Rasterizer::release_memory` frees them all.
- **The crate does no I/O.** It reads no files and no clock and spawns no threads. The caller
  reads the font and uploads the atlas.
- **Coordinates.** Outlines and raw metrics are in font units, y up, origin at the pen position
  on the baseline. Layouts, quads and carets are in pixels, y down, origin at the top-left of the
  layout box. Atlas rows run top to bottom; UVs are normalised with v down.
- **Text indices are byte offsets** into the UTF-8 text; for rich text, into the runs' texts
  joined end to end. Caret functions always return character boundaries.
- **A layout holds one entry per character** (or ligature), spaces, tabs and line feeds included,
  in text order. `lines()` is never empty: empty text has one empty line, and text ending in a
  line feed has a final empty line, so a caret always has a place.
- **Line box** = (ascent + descent + line gap) x `line_spacing`, the text centred in it. Fallback
  glyphs do not change a line's height.
- **Colours** are passed through untouched; the engine's convention is linear RGBA.
- **Steady state does not allocate**: a `TextLayout`, a `Rasterizer`, an `Outline` and a
  `GlyphBitmap` keep their buffers between uses.
- **Atlas validity.** Glyphs asked for since `begin_frame()` are never evicted. Quads kept across
  frames must be rebuilt when `generation()` changes. Each placed glyph is reported in
  `dirty_rects()` with its padding, and nothing else changes, so a texture updated from them
  matches `pixels()` exactly and an eviction uploads nothing of its own. Past 64 rectangles in
  one frame the two that waste least are merged. `dirty_bounds()` is their union: simpler, but
  after evictions new glyphs land in freed slots all over the atlas, so it can cover most of
  it; upload the rectangles for the smallest transfer. A fixed-size atlas (the
  default) never changes what a UV means; a growing one does, and announces it through
  `size_generation()`.
- **Drawing.** Coverage is linear area: no gamma correction or stem darkening is baked in.
  Coverage atlas: `alpha = texel`, quads on whole pixels, nearest or bilinear sampling.
  Distance-field atlas: bilinear sampling and
  `alpha = clamp((texel - 0.5) * distance_range + 0.5, 0, 1)`, where `texel` is the one channel
  or, for a multi-channel atlas, `median(r, g, b)` of the three interpolated channels. An outline
  of `w` pixels uses the same expression with `+ w` inside the clamp; thicker or thinner weights
  shift the `0.5`. A quad with `distance_range` 0 comes from a coverage atlas: its texel is the
  alpha. Decoration bars sample the opaque block and carry a range under which the formula
  gives full opacity, so one shader path draws them.

## What is not there

- Right-to-left text and bidirectional reordering.
- Complex-script shaping: Arabic joining, Indic reordering, mark positioning, contextual
  substitutions. Only pair kerning and standard ligatures are applied.
- Variable PostScript outlines (`CFF2`): such files are refused with `FontError::Unsupported`.
  In `CFF `, accented glyphs built with the deprecated four-operand `endchar` come out empty.
- Variable-font axes: a variable font loads as its default instance.
- Hinting. Small text is rendered unhinted with sub-pixel positioning.
- Colour and bitmap glyphs (emoji fonts), vertical writing.
- A true-distance fourth channel beside the three of a multi-channel field, and sharp corners
  on outlines drawn from one: effects away from the edge use the plain distance.
- Detail finer than the stored field: a distance field samples distance at texel centres, so a
  stroke thinner than about one and a half texels of the stored size (the hairlines of a serif
  face stored at 32 px) breaks up, and a multi-channel field drawn at six times its stored size
  or more shows small chips where strokes join at an inside corner. Store such faces larger.
- Exact union coverage for overlapping contours (see the rasteriser above).
- `kern` subtable formats other than 0; language-specific `GPOS`/`GSUB` features.
- Hyphenation dictionaries and full Unicode line-breaking classes; the break rules are the
  subset listed above.

## Verifying by eye

`cargo test -p renew-font --release --test system_fonts -- --nocapture` reads fonts from
`C:/Windows/Fonts` (or the directory in `RENEW_TEST_FONT_DIR`), skips what is absent, prints
timings and writes pictures to the build's temporary directory: `paragraph.png` (sizes,
wrapping, alignment, rich text, caret and selection), `sdf_text.png` (one distance field drawn
from 14 to 200 px, with outlines), `msdf_compare.png` and `msdf_detail.png` (one-channel against
three-channel fields, magnified), and the atlases themselves. It also reads every font in the
directory and decodes every glyph. `RENEW_TEST_EXTRA_FONTS` (paths separated by `;`) adds font
files from elsewhere, for instance `.otf` files with PostScript outlines, to `extra_fonts.png`
and to the damaged-file test.

## Using renew-font 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-font = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-font --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
