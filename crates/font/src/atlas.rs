//! A dynamic glyph atlas: one R8 image that glyphs are rasterised into on
//! demand, with shelf packing, least-recently-used eviction and dirty
//! rectangles for partial texture uploads.

use std::collections::{HashMap, HashSet};
use std::hash::{BuildHasherDefault, Hasher};

use crate::face::GlyphId;
use crate::library::{FaceId, FontLibrary};
use crate::outline::Outline;
use crate::raster::{GlyphBitmap, Rasterizer, coverage_extent, field_extent};

/// What the atlas stores for each glyph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AtlasMode {
    /// Anti-aliased coverage, one bitmap per glyph, pixel size and sub-pixel
    /// position. Sharpest at 1:1; draw with `alpha = texel`.
    Coverage,
    /// A signed distance field per glyph, shared by every size. Scales,
    /// outlines and glows from one texture; draw with
    /// `alpha = clamp((texel - 0.5) * distance_range + 0.5, 0, 1)`.
    Sdf {
        /// Pixels per em the fields are stored at (32 to 64 is typical).
        size: f32,
        /// Distance in texels encoded each side of the edge.
        spread: f32,
    },
}

/// How to build a [`GlyphAtlas`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AtlasConfig {
    /// Width in texels; fixed for the atlas's lifetime.
    pub width: u32,
    /// Initial height in texels.
    pub height: u32,
    /// The height may double up to this before glyphs are evicted. Equal to
    /// `height` (the default) the atlas never resizes. Growing changes what
    /// normalised UVs mean: when [`GlyphAtlas::size_generation`] changes,
    /// quads built earlier — in the same frame too — must be rebuilt.
    pub max_height: u32,
    /// What is stored per glyph.
    pub mode: AtlasMode,
    /// Empty texels kept between glyphs so that filtering does not bleed.
    pub padding: u32,
    /// Horizontal sub-pixel positions cached per glyph in coverage mode,
    /// 1..=4. Glyphs above 40 pixels per em always use one.
    pub subpixel_bins: u8,
    /// Distance-field mode only: store a three-channel field (RGB, three
    /// bytes per texel) whose median keeps corners sharp under
    /// magnification. Draw with `d = median(r, g, b)` in place of the
    /// single texel value; everything else is as in the one-channel mode.
    pub multi_channel: bool,
}

impl Default for AtlasConfig {
    fn default() -> Self {
        Self::coverage(1024, 1024)
    }
}

impl AtlasConfig {
    /// A coverage atlas of a fixed size: when it fills up, the glyphs unused
    /// for longest make room.
    #[must_use]
    pub fn coverage(width: u32, height: u32) -> Self {
        Self {
            width,
            height,
            max_height: height,
            mode: AtlasMode::Coverage,
            padding: 1,
            subpixel_bins: 3,
            multi_channel: false,
        }
    }

    /// A distance-field atlas storing glyphs at `size` pixels per em with
    /// `spread` texels of distance each side of the edge.
    #[must_use]
    pub fn sdf(width: u32, height: u32, size: f32, spread: f32) -> Self {
        Self {
            mode: AtlasMode::Sdf { size, spread },
            ..Self::coverage(width, height)
        }
    }

    /// A multi-channel distance-field atlas: as [`AtlasConfig::sdf`], with
    /// three bytes per texel. [`GlyphAtlas::mode`] still reports
    /// [`AtlasMode::Sdf`]; [`GlyphAtlas::channels`] tells the two apart.
    #[must_use]
    pub fn msdf(width: u32, height: u32, size: f32, spread: f32) -> Self {
        Self {
            multi_channel: true,
            ..Self::sdf(width, height, size, spread)
        }
    }
}

/// A rectangle of atlas texels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AtlasRect {
    /// Left edge.
    pub x: u32,
    /// Top edge.
    pub y: u32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

/// Which glyph image is wanted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlyphKey {
    /// The face the glyph belongs to.
    pub face: FaceId,
    /// The glyph.
    pub glyph: GlyphId,
    /// Pixels per em it will be drawn at.
    pub size: f32,
    /// The pen's horizontal position; only its fractional part matters, and
    /// only in coverage mode.
    pub subpixel_x: f32,
}

