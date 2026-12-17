//! The operations a texture pipeline needs. Every function returns a new
//! image; none mutates its input except [`blit`], whose target is the
//! point.

mod convert;
mod environment;
mod mip;
mod resize;
mod transform;

pub use convert::{
    Channel, convert, linear_to_srgb, pack_channels, premultiply, srgb_to_linear, swizzle,
    to_linear, to_srgb, unpremultiply,
};
pub use environment::{
    cube_to_equirect, equirect_to_cube, sh9_basis, sh9_from_equirect, sh9_irradiance, sh9_radiance,
};
pub use mip::{
    MipKind, MipOptions, alpha_coverage, mip_chain, mip_level_count, normal_from_height,
};
pub use resize::{Edge, Filter, ResizeOptions, resize, resize_with};
pub use transform::{
    blit, crop, flip_horizontal, flip_vertical, orient, rotate90, rotate180, rotate270,
};
