//! The map: a grid, the tile sets its cells refer to, and its layers.

use crate::coord::{ChunkCoord, TileCoord, TileRect};
use crate::grid::Grid;
use crate::layer::{ImageLayer, Layer, LayerId, LayerInfo, MapObject, ObjectLayer, TileLayer};
use crate::property::Properties;
use crate::tile::Tile;
use crate::tileset::{TileData, TileSet};
use core::fmt;
use renew_fixed::{Digest, Vec2};

/// Why a map refused an operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MapError {
    /// No layer has this id.
    UnknownLayer {
        /// The id.
        layer: LayerId,
    },
    /// The layer holds objects or an image, not tiles.
    NotATileLayer {
        /// The id.
        layer: LayerId,
    },
    /// The layer holds tiles or an image, not objects.
    NotAnObjectLayer {
        /// The id.
        layer: LayerId,
    },
    /// The cell is outside a bounded map.
    OutOfBounds {
        /// The cell.
        cell: TileCoord,
    },
    /// A tile names a tile set the map does not have.
    UnknownTileSet {
        /// The tile set index.
        set: u16,
    },
    /// A tile names an id past the end of its tile set.
    UnknownTile {
        /// The tile set index.
        set: u16,
        /// The id.
        id: u32,
    },
    /// More tile sets than a tile can address.
    TooManyTileSets,
    /// More layers than a [`LayerId`] can address.
    TooManyLayers,
    /// A flood fill's limit rectangle covers more cells than
    /// [`MAX_FLOOD_AREA`](crate::MAX_FLOOD_AREA).
    RegionTooLarge {
        /// The cells it covers.
        cells: u64,
    },
    /// Undoing or redoing found a cell different from what the change list expects, so the map
    /// moved on since it was recorded. Nothing was changed.
    Conflict {
        /// The layer.
        layer: LayerId,
        /// The first cell that disagreed.
        cell: TileCoord,
    },
}

impl fmt::Display for MapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownLayer { layer } => write!(f, "layer {} does not exist", layer.0),
            Self::NotATileLayer { layer } => write!(f, "layer {} is not a tile layer", layer.0),
            Self::NotAnObjectLayer { layer } => {
                write!(f, "layer {} is not an object layer", layer.0)
            }
            Self::OutOfBounds { cell } => {
                write!(f, "cell ({}, {}) is outside the map", cell.x, cell.y)
            }
            Self::UnknownTileSet { set } => write!(f, "tile set {set} does not exist"),
            Self::UnknownTile { set, id } => write!(f, "tile set {set} has no tile {id}"),
            Self::TooManyTileSets => {
                write!(f, "a map holds at most {} tile sets", Tile::MAX_SET + 1)
            }
            Self::TooManyLayers => f.write_str("too many layers"),
            Self::RegionTooLarge { cells } => write!(
                f,
                "a flood fill limited to {cells} cells is past the {} cell maximum",
                crate::MAX_FLOOD_AREA
            ),
            Self::Conflict { layer, cell } => write!(
                f,
                "layer {} cell ({}, {}) no longer holds what the change list recorded",
                layer.0, cell.x, cell.y
            ),
        }
    }
}

impl core::error::Error for MapError {}

/// A tile map: a grid, tile sets and layers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileMap {
    /// The map's class name.
    pub class: String,
    /// Custom properties.
    pub properties: Properties,
    /// Background colour, straight sRGB bytes, red first.
    pub background: Option<[u8; 4]>,
    grid: Grid,
    bounds: Option<TileRect>,
    tile_sets: Vec<TileSet>,
    layers: Vec<Layer>,
    next_object_id: u32,
    shape_revision: u64,
}

impl TileMap {
    /// An unbounded map on `grid`, with no tile sets and no layers.
    #[must_use]
    pub fn new(grid: Grid) -> Self {
        Self {
            class: String::new(),
            properties: Properties::new(),
            background: None,
            grid,
            bounds: None,
            tile_sets: Vec::new(),
            layers: Vec::new(),
            next_object_id: 1,
            shape_revision: 0,
        }
    }

    /// The same map, refusing cells outside `bounds`.
    #[must_use]
    pub const fn with_bounds(mut self, bounds: TileRect) -> Self {
        self.bounds = Some(bounds);
        self
    }

    /// The grid.
    #[must_use]
    pub const fn grid(&self) -> &Grid {
        &self.grid
    }

    /// Replace the grid (cells keep their coordinates).
    pub const fn set_grid(&mut self, grid: Grid) {
        self.grid = grid;
        self.shape_revision += 1;
    }

    /// The cells a bounded map accepts, or `None` for an unbounded one.
    #[must_use]
    pub const fn bounds(&self) -> Option<TileRect> {
        self.bounds
    }