/// Where a glyph's image is in the atlas and how to place its quad.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AtlasGlyph {
    /// The glyph's texels.
    pub rect: AtlasRect,
    /// Pixels from the pen position (rounded down in coverage mode) to the
    /// quad's left edge.
    pub left: f32,
    /// Pixels from the baseline up to the quad's top edge.
    pub top: f32,
    /// Quad width in pixels at the requested size.
    pub width: f32,
    /// Quad height in pixels at the requested size.
    pub height: f32,
    /// Distance-field atlases: screen pixels covered by the texel value
    /// range 0..1 at the requested size. 0 for coverage atlases.
    pub distance_range: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    face: u32,
    glyph: u16,
    /// Quarter pixels per em; 0 in distance-field mode.
    size: u16,
    bin: u8,
}

/// Hashes the handful of small integers that make up a key.
///
/// Each value is folded in by an exclusive-or and a multiplication by 2^64
/// divided by the golden ratio, which sends consecutive integers far apart;
/// the high half of the product, where a multiplication mixes best, is then
/// folded onto the low half that a table indexes with.
#[derive(Default)]
struct KeyHasher(u64);

impl KeyHasher {
    #[inline]
    fn mix(&mut self, v: u64) {
        let product = (self.0 ^ v).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = product ^ (product >> 32);
    }
}

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.mix(u64::from(b));
        }
    }

    fn write_u8(&mut self, v: u8) {
        self.mix(u64::from(v));
    }

    fn write_u16(&mut self, v: u16) {
        self.mix(u64::from(v));
    }

    fn write_u32(&mut self, v: u32) {
        self.mix(u64::from(v));
    }
}

const NO_SHELF: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
struct Entry {
    key: CacheKey,
    x: u32,
    y: u32,
    w: u32,
    h: u32,
    left: i32,
    top: i32,
    last_used: u32,
    /// The shelf holding the pixels, or `NO_SHELF` for a glyph without any.
    shelf: u32,
    slot_w: u32,
    live: bool,
}

#[derive(Debug)]
struct Shelf {
    y: u32,
    height: u32,
    cursor: u32,
    live: u32,
    /// Freed slots: (x, width).
    free: Vec<(u32, u32)>,
    /// Holds the white block; never reused or released.
    pinned: bool,
}

struct Placement {
    shelf: u32,
    x: u32,
    y: u32,
    slot_w: u32,
}

/// Above this many pixels per em a coverage glyph is cached at one
/// position only, rounded to the nearest pixel.
const SUBPIXEL_MAX_SIZE: f32 = 40.0;
/// Side of the always-opaque block kept for drawing solid rectangles.
const WHITE: u32 = 4;
/// Most dirty rectangles kept before they are merged into one.
const MAX_DIRTY: usize = 64;

/// A dynamic glyph atlas.
///
/// Glyphs from any number of faces and sizes share one R8 image. Ask for a
/// glyph with [`GlyphAtlas::glyph`]; it is rasterised the first time and
/// remembered. After building a frame's quads, upload
/// [`GlyphAtlas::dirty_rects`] to the GPU texture.
pub struct GlyphAtlas {
    config: AtlasConfig,
    width: u32,
    height: u32,
    /// Bytes per texel: 1, or 3 for a multi-channel distance field.
    channels: usize,
    pixels: Vec<u8>,
    map: HashMap<CacheKey, u32, BuildHasherDefault<KeyHasher>>,
    /// Glyphs that found no room since the last frame start or eviction;
    /// asking for one again costs a lookup, not another attempt.
    unplaceable: HashSet<CacheKey, BuildHasherDefault<KeyHasher>>,
    /// Requests since the frame started that could not be placed.
    dropped: u32,
    entries: Vec<Entry>,
    free_entries: Vec<u32>,
    shelves: Vec<Shelf>,
    next_y: u32,
    frame: u32,
    generation: u32,
    size_generation: u32,
    dirty: Vec<AtlasRect>,
    rasterizer: Rasterizer,
    outline: Outline,
    bitmap: GlyphBitmap,
    scratch: Vec<u32>,
}

