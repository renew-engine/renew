//! Coverage masks for path fills: rasterised once, kept in an atlas, and
//! found again by what was drawn and how it was transformed.
//!
//! A mask is the exact coverage of one fill (or one composited stroke) in
//! physical pixels. It is keyed by a hash of the geometry, the fill rule,
//! the transform's linear part and the fractional part of its
//! translation, so a shape that stands still, or moves by whole pixels,
//! is rasterised once and afterwards costs one hash and one instance per
//! frame. Masks larger than [`TILE`] are stored as tiles.

use std::collections::HashMap;

/// The largest piece of a mask stored in one atlas rectangle, in pixels:
/// with its texel of spacing, two fit across a page.
pub(crate) const TILE: u32 = 1023;
/// Page width, in texels.
const WIDTH: u32 = 2048;
/// A page's first height.
const FIRST_HEIGHT: u32 = 1024;
/// A page doubles its height up to this.
const MAX_HEIGHT: u32 = 8192;
/// The most pages the atlas keeps: its budget, 16 MB of coverage each.
/// A frame whose masks need more than all of them draws the rest at a
/// reduced resolution (see [`MaskAtlas::insert`]).
pub(crate) const MAX_PAGES: usize = 4;
/// Every page's texels together.
const CAPACITY: u64 = MAX_PAGES as u64 * WIDTH as u64 * MAX_HEIGHT as u64;
/// The most pixels one mask may cover at full resolution: two whole
/// pages, which holds a full-screen fill on an 8K target. A larger fill
/// is rasterised smaller and stretched.
pub(crate) const MAX_MASK_PIXELS: u64 = WIDTH as u64 * MAX_HEIGHT as u64 * 2;

/// What identifies one mask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct MaskKey(pub [u64; 2]);

/// Feeds bytes into two independent 64-bit hashes; together they name a
/// mask well enough that a collision is not a practical event.
#[derive(Clone, Copy, Debug)]
pub(crate) struct KeyHasher {
    a: u64,
    b: u64,
}

impl KeyHasher {
    pub(crate) fn new(tag: u32) -> Self {
        let mut hasher = Self {
            a: 0xcbf2_9ce4_8422_2325,
            b: 0x8422_2325_cbf2_9ce4,
        };
        hasher.u32(tag);
        hasher
    }

    pub(crate) fn u32(&mut self, value: u32) {
        self.a = (self.a ^ u64::from(value)).wrapping_mul(0x0000_0100_0000_01b3);
        self.b = (self.b.rotate_left(29) ^ u64::from(value)).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    }

    pub(crate) fn f32(&mut self, value: f32) {
        // Adding zero folds -0.0 onto 0.0, which draw alike.
        self.u32((value + 0.0).to_bits());
    }

    pub(crate) fn finish(self) -> MaskKey {
        MaskKey([self.a, self.b])
    }
}

/// One rectangle of mask texels and where it sits in its mask.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MaskTile {
    /// The atlas page the tile is on.
    pub page: u32,
    /// Texels of that page: x, y, width, height.
    pub rect: [u32; 4],
    /// Offset of the tile inside the mask, in pixels.
    pub offset: [u32; 2],
}

/// A cached mask.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MaskEntry {
    /// Top-left of the mask relative to the transform's whole-pixel
    /// translation, and its size.
    pub origin: [i32; 2],
    pub size: [u32; 2],
    /// The mask's size in texels: `size`, unless the mask was too large
    /// to keep whole and was rasterised smaller.
    pub texels: [u32; 2],
    /// The whole shape's pixel bounds relative to the whole-pixel
    /// translation (x0, y0, x1, y1). The mask holds `origin..origin +
    /// size` of it, which may be less when the shape reaches far past the
    /// canvas; it is good at any translation that lands no pixel outside
    /// that part on the canvas.
    pub full: [i32; 4],
    /// Rasterised smaller than its size because the atlas was full: good
    /// until room is next made.
    pub degraded: bool,
    /// The atlas's room count when the mask was made.
    made_at: u32,
    first_tile: u32,
    tile_count: u32,
    last_used: u32,
}

#[derive(Clone, Copy, Debug)]
struct Shelf {
    y: u32,
    height: u32,
    used: u32,
}