    /// Whether `cell` may hold a tile.
    #[must_use]
    pub fn in_bounds(&self, cell: TileCoord) -> bool {
        self.bounds.is_none_or(|b| b.contains(cell))
    }

    /// Bumps whenever the grid, the tile set list or any tile's collision changes, which can
    /// change every collision shape without touching a cell.
    #[must_use]
    pub fn shape_revision(&self) -> u64 {
        // A sum of counters that only grow grows whenever one of them does.
        self.tile_sets.iter().fold(self.shape_revision, |acc, s| {
            acc.wrapping_add(s.shape_revision())
        })
    }

    /// Add a tile set, returning its index (the `set` of the tiles that use it).
    ///
    /// # Errors
    ///
    /// [`MapError::TooManyTileSets`].
    pub fn add_tile_set(&mut self, set: TileSet) -> Result<u16, MapError> {
        let index = u16::try_from(self.tile_sets.len()).map_err(|_| MapError::TooManyTileSets)?;
        if index > Tile::MAX_SET {
            return Err(MapError::TooManyTileSets);
        }
        self.tile_sets.push(set);
        self.shape_revision += 1;
        Ok(index)
    }

    /// Tile set `index`.
    #[must_use]
    pub fn tile_set(&self, index: u16) -> Option<&TileSet> {
        self.tile_sets.get(usize::from(index))
    }

    /// Tile set `index`, to change. Collision caches rebuild only if a collision shape changes.
    pub fn tile_set_mut(&mut self, index: u16) -> Option<&mut TileSet> {
        self.tile_sets.get_mut(usize::from(index))
    }

    /// Every tile set, by index.
    #[must_use]
    pub fn tile_sets(&self) -> &[TileSet] {
        &self.tile_sets
    }

    /// What the tile set says about a placed tile.
    #[must_use]
    pub fn tile_data(&self, tile: Tile) -> Option<&TileData> {
        self.tile_set(tile.set())?.tile(tile.id())
    }

    /// Add a layer on top of the others, returning its id.
    ///
    /// # Errors
    ///
    /// [`MapError::TooManyLayers`].
    pub fn add_layer(&mut self, layer: Layer) -> Result<LayerId, MapError> {
        let id = u32::try_from(self.layers.len()).map_err(|_| MapError::TooManyLayers)?;
        self.layers.push(layer);
        Ok(LayerId(id))
    }

    /// Layer `id`.
    #[must_use]
    pub fn layer(&self, id: LayerId) -> Option<&Layer> {
        self.layers.get(id.0 as usize)
    }

    /// Layer `id`'s name, visibility, offset and properties, to change.
    pub fn layer_info_mut(&mut self, id: LayerId) -> Option<&mut LayerInfo> {
        self.layers.get_mut(id.0 as usize).map(Layer::info_mut)
    }

    /// Object layer `id`, to change its objects.
    ///
    /// # Errors
    ///
    /// [`MapError::UnknownLayer`] or [`MapError::NotAnObjectLayer`].
    pub fn object_layer_mut(&mut self, id: LayerId) -> Result<&mut ObjectLayer, MapError> {
        match self.layers.get_mut(id.0 as usize) {
            Some(Layer::Objects(l)) => Ok(l),
            Some(_) => Err(MapError::NotAnObjectLayer { layer: id }),
            None => Err(MapError::UnknownLayer { layer: id }),
        }
    }

    /// Image layer `id`, to change its image.
    #[must_use]
    pub fn image_layer_mut(&mut self, id: LayerId) -> Option<&mut ImageLayer> {
        match self.layers.get_mut(id.0 as usize) {
            Some(Layer::Image(l)) => Some(l),
            _ => None,
        }
    }

    /// Every layer, bottom first.
    #[must_use]
    pub fn layers(&self) -> &[Layer] {
        &self.layers
    }

    /// The first layer called `name`.
    #[must_use]
    pub fn layer_by_name(&self, name: &str) -> Option<LayerId> {
        self.layers
            .iter()
            .position(|l| l.name() == name)
            .and_then(|i| u32::try_from(i).ok())
            .map(LayerId)
    }

    /// Tile layer `id`.
    ///
    /// # Errors
    ///
    /// [`MapError::UnknownLayer`] or [`MapError::NotATileLayer`].
    pub fn tile_layer(&self, id: LayerId) -> Result<&TileLayer, MapError> {
        match self.layers.get(id.0 as usize) {
            Some(Layer::Tiles(l)) => Ok(l),
            Some(_) => Err(MapError::NotATileLayer { layer: id }),
            None => Err(MapError::UnknownLayer { layer: id }),
        }
    }

    /// Move the chunks of tile layer `id` changed since the last call into `out` (see
    /// [`TileLayer::take_dirty`]).
    ///
    /// # Errors
    ///
    /// [`MapError::UnknownLayer`] or [`MapError::NotATileLayer`].
    pub fn take_dirty(&mut self, id: LayerId, out: &mut Vec<ChunkCoord>) -> Result<(), MapError> {
        self.tile_layer_mut(id)?.take_dirty(out);
        Ok(())
    }

