//! Tile layers: large tile maps drawn from static per-chunk geometry.
//!
//! A [`TileLayer`] keeps cells in square chunks and caches their visible
//! instances in one device-local buffer, ordered across chunk boundaries.
//! Tile images come from a [`TileAtlas`] (tile index to atlas rectangle and
//! array layer) uploaded as a table the vertex stage reads, and animated
//! tiles resolve through a small per-frame table of which tile each
//! animation shows now, so animation rebuilds nothing either.
//!
//! The layer consumes plain data (cell words and rectangles); where the
//! cells come from (an editor import, a procedural generator, a
//! simulation's tile map) is the caller's business.

use std::collections::BTreeMap;

use renew_math::{Rect, Vec2};
use renew_rhi::{
    BindEntry, BindGroup, Buffer, BufferUsage, BufferWrite, Device, Draw, DrawList, ScissorRect,
    StaticBuffer, Stream, Viewport,
};

use crate::Render2dError;
use crate::camera::Camera2d;
use crate::fill::SubRegion;
use crate::light::Lighting2d;
use crate::world::{BlendMode, Renderer2d, TextureId, f32_bytes};

/// Bytes of the layer's uniform block (nine `vec4`s, see `tile.vert`).
const UNIFORM_BYTES: usize = 9 * 16;

/// Bytes of one tile-table entry: the rectangle, then layer and
/// animation slot.
const TILE_ENTRY_BYTES: usize = 32;

/// One cell of a tile layer: empty, or a tile index with editor-style
/// flip bits.
///
/// The low 29 bits hold the tile index plus one, so the all-zero word is
/// the empty cell; [`Self::FLIP_H`], [`Self::FLIP_V`] and
/// [`Self::FLIP_D`] mirror the tile horizontally, vertically and across
/// its anti-diagonal. The diagonal acts first: a quarter turn clockwise
/// is `FLIP_D | FLIP_H`, half a turn `FLIP_H | FLIP_V`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TileCell(pub u32);

impl TileCell {
    /// The empty cell: draws nothing.
    pub const EMPTY: Self = Self(0);
    /// Mirror left for right.
    pub const FLIP_H: u32 = 1 << 31;
    /// Mirror top for bottom.
    pub const FLIP_V: u32 = 1 << 30;
    /// Mirror across the anti-diagonal (swap the tile's axes).
    pub const FLIP_D: u32 = 1 << 29;
    /// The largest tile index a cell can name.
    pub const MAX_TILE: u32 = (1 << 29) - 2;
    const INDEX: u32 = (1 << 29) - 1;

    /// A cell showing `tile`, unflipped; `None` past [`Self::MAX_TILE`].
    #[must_use]
    pub const fn new(tile: u32) -> Option<Self> {
        if tile > Self::MAX_TILE {
            None
        } else {
            Some(Self(tile + 1))
        }
    }

    /// The same cell with the three flips set as given (an empty cell
    /// stays empty).
    #[must_use]
    pub const fn flipped(self, h: bool, v: bool, d: bool) -> Self {
        if self.0 & Self::INDEX == 0 {
            return Self::EMPTY;
        }
        let mut word = self.0 & Self::INDEX;
        if h {
            word |= Self::FLIP_H;
        }
        if v {
            word |= Self::FLIP_V;
        }
        if d {
            word |= Self::FLIP_D;
        }
        Self(word)
    }

    /// The tile index, or `None` for an empty cell.
    #[must_use]
    pub const fn tile(self) -> Option<u32> {
        match self.0 & Self::INDEX {
            0 => None,
            n => Some(n - 1),
        }
    }

    /// Whether the cell draws nothing.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 & Self::INDEX == 0
    }

    /// The flips: horizontal, vertical, diagonal.
    #[must_use]
    pub const fn flips(self) -> (bool, bool, bool) {
        (
            self.0 & Self::FLIP_H != 0,
            self.0 & Self::FLIP_V != 0,
            self.0 & Self::FLIP_D != 0,
        )
    }
}

/// Where a corner of a drawn tile samples, as a fraction of the tile's
/// atlas rectangle: the flips act on the drawn corner first, then the
/// diagonal swaps the axes. The vertex stage does exactly this.
#[must_use]
pub fn tile_corner_uv(corner: [f32; 2], flip_h: bool, flip_v: bool, flip_d: bool) -> [f32; 2] {
    let across = if flip_h { 1.0 - corner[0] } else { corner[0] };
    let down = if flip_v { 1.0 - corner[1] } else { corner[1] };
    if flip_d {
        [down, across]
    } else {
        [across, down]
    }
}

#[derive(Debug, Clone)]
struct TileAnimation {
    /// Frame tile and the time its frame ends, seconds into the cycle.
    frames: Vec<(u32, f32)>,
    total: f32,
}

impl TileAnimation {
    fn frame_at(&self, time: f32) -> u32 {
        let t = time.rem_euclid(self.total);
        let at = self.frames.partition_point(|&(_, end)| end <= t);
        self.frames
            .get(at)
            .or(self.frames.last())
            .map_or(0, |&(tile, _)| tile)
    }
}

/// A tile set as the renderer needs it: tile index to atlas rectangle
/// (texels, sub-texel edges allowed) and texture-array layer, plus the
/// tiles that animate.
#[derive(Debug, Clone)]
pub struct TileAtlas {
    texture: TextureId,
    tiles: Vec<[f32; 8]>,
    animations: Vec<TileAnimation>,
}

impl TileAtlas {
    /// An atlas of no tiles over `texture`.
    #[must_use]
    pub fn new(texture: TextureId) -> Self {
        Self {
            texture,
            tiles: Vec::new(),
            animations: Vec::new(),
        }
    }

    /// The texture the tiles sample.
    #[must_use]
    pub fn texture(&self) -> TextureId {
        self.texture
    }

    /// Add a tile showing `rect` of array layer `layer`; returns its
    /// index.
    pub fn push(&mut self, rect: SubRegion, layer: u32) -> u32 {
        #[allow(clippy::cast_precision_loss, reason = "array layers are small")]
        let layer = layer as f32;
        self.tiles.push([
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            layer,
            0.0,
            0.0,
            0.0,
        ]);
        u32::try_from(self.tiles.len() - 1).unwrap_or(u32::MAX)
    }