/// One atlas page: a texture's worth of mask texels, packed in shelves.
#[derive(Debug, Default)]
struct Page {
    height: u32,
    pixels: Vec<u8>,
    shelves: Vec<Shelf>,
    top: u32,
    /// Texel rectangle changed since the last upload: x0, y0, x1, y1.
    dirty: Option<[u32; 4]>,
    /// Counts the times the page was repacked or emptied, so a renderer
    /// can tell its texture is stale.
    generation: u32,
    /// The previous page image, kept so that repacking allocates nothing
    /// the second time.
    spare: Vec<u8>,
}

/// Where a page put a rectangle, and how to take it back.
#[derive(Clone, Copy, Debug)]
struct Placed {
    at: [u32; 2],
    shelf: usize,
    used: u32,
    opened: Option<u32>,
}

/// How to take back one allocation: the shelf it went on, what that
/// shelf had used before, and whether the shelf was opened for it.
#[derive(Clone, Copy, Debug)]
struct Undo {
    page: usize,
    shelf: usize,
    used: u32,
    opened: Option<u32>,
}

impl Page {
    /// Room for `width` x `height` texels on this page, and how to take
    /// it back.
    fn allocate_undoable(&mut self, width: u32, height: u32) -> Option<Placed> {
        // One texel of spacing keeps neighbours out of each other's
        // filtering.
        let (w, h) = (width + 1, height + 1);
        if w > WIDTH {
            return None;
        }
        let mut best: Option<usize> = None;
        for (index, shelf) in self.shelves.iter().enumerate() {
            let fits =
                shelf.height >= h && shelf.height <= h + h / 4 + 8 && WIDTH - shelf.used >= w;
            if fits && best.is_none_or(|b| self.shelves[b].height > shelf.height) {
                best = Some(index);
            }
        }
        let mut opened = None;
        let index = if let Some(index) = best {
            index
        } else {
            if self.top + h > MAX_HEIGHT {
                return None;
            }
            opened = Some(self.top);
            let mut wanted = self.height.max(FIRST_HEIGHT);
            while wanted < self.top + h {
                wanted *= 2;
            }
            let wanted = wanted.min(MAX_HEIGHT);
            if wanted != self.height {
                self.height = wanted;
                self.pixels.resize(WIDTH as usize * wanted as usize, 0);
                // The texture is recreated at the new size: send it all.
                self.dirty = Some([0, 0, WIDTH, self.top.max(1)]);
            }
            self.shelves.push(Shelf {
                y: self.top,
                height: h,
                used: 0,
            });
            self.top += h;
            self.shelves.len() - 1
        };
        let shelf = &mut self.shelves[index];
        let at = [shelf.used, shelf.y];
        let used = shelf.used;
        shelf.used += w;
        Some(Placed {
            at,
            shelf: index,
            used,
            opened,
        })
    }

    /// Forget every shelf; the pixels are rewritten before they are read.
    fn empty(&mut self) {
        self.shelves.clear();
        self.top = 0;
        self.dirty = None;
        self.generation = self.generation.wrapping_add(1);
    }

    fn mark(&mut self, at: [u32; 2], w: u32, h: u32) {
        let d = self
            .dirty
            .get_or_insert([at[0], at[1], at[0] + w, at[1] + h]);
        *d = [
            d[0].min(at[0]),
            d[1].min(at[1]),
            d[2].max(at[0] + w),
            d[3].max(at[1] + h),
        ];
    }
}

/// The mask atlas and its index: up to [`MAX_PAGES`] pages.
#[derive(Debug, Default)]
pub(crate) struct MaskAtlas {
    pages: Vec<Page>,
    entries: HashMap<MaskKey, MaskEntry>,
    tiles: Vec<MaskTile>,
    frame: u32,
    /// Counts the times room was made (masks thrown away); a mask made
    /// at reduced resolution is tried again at full resolution after.
    repacks: u32,
    /// Scratch for the masks that survive making room.
    kept: Vec<(MaskKey, MaskEntry)>,
    /// Scratch for the page images being repacked from.
    old: Vec<Vec<u8>>,
    /// The allocations of the mask being inserted, to take back if it
    /// does not fit whole.
    undo: Vec<Undo>,
    overflowed: bool,
}

