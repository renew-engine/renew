//! The set of loaded faces and their fallback chains.

use std::sync::Arc;

use crate::error::FontError;
use crate::face::{Face, GlyphId};

/// Most faces [`FontLibrary::load_collection`] takes from one file.
const MAX_COLLECTION_FACES: u32 = 256;

/// Names one face inside a [`FontLibrary`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct FaceId(pub u32);

/// Every face a program has loaded, plus which faces stand in for which
/// when a glyph is missing.
///
/// Faces are never removed, so a [`FaceId`] stays valid for the library's
/// lifetime.
#[derive(Debug, Default)]
pub struct FontLibrary {
    faces: Vec<Face>,
    /// Per-face fallback chains, indexed like `faces`.
    fallbacks: Vec<Vec<FaceId>>,
    global: Vec<FaceId>,
}

impl FontLibrary {
    /// An empty library.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses the first face of a font file and adds it.
    ///
    /// # Errors
    ///
    /// The [`FontError`] from parsing; the library is unchanged.
    pub fn load(&mut self, data: Vec<u8>) -> Result<FaceId, FontError> {
        self.load_index(data, 0)
    }

    /// Parses face `index` of a font file (collections hold several) and adds it.
    ///
    /// # Errors
    ///
    /// The [`FontError`] from parsing; the library is unchanged.
    pub fn load_index(&mut self, data: Vec<u8>, index: u32) -> Result<FaceId, FontError> {
        Face::parse_index(data, index).map(|face| self.add(face))
    }

    /// Parses every face of a font file and adds them all, in file order.
    /// The faces share one copy of the file's bytes.
    ///
    /// # Errors
    ///
    /// The first [`FontError`] met; the library is unchanged.
    pub fn load_collection(&mut self, data: Vec<u8>) -> Result<Vec<FaceId>, FontError> {
        let count = Face::count_faces(&data)?;
        if count > MAX_COLLECTION_FACES {
            return Err(FontError::Unsupported {
                what: "a collection of more than 256 faces",
            });
        }
        let data = Arc::new(data);
        let faces = (0..count)
            .map(|index| Face::parse_shared(Arc::clone(&data), index))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(faces.into_iter().map(|face| self.add(face)).collect())
    }

    /// Adds an already parsed face.
    pub fn add(&mut self, face: Face) -> FaceId {
        let id = FaceId(self.faces.len() as u32);
        self.faces.push(face);
        self.fallbacks.push(Vec::new());
        id
    }

    /// The face behind an id.
    #[inline]
    #[must_use]
    pub fn face(&self, id: FaceId) -> Option<&Face> {
        self.faces.get(id.0 as usize)
    }

    /// Number of faces loaded.
    #[must_use]
    pub fn len(&self) -> usize {
        self.faces.len()
    }

    /// True when no face is loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.faces.is_empty()
    }

    /// Sets the faces tried, in order, when `face` has no glyph for a
    /// character. Replaces any earlier chain; unknown ids are ignored.
    pub fn set_fallbacks(&mut self, face: FaceId, chain: &[FaceId]) {
        let count = self.faces.len() as u32;
        if let Some(slot) = self.fallbacks.get_mut(face.0 as usize) {
            slot.clear();
            slot.extend(chain.iter().copied().filter(|f| f.0 < count && *f != face));
        }
    }

    /// Adds a face tried after every per-face chain (symbols, CJK, emoji outlines).
    pub fn add_global_fallback(&mut self, face: FaceId) {
        if (face.0 as usize) < self.faces.len() && !self.global.contains(&face) {
            self.global.push(face);
        }
    }

    /// Finds the face that will draw `ch` when the text asks for `face`:
    /// the face itself, then its fallback chain, then the global fallbacks.
    /// When nobody has the character the answer is `(face, GlyphId(0))`, the
    /// requested face's "missing glyph" box.
    #[inline]
    #[must_use]
    pub fn resolve(&self, face: FaceId, ch: char) -> (FaceId, GlyphId) {
        if let Some(g) = self.face(face).and_then(|f| f.glyph(ch)) {
            return (face, g);
        }
        self.resolve_fallback(face, ch)
    }

    #[cold]
    fn resolve_fallback(&self, face: FaceId, ch: char) -> (FaceId, GlyphId) {
        let chain = self
            .fallbacks
            .get(face.0 as usize)
            .map_or(&[][..], Vec::as_slice);
        for &candidate in chain.iter().chain(&self.global) {
            if let Some(g) = self.face(candidate).and_then(|f| f.glyph(ch)) {
                return (candidate, g);
            }
        }
        (face, GlyphId(0))
    }
}