    /// Add a sheet of `columns x rows` tiles of `tile` texels laid out
    /// from `origin`, left to right then top to bottom, `spacing` texels
    /// apart; returns the index of the first.
    pub fn push_grid(
        &mut self,
        origin: [u32; 2],
        tile: [u32; 2],
        columns: u32,
        rows: u32,
        spacing: [u32; 2],
    ) -> u32 {
        let first = u32::try_from(self.tiles.len()).unwrap_or(u32::MAX);
        let step = [
            u64::from(tile[0]) + u64::from(spacing[0]),
            u64::from(tile[1]) + u64::from(spacing[1]),
        ];
        for row in 0..rows {
            for column in 0..columns {
                // Wide arithmetic: a sheet placed near the end of the
                // integers is visible nonsense, never an overflow.
                #[allow(
                    clippy::cast_precision_loss,
                    reason = "atlas texels sit far below 2^24"
                )]
                let rect = SubRegion {
                    x: (u64::from(origin[0]) + u64::from(column) * step[0]) as f32,
                    y: (u64::from(origin[1]) + u64::from(row) * step[1]) as f32,
                    width: tile[0] as f32,
                    height: tile[1] as f32,
                };
                self.push(rect, 0);
            }
        }
        first
    }

    /// Make `tile` animate through `frames` (tile index, seconds shown),
    /// cycling forever; every cell showing `tile` animates in step.
    /// Replaces an earlier animation of the same tile.
    ///
    /// # Errors
    ///
    /// [`Render2dError::InvalidAnimation`] for no frames, a frame naming
    /// a tile that does not exist, an animated tile that does not exist,
    /// or a duration that is not positive and finite.
    pub fn animate(&mut self, tile: u32, frames: &[(u32, f32)]) -> Result<(), Render2dError> {
        let count = self.tiles.len();
        if tile as usize >= count {
            return Err(Render2dError::InvalidAnimation {
                reason: "the animated tile does not exist",
            });
        }
        if frames.is_empty() {
            return Err(Render2dError::InvalidAnimation {
                reason: "an animation needs at least one frame",
            });
        }
        let mut timeline = Vec::with_capacity(frames.len());
        let mut end = 0.0f32;
        for &(frame, seconds) in frames {
            if frame as usize >= count {
                return Err(Render2dError::InvalidAnimation {
                    reason: "a frame names a tile that does not exist",
                });
            }
            if !(seconds.is_finite() && seconds > 0.0) {
                return Err(Render2dError::InvalidAnimation {
                    reason: "a frame duration is not a positive number of seconds",
                });
            }
            end += seconds;
            timeline.push((frame, end));
        }
        let animation = TileAnimation {
            frames: timeline,
            total: end,
        };
        let entry = &mut self.tiles[tile as usize];
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the slot was written by this function from a small index"
        )]
        let existing = entry[5] as usize;
        if existing > 0 {
            self.animations[existing - 1] = animation;
        } else {
            self.animations.push(animation);
            #[allow(clippy::cast_precision_loss, reason = "animation counts are small")]
            let slot = self.animations.len() as f32;
            entry[5] = slot;
        }
        Ok(())
    }

    /// The number of tiles.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    /// Whether the atlas has no tiles.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    /// The tile an animated `tile` shows `time` seconds into the clock,
    /// or `tile` itself when it does not animate.
    #[must_use]
    pub fn frame_at(&self, tile: u32, seconds: f32) -> u32 {
        let Some(entry) = self.tiles.get(tile as usize) else {
            return tile;
        };
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "the slot was written from a small index"
        )]
        let slot = entry[5] as usize;
        match slot.checked_sub(1).and_then(|s| self.animations.get(s)) {
            Some(animation) => animation.frame_at(seconds),
            None => tile,
        }
    }

    /// The largest tile rectangle, in texels.
    fn max_tile(&self) -> Vec2 {
        self.tiles.iter().fold(Vec2::ZERO, |size, t| {
            size.max(Vec2::new(t[2].max(t[3]), t[2].max(t[3])))
        })
    }

    fn table_bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.tiles.len().max(1) * TILE_ENTRY_BYTES);
        for tile in &self.tiles {
            bytes.extend_from_slice(&f32_bytes::<8, TILE_ENTRY_BYTES>(*tile));
        }
        if bytes.is_empty() {
            bytes.resize(TILE_ENTRY_BYTES, 0);
        }
        bytes
    }
}

/// Which axis a staggered grid shifts along.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaggerAxis {
    /// Every other column is shifted down by half a cell.
    X,
    /// Every other row is shifted right by half a cell.
    Y,
}

/// Which rows or columns of a staggered grid are shifted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaggerIndex {
    /// The odd ones.
    Odd,
    /// The even ones.
    Even,
}

/// How cells sit in the world, in the terms tile editors use.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum GridShape {
    /// Square or rectangular cells in rows and columns.
    Orthogonal,
    /// Diamond cells: +x runs down-right and +y down-left on screen.
    Isometric,
    /// Rows (or columns) shifted by half a cell: isometric staggered
    /// with `side` 0, hexagonal with `side` the length of the hexagon's
    /// flat side along the stagger axis, in world units.
    Staggered {
        /// The axis the shift runs along.
        axis: StaggerAxis,
        /// Which rows or columns shift.
        index: StaggerIndex,
        /// The hexagon side length; 0 for isometric staggered.
        side: f32,
    },
}

/// How a tile layer lays its cells out.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct TileLayerDesc {
    /// One cell's size in world units (the tile editor's tile size).
    pub cell: Vec2,
    /// The grid shape.
    pub shape: GridShape,
    /// Where the bounding box of cell (0, 0) has its top-left corner.
    pub origin: Vec2,
    /// Cells per chunk side, 1..=256; 32 by default. Larger chunks mean
    /// fewer draws and coarser culling and rebuilds.
    pub chunk_size: u32,
    /// World units per atlas texel: a tile of `w x h` texels draws `w *
    /// texel_scale` wide. 1 by default.
    pub texel_scale: f32,
    /// A world-space shift of every tile image (the tile set's drawing
    /// offset).
    pub tile_offset: Vec2,
}