impl MaskAtlas {
    /// Page width in texels.
    #[expect(clippy::unused_self, reason = "read like the height, which varies")]
    pub(crate) fn width(&self) -> u32 {
        WIDTH
    }

    /// How many pages hold masks.
    pub(crate) fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Page `page`'s height in texels; zero until its first mask.
    pub(crate) fn height(&self, page: usize) -> u32 {
        self.pages.get(page).map_or(0, |p| p.height)
    }

    /// Page `page`'s image: `width * height` coverage bytes.
    pub(crate) fn pixels(&self, page: usize) -> &[u8] {
        self.pages.get(page).map_or(&[], |p| &p.pixels)
    }

    /// The texel rectangle of page `page` changed since
    /// [`Self::clear_dirty`]: x, y, width, height.
    pub(crate) fn dirty(&self, page: usize) -> Option<[u32; 4]> {
        self.pages
            .get(page)
            .and_then(|p| p.dirty)
            .map(|d| [d[0], d[1], d[2] - d[0], d[3] - d[1]])
    }

    pub(crate) fn clear_dirty(&mut self) {
        for page in &mut self.pages {
            page.dirty = None;
        }
    }

    /// Changes whenever page `page` was repacked or emptied.
    pub(crate) fn generation(&self, page: usize) -> u32 {
        self.pages.get(page).map_or(0, |p| p.generation)
    }

    /// Make room: keep every mask drawn in the frame that just ended and,
    /// most recently drawn first, as many others as fit in `keep` texels;
    /// throw the rest away and pack what is kept together again. The
    /// masks that are kept are copied, not rasterised again, so a frame
    /// that makes room costs a copy of what is kept.
    fn compact(&mut self, keep: u64) {
        let frame = self.frame;
        self.overflowed = false;
        if self.entries.values().all(|entry| entry.last_used == frame) {
            // Everything is in use: there is no room to be made.
            return;
        }
        let old_tiles = core::mem::take(&mut self.tiles);
        let mut kept = core::mem::take(&mut self.kept);
        kept.clear();
        kept.extend(self.entries.drain());
        // Most recently drawn first; among equals, the order they were
        // made in (the hash map's own order is not the same from run to
        // run).
        kept.sort_unstable_by_key(|(_, entry)| {
            (frame.wrapping_sub(entry.last_used), entry.first_tile)
        });
        let mut total = 0u64;
        let before = kept.len();
        kept.retain(|(_, entry)| {
            let area = u64::from(entry.texels[0]) * u64::from(entry.texels[1]);
            let take = entry.last_used == frame || total + area <= keep;
            if take {
                total += area;
            }
            take
        });
        if kept.len() < before {
            self.repacks = self.repacks.wrapping_add(1);
        }
        kept.sort_unstable_by_key(|(_, entry)| entry.first_tile);
        let mut old = core::mem::take(&mut self.old);
        old.clear();
        for page in &mut self.pages {
            let mut pixels = core::mem::take(&mut page.spare);
            pixels.clear();
            pixels.resize(page.pixels.len(), 0);
            old.push(core::mem::replace(&mut page.pixels, pixels));
            page.empty();
        }
        for (key, mut entry) in kept.drain(..) {
            let first = self.tiles.len();
            let from = entry.first_tile as usize;
            let tiles = old_tiles
                .get(from..from + entry.tile_count as usize)
                .unwrap_or(&[]);
            let mut whole = !tiles.is_empty();
            for tile in tiles {
                let [x, y, w, h] = tile.rect;
                let Some((page, at)) = self.allocate(w, h, false) else {
                    whole = false;
                    break;
                };
                if let (Some(src), Some(dst)) =
                    (old.get(tile.page as usize), self.pages.get_mut(page))
                {
                    for row in 0..h {
                        let from = ((y + row) * WIDTH + x) as usize;
                        let to = ((at[1] + row) * WIDTH + at[0]) as usize;
                        if let (Some(src), Some(dst)) = (
                            src.get(from..from + w as usize),
                            dst.pixels.get_mut(to..to + w as usize),
                        ) {
                            dst.copy_from_slice(src);
                        }
                    }
                }
                self.tiles.push(MaskTile {
                    page: page as u32,
                    rect: [at[0], at[1], w, h],
                    offset: tile.offset,
                });
            }
            if whole && let Ok(first_tile) = u32::try_from(first) {
                entry.first_tile = first_tile;
                self.entries.insert(key, entry);
            } else {
                // Did not fit the new packing: rasterised again when it
                // is next drawn.
                self.tiles.truncate(first);
            }
        }
        self.undo.clear();
        for (page, pixels) in self.pages.iter_mut().zip(old.drain(..)) {
            page.spare = pixels;
            // The texture no longer matches anywhere: it is sent whole.
            page.dirty = None;
        }
        self.kept = kept;
        self.old = old;
        self.overflowed = false;
    }

