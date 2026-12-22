//! 2D rendering over the rendering crate, in two paths that share the
//! sprite vocabulary ([`Sprite`], [`Region`], [`SubRegion`]):
//!
//! - **The painter's path**, [`SpriteRenderer`]: batched 2D sprites, one
//!   atlas, one pipeline, one instanced draw per frame, in exactly the
//!   order pushed. Its contract follows.
//! - **The world path**: [`Renderer2d`] (textures, texture arrays, blend
//!   modes, pipelines), [`SpriteScene`] (sorted, batched, culled world
//!   sprites through a [`Camera2d`]), [`TileLayer`] (chunked tile maps),
//!   [`Lighting2d`] (normal-mapped lights with occluder shadows) and
//!   [`ScreenPass`] (pixel-perfect upscaling and screen effects), on the
//!   rendering crate's general frame path. World space is y-down like the
//!   canvas; every object prepares once a frame and hands out draw lists
//!   and buffer writes for a frame the caller composes. The README's
//!   "The world path" section states its contract.
//!
//! # Contract of the painter's path
//!
//! - **Fill order is draw order.** Sprites composite in exactly the
//!   order pushed — painter's algorithm, no sort keys, no batches. A
//!   caller that wants order sorts before pushing.
//! - **Everything composites premultiplied.** Atlas bytes are authored,
//!   straight alpha: the hardware decodes them on sample and the
//!   fragment stage multiplies each texel's colour by its alpha. Tints
//!   are premultiplied by the caller. The pipeline composites
//!   `src + dst * (1 - src.a)` by default; a renderer built with
//!   [`SpriteRenderer::with_blend`] composites that same premultiplied
//!   source by the mode it names — additive adds it and covers
//!   nothing. Bytes that break either convention composite wrong,
//!   visibly, not unsafely.
//! - **All allocations happen at creation.** `begin`/`push`/`item`
//!   allocate nothing; the crate's gate measures it.
//! - **Target-agnostic.** [`SpriteRenderer::item`] returns the
//!   rendering crate's own draw item and its `color_attachment` the matching
//!   color attachment; the caller composes the frame on its own stack
//!   and hands it to whichever target it holds. This crate never
//!   renders, never presents, and never touches a window.
//! - **Zero rotation and unit scale are exact**, and quarter turns,
//!   the negative-scale mirror and flips permute an integer-cornered
//!   sprite's corners and lanes bit for bit; the sine and cosine of a
//!   turn are this crate's own, so a turned sprite packs the same
//!   corners on every platform. A region that is ever turned owes a
//!   one-texel transparent gutter ([`Region`]); under linear filtering
//!   ([`AtlasDesc`]) every region does.
//!
//! The pure half ([`Canvas`], [`Region`], [`SubRegion`], [`Sprite`],
//! [`Instance`], the corner transform, the turn's sine and cosine, the
//! ortho and UV maps) lives apart from the device half
//! ([`SpriteRenderer`]) so the math is testable without a GPU and the
//! rendering-crate seam stays one module wide.

// Diagnostics go through sinks; the standard output macros are banned in
// this crate by construction, not convention.
#![deny(clippy::print_stdout, clippy::print_stderr)]

mod camera;
mod fill;
mod gpu;
mod light;
mod scene;
mod screen;
mod sort;
mod tiles;
mod world;

pub use camera::Camera2d;
pub use fill::{Canvas, Instance, Region, Sprite, SubRegion, cut_to};
pub use gpu::{AtlasDesc, Render2dError, SpriteRenderer};
pub use light::{
    LIGHT_FORMAT, Light2d, LightKind, LightStats, Lighting2d, LightingDesc, OccluderCasting,
};
pub use scene::{LayerSort, MAX_VIEWS, SceneStats, SpriteDraw, SpriteScene, ViewId};
pub use screen::{ScreenPass, ScreenSource, UpscaleFilter};
pub use tiles::{
    DEFAULT_REBUILD_BUDGET, GridShape, StaggerAxis, StaggerIndex, TileAtlas, TileCell, TileLayer,
    TileLayerDesc, TileStats, tile_corner_uv,
};
pub use world::{BlendMode, Renderer2d, TextureId, TextureSource};

// Presentation helpers: camera follow and shake, screen fitting,
// parallax, flipbook playback, nine-slice layout. Pure arithmetic.
mod fit;
mod flipbook;
mod follow;
mod nine;
mod parallax;
// (re-exports of the helpers above)
pub use fit::{FitMode, ScreenFit, fit_screen, subpixel_camera};
pub use flipbook::{Advance, FlipFrame, Flipbook, FlipbookPlayer, Playback};
pub use follow::{CameraFollow, CameraShake};
pub use nine::{MAX_TILE_COPIES, NineSlice, SliceFill};
pub use parallax::ParallaxLayer;