impl TileLayerDesc {
    /// An orthogonal layer of `cell`-sized cells at the origin, 32-cell
    /// chunks, one world unit per texel.
    #[must_use]
    pub const fn new(cell: Vec2) -> Self {
        Self {
            cell,
            shape: GridShape::Orthogonal,
            origin: Vec2::ZERO,
            chunk_size: 32,
            texel_scale: 1.0,
            tile_offset: Vec2::ZERO,
        }
    }

    /// The grid shape.
    #[must_use]
    pub const fn shape(mut self, shape: GridShape) -> Self {
        self.shape = shape;
        self
    }

    /// Where cell (0, 0)'s bounding box starts.
    #[must_use]
    pub const fn origin(mut self, origin: Vec2) -> Self {
        self.origin = origin;
        self
    }

    /// Cells per chunk side, clamped to 1..=256.
    #[must_use]
    pub const fn chunk_size(mut self, cells: u32) -> Self {
        self.chunk_size = if cells == 0 {
            1
        } else if cells > 256 {
            256
        } else {
            cells
        };
        self
    }

    /// World units per atlas texel.
    #[must_use]
    pub const fn texel_scale(mut self, scale: f32) -> Self {
        self.texel_scale = scale;
        self
    }

    /// Shift every tile image by `offset` world units.
    #[must_use]
    pub const fn tile_offset(mut self, offset: Vec2) -> Self {
        self.tile_offset = offset;
        self
    }

    /// The world step per cell along x and along y, the half-cell shift
    /// of staggered rows or columns, the stagger axis code (0 none, 1 x,
    /// 2 y), and the shifted parity.
    fn lattice(&self) -> (Vec2, Vec2, Vec2, u32, u32) {
        let Vec2 { x: w, y: h } = self.cell;
        match self.shape {
            GridShape::Orthogonal => (Vec2::new(w, 0.0), Vec2::new(0.0, h), Vec2::ZERO, 0, 0),
            GridShape::Isometric => (
                Vec2::new(w * 0.5, h * 0.5),
                Vec2::new(-w * 0.5, h * 0.5),
                Vec2::ZERO,
                0,
                0,
            ),
            GridShape::Staggered { axis, index, side } => {
                let parity = match index {
                    StaggerIndex::Odd => 1,
                    StaggerIndex::Even => 0,
                };
                match axis {
                    StaggerAxis::Y => (
                        Vec2::new(w, 0.0),
                        Vec2::new(0.0, h.midpoint(side)),
                        Vec2::new(w * 0.5, 0.0),
                        2,
                        parity,
                    ),
                    StaggerAxis::X => (
                        Vec2::new(w.midpoint(side), 0.0),
                        Vec2::new(0.0, h),
                        Vec2::new(0.0, h * 0.5),
                        1,
                        parity,
                    ),
                }
            }
        }
    }

    /// The top-left of cell `(x, y)`'s bounding box, in world units.
    #[must_use]
    pub fn cell_position(&self, x: i32, y: i32) -> Vec2 {
        let (ax, ay, shift, axis, parity) = self.lattice();
        #[allow(
            clippy::cast_precision_loss,
            reason = "cell indices sit far below 2^24"
        )]
        let mut p = self.origin + ax * x as f32 + ay * y as f32;
        let shifted = match axis {
            1 => (x & 1).cast_unsigned() == parity,
            2 => (y & 1).cast_unsigned() == parity,
            _ => false,
        };
        if shifted {
            p += shift;
        }
        p
    }
}

/// What the last `prepare` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TileStats {
    /// Chunks whose last build holds at least one tile.
    pub chunks: u32,
    /// Chunks drawn (in view, built, not empty).
    pub visible: u32,
    /// Chunks rebuilt by this `prepare`.
    pub rebuilt: u32,
    /// Dirty chunks left for later `prepare`s by the rebuild budget.
    pub pending: u32,
    /// Tile instances drawn.
    pub tiles: u32,
    /// Cells the last builds skipped because they name a tile the atlas
    /// does not have; they show once the atlas has it.
    pub invalid: u32,
}

/// The number of chunks one `prepare` rebuilds unless told otherwise.
pub const DEFAULT_REBUILD_BUDGET: u32 = 64;

/// Bytes of one tile instance: the cell's x and y, then the cell word.
const INSTANCE_BYTES: usize = 12;

struct Chunk {
    cells: Box<[TileCell]>,
    /// The built instances, row by row: each row's unshifted cells, then
    /// its shifted ones (all of a row's cells are "unshifted" unless the
    /// grid staggers along x).
    bytes: Vec<u8>,
    /// Instance index where each row's two parts start, `2n + 1` entries;
    /// the last is the instance count.
    rows: Vec<u32>,
    invalid: u32,
    dirty: bool,
}

impl Chunk {
    fn new(cells: Box<[TileCell]>) -> Self {
        Self {
            cells,
            bytes: Vec::new(),
            rows: Vec::new(),
            invalid: 0,
            dirty: true,
        }
    }

    fn count(&self) -> u32 {
        self.rows.last().copied().unwrap_or(0)
    }

    /// The bytes of row `row`'s part `part` (0 unshifted, 1 shifted).
    fn part(&self, row: usize, part: usize) -> &[u8] {
        let (Some(&start), Some(&end)) = (
            self.rows.get(row * 2 + part),
            self.rows.get(row * 2 + part + 1),
        ) else {
            return &[];
        };
        self.bytes
            .get(start as usize * INSTANCE_BYTES..end as usize * INSTANCE_BYTES)
            .unwrap_or(&[])
    }
}

/// The visible set and the exact instance bytes that the next submitted
/// frame will see. A new prepare can replace an earlier, unsubmitted one.
#[derive(Default)]
struct VisibleTiles {
    keys: Vec<(i32, i32)>,
    cached_keys: Vec<(i32, i32)>,
    resident: Option<StaticBuffer>,
    bytes: Vec<u8>,
    scratch: Vec<u8>,
    upload_bytes: usize,
}