    /// Texel rows handed out on every page, times the page width.
    fn allocated(&self) -> u64 {
        self.pages
            .iter()
            .map(|p| u64::from(p.top) * u64::from(WIDTH))
            .sum()
    }

    /// Start a frame. Masks drawn in the last frame are never moved while
    /// a frame is being recorded; this is where room is made: when the
    /// last frame ran out, or the atlas is seven-eighths handed out. Masks
    /// drawn recently are kept (up to three quarters of the budget), so a
    /// shape moving through its sixteen sub-pixel phases, or content that
    /// comes and goes, is not rasterised again each time it returns.
    pub(crate) fn begin_frame(&mut self) {
        if self.overflowed || self.allocated() > CAPACITY / 8 * 7 {
            self.compact(CAPACITY / 4 * 3);
        }
        self.frame = self.frame.wrapping_add(1);
    }

    /// The cached mask for `key`, marked as drawn this frame. A mask
    /// rasterised at reduced resolution is found until room is next made,
    /// so that it is then made again at full resolution.
    pub(crate) fn find(&mut self, key: MaskKey) -> Option<MaskEntry> {
        let frame = self.frame;
        let repacks = self.repacks;
        let entry = self.entries.get_mut(&key)?;
        if entry.degraded && entry.made_at != repacks {
            return None;
        }
        entry.last_used = frame;
        Some(*entry)
    }

    /// The tiles of `entry`.
    #[cfg(test)]
    pub(crate) fn tiles(&self, entry: &MaskEntry) -> &[MaskTile] {
        let first = entry.first_tile as usize;
        self.tiles
            .get(first..first + entry.tile_count as usize)
            .unwrap_or(&[])
    }

