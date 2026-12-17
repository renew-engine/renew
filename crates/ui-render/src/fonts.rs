//! Real fonts for the interface: a set of parsed faces that answers
//! layout's measurement questions and hands glyph outlines to
//! renderers.
//!
//! Layout asks in `Fixed`; a face answers in `f32`. The conversion
//! happens here, once, by rounding to the nearest raw fixed-point unit.
//! The face's own arithmetic is plain IEEE multiplication of numbers
//! read from the font file, so the same file gives the same answers —
//! and the same line breaks — on every machine.

use renew_font::{Face, FaceId, FontLibrary, GlyphId};
use renew_ui::kit::{BakedMetrics, Fixed, FontId, TextMetrics};

/// A set of font faces addressed by [`FontId`]: the first face added is
/// `FontId(0)`, the default every element starts with.
///
/// Ids with no face fall back to the built-in baked face, so an
/// interface still lays out and draws before any font is loaded.
#[derive(Debug, Default)]
pub struct Fonts {
    library: FontLibrary,
}

#[allow(
    clippy::cast_precision_loss,
    reason = "font sizes and advances are far inside an f32's exact range"
)]
fn to_f32(value: Fixed) -> f32 {
    value.to_bits() as f32 / 65536.0
}

#[allow(
    clippy::cast_possible_truncation,
    reason = "glyph measurements are thousands of pixels at most; the product fits an i64 with room to spare"
)]
fn to_fixed(value: f32) -> Fixed {
    if value.is_finite() {
        Fixed::from_bits((f64::from(value) * 65536.0).round() as i64)
    } else {
        Fixed::ZERO
    }
}

impl Fonts {
    /// An empty set: every id measures and draws as the baked face.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a face. Returns the id elements select it by.
    pub fn add(&mut self, face: Face) -> FontId {
        let id = self.library.add(face);
        FontId(u16::try_from(id.0).unwrap_or(u16::MAX))
    }

    /// Parse a `.ttf`, `.otf` or `.ttc` file's bytes and add its first
    /// face.
    ///
    /// # Errors
    ///
    /// Whatever the font parser refuses the bytes with.
    pub fn load(&mut self, data: Vec<u8>) -> Result<FontId, renew_font::FontError> {
        Ok(self.add(Face::parse(data)?))
    }

    /// The face behind an id, if one was added.
    #[must_use]
    pub fn face(&self, font: FontId) -> Option<&Face> {
        self.library.face(FaceId(u32::from(font.0)))
    }

    /// The font library's id for an interface font, if a face was added
    /// for it.
    #[must_use]
    pub fn face_id(&self, font: FontId) -> Option<FaceId> {
        let id = FaceId(u32::from(font.0));
        self.library.face(id).map(|_| id)
    }

    /// The underlying library, for renderers that draw through it.
    #[must_use]
    pub fn library(&self) -> &FontLibrary {
        &self.library
    }

    /// How many faces the set holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.library.len()
    }

    /// Whether the set holds no face.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.library.is_empty()
    }

    /// The glyph a face draws `ch` with; the missing glyph when it has
    /// none.
    pub(crate) fn glyph(face: &Face, ch: char) -> GlyphId {
        face.glyph(ch).unwrap_or(GlyphId(0))
    }
}

impl TextMetrics for Fonts {
    fn advance(&self, font: FontId, size: Fixed, ch: char) -> Fixed {
        let Some(face) = self.face(font) else {
            return BakedMetrics.advance(font, size, ch);
        };
        to_fixed(face.advance(Self::glyph(face, ch)) * face.scale(to_f32(size)))
    }

    fn kerning(&self, font: FontId, size: Fixed, left: char, right: char) -> Fixed {
        let Some(face) = self.face(font) else {
            return Fixed::ZERO;
        };
        to_fixed(
            face.kerning(Self::glyph(face, left), Self::glyph(face, right))
                * face.scale(to_f32(size)),
        )
    }

    fn ascent(&self, font: FontId, size: Fixed) -> Fixed {
        match self.face(font) {
            Some(face) => to_fixed(face.line_metrics(to_f32(size)).ascent),
            None => BakedMetrics.ascent(font, size),
        }
    }

    fn descent(&self, font: FontId, size: Fixed) -> Fixed {
        match self.face(font) {
            Some(face) => to_fixed(face.line_metrics(to_f32(size)).descent),
            None => BakedMetrics.descent(font, size),
        }
    }

    fn line_height(&self, font: FontId, size: Fixed) -> Fixed {
        match self.face(font) {
            Some(face) => to_fixed(face.line_metrics(to_f32(size)).line_height),
            None => BakedMetrics.line_height(font, size),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Bytes that are not a font are refused, and an id with no face
    /// measures as the baked face at every size there is.
    #[test]
    fn hostile_bytes_and_sizes_are_answered() {
        let mut fonts = Fonts::new();
        for bytes in [Vec::new(), vec![0u8; 3], vec![0xff; 4096], b"OTTO".to_vec()] {
            assert!(fonts.load(bytes).is_err());
        }
        assert!(fonts.is_empty());
        assert_eq!(fonts.len(), 0);
        assert!(fonts.face(FontId(u16::MAX)).is_none());
        assert!(fonts.face_id(FontId(0)).is_none());
        for size in [
            Fixed::MIN,
            -Fixed::ONE,
            Fixed::ZERO,
            Fixed::EPSILON,
            Fixed::from_int(16),
            Fixed::MAX,
        ] {
            for font in [FontId(0), FontId(u16::MAX)] {
                for ch in ['A', ' ', '\u{0}', '\u{1f600}', char::MAX] {
                    assert_eq!(
                        fonts.advance(font, size, ch),
                        BakedMetrics.advance(font, size, ch)
                    );
                    let _ = fonts.kerning(font, size, ch, 'V');
                }
                let _ = fonts.ascent(font, size);
                let _ = fonts.descent(font, size);
                let _ = fonts.line_height(font, size);
            }
        }
    }
}