/// One copy covers every edit between the first and last difference.
/// A shorter stream needs no tail update: the draw count hides the rest.
fn changed_span(old: &[u8], new: &[u8]) -> std::ops::Range<usize> {
    // Compare long unchanged runs a block at a time. A single edited
    // cell can sit anywhere in a multi-megabyte visible layer.
    const BLOCK: usize = 256;
    let common = old.len().min(new.len());
    let front = old
        .as_chunks::<BLOCK>()
        .0
        .iter()
        .zip(new.as_chunks::<BLOCK>().0)
        .take_while(|(a, b)| a == b)
        .count()
        * BLOCK;
    let prefix = front
        + old[front..common]
            .iter()
            .zip(&new[front..common])
            .take_while(|(a, b)| a == b)
            .count();
    let end = if new.len() > old.len() {
        new.len()
    } else {
        let back = old[prefix..common]
            .rchunks_exact(BLOCK)
            .zip(new[prefix..].rchunks_exact(BLOCK))
            .take_while(|(a, b)| a == b)
            .count()
            * BLOCK;
        let edge = common - back;
        edge - old[prefix..edge]
            .iter()
            .zip(&new[prefix..edge])
            .rev()
            .take_while(|(a, b)| a == b)
            .count()
    };
    prefix..end
}

impl VisibleTiles {
    /// Return true when the device-local copy will be ready on submit.
    fn stage(&mut self, device: &Device) -> Result<bool, Render2dError> {
        let next = &self.scratch;
        if let Some(buffer) = self.resident.as_ref().filter(|b| b.len() >= next.len()) {
            let span = changed_span(&self.bytes, next);
            if !span.is_empty() {
                if !device.can_defer_buffer_write(span.len()) {
                    return Ok(false);
                }
                self.upload_bytes = span.len();
                buffer.write_deferred(span.start, &next[span])?;
            }
        } else {
            if !device.can_defer_buffer_write(next.len()) {
                return Ok(false);
            }
            self.upload_bytes = next.len();
            self.resident = Some(device.create_static_buffer_deferred(next)?);
        }
        std::mem::swap(&mut self.bytes, &mut self.scratch);
        std::mem::swap(&mut self.cached_keys, &mut self.keys);
        Ok(true)
    }
}

/// A tile map layer: cells in chunks, each chunk's instances built once
/// and kept until the chunk changes.
///
/// Per frame: edit cells as the game needs, [`Self::prepare`] with the
/// camera and the clock, then put [`Self::draws`] in your colour pass,
/// [`Self::normal_draws`] in the lighting's normal pass when the layer is
/// lit, and [`Self::writes`] in the frame's writes.
///
/// **Building.** A chunk is rebuilt (its cells walked into instances)
/// only when it is dirty, on the CPU, without touching the device: at
/// most [`Self::set_rebuild_budget`] chunks a `prepare`, the ones in view
/// first, so a streamed or generated region never hitches a frame and a
/// cell painted every frame costs one small rebuild. What is in view and
/// built is drawn in one draw. A change to this set or a rebuild
/// gathers the instances again. Only the changed byte span is queued
/// for upload. A full deferred queue falls back to a per-frame stream.
///
/// **Order.** The gathered instances run in the order an editor draws an
/// unchunked layer: row by row, top to bottom, left to right in each row
/// (rows of a grid staggered along x draw their unshifted cells first).
/// Tiles larger than their cells overlap their neighbours identically at
/// every chunk size.
#[allow(
    clippy::struct_excessive_bools,
    reason = "four independent switches a caller sets; no state machine hides in them"
)]
pub struct TileLayer {
    desc: TileLayerDesc,
    atlas: TileAtlas,
    chunks: BTreeMap<(i32, i32), Chunk>,
    table: StaticBuffer,
    table_tiles: usize,
    table_dirty: bool,
    uniform: Buffer,
    frames: Buffer,
    frames_capacity: usize,
    group: BindGroup,
    stream: Stream,
    uniform_bytes: [u8; UNIFORM_BYTES],
    frame_bytes: Vec<u8>,
    instances: VisibleTiles,
    budget: Option<u32>,
    tint: [f32; 4],
    lit: bool,
    blend: BlendMode,
    snap: bool,
    visible: bool,
    view_rect: Option<Rect>,
    draws: DrawList,
    normal_draws: DrawList,
    stats: TileStats,
}

impl TileLayer {
    /// An empty layer laid out by `desc`, drawing tiles from `atlas`.
    ///
    /// # Errors
    ///
    /// The rendering crate's errors creating the table, buffers, stream
    /// or bind group.
    pub fn new(
        device: &Device,
        renderer: &Renderer2d,
        atlas: TileAtlas,
        desc: TileLayerDesc,
    ) -> Result<Self, Render2dError> {
        let desc = desc.chunk_size(desc.chunk_size);
        let table = device.create_static_buffer(&atlas.table_bytes())?;
        let uniform = device.create_buffer(UNIFORM_BYTES, BufferUsage::PerFrame)?;
        let frames_capacity = (atlas.animations.len() * 4).max(16);
        let frames = device.create_buffer(frames_capacity, BufferUsage::PerFrame)?;
        let group = Self::group(device, renderer, &uniform, &table, &frames, frames_capacity)?;
        Ok(Self {
            desc,
            table_tiles: atlas.len(),
            atlas,
            chunks: BTreeMap::new(),
            table,
            table_dirty: false,
            uniform,
            frames,
            frames_capacity,
            group,
            stream: device.create_stream(64 * 1024)?,
            uniform_bytes: [0; UNIFORM_BYTES],
            frame_bytes: Vec::new(),
            instances: VisibleTiles::default(),
            budget: Some(DEFAULT_REBUILD_BUDGET),
            tint: [1.0; 4],
            lit: false,
            blend: BlendMode::Alpha,
            snap: false,
            visible: true,
            view_rect: None,
            draws: DrawList::new(),
            normal_draws: DrawList::new(),
            stats: TileStats::default(),
        })
    }

    fn group(
        device: &Device,
        renderer: &Renderer2d,
        uniform: &Buffer,
        table: &StaticBuffer,
        frames: &Buffer,
        frames_capacity: usize,
    ) -> Result<BindGroup, Render2dError> {
        Ok(device.create_bind_group(
            &renderer.tile_layout,
            &[
                BindEntry::uniform(0, uniform, 0, UNIFORM_BYTES),
                BindEntry::storage_static(1, table, 0, table.len()),
                BindEntry::storage(2, frames, 0, frames_capacity),
            ],
        )?)
    }

    /// The layout the layer was built with.
    #[must_use]
    pub fn desc(&self) -> TileLayerDesc {
        self.desc
    }