    /// How many tiles `entry` is stored as.
    #[expect(
        clippy::unused_self,
        reason = "tiles are the atlas's business, not the entry's"
    )]
    pub(crate) fn tile_count(&self, entry: &MaskEntry) -> u32 {
        entry.tile_count
    }

    /// Tile `index` of `entry`.
    pub(crate) fn tile(&self, entry: &MaskEntry, index: u32) -> Option<MaskTile> {
        if index >= entry.tile_count {
            return None;
        }
        self.tiles.get((entry.first_tile + index) as usize).copied()
    }

    /// Room for `width` x `height` texels: on a page that has it, on a new
    /// page while the budget allows, or on a page none of whose masks has
    /// been drawn this frame, which is emptied for it (its masks are
    /// rasterised again when they are next drawn).
    fn allocate(&mut self, width: u32, height: u32, evict: bool) -> Option<(usize, [u32; 2])> {
        let found = self.place(width, height, evict);
        if let Some((page, placed)) = found {
            self.undo.push(Undo {
                page,
                shelf: placed.shelf,
                used: placed.used,
                opened: placed.opened,
            });
            return Some((page, placed.at));
        }
        None
    }

    fn place(&mut self, width: u32, height: u32, evict: bool) -> Option<(usize, Placed)> {
        for (index, page) in self.pages.iter_mut().enumerate() {
            if let Some(placed) = page.allocate_undoable(width, height) {
                return Some((index, placed));
            }
        }
        if self.pages.len() < MAX_PAGES {
            self.pages.push(Page::default());
            let index = self.pages.len() - 1;
            return self.pages[index]
                .allocate_undoable(width, height)
                .map(|placed| (index, placed));
        }
        if !evict {
            return None;
        }
        let index = self.evict_idle_page()?;
        self.pages
            .get_mut(index)?
            .allocate_undoable(width, height)
            .map(|placed| (index, placed))
    }

    /// Empty a page none of whose masks has been drawn this frame (and
    /// that holds no piece of the mask being inserted); its masks are
    /// rasterised again when they are next drawn. The page's index, or
    /// `None` when every page is busy.
    fn evict_idle_page(&mut self) -> Option<usize> {
        let frame = self.frame;
        let mut busy = [false; MAX_PAGES];
        for undo in &self.undo {
            if let Some(flag) = busy.get_mut(undo.page) {
                *flag = true;
            }
        }
        for entry in self.entries.values() {
            if entry.last_used == frame {
                let first = entry.first_tile as usize;
                for tile in self
                    .tiles
                    .get(first..first + entry.tile_count as usize)
                    .unwrap_or(&[])
                {
                    if let Some(flag) = busy.get_mut(tile.page as usize) {
                        *flag = true;
                    }
                }
            }
        }
        let index = (0..self.pages.len()).find(|i| !busy[*i] && self.pages[*i].top > 0)?;
        let tiles = &self.tiles;
        self.entries.retain(|_, entry| {
            let first = entry.first_tile as usize;
            !tiles
                .get(first..first + entry.tile_count as usize)
                .unwrap_or(&[])
                .iter()
                .any(|tile| tile.page as usize == index)
        });
        self.repacks = self.repacks.wrapping_add(1);
        self.pages.get_mut(index)?.empty();
        Some(index)
    }

    /// Give back everything the mask being inserted took, latest first.
    fn take_back(&mut self) {
        while let Some(undo) = self.undo.pop() {
            let Some(page) = self.pages.get_mut(undo.page) else {
                continue;
            };
            if let Some(top) = undo.opened {
                page.shelves.pop();
                page.top = top;
            } else if let Some(shelf) = page.shelves.get_mut(undo.shelf) {
                shelf.used = undo.used;
            }
        }
    }

    /// Store a freshly rasterised mask (`texels[0] * texels[1]` coverage
    /// bytes, covering `size` pixels) under `key`. `None` when no page has
    /// room this frame (every page holds masks drawn in it); room is made
    /// at the next [`Self::begin_frame`], and the caller may try again at
    /// a lower resolution meanwhile.
    #[expect(clippy::too_many_arguments, reason = "one mask's whole description")]
    pub(crate) fn insert(
        &mut self,
        key: MaskKey,
        origin: [i32; 2],
        size: [u32; 2],
        texels: [u32; 2],
        full: [i32; 4],
        degraded: bool,
        coverage: &[u8],
    ) -> Option<MaskEntry> {
        if coverage.len() != texels[0] as usize * texels[1] as usize
            || texels[0] == 0
            || texels[1] == 0
            || size[0] == 0
            || size[1] == 0
        {
            return None;
        }
        // The last eighth of the budget is kept for masks at reduced
        // resolution, so that one the atlas cannot hold whole still finds
        // room for a smaller copy.
        let area = u64::from(texels[0]) * u64::from(texels[1]);
        self.undo.clear();
        while !degraded && self.allocated() + area > CAPACITY / 8 * 7 {
            if self.evict_idle_page().is_none() {
                self.overflowed = true;
                return None;
            }
        }
        let (pixels, size) = (size, texels);
        let first_tile = u32::try_from(self.tiles.len()).ok()?;
        self.undo.clear();
        let mut count = 0u32;
        let mut y = 0;
        while y < size[1] {
            let th = (size[1] - y).min(TILE);
            let mut x = 0;
            while x < size[0] {
                let tw = (size[0] - x).min(TILE);
                let Some((page_index, at)) = self.allocate(tw, th, true) else {
                    // The room the tiles placed so far took is given back,
                    // so that a smaller attempt can still fit.
                    self.tiles.truncate(first_tile as usize);
                    self.take_back();
                    self.overflowed = true;
                    return None;
                };
                if let Some(page) = self.pages.get_mut(page_index) {
                    for row in 0..th {
                        let from = ((y + row) * size[0] + x) as usize;
                        let to = ((at[1] + row) * WIDTH + at[0]) as usize;
                        if let (Some(src), Some(dst)) = (
                            coverage.get(from..from + tw as usize),
                            page.pixels.get_mut(to..to + tw as usize),
                        ) {
                            dst.copy_from_slice(src);
                        }
                    }
                    page.mark(at, tw, th);
                }
                self.tiles.push(MaskTile {
                    page: page_index as u32,
                    rect: [at[0], at[1], tw, th],
                    offset: [x, y],
                });
                count += 1;
                x += tw;
            }
            y += th;
        }
        let entry = MaskEntry {
            origin,
            size: pixels,
            texels,
            full,
            degraded,
            first_tile,
            tile_count: count,
            last_used: self.frame,
            made_at: self.repacks,
        };
        // A key drawn again with another crop replaces the old entry; its
        // texels stay allocated until the next repacking.
        self.entries.insert(key, entry);
        Some(entry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u32) -> MaskKey {
        let mut hasher = KeyHasher::new(7);
        hasher.u32(n);
        hasher.finish()
    }

    #[test]
    fn a_mask_is_found_again_and_large_ones_are_tiled() {
        let mut atlas = MaskAtlas::default();
        atlas.begin_frame();
        let small = vec![200u8; 30 * 20];
        let entry = atlas
            .insert(
                key(1),
                [5, -3],
                [30, 20],
                [30, 20],
                [5, -3, 35, 17],
                false,
                &small,
            )
            .unwrap();
        assert_eq!(atlas.tiles(&entry).len(), 1);
        let found = atlas.find(key(1)).unwrap();
        assert_eq!((found.origin, found.size), ([5, -3], [30, 20]));
        let tile = atlas.tiles(&found)[0];
        let at = (tile.rect[1] * atlas.width() + tile.rect[0]) as usize;
        assert_eq!(atlas.pixels(tile.page as usize)[at], 200);
        assert!(atlas.find(key(2)).is_none());

        let wide = vec![9u8; 1500 * 40];
        let entry = atlas
            .insert(
                key(3),
                [0, 0],
                [1500, 40],
                [1500, 40],
                [0, 0, 1500, 40],
                false,
                &wide,
            )
            .unwrap();
        let tiles = atlas.tiles(&entry);
        assert_eq!(tiles.len(), 2);
        assert_eq!((tiles[1].offset, tiles[1].rect[2]), ([1023, 0], 477));
        assert!(atlas.dirty(0).is_some());
        // A wrong byte count is refused rather than read past.
        assert!(
            atlas
                .insert(
                    key(4),
                    [0, 0],
                    [10, 10],
                    [10, 10],
                    [0, 0, 10, 10],
                    false,
                    &small
                )
                .is_none()
        );
    }

    fn texel(atlas: &MaskAtlas, entry: &MaskEntry) -> u8 {
        let tile = atlas.tiles(entry)[0];
        let at = ((tile.rect[1] + 5) * atlas.width() + tile.rect[0] + 5) as usize;
        atlas.pixels(tile.page as usize)[at]
    }

    #[test]
    fn a_full_atlas_takes_more_pages_then_evicts_pages_nobody_drew() {
        let mut atlas = MaskAtlas::default();
        atlas.begin_frame();
        let block = |n: u32| vec![(n % 250 + 1) as u8; 1023 * 1023];
        let mut stored = 0u32;
        for n in 0..200 {
            if atlas
                .insert(
                    key(n),
                    [0, 0],
                    [1023, 1023],
                    [1023, 1023],
                    [0, 0, 1023, 1023],
                    false,
                    &block(n),
                )
                .is_none()
            {
                break;
            }
            stored += 1;
        }
        // Every page is used before anything is refused.
        assert_eq!(atlas.page_count(), MAX_PAGES);
        assert!(stored >= 8 * MAX_PAGES as u32, "{stored}");
        // Everything drawn this frame is still there, unchanged.
        for n in 0..stored {
            let entry = atlas.find(key(n)).unwrap();
            assert_eq!(texel(&atlas, &entry), (n % 250 + 1) as u8);
        }
        // The next frame draws only the first one; the others are not
        // drawn, so their pages can be emptied for new masks mid-frame,
        // without waiting for a repack, and the first stays intact.
        atlas.begin_frame();
        let first = atlas.find(key(0)).unwrap();
        assert_eq!(texel(&atlas, &first), 1);
        let mut fresh = 0;
        for n in 1000..1000 + stored {
            if atlas
                .insert(
                    key(n),
                    [0, 0],
                    [1023, 1023],
                    [1023, 1023],
                    [0, 0, 1023, 1023],
                    false,
                    &block(n),
                )
                .is_some()
            {
                fresh += 1;
            }
        }
        assert!(fresh >= stored / 2, "{fresh} of {stored}");
        let first = atlas.find(key(0)).unwrap();
        assert_eq!(texel(&atlas, &first), 1);
        // A degraded mask is good until room is next made.
        let mut atlas = MaskAtlas::default();
        atlas.begin_frame();
        let small = vec![7u8; 4];
        atlas
            .insert(
                key(5000),
                [0, 0],
                [4, 4],
                [2, 2],
                [0, 0, 4, 4],
                true,
                &small,
            )
            .unwrap();
        atlas
            .insert(
                key(5001),
                [0, 0],
                [4, 4],
                [4, 4],
                [0, 0, 4, 4],
                false,
                &[9; 16],
            )
            .unwrap();
        // Found in later frames while nothing changes...
        atlas.begin_frame();
        assert!(atlas.find(key(5000)).is_some());
        // ...and given up once room is made (here: the mask nobody drew
        // is thrown away), so that it is made again at full resolution.
        atlas.begin_frame();
        assert!(atlas.find(key(5000)).is_some());
        atlas.compact(0);
        assert!(atlas.find(key(5001)).is_none());
        assert!(atlas.find(key(5000)).is_none());
    }

    /// Insert one 1023 x 1023 block (one tile, two to a shelf, sixteen to
    /// a page) under `key(n)`.
    fn block(atlas: &mut MaskAtlas, n: u32, degraded: bool, pixels: &[u8]) -> Option<MaskEntry> {
        atlas.insert(
            key(n),
            [0, 0],
            [1023, 1023],
            [1023, 1023],
            [0, 0, 1023, 1023],
            degraded,
            pixels,
        )
    }

    #[test]
    fn a_rectangle_wider_than_a_page_is_refused() {
        let mut page = Page::default();
        assert!(page.allocate_undoable(WIDTH, 1).is_none());
        assert!(page.shelves.is_empty() && page.pixels.is_empty());
        // With its texel of spacing, one narrower fits exactly.
        let placed = page.allocate_undoable(WIDTH - 1, 1).unwrap();
        assert_eq!(placed.at, [0, 0]);
        assert_eq!(page.shelves[0].used, WIDTH);
    }

    #[test]
    fn a_tile_index_past_the_entry_names_no_tile() {
        let mut atlas = MaskAtlas::default();
        atlas.begin_frame();
        let entry = atlas
            .insert(
                key(1),
                [0, 0],
                [1500, 10],
                [1500, 10],
                [0, 0, 1500, 10],
                false,
                &[1; 15_000],
            )
            .unwrap();
        assert_eq!(atlas.tile_count(&entry), 2);
        assert_eq!(atlas.tile(&entry, 1).unwrap().offset, [1023, 0]);
        assert!(atlas.tile(&entry, 2).is_none());
    }

    #[test]
    fn making_room_when_everything_fits_throws_nothing_away() {
        let mut atlas = MaskAtlas::default();
        atlas.begin_frame();
        let pixels = [5u8; 16];
        for n in 0..2 {
            atlas
                .insert(key(n), [0, 0], [4, 4], [4, 4], [0, 0, 4, 4], false, &pixels)
                .unwrap();
        }
        // Only the first is drawn in the next frame; the other is idle,
        // but the budget holds both.
        atlas.begin_frame();
        assert!(atlas.find(key(0)).is_some());
        let generation = atlas.generation(0);
        atlas.compact(CAPACITY);
        assert_eq!(atlas.repacks, 0, "nothing was thrown away");
        // The page was repacked (its texture must be sent again), and
        // both masks survive it with their texels.
        assert_ne!(atlas.generation(0), generation);
        for n in 0..2 {
            let entry = atlas.find(key(n)).unwrap();
            let tile = atlas.tiles(&entry)[0];
            let at = (tile.rect[1] * WIDTH + tile.rect[0]) as usize;
            assert_eq!(atlas.pixels(tile.page as usize)[at], 5, "mask {n}");
        }
    }

    #[test]
    fn a_mask_that_does_not_fit_whole_gives_back_the_room_its_tiles_took() {
        let mut atlas = MaskAtlas::default();
        atlas.begin_frame();
        let one = vec![1u8; 1023 * 1023];
        // Up to the budget's seven eighths at full resolution (the last
        // block opens the last shelf it allows), leaving nine places: the
        // other half of that shelf and four empty shelves.
        for n in 0..55 {
            assert!(block(&mut atlas, n, false, &one).is_some(), "block {n}");
        }
        // Ten tiles, all drawn this frame: nine fit, the tenth has
        // nowhere to go and no page may be emptied for it.
        let (w, h) = (1023 * 5, 1023 * 2);
        let ten = vec![2u8; w * h];
        let size = [w as u32, h as u32];
        let refused = atlas.insert(
            key(100),
            [0, 0],
            size,
            size,
            [0, 0, i32::try_from(w).unwrap(), i32::try_from(h).unwrap()],
            true,
            &ten,
        );
        assert!(refused.is_none());
        assert!(atlas.find(key(100)).is_none());
        // The nine places its first tiles took are free again: a mask of
        // nine tiles fits in them.
        let side = 1023 * 3;
        let nine = vec![3u8; side * side];
        let size = [side as u32, side as u32];
        let entry = atlas
            .insert(
                key(101),
                [0, 0],
                size,
                size,
                [
                    0,
                    0,
                    i32::try_from(side).unwrap(),
                    i32::try_from(side).unwrap(),
                ],
                true,
                &nine,
            )
            .unwrap();
        assert_eq!(atlas.tile_count(&entry), 9);
        // Every mask stored before is untouched.
        for n in 0..55 {
            let found = atlas.find(key(n)).unwrap();
            assert_eq!(texel(&atlas, &found), 1, "block {n}");
        }
    }

    #[test]
    fn a_page_nobody_drew_this_frame_is_emptied_for_a_tile_with_nowhere_else_to_go() {
        let mut atlas = MaskAtlas::default();
        atlas.begin_frame();
        let one = vec![1u8; 1023 * 1023];
        // Exactly the budget's seven eighths: the next frame starts
        // without making room.
        for n in 0..55 {
            assert!(block(&mut atlas, n, false, &one).is_some(), "block {n}");
        }
        atlas.begin_frame();
        assert_eq!(atlas.repacks, 0);
        // The last nine places, then one more, all drawn this frame.
        let two = vec![2u8; 1023 * 1023];
        for n in 100..110 {
            assert!(block(&mut atlas, n, true, &two).is_some(), "block {n}");
        }
        // The first page held the first sixteen blocks, none drawn this
        // frame: it was emptied, and they are made again when next drawn.
        for n in 0..16 {
            assert!(atlas.find(key(n)).is_none(), "block {n}");
        }
        for n in 16..55 {
            let found = atlas.find(key(n)).unwrap();
            assert_eq!(texel(&atlas, &found), 1, "block {n}");
        }
        // Room was made: the reduced masks made before it are given up, to
        // be made again at full resolution; the one made after is kept,
        // on the emptied page.
        for n in 100..109 {
            assert!(atlas.find(key(n)).is_none(), "block {n}");
        }
        let last = atlas.find(key(109)).unwrap();
        assert_eq!(texel(&atlas, &last), 2);
        assert_eq!(atlas.tiles(&last)[0].page, 0);
    }

    #[test]
    fn keys_tell_geometry_apart() {
        let mut a = KeyHasher::new(1);
        let mut b = KeyHasher::new(1);
        a.f32(1.0);
        a.f32(2.0);
        b.f32(2.0);
        b.f32(1.0);
        assert_ne!(a.finish(), b.finish());
        let mut zero = KeyHasher::new(1);
        let mut minus = KeyHasher::new(1);
        zero.f32(0.0);
        minus.f32(-0.0);
        assert_eq!(zero.finish(), minus.finish());
    }
}
