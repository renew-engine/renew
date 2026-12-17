//! The scene renderer: meshes, materials, lights, shadows, sky and the frame they compose into.

#![deny(clippy::print_stdout, clippy::print_stderr)]
mod cluster;
mod compose;
mod debug;
mod error;
mod extension;
mod frame;
mod geometry;
mod handle;
mod material;
mod renderer;
mod sanitize;
mod shadow;
mod sky_light;
mod stats;
mod texture;
mod xmath;

pub use debug::{DebugDepth, DebugDraw};
pub use error::RenderError;
pub use extension::{
    FrameWrites, OverlayPass, Phase, PhaseItems, RenderExtension, SceneDepth, ViewContext,
};
pub use frame::{
    Ambient, Billboard, BillboardBlend, DebugView, DirectionalLight, Draw, Environment, Fog,
    FogMode, Frame, HeightFog, JointRange, Light, LocalShadows, PointLight, Sky, SpotLight,
    SunDisc, SunShadows, Tonemap, View, ViewClear, ViewTarget,
};
pub use geometry::MeshOptions;
pub use handle::{MaterialHandle, MeshHandle, RenderTargetHandle, SamplerHandle, TextureHandle};
pub use material::{
    AlphaMode, Material, Outline, OutlineColor, Shading, Sway, SwayWeight, ToonParams, UvTransform,
};
pub use renderer::{Renderer, RendererDesc};
pub use stats::FrameStats;
pub use texture::{
    Address, CubeTextureDesc, Filter, Mips, SamplerDesc, TextureDesc, TextureFormat,
};