    /// The tiles the layer draws.
    #[must_use]
    pub fn atlas(&self) -> &TileAtlas {
        &self.atlas
    }

    /// Change the tiles (add tiles or animations, or replace the atlas):
    /// the table is uploaded again at the next `prepare`, the chunks that
    /// skipped a cell for want of a tile are rebuilt, and every chunk is
    /// rebuilt if the atlas lost tiles.
    pub fn atlas_mut(&mut self) -> &mut TileAtlas {
        self.table_dirty = true;
        &mut self.atlas
    }

    /// How many chunks one `prepare` may rebuild, the ones in view first;
    /// `None` rebuilds every dirty chunk at once (a loading screen).
    /// [`DEFAULT_REBUILD_BUDGET`] until set. Chunks waiting for a rebuild
    /// keep drawing what they last built.
    pub fn set_rebuild_budget(&mut self, chunks: Option<u32>) {
        self.budget = chunks;
    }

    fn chunk_of(&self, cell: [i32; 2]) -> ((i32, i32), usize) {
        #[allow(clippy::cast_possible_wrap, reason = "chunk sizes are at most 256")]
        let n = self.desc.chunk_size as i32;
        let (cx, cy) = (cell[0].div_euclid(n), cell[1].div_euclid(n));
        let (lx, ly) = (cell[0].rem_euclid(n), cell[1].rem_euclid(n));
        #[allow(
            clippy::cast_sign_loss,
            reason = "Euclidean remainders are non-negative"
        )]
        let index = (ly * n + lx) as usize;
        ((cy, cx), index)
    }

    fn cells_per_chunk(&self) -> usize {
        (self.desc.chunk_size * self.desc.chunk_size) as usize
    }

    /// Replace chunk `chunk` (chunk coordinates: cell / chunk size) with
    /// `cells`, `chunk_size * chunk_size` of them, row-major; it is
    /// rebuilt by a coming `prepare`.
    ///
    /// # Errors
    ///
    /// [`Render2dError::ChunkSize`] when `cells` is the wrong length.
    pub fn set_chunk(&mut self, chunk: [i32; 2], cells: &[TileCell]) -> Result<(), Render2dError> {
        let expected = self.cells_per_chunk();
        if cells.len() != expected {
            return Err(Render2dError::ChunkSize {
                expected,
                actual: cells.len(),
            });
        }
        let key = (chunk[1], chunk[0]);
        match self.chunks.get_mut(&key) {
            Some(existing) => {
                existing.cells.copy_from_slice(cells);
                existing.dirty = true;
            }
            None => {
                self.chunks.insert(key, Chunk::new(cells.into()));
            }
        }
        Ok(())
    }

    /// Set one cell (cell coordinates); its chunk is created if needed and
    /// rebuilt by a coming `prepare`. Erasing where no chunk exists does
    /// nothing.
    pub fn set_cell(&mut self, cell: [i32; 2], value: TileCell) {
        let (key, index) = self.chunk_of(cell);
        let size = self.cells_per_chunk();
        if value.is_empty() && !self.chunks.contains_key(&key) {
            return;
        }
        let chunk = self
            .chunks
            .entry(key)
            .or_insert_with(|| Chunk::new(vec![TileCell::EMPTY; size].into_boxed_slice()));
        if chunk.cells[index] != value {
            chunk.cells[index] = value;
            chunk.dirty = true;
        }
    }

    /// The cell at `cell`; empty where nothing was set.
    #[must_use]
    pub fn cell(&self, cell: [i32; 2]) -> TileCell {
        let (key, index) = self.chunk_of(cell);
        self.chunks
            .get(&key)
            .map_or(TileCell::EMPTY, |chunk| chunk.cells[index])
    }

    /// Rebuild chunk `chunk` by a coming `prepare` even though no cell
    /// changed through this layer.
    pub fn mark_dirty(&mut self, chunk: [i32; 2]) {
        if let Some(chunk) = self.chunks.get_mut(&(chunk[1], chunk[0])) {
            chunk.dirty = true;
        }
    }

    /// Forget chunk `chunk` and its instances.
    pub fn remove_chunk(&mut self, chunk: [i32; 2]) {
        self.chunks.remove(&(chunk[1], chunk[0]));
    }

    /// Multiply every tile by a premultiplied tint (a fade, a colour
    /// grade for a layer).
    pub fn set_tint(&mut self, tint: [f32; 4]) {
        self.tint = tint;
    }

    /// Multiply the layer by the light buffer, and draw its normals in
    /// the lighting's normal pass, when `lit`.
    pub fn set_lit(&mut self, lit: bool) {
        self.lit = lit;
    }

    /// How the layer meets the target.
    pub fn set_blend(&mut self, blend: BlendMode) {
        self.blend = blend;
    }

    /// Snap every tile's top-left corner to a whole target pixel.
    pub fn set_pixel_snap(&mut self, on: bool) {
        self.snap = on;
    }

    /// Draw into `rect` (target pixels) of a larger target instead of
    /// the whole of it: split screen, picture in picture. The draws carry
    /// that viewport and scissor, and `prepare`'s `viewport` is then the
    /// rectangle's size. `None`, the default, is the whole target.
    pub fn set_view_rect(&mut self, rect: Option<Rect>) {
        self.view_rect = rect;
    }

    /// Draw the layer or not; a hidden layer still rebuilds its dirty
    /// chunks within its budget, so showing it again costs nothing.
    pub fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    /// Upload a changed atlas's table, rebuild dirty chunks within the
    /// budget (those in view first), advance the animations to `time`
    /// seconds, gather the chunks in view of `camera` over a
    /// `viewport`-sized target, and build the draws: lit tiles sample
    /// `lighting`'s light buffer (one white texel without it).
    ///
    /// # Errors
    ///
    /// [`Render2dError::StaleTexture`] when the atlas's texture was
    /// removed (the layer then draws nothing); the rendering crate's
    /// errors uploading a changed table or growing the stream.
    pub fn prepare(
        &mut self,
        device: &Device,
        renderer: &Renderer2d,
        camera: &Camera2d,
        viewport: Vec2,
        time: f32,
        lighting: Option<&Lighting2d>,
    ) -> Result<TileStats, Render2dError> {
        // Nothing from an earlier frame may survive a failed prepare.
        self.draws.clear();
        self.normal_draws.clear();
        self.stream.clear();
        self.instances.upload_bytes = 0;
        let entry = renderer
            .texture(self.atlas.texture)
            .ok_or(Render2dError::StaleTexture)?;
        if self.table_dirty {
            self.upload_table(device, renderer)?;
        }
        let viewport = self.view_rect.map_or(viewport, Rect::size);
        let view = camera.visible_rect(viewport);
        let reach = self.atlas.max_tile() * self.desc.texel_scale;
        let mut stats = self.rebuild_dirty(view, reach);

        self.frame_bytes.clear();
        for animation in &self.atlas.animations {
            self.frame_bytes
                .extend_from_slice(&animation.frame_at(time).to_ne_bytes());
        }
        self.frame_bytes.resize(self.frames_capacity, 0);
        self.write_block(camera, viewport, entry.extent);

        let count = if self.visible {
            self.gather(device, view, reach, &mut stats)?
        } else {
            0
        };
        stats.tiles = count;
        if count > 0 {
            let light_group = lighting.map_or(&renderer.unlit_group, Lighting2d::light_group);
            let instances = |draw: Draw| match &self.instances.resident {
                Some(buffer) if self.stream.is_empty() => draw.vertex_buffer(0, buffer, 0),
                _ => draw.vertex_stream(0, self.stream.buffer(), 0),
            };
            let mut draw = instances(Draw::new(&renderer.tile_pipelines[self.blend.index()]))
                .bind(0, &entry.group)
                .bind(1, &self.group)
                .bind(2, light_group)
                .vertices(0, 6)
                .instances(0, count);
            if let Some(rect) = self.view_rect {
                draw = draw
                    .viewport(Viewport::new(
                        rect.min.x,
                        rect.min.y,
                        rect.width(),
                        rect.height(),
                    ))
                    .scissor(scissor_of(rect));
            }
            self.draws.push(draw);
            if self.lit {
                self.normal_draws.push(
                    instances(Draw::new(&renderer.tile_normal))
                        .bind(0, &entry.group)
                        .bind(1, &self.group)
                        .vertices(0, 6)
                        .instances(0, count),
                );
            }
        }
        self.stats = stats;
        Ok(stats)
    }

    /// Upload the atlas's table again and mark the chunks it affects:
    /// those that skipped cells for want of a tile, or all of them when
    /// tiles were lost.
    fn upload_table(
        &mut self,
        device: &Device,
        renderer: &Renderer2d,
    ) -> Result<(), Render2dError> {
        self.table = device.create_static_buffer(&self.atlas.table_bytes())?;
        let wanted = (self.atlas.animations.len() * 4).max(16);
        if wanted > self.frames_capacity {
            self.frames = device.create_buffer(wanted, BufferUsage::PerFrame)?;
            self.frames_capacity = wanted;
        }
        self.group = Self::group(
            device,
            renderer,
            &self.uniform,
            &self.table,
            &self.frames,
            self.frames_capacity,
        )?;
        let shrank = self.atlas.len() < self.table_tiles;
        for chunk in self.chunks.values_mut() {
            if shrank || chunk.invalid > 0 {
                chunk.dirty = true;
            }
        }
        self.table_tiles = self.atlas.len();
        self.table_dirty = false;
        Ok(())
    }

    /// Rebuild dirty chunks, those intersecting `view` first, up to the
    /// budget; count what is built and what waits.
    fn rebuild_dirty(&mut self, view: Rect, reach: Vec2) -> TileStats {
        let mut stats = TileStats::default();
        let mut budget = self.budget.unwrap_or(u32::MAX);
        let desc = self.desc;
        let tile_count = self.atlas.len();
        for in_view_pass in [true, false] {
            for (&(cy, cx), chunk) in &mut self.chunks {
                if !chunk.dirty || budget == 0 {
                    continue;
                }
                if chunk_bounds(&desc, cx, cy, reach).intersects(view) != in_view_pass {
                    continue;
                }
                build_chunk(&desc, cx, cy, chunk, tile_count);
                // Even when hidden, an edited chunk might belong to the
                // last visible set the buffer still holds.
                if self.instances.cached_keys.binary_search(&(cy, cx)).is_ok() {
                    self.instances.cached_keys.clear();
                }
                chunk.dirty = false;
                budget -= 1;
                stats.rebuilt += 1;
            }
        }
        for chunk in self.chunks.values() {
            stats.pending += u32::from(chunk.dirty);
            stats.invalid += chunk.invalid;
            stats.chunks += u32::from(chunk.count() > 0);
        }
        stats
    }

    /// One draw in global row order. A band is one row of chunks. In
    /// each cell row, unshifted cells precede shifted ones across the band.
    fn gather(
        &mut self,
        device: &Device,
        view: Rect,
        reach: Vec2,
        stats: &mut TileStats,
    ) -> Result<u32, Render2dError> {
        let n = self.desc.chunk_size as usize;
        let mut count = 0u32;
        let visible = &mut self.instances;
        visible.keys.clear();
        for (&(cy, cx), chunk) in &self.chunks {
            if chunk.count() > 0 && chunk_bounds(&self.desc, cx, cy, reach).intersects(view) {
                visible.keys.push((cy, cx));
                stats.visible += 1;
                count = count
                    .checked_add(chunk.count())
                    .ok_or(Render2dError::TooMany {
                        what: "visible tiles",
                    })?;
            }
        }
        if count == 0 || visible.keys == visible.cached_keys {
            return Ok(count);
        }
        visible.scratch.clear();
        for band in visible.keys.chunk_by(|a, b| a.0 == b.0) {
            if let [only] = band {
                visible.scratch.extend_from_slice(&self.chunks[only].bytes);
            } else {
                for row in 0..n {
                    for part in 0..2 {
                        for key in band {
                            visible
                                .scratch
                                .extend_from_slice(self.chunks[key].part(row, part));
                        }
                    }
                }
            }
        }
        if !visible.stage(device)? {
            visible.upload_bytes = visible.scratch.len();
            self.stream.push(&visible.scratch);
            self.stream.prepare(device)?;
        }
        Ok(count)
    }

    /// Instance bytes queued or streamed by the last successful prepare.
    /// Zero when the same visible geometry can be drawn again.
    #[must_use]
    pub fn instance_upload_bytes(&self) -> usize {
        self.instances.upload_bytes
    }

    /// The layer's uniform block for this frame (see `tile.vert`).
    fn write_block(&mut self, camera: &Camera2d, viewport: Vec2, atlas: renew_rhi::Extent) {
        let clip = camera.clip_from_world(viewport);
        let origin = self.view_rect.map_or(Vec2::ZERO, |rect| rect.min);
        let (ax, ay, shift, axis, parity_bits) = self.desc.lattice();
        #[allow(clippy::cast_precision_loss, reason = "small codes and texture sides")]
        let values: [f32; 36] = [
            clip[0],
            clip[2],
            clip[4],
            if self.snap { 1.0 } else { 0.0 },
            clip[1],
            clip[3],
            clip[5],
            0.0,
            origin.x,
            origin.y,
            viewport.x,
            viewport.y,
            ax.x,
            ax.y,
            ay.x,
            ay.y,
            self.desc.cell.x,
            self.desc.cell.y,
            self.desc.texel_scale,
            axis as f32,
            parity_bits as f32,
            shift.x,
            shift.y,
            0.0,
            self.desc.origin.x,
            self.desc.origin.y,
            self.desc.tile_offset.x,
            self.desc.tile_offset.y,
            self.tint[0],
            self.tint[1],
            self.tint[2],
            self.tint[3],
            if self.lit { 1.0 } else { 0.0 },
            1.0 / atlas.width as f32,
            1.0 / atlas.height as f32,
            0.0,
        ];
        self.uniform_bytes = f32_bytes(values);
    }

    /// The colour draws: one draw for everything in view.
    #[must_use]
    pub fn draws(&self) -> &DrawList {
        &self.draws
    }

    /// The normal draws (empty unless the layer is lit).
    #[must_use]
    pub fn normal_draws(&self) -> &DrawList {
        &self.normal_draws
    }

    /// The layer block, the animation table and an optional fallback stream,
    /// for `Frame::writes`.
    #[must_use]
    pub fn writes(&self) -> [BufferWrite<'_>; 3] {
        [
            BufferWrite::new(&self.uniform, 0, &self.uniform_bytes),
            BufferWrite::new(&self.frames, 0, &self.frame_bytes),
            if self.stream.is_empty() {
                BufferWrite::EMPTY
            } else {
                self.stream.write()
            },
        ]
    }

    /// Counts from the last `prepare`.
    #[must_use]
    pub fn stats(&self) -> TileStats {
        self.stats
    }
}

