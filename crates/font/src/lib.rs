//! Fonts: TrueType parsing, glyph rasterisation, distance fields, atlases and text layout.
//!
//! From the bytes of a font file to rectangles a renderer can draw:
//!
//! 1. [`Face`] parses a `.ttf`, a `.otf` (TrueType or PostScript outlines)
//!    or one face of a `.ttc` and answers metrics, character-to-glyph,
//!    kerning, ligature and outline queries. The file is untrusted: every
//!    read is checked.
//! 2. [`Rasterizer`] turns an [`Outline`] into anti-aliased coverage, a
//!    signed distance field or a multi-channel one.
//! 3. [`GlyphAtlas`] packs glyph images into one image on demand and
//!    reports which texels changed.
//! 4. [`TextLayout`] turns UTF-8 text into positioned glyphs, lines, quads
//!    and caret geometry.
//!
//! Font bytes and every number a caller passes are treated as hostile:
//! each public function returns, for any input, an error or a documented
//! sanitised result in bounded time and memory.
//!
//! Everything is plain data and runs on the CPU. The crate reads no files,
//! no clock and spawns nothing; the caller supplies font bytes and uploads
//! the atlas.
//!
//! Coordinates: outlines and raw metrics are in font units with y up;
//! layouts, quads and carets are in pixels with y down, measured from the
//! top-left corner of the layout box.

// Fonts are 16-bit tables scaled to floating-point pixels: the numeric
// casts below are the subject matter, each one bounded by the format (a
// u16 glyph count, a bitmap side capped at 4096) or deliberately
// saturating (float to integer on values clamped just before).
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_precision_loss,
    clippy::cast_sign_loss,
    clippy::cast_lossless,
    clippy::many_single_char_names,
    clippy::similar_names,
    clippy::too_many_lines,
    clippy::module_name_repetitions,
    clippy::float_cmp
)]
#![deny(clippy::print_stdout, clippy::print_stderr)]

mod atlas;
mod cff;
mod cursor;
mod error;
mod face;
mod glyf;
mod layout;
mod library;
mod otl;
mod outline;
mod raster;
#[cfg(test)]
mod tests;

pub use atlas::{AtlasConfig, AtlasGlyph, AtlasMode, AtlasRect, GlyphAtlas, GlyphKey};
pub use cursor::{next_char, next_word, prev_char, prev_word, word_range};
pub use error::FontError;
pub use face::{Face, FaceMetrics, GlyphId, LineMetrics};
pub use layout::{
    Affinity, Align, Caret, CaretPosition, Decoration, GlyphKind, GlyphQuad, LayoutOptions, Line,
    Overflow, PositionedGlyph, TextLayout, TextRun, TextStyle, VerticalAlign, Wrap, measure,
};
pub use library::{FaceId, FontLibrary};
pub use outline::{Bounds, Outline, Point, Segment};
pub use raster::{GlyphBitmap, MAX_BITMAP_SIDE, Rasterizer};