impl core::fmt::Debug for GlyphAtlas {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("GlyphAtlas")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("glyphs", &self.map.len())
            .field("generation", &self.generation)
            .finish_non_exhaustive()
    }
}

/// Shelf height for a glyph of height `h`: a few classes so that glyphs of
/// similar height share shelves and freed slots are reusable.
fn height_class(h: u32) -> u32 {
    let step = match h {
        0..=32 => 4,
        33..=64 => 8,
        65..=128 => 16,
        _ => 32,
    };
    h.div_ceil(step) * step
}

impl GlyphAtlas {
    /// An atlas with the white block in place and nothing else.
    ///
    /// Sizes are clamped to sane values: at least 64 texels each way, at
    /// most 16384.
    #[must_use]
    pub fn new(config: AtlasConfig) -> Self {
        let mut config = config;
        config.width = config.width.clamp(64, 16384);
        config.height = config.height.clamp(64, 16384);
        config.max_height = config.max_height.clamp(config.height, 16384);
        config.padding = config.padding.min(8);
        config.subpixel_bins = config.subpixel_bins.clamp(1, 4);
        if let AtlasMode::Sdf { size, spread } = &mut config.mode {
            *size = if size.is_finite() {
                size.clamp(8.0, 256.0)
            } else {
                48.0
            };
            *spread = if spread.is_finite() {
                spread.clamp(1.0, 32.0)
            } else {
                6.0
            };
        }
        config.multi_channel &= matches!(config.mode, AtlasMode::Sdf { .. });
        let channels = if config.multi_channel { 3 } else { 1 };
        let mut atlas = Self {
            config,
            width: config.width,
            height: config.height,
            channels,
            pixels: vec![0; (config.width * config.height) as usize * channels],
            map: HashMap::default(),
            unplaceable: HashSet::default(),
            dropped: 0,
            entries: Vec::new(),
            free_entries: Vec::new(),
            shelves: Vec::new(),
            next_y: 0,
            frame: 1,
            generation: 0,
            size_generation: 0,
            dirty: Vec::new(),
            rasterizer: Rasterizer::new(),
            outline: Outline::new(),
            bitmap: GlyphBitmap::new(),
            scratch: Vec::new(),
        };
        atlas.reset_layout();
        atlas
    }