/// Walk a chunk's cells into its instances, row by row, each row's
/// unshifted cells before its shifted ones; count the cells naming tiles
/// the atlas does not have.
fn build_chunk(desc: &TileLayerDesc, cx: i32, cy: i32, chunk: &mut Chunk, tile_count: usize) {
    let n = desc.chunk_size as usize;
    let stagger_x = matches!(
        desc.shape,
        GridShape::Staggered {
            axis: StaggerAxis::X,
            ..
        }
    );
    let (_, _, _, _, parity) = desc.lattice();
    chunk.bytes.clear();
    chunk.rows.clear();
    chunk.invalid = 0;
    let mut count = 0u32;
    let side = i64::from(desc.chunk_size);
    let base_x = i64::from(cx) * side;
    let base_y = i64::from(cy) * side;
    for (ly, row_y) in (0..n).zip(base_y..) {
        for part in 0..2u32 {
            chunk.rows.push(count);
            for (lx, column_x) in (0..n).zip(base_x..) {
                let cell = chunk.cells[ly * n + lx];
                let Some(index) = cell.tile() else {
                    continue;
                };
                // Cells of a chunk straddling the integer range's edge
                // that lie outside it cannot have been set.
                let (Ok(x), Ok(y)) = (i32::try_from(column_x), i32::try_from(row_y)) else {
                    continue;
                };
                let shifted = stagger_x && (x & 1).cast_unsigned() == parity;
                if u32::from(shifted) != part {
                    continue;
                }
                if index as usize >= tile_count {
                    chunk.invalid += 1;
                    continue;
                }
                chunk.bytes.extend_from_slice(&x.to_ne_bytes());
                chunk.bytes.extend_from_slice(&y.to_ne_bytes());
                chunk.bytes.extend_from_slice(&cell.0.to_ne_bytes());
                count += 1;
            }
        }
    }
    chunk.rows.push(count);
}

