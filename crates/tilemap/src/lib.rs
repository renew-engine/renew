//! Tile maps: layers, chunks, tile sets, auto-tiling, queries and collision geometry in integer
//! and fixed-point space.
//!
//! A [`TileMap`] holds a [`Grid`] (orthogonal, isometric, staggered or hexagonal), the
//! [`TileSet`]s its cells refer to, and [`Layer`]s: chunked tile layers, object layers and image
//! layers. Every edit returns a [`ChangeList`] that undoes it. Terrain painting picks fitting
//! tiles ([`terrain`]); rays, lines of sight and neighbour queries walk the grid exactly;
//! collision geometry comes out as merged rectangles, closed outlines and one-sided chains,
//! rebuilt chunk by chunk; a cost grid feeds path search.
//!
//! Simulation crate: integers and fixed point only, no floats, no hashing, defined iteration
//! order, and a `digest()` on every stateful type.

#![deny(clippy::print_stdout, clippy::print_stderr)]
#![deny(clippy::float_arithmetic)]
#![warn(missing_docs)]
// Cell indices, chunk offsets and half-unit coordinates move between i32, i64, u32 and usize
// constantly; every such cast is range-checked by construction or clamped explicitly.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap
)]
// Geometry reads best in the names of the maths it implements: x, y, w, h, a, b, p, q.
#![allow(clippy::many_single_char_names)]

mod collision;
mod coord;
mod edit;
mod grid;
mod layer;
mod line;
mod map;
mod nav;
mod property;
mod query;
pub mod terrain;
mod tile;
mod tileset;

pub use collision::{
    Chain, CollisionCache, CollisionOptions, Geometry, Loop, SolidPolygon, SolidRect,
    build_geometry, merge_rectangles,
};
pub use coord::{CHUNK_SIZE, ChunkCoord, Direction, TileCoord, TileRect};
pub use edit::{Apply, Change, ChangeList, History, MAX_FLOOD_AREA, Stamp, StampCell};
pub use grid::{
    CellPolygon, Grid, GridError, GridShape, HexLayout, HexOrientation, Neighbours, StaggerAxis,
    StaggerIndex,
};
pub use layer::{
    ChunkView, ImageLayer, Layer, LayerId, LayerInfo, MapObject, ObjectLayer, ObjectShape,
    TileLayer,
};
pub use line::line_cells;
pub use map::{MapError, TileMap};
pub use nav::{CostGrid, cost_grid};
pub use property::{Properties, PropertyValue};
pub use query::{
    MAX_RAY_CELLS, Ray, RayHit, RayScratch, cast_ray, cast_ray_collision, cast_ray_collision_with,
    line_of_sight, ray_cells,
};
pub use terrain::{Terrain, TerrainError, TerrainMode, TerrainSet, TileTerrain, TransformRules};
pub use tile::{Tile, TileTransform};
pub use tileset::{
    Animation, Atlas, CollisionShape, Frame, MAX_POLYGON_POINTS, MAX_TILE_SIZE, NavCost, Polygon,
    PolygonError, Side, TileCollision, TileData, TileSet, TileSetError, cell_phase,
};