    /// Tile layer `id`, to change. Crate-internal: cell edits go through the map so they are
    /// validated and recorded, and a tile layer is never swapped out from under a cache.
    pub(crate) fn tile_layer_mut(&mut self, id: LayerId) -> Result<&mut TileLayer, MapError> {
        match self.layers.get_mut(id.0 as usize) {
            Some(Layer::Tiles(l)) => Ok(l),
            Some(_) => Err(MapError::NotATileLayer { layer: id }),
            None => Err(MapError::UnknownLayer { layer: id }),
        }
    }

    /// The tile at `cell` of layer `layer` (`None` for an empty cell or a missing layer).
    #[must_use]
    pub fn get(&self, layer: LayerId, cell: TileCoord) -> Option<Tile> {
        self.tile_layer(layer).ok()?.get(cell)
    }

    /// Check that a tile names a tile the map has.
    ///
    /// # Errors
    ///
    /// [`MapError::UnknownTileSet`] or [`MapError::UnknownTile`].
    pub fn check_tile(&self, tile: Tile) -> Result<(), MapError> {
        let set = self
            .tile_set(tile.set())
            .ok_or(MapError::UnknownTileSet { set: tile.set() })?;
        if tile.id() >= set.tile_count() {
            return Err(MapError::UnknownTile {
                set: tile.set(),
                id: tile.id(),
            });
        }
        Ok(())
    }

    /// Put `tile` at `cell` (or clear it) without recording a change list, returning what was
    /// there. For bulk building; interactive edits use [`set_tile`](Self::set_tile).
    ///
    /// # Errors
    ///
    /// [`MapError::OutOfBounds`], an unknown tile, or a bad layer.
    pub fn put(
        &mut self,
        layer: LayerId,
        cell: TileCoord,
        tile: Option<Tile>,
    ) -> Result<Option<Tile>, MapError> {
        if !self.in_bounds(cell) {
            return Err(MapError::OutOfBounds { cell });
        }
        if let Some(t) = tile {
            self.check_tile(t)?;
        }
        Ok(self.tile_layer_mut(layer)?.put(cell, tile))
    }

    /// The cell under a world point, and its tile if it has one.
    #[must_use]
    pub fn tile_at_world(&self, layer: LayerId, point: Vec2) -> (TileCoord, Option<Tile>) {
        let cell = self.grid.world_to_tile(point);
        (cell, self.get(layer, cell))
    }

    /// Add an object to an object layer, giving it the next free id when its id is 0.
    /// Returns the id.
    ///
    /// # Errors
    ///
    /// [`MapError::UnknownLayer`] or [`MapError::NotAnObjectLayer`].
    pub fn add_object(&mut self, layer: LayerId, mut object: MapObject) -> Result<u32, MapError> {
        if object.id == 0 {
            object.id = self.next_object_id;
        }
        let id = object.id;
        match self.layers.get_mut(layer.0 as usize) {
            Some(Layer::Objects(l)) => l.objects.push(object),
            Some(_) => return Err(MapError::NotAnObjectLayer { layer }),
            None => return Err(MapError::UnknownLayer { layer }),
        }
        self.next_object_id = self.next_object_id.max(id.saturating_add(1));
        Ok(id)
    }

    /// The id the next added object without one receives.
    #[must_use]
    pub const fn next_object_id(&self) -> u32 {
        self.next_object_id
    }

    /// Raise the id the next added object without one receives to at least `id` (an editor's
    /// saved counter, so ids of deleted objects are not handed out again). Never lowers it,
    /// so ids already in use stay unique.
    pub fn reserve_object_ids(&mut self, id: u32) {
        self.next_object_id = self.next_object_id.max(id);
    }

    /// FNV-1a over everything that shapes the map's future: grid, bounds, tile sets, layers,
    /// objects and properties. Layer revisions and dirty sets are consumer bookkeeping and are
    /// left out; so is the shape revision, for the same reason.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_str(&self.class);
        self.properties.write_digest(&mut d);
        match self.background {
            Some(c) => {
                d.write_bool(true);
                d.write_bytes(&c);
            }
            None => d.write_bool(false),
        }
        self.grid.write_digest(&mut d);
        match self.bounds {
            Some(b) => {
                d.write_bool(true);
                b.write_digest(&mut d);
            }
            None => d.write_bool(false),
        }
        d.write_len(self.tile_sets.len());
        for s in &self.tile_sets {
            s.write_digest(&mut d);
        }
        d.write_len(self.layers.len());
        for l in &self.layers {
            l.write_digest(&mut d);
        }
        d.write_u32(self.next_object_id);
        d.finish()
    }
}