/// A world-space box holding everything chunk (`cx`, `cy`) can draw:
/// its lattice corners, the cell boxes, tiles reaching past their cells
/// by up to `reach`, the stagger shift and the tile offset. Computed in
/// floating point, so chunks at the ends of the integer range cannot
/// overflow it.
#[allow(
    clippy::cast_precision_loss,
    reason = "chunk corners far out lose precision, never range"
)]
fn chunk_bounds(desc: &TileLayerDesc, cx: i32, cy: i32, reach: Vec2) -> Rect {
    let n = desc.chunk_size as f32;
    let (x0, y0) = (cx as f32 * n, cy as f32 * n);
    let (ax, ay, shift, _, _) = desc.lattice();
    let corner = |x: f32, y: f32| desc.origin + ax * x + ay * y;
    let points = [
        corner(x0, y0),
        corner(x0 + n, y0),
        corner(x0, y0 + n),
        corner(x0 + n, y0 + n),
    ];
    let mut lo = points[0];
    let mut hi = points[0];
    for p in &points[1..] {
        lo = lo.min(*p);
        hi = hi.max(*p);
    }
    let cell = desc.cell;
    let offset = desc.tile_offset;
    lo = lo + shift.min(Vec2::ZERO) + offset.min(Vec2::ZERO)
        - Vec2::new(0.0, (reach.y - cell.y).max(0.0));
    hi = hi
        + shift.max(Vec2::ZERO)
        + offset.max(Vec2::ZERO)
        + Vec2::new(cell.x.max(reach.x), cell.y);
    Rect::from_min_max(lo, hi)
}

impl core::fmt::Debug for TileLayer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TileLayer")
            .field("desc", &self.desc)
            .field("tiles", &self.atlas.len())
            .field("chunks", &self.chunks.len())
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

