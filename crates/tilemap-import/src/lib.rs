//! Reads tile maps authored in common map editors into the engine's tile map.
//!
//! Two formats: Tiled's JSON maps (`.tmj`) and tile sets (`.tsj`), and LDtk's JSON projects
//! (`.ldtk`, with separately saved levels `.ldtkl`). Every document is treated as untrusted:
//! each number is range-checked before it is used, and every refusal is an [`ImportError`]
//! naming the file, the JSON pointer and what was wrong there.
//!
//! The readers never touch the filesystem. A map that refers to other files (external tile
//! sets, object templates, separately saved levels) gets them from a callback that receives the
//! path relative to the main document's directory and returns the bytes, or `None` to refuse.
//!
//! # Units
//!
//! Layout units are the editor's pixels times [`ImportOptions::units_per_pixel`]. The grid maps
//! layout to world with a scale of `(k, -k)`, `k = world_per_pixel / units_per_pixel`, so one
//! editor pixel spans `world_per_pixel` world units and rows go down the screen as +Y goes up.

#![deny(clippy::print_stdout, clippy::print_stderr)]
#![warn(missing_docs)]
// The editors are named in prose throughout (LDtk, Tiled); they are names, not code.
#![allow(clippy::doc_markdown)]

mod common;
mod compress;
mod error;
mod ldtk;
mod tiled;

#[cfg(test)]
mod tests;

pub use compress::CompressionFault;
pub use error::{ImportError, ImportErrorKind};

use renew_fixed::{Fixed, Vec2};
use renew_tilemap::{Grid, TileMap, TileSet};

/// How an import maps editor units onto the engine's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportOptions {
    /// World units one editor pixel spans (positive). Default one.
    pub world_per_pixel: Fixed,
    /// Layout units per editor pixel (at least one). Collision coordinates must be whole after
    /// this scaling, so a value above one accepts half-pixel or finer collision shapes. Default one.
    pub units_per_pixel: i32,
    /// Simulation ticks per second, for turning animation frame durations into ticks (at
    /// least one). Default 60.
    pub ticks_per_second: u32,
    /// What a document may make the reader allocate.
    pub limits: ImportLimits,
}

/// Bounds on what one import may build, so a small document cannot ask for a large
/// allocation or a long run.
///
/// Everything a document can make the reader build is charged to a budget before it is built,
/// at a documented cost (see the crate README): tile sets, tile entries, properties, layers,
/// placed cells and the chunks they start, objects and their points (a template's copy on every
/// use), collision points, animation frames, terrains, kept strings, and base64-decoded and
/// inflated tile data. The budget is `min(max_bytes, max(1 MiB, max_expansion x input))`, where
/// the input counts the main document and every file the callback returns. Parsing the JSON
/// itself is not charged: it is bounded by the input the caller hands over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportLimits {
    /// The most bytes one import may charge. Default 128 MiB.
    pub max_bytes: u64,
    /// The bytes one input byte may make the reader charge. Default 256.
    pub max_expansion: u64,
    /// The most layers a map may have, LDtk spill layers included. Default 4096.
    pub max_layers: u32,
    /// The most LDtk tiles one cell may stack (each past the first needs a layer of its own).
    /// Default 16.
    pub max_stacked_tiles: u32,
}

impl Default for ImportLimits {
    fn default() -> Self {
        Self {
            max_bytes: 128 << 20,
            max_expansion: 256,
            max_layers: 4096,
            max_stacked_tiles: 16,
        }
    }
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            world_per_pixel: Fixed::ONE,
            units_per_pixel: 1,
            ticks_per_second: 60,
            limits: ImportLimits::default(),
        }
    }
}

impl ImportOptions {
    /// Refuse options out of range.
    fn check(&self) -> Result<(), ImportError> {
        let bad = |name| {
            Err(ImportError::new(
                "",
                ImportErrorKind::InvalidOption { name },
            ))
        };
        if self.world_per_pixel <= Fixed::ZERO {
            return bad("world_per_pixel");
        }
        if !(1..=1 << 12).contains(&self.units_per_pixel) {
            return bad("units_per_pixel");
        }
        if self.ticks_per_second == 0 {
            return bad("ticks_per_second");
        }
        if self.limits.max_stacked_tiles == 0 {
            return bad("limits.max_stacked_tiles");
        }
        Ok(())
    }

    /// The grid scaled to these options: `(k, -k)` world units per layout unit.
    fn scale(&self, grid: Grid) -> Result<Grid, ImportError> {
        let k = self
            .world_per_pixel
            .checked_div(Fixed::from_int(self.units_per_pixel))
            .filter(|k| *k > Fixed::ZERO)
            .ok_or_else(|| {
                ImportError::new(
                    "",
                    ImportErrorKind::InvalidOption {
                        name: "world_per_pixel",
                    },
                )
            })?;
        grid.with_scale(Vec2::new(k, -k))
            .map_err(|e| ImportError::new("", ImportErrorKind::Grid(e)))
    }
}

/// Which level of an LDtk project to read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LdtkLevel<'a> {
    /// The level at this position in the project (worlds' levels counted in order).
    Index(usize),
    /// The level with this identifier.
    Identifier(&'a str),
    /// The level with this instance id.
    Iid(&'a str),
}

/// Read a Tiled JSON map (`.tmj`).
///
/// `files` supplies external tile sets (`.tsj`) and object templates (`.tj`), given their path
/// relative to the map's directory; the XML forms are refused as not JSON.
///
/// Tile sets keep their order (map tile set `i` is the map's `i`-th entry; an external set
/// shared by a template that the map does not list is added after them). Group layers are
/// flattened into their children in drawing order, named `group/child`, with offsets added,
/// opacity and parallax multiplied, tints multiplied and visibility combined.
///
/// # Errors
///
/// An [`ImportError`] naming the first problem.
pub fn read_tiled_map(
    json: &[u8],
    files: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    options: &ImportOptions,
) -> Result<TileMap, ImportError> {
    options.check()?;
    tiled::read_map(json, files, options)
}

/// Read a Tiled JSON tile set (`.tsj`) on its own. Image paths stay as written.
///
/// # Errors
///
/// An [`ImportError`] naming the first problem.
pub fn read_tiled_tileset(json: &[u8], options: &ImportOptions) -> Result<TileSet, ImportError> {
    options.check()?;
    tiled::read_tileset_document(json, options)
}

/// Read one level of an LDtk project (`.ldtk`) as a map.
///
/// `files` supplies the level file when the project saves levels separately, given its path
/// relative to the project's directory.
///
/// # Errors
///
/// An [`ImportError`] naming the first problem.
pub fn read_ldtk(
    json: &[u8],
    level: LdtkLevel<'_>,
    files: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    options: &ImportOptions,
) -> Result<TileMap, ImportError> {
    options.check()?;
    ldtk::read(json, level, files, options)
}