    /// Empties the packing state and draws the white block.
    fn reset_layout(&mut self) {
        let pad = self.config.padding;
        self.pixels.fill(0);
        self.map.clear();
        self.unplaceable.clear();
        self.entries.clear();
        self.free_entries.clear();
        self.shelves.clear();
        self.shelves.push(Shelf {
            y: pad,
            height: WHITE,
            cursor: pad + WHITE + pad,
            live: 1,
            free: Vec::new(),
            pinned: true,
        });
        self.next_y = pad + WHITE + pad;
        for row in 0..WHITE {
            let start = ((pad + row) * self.width + pad) as usize * self.channels;
            self.pixels[start..start + WHITE as usize * self.channels].fill(255);
        }
        self.dirty.clear();
        self.dirty.push(AtlasRect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        });
    }

    /// What the atlas stores per glyph.
    #[must_use]
    pub fn mode(&self) -> AtlasMode {
        self.config.mode
    }

    /// Width in texels.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Current height in texels.
    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The image: `width * height * channels` bytes, row-major, top row
    /// first. One byte per texel (R8), or three (RGB) for a multi-channel
    /// distance-field atlas.
    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Bytes per texel: 1, or 3 for a multi-channel distance-field atlas.
    #[must_use]
    pub fn channels(&self) -> u32 {
        self.channels as u32
    }

    /// Number of glyph images currently cached.
    #[must_use]
    pub fn glyph_count(&self) -> usize {
        self.map.len()
    }

    /// Marks the start of a frame. Glyphs asked for since the latest call
    /// are never evicted, so quads built this frame stay valid.
    pub fn begin_frame(&mut self) {
        self.frame = self.frame.wrapping_add(1);
        self.unplaceable.clear();
        self.dropped = 0;
    }

    /// How many glyph requests since [`GlyphAtlas::begin_frame`] found no
    /// room: the atlas was full of glyphs used this frame, or the glyph is
    /// larger than the atlas. Those glyphs are missing from the picture;
    /// more than zero means the atlas is too small for what is on screen
    /// (or needs `max_height` raised).
    #[must_use]
    pub fn dropped_glyphs(&self) -> u32 {
        self.dropped
    }

    /// UV of the centre of an always-opaque block of texels, for drawing
    /// solid rectangles (underlines, selections) in the same batch as text.
    #[must_use]
    pub fn white_uv(&self) -> [f32; 2] {
        let c = (self.config.padding + WHITE / 2) as f32;
        [c / self.width as f32, c / self.height as f32]
    }

    /// Texel regions changed since the last [`GlyphAtlas::clear_dirty`]: each
    /// glyph placed, with its padding, and at most 64 rectangles (beyond
    /// that, neighbouring ones are merged). Uploading these is the smallest
    /// transfer.
    #[must_use]
    pub fn dirty_rects(&self) -> &[AtlasRect] {
        &self.dirty
    }

    /// The union of the dirty regions, `None` when nothing changed.
    ///
    /// One rectangle is simpler to upload but can be far larger than the
    /// regions themselves: glyphs placed after an eviction land in freed
    /// slots anywhere in the atlas.
    #[must_use]
    pub fn dirty_bounds(&self) -> Option<AtlasRect> {
        let first = *self.dirty.first()?;
        let (mut x0, mut y0) = (first.x, first.y);
        let (mut x1, mut y1) = (first.x + first.width, first.y + first.height);
        for r in &self.dirty[1..] {
            x0 = x0.min(r.x);
            y0 = y0.min(r.y);
            x1 = x1.max(r.x + r.width);
            y1 = y1.max(r.y + r.height);
        }
        Some(AtlasRect {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    /// Forgets the dirty regions; call after uploading them.
    pub fn clear_dirty(&mut self) {
        self.dirty.clear();
    }

    /// Changes whenever glyphs were evicted or the atlas resized: quads
    /// built before the change may point at reused texels and must be rebuilt.
    #[must_use]
    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// Changes only when the atlas's height changed: the GPU texture must be
    /// recreated at the new size.
    #[must_use]
    pub fn size_generation(&self) -> u32 {
        self.size_generation
    }

    /// Drops every cached glyph. The size is kept.
    pub fn clear(&mut self) {
        self.reset_layout();
        self.generation = self.generation.wrapping_add(1);
    }

    /// Records a changed rectangle. Past [`MAX_DIRTY`] rectangles, the two
    /// whose union adds the fewest texels beyond their own are merged, so
    /// that a burst of new glyphs still uploads little more than the glyphs
    /// themselves (glyphs placed one after another sit side by side on a
    /// shelf, and merge first).
    fn add_dirty(&mut self, rect: AtlasRect) {
        self.dirty.push(rect);
        if self.dirty.len() <= MAX_DIRTY {
            return;
        }
        let union = |a: &AtlasRect, b: &AtlasRect| {
            let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
            let x1 = (a.x + a.width).max(b.x + b.width);
            let y1 = (a.y + a.height).max(b.y + b.height);
            AtlasRect {
                x: x0,
                y: y0,
                width: x1 - x0,
                height: y1 - y0,
            }
        };
        let area = |r: &AtlasRect| i64::from(r.width) * i64::from(r.height);
        let mut best = (i64::MAX, 0, 1);
        for (i, a) in self.dirty.iter().enumerate() {
            for (j, b) in self.dirty.iter().enumerate().skip(i + 1) {
                let waste = area(&union(a, b)) - area(a) - area(b);
                if waste < best.0 {
                    best = (waste, i, j);
                }
            }
        }
        let (_, i, j) = best;
        let merged = self.dirty.swap_remove(j);
        if let Some(host) = self.dirty.get_mut(i) {
            *host = union(host, &merged);
        }
    }

    /// Looks a glyph up, rasterising and packing it on first use.
    ///
    /// `None` means there is nothing to draw: the glyph has no outline (a
    /// space) or cannot be decoded, the face id is unknown, the size is not
    /// a positive finite number, or the glyph cannot fit even after evicting
    /// everything not used this frame. Only the last case counts in
    /// [`GlyphAtlas::dropped_glyphs`]; it is remembered until the next
    /// frame or eviction, so asking again is cheap.
    pub fn glyph(&mut self, fonts: &FontLibrary, key: GlyphKey) -> Option<AtlasGlyph> {
        if !(key.size.is_finite() && key.size > 0.0) {
            return None;
        }
        let mut wrap = 0;
        let cache_key = match self.config.mode {
            AtlasMode::Coverage => {
                // Large glyphs gain nothing visible from sub-pixel variants
                // and cost the most texels: they sit on whole pixels.
                let bins = if key.size > SUBPIXEL_MAX_SIZE {
                    1
                } else {
                    self.config.subpixel_bins
                };
                let fract = key.subpixel_x - key.subpixel_x.floor();
                let mut bin = if fract.is_finite() {
                    (fract * f32::from(bins) + 0.5) as u8
                } else {
                    0
                };
                if bin >= bins {
                    bin = 0;
                    wrap = 1;
                }
                let size = (key.size * 4.0 + 0.5).clamp(1.0, 65535.0) as u16;
                CacheKey {
                    face: key.face.0,
                    glyph: key.glyph.0,
                    size,
                    bin,
                }
            }
            AtlasMode::Sdf { .. } => CacheKey {
                face: key.face.0,
                glyph: key.glyph.0,
                size: 0,
                bin: 0,
            },
        };
        let index = match self.map.get(&cache_key) {
            Some(&i) => i,
            None if self.unplaceable.contains(&cache_key) => {
                self.dropped = self.dropped.saturating_add(1);
                return None;
            }
            None => self.insert(fonts, cache_key)?,
        };
        let frame = self.frame;
        let e = self.entries.get_mut(index as usize)?;
        e.last_used = frame;
        if e.shelf == NO_SHELF {
            return None;
        }
        let rect = AtlasRect {
            x: e.x,
            y: e.y,
            width: e.w,
            height: e.h,
        };
        Some(match self.config.mode {
            AtlasMode::Coverage => AtlasGlyph {
                rect,
                left: (e.left + wrap) as f32,
                top: e.top as f32,
                width: e.w as f32,
                height: e.h as f32,
                distance_range: 0.0,
            },
            AtlasMode::Sdf { size, spread } => {
                let s = key.size / size;
                AtlasGlyph {
                    rect,
                    left: e.left as f32 * s,
                    top: e.top as f32 * s,
                    width: e.w as f32 * s,
                    height: e.h as f32 * s,
                    distance_range: 2.0 * spread * s,
                }
            }
        })
    }

    /// Gives a glyph a place and rasterises it there; `None` when the face
    /// is unknown or there is no room.
    ///
    /// The place is found first, from the size the bitmap will have, so
    /// that a glyph with nowhere to go costs no rasterisation.
    fn insert(&mut self, fonts: &FontLibrary, key: CacheKey) -> Option<u32> {
        let face = fonts.face(FaceId(key.face))?;
        let (scale, shift) = match self.config.mode {
            AtlasMode::Coverage => (
                face.scale(f32::from(key.size) * 0.25),
                f32::from(key.bin) / f32::from(self.config.subpixel_bins),
            ),
            AtlasMode::Sdf { size, .. } => (face.scale(size), 0.0),
        };
        let extent = if face.outline(GlyphId(key.glyph), &mut self.outline).is_ok() {
            match self.config.mode {
                AtlasMode::Coverage => coverage_extent(&self.outline, scale, shift),
                AtlasMode::Sdf { spread, .. } => field_extent(&self.outline, scale, spread),
            }
        } else {
            None
        };
        let mut entry = Entry {
            key,
            x: 0,
            y: 0,
            w: 0,
            h: 0,
            left: 0,
            top: 0,
            last_used: self.frame,
            shelf: NO_SHELF,
            slot_w: 0,
            live: true,
        };
        if let Some((w, h)) = extent {
            let Some(place) = self.allocate(w, h) else {
                self.unplaceable.insert(key);
                self.dropped = self.dropped.saturating_add(1);
                return None;
            };
            match self.config.mode {
                AtlasMode::Coverage => {
                    self.rasterizer
                        .rasterize(&self.outline, scale, shift, 0.0, &mut self.bitmap);
                }
                AtlasMode::Sdf { spread, .. } if self.channels == 3 => {
                    self.rasterizer.multi_channel_distance_field(
                        &self.outline,
                        scale,
                        spread,
                        &mut self.bitmap,
                    );
                }
                AtlasMode::Sdf { spread, .. } => {
                    self.rasterizer
                        .distance_field(&self.outline, scale, spread, &mut self.bitmap);
                }
            }
            if self.bitmap.width == w && self.bitmap.height == h {
                self.fill_slot(&place, w, h);
                entry.x = place.x;
                entry.y = place.y;
                entry.w = w;
                entry.h = h;
                entry.left = self.bitmap.left;
                entry.top = self.bitmap.top;
                entry.shelf = place.shelf;
                entry.slot_w = place.slot_w;
            } else {
                // The rasteriser refused the outline (its work budget): the
                // glyph is remembered as having nothing to draw.
                self.free_slot(place.shelf, place.x, place.slot_w);
            }
        }
        let index = if let Some(i) = self.free_entries.pop() {
            self.entries[i as usize] = entry;
            i
        } else {
            self.entries.push(entry);
            (self.entries.len() - 1) as u32
        };
        self.map.insert(key, index);
        Some(index)
    }

    /// Copies the freshly rasterised bitmap into its slot and empties the
    /// `padding` texels around it, then marks that padded rectangle for
    /// upload.
    ///
    /// Freed glyphs are not erased, so the texels around a new glyph may
    /// still hold an old one (a shelf laid out again with another height
    /// puts old pixels where padding now is). The padding ring can never
    /// hold a live glyph's texels — slots on a shelf and shelves themselves
    /// are kept `padding` apart — so emptying it here is always safe, and
    /// the upload stays as local as the glyph.
    fn fill_slot(&mut self, place: &Placement, w: u32, h: u32) {
        let pad = self.config.padding;
        let ring = AtlasRect {
            x: place.x.saturating_sub(pad),
            y: place.y.saturating_sub(pad),
            width: (place.x + w + pad).min(self.width) - place.x.saturating_sub(pad),
            height: (place.y + h + pad).min(self.height) - place.y.saturating_sub(pad),
        };
        let (aw, bytes) = (self.width as usize, self.channels);
        for row in ring.y..ring.y + ring.height {
            let start = (row as usize * aw + ring.x as usize) * bytes;
            if let Some(texels) = self
                .pixels
                .get_mut(start..start + ring.width as usize * bytes)
            {
                texels.fill(0);
            }
        }
        let (x, y) = (place.x as usize, place.y as usize);
        let row_bytes = w as usize * bytes;
        for row in 0..h as usize {
            let start = ((y + row) * aw + x) * bytes;
            if let Some(dst) = self.pixels.get_mut(start..start + row_bytes)
                && let Some(src) = self.bitmap.data.get(row * row_bytes..(row + 1) * row_bytes)
            {
                dst.copy_from_slice(src);
            }
        }
        self.add_dirty(ring);
    }

    /// Finds room for a `w` x `h` glyph: existing shelves, then a new shelf,
    /// then a taller atlas, then evicting glyphs not used this frame.
    fn allocate(&mut self, w: u32, h: u32) -> Option<Placement> {
        let pad = self.config.padding;
        if w + 2 * pad > self.width
            || height_class(h) + 2 * pad + WHITE + pad > self.config.max_height
        {
            return None;
        }
        loop {
            if let Some(p) = self.try_place(w, h) {
                return Some(p);
            }
            if self.height < self.config.max_height {
                self.grow();
            } else if !self.evict_oldest() {
                return None;
            }
        }
    }

    fn try_place(&mut self, w: u32, h: u32) -> Option<Placement> {
        let pad = self.config.padding;
        let class = height_class(h);
        let need = w + pad;
        let width = self.width;
        let take = |i: usize, shelf: &mut Shelf| {
            let x = shelf.cursor;
            shelf.cursor += need;
            shelf.live += 1;
            Placement {
                shelf: i as u32,
                x,
                y: shelf.y,
                slot_w: need,
            }
        };
        for (i, shelf) in self.shelves.iter_mut().enumerate() {
            if shelf.pinned || shelf.height != class {
                continue;
            }
            if let Some(k) = shelf.free.iter().position(|&(_, sw)| sw >= need) {
                let (x, sw) = shelf.free.swap_remove(k);
                let slot_w = if sw - need >= 8 {
                    shelf.free.push((x + need, sw - need));
                    need
                } else {
                    sw
                };
                shelf.live += 1;
                return Some(Placement {
                    shelf: i as u32,
                    x,
                    y: shelf.y,
                    slot_w,
                });
            }
            if shelf.cursor + need <= width {
                return Some(take(i, shelf));
            }
        }
        if self.next_y + class + pad <= self.height {
            self.shelves.push(Shelf {
                y: self.next_y,
                height: class,
                cursor: pad,
                live: 0,
                free: Vec::new(),
                pinned: false,
            });
            self.next_y += class + pad;
            let i = self.shelves.len() - 1;
            return self.shelves.last_mut().map(|shelf| take(i, shelf));
        }
        // Last resort before growing or evicting: an emptied, taller shelf.
        let (i, shelf) = self
            .shelves
            .iter_mut()
            .enumerate()
            .find(|(_, s)| !s.pinned && s.live == 0 && s.height >= class)?;
        Some(take(i, shelf))
    }

    fn grow(&mut self) {
        let new_height = self.height.saturating_mul(2).min(self.config.max_height);
        self.pixels
            .resize((self.width * new_height) as usize * self.channels, 0);
        self.height = new_height;
        self.unplaceable.clear();
        self.generation = self.generation.wrapping_add(1);
        self.size_generation = self.size_generation.wrapping_add(1);
        self.dirty.clear();
        self.dirty.push(AtlasRect {
            x: 0,
            y: 0,
            width: self.width,
            height: self.height,
        });
    }

    /// Frees the least recently used quarter of the glyphs that were not
    /// used this frame. False when there was nothing to free.
    fn evict_oldest(&mut self) -> bool {
        let frame = self.frame;
        self.scratch.clear();
        self.scratch.extend(
            self.entries
                .iter()
                .enumerate()
                .filter(|(_, e)| e.live && e.last_used != frame)
                .map(|(i, _)| i as u32),
        );
        if self.scratch.is_empty() {
            return false;
        }
        let entries = &self.entries;
        self.scratch.sort_unstable_by_key(|&i| {
            core::cmp::Reverse(frame.wrapping_sub(entries[i as usize].last_used))
        });
        let count = (self.scratch.len() / 4).max(16).min(self.scratch.len());
        for k in 0..count {
            let index = self.scratch[k];
            self.evict(index);
        }
        // Room may have appeared for glyphs that had none.
        self.unplaceable.clear();
        self.generation = self.generation.wrapping_add(1);
        true
    }

    /// Forgets a glyph and frees its slot. Its texels stay as they are
    /// until something is placed over or beside them (see `fill_slot`), so
    /// an eviction uploads nothing.
    fn evict(&mut self, index: u32) {
        let Some(entry) = self.entries.get_mut(index as usize) else {
            return;
        };
        entry.live = false;
        let entry = *entry;
        self.map.remove(&entry.key);
        self.free_entries.push(index);
        if entry.shelf == NO_SHELF {
            return;
        }
        self.free_slot(entry.shelf, entry.x, entry.slot_w);
    }

    /// Returns a slot to its shelf; a shelf left empty is reset, and empty
    /// shelves at the bottom go back to the unused area.
    fn free_slot(&mut self, shelf: u32, x: u32, slot_w: u32) {
        let pad = self.config.padding;
        let Some(shelf) = self.shelves.get_mut(shelf as usize) else {
            return;
        };
        shelf.live = shelf.live.saturating_sub(1);
        if shelf.live > 0 {
            shelf.free.push((x, slot_w));
            return;
        }
        shelf.cursor = pad;
        shelf.free.clear();
        while let Some(last) = self.shelves.last() {
            if last.pinned || last.live > 0 {
                break;
            }
            self.next_y = last.y;
            self.shelves.pop();
        }
    }
}