/// The whole pixels of `rect` that lie on the target: a negative origin
/// is clamped to zero and the size shrinks by what was clamped, so the
/// scissor never reaches past the rectangle's far edges.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "clamped to non-negative pixels before the cast; saturation covers the rest"
)]
pub(crate) fn scissor_of(rect: Rect) -> ScissorRect {
    let min = rect.min.max(Vec2::ZERO);
    let max = rect.max.max(min);
    ScissorRect::new(
        min.x as u32,
        min.y as u32,
        (max.x - min.x) as u32,
        (max.y - min.y) as u32,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_scissor_never_reaches_past_its_rectangle() {
        let s = scissor_of(Rect::from_xywh(-30.0, -10.0, 100.0, 50.0));
        assert_eq!((s.x, s.y, s.width, s.height), (0, 0, 70, 40));
        let s = scissor_of(Rect::from_xywh(10.0, 20.0, 30.0, 40.0));
        assert_eq!((s.x, s.y, s.width, s.height), (10, 20, 30, 40));
        let s = scissor_of(Rect::from_xywh(-50.0, 0.0, 20.0, 5.0));
        assert_eq!((s.width, s.height), (0, 5));
    }

    #[test]
    fn uploads_include_new_bytes_after_a_shorter_slice() {
        let old = [0; 1025];
        for i in [0, 1, 255, 256, 511, 512, 1024] {
            let mut next = old;
            next[i] = 9;
            assert_eq!(changed_span(&old, &next), i..i + 1);
        }
        assert_eq!(changed_span(&old, &old), 1025..1025);
        assert_eq!(changed_span(&[1, 2], &[1, 2, 3, 4]), 2..4);
        assert_eq!(changed_span(&[1, 2, 3, 4], &[1, 2]), 2..2);
        assert_eq!(changed_span(&[1, 2, 3, 4], &[1, 3, 2, 4]), 1..3);
    }

    #[test]
    fn columns_stagger_even_cells_and_clamp_chunk_sizes() {
        let desc = TileLayerDesc::new(Vec2::new(10.0, 20.0)).shape(GridShape::Staggered {
            axis: StaggerAxis::X,
            index: StaggerIndex::Even,
            side: 2.0,
        });
        assert_eq!(desc.cell_position(0, 0), Vec2::new(0.0, 10.0));
        assert_eq!(desc.cell_position(-1, 0), Vec2::new(-6.0, 0.0));
        assert_eq!(desc.chunk_size(0).chunk_size, 1);
        assert_eq!(desc.chunk_size(257).chunk_size, 256);
        let empty = Chunk::new(Box::new([TileCell::EMPTY]));
        assert_eq!(empty.part(0, 0), []);
    }

    #[test]
    fn cells_carry_a_tile_and_three_flips() {
        assert!(TileCell::EMPTY.is_empty());
        assert_eq!(TileCell::EMPTY.tile(), None);
        let cell = TileCell::new(41).unwrap().flipped(true, false, true);
        assert_eq!(cell.tile(), Some(41));
        assert_eq!(cell.flips(), (true, false, true));
        assert_eq!(TileCell::new(TileCell::MAX_TILE + 1), None);
        assert_eq!(TileCell::EMPTY.flipped(true, true, true), TileCell::EMPTY);
    }

    #[test]
    fn diagonal_with_horizontal_is_a_quarter_turn_clockwise() {
        // Turned a quarter clockwise, the drawn top-left shows the
        // image's bottom-left, the top-right its top-left.
        assert_eq!(tile_corner_uv([0.0, 0.0], true, false, true), [0.0, 1.0]);
        assert_eq!(tile_corner_uv([1.0, 0.0], true, false, true), [0.0, 0.0]);
        assert_eq!(tile_corner_uv([1.0, 1.0], true, false, true), [1.0, 0.0]);
        // Half a turn is both mirrors.
        assert_eq!(tile_corner_uv([0.0, 0.0], true, true, false), [1.0, 1.0]);
    }

    #[test]
    fn animations_cycle_through_their_frames() {
        let mut atlas = TileAtlas::new(TextureId::from_raw_for_tests(0));
        let first = atlas.push_grid([0, 0], [16, 16], 4, 1, [0, 0]);
        assert_eq!(first, 0);
        atlas.animate(0, &[(1, 0.5), (2, 0.25), (3, 0.25)]).unwrap();
        assert_eq!(atlas.frame_at(0, 0.0), 1);
        assert_eq!(atlas.frame_at(0, 0.6), 2);
        assert_eq!(atlas.frame_at(0, 0.8), 3);
        assert_eq!(atlas.frame_at(0, 1.1), 1);
        assert_eq!(atlas.frame_at(3, 9.0), 3);
        assert!(atlas.animate(0, &[]).is_err());
        assert!(atlas.animate(0, &[(9, 1.0)]).is_err());
        assert!(atlas.animate(0, &[(1, 0.0)]).is_err());
        // Re-animating replaces rather than adding a slot.
        atlas.animate(0, &[(3, 1.0)]).unwrap();
        assert_eq!(atlas.animations.len(), 1);
        assert_eq!(atlas.frame_at(0, 0.2), 3);
    }

    #[test]
    fn grid_shapes_place_cells_as_editors_do() {
        let ortho = TileLayerDesc::new(Vec2::new(16.0, 16.0));
        assert_eq!(ortho.cell_position(2, 3), Vec2::new(32.0, 48.0));
        let iso = ortho.shape(GridShape::Isometric);
        assert_eq!(iso.cell_position(1, 0), Vec2::new(8.0, 8.0));
        assert_eq!(iso.cell_position(0, 1), Vec2::new(-8.0, 8.0));
        let hex = TileLayerDesc::new(Vec2::new(32.0, 32.0)).shape(GridShape::Staggered {
            axis: StaggerAxis::Y,
            index: StaggerIndex::Odd,
            side: 16.0,
        });
        assert_eq!(hex.cell_position(0, 0), Vec2::new(0.0, 0.0));
        assert_eq!(hex.cell_position(0, 1), Vec2::new(16.0, 24.0));
        assert_eq!(hex.cell_position(1, 2), Vec2::new(32.0, 48.0));
        assert_eq!(hex.cell_position(0, -1), Vec2::new(16.0, -24.0));
    }
}
