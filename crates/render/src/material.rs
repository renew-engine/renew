//! Materials: how a surface responds to light, as plain data.

use crate::handle::{SamplerHandle, TextureHandle};
use crate::sanitize::{MAX_RADIANCE, Repairs};

/// Which lighting model shades a surface.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Shading {
    /// Metallic-roughness physically based shading.
    #[default]
    Pbr,
    /// Banded cel shading.
    Toon(ToonParams),
    /// Base colour and emissive only; lights, shadows and ambient are ignored.
    Unlit,
}

/// How a surface's alpha is used.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum AlphaMode {
    /// Alpha is ignored; the surface writes depth.
    #[default]
    Opaque,
    /// Fragments whose alpha is below `cutoff` are discarded; the rest are opaque.
    Mask {
        /// The alpha below which a fragment is dropped.
        cutoff: f32,
    },
    /// Alpha becomes coverage through an ordered dither: a fragment is
    /// kept or dropped by a screen-space pattern, so the surface fades
    /// without sorting, still writes depth, and casts a thinning shadow.
    /// Fade a whole draw with the alpha of its colour.
    Dithered,
    /// Straight alpha blended over what is behind; sorted back to front, no depth write.
    Blend,
    /// Colour scaled by alpha is added to what is behind.
    Additive,
    /// Colour is already multiplied by alpha; blended over what is behind.
    Premultiplied,
}

impl AlphaMode {
    /// Whether fragments may be discarded, which needs a fragment stage
    /// even in depth-only passes.
    #[must_use]
    pub const fn has_holes(self) -> bool {
        matches!(self, Self::Mask { .. } | Self::Dithered)
    }

    /// Whether the surface is drawn in the sorted transparent phase.
    #[must_use]
    pub const fn is_transparent(self) -> bool {
        matches!(self, Self::Blend | Self::Additive | Self::Premultiplied)
    }
}

/// An affine change applied to the first texture coordinate set:
/// scale, then rotate about the origin, then offset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UvTransform {
    /// Added after scaling and rotating.
    pub offset: [f32; 2],
    /// Multiplies each coordinate first.
    pub scale: [f32; 2],
    /// Counter-clockwise rotation, radians.
    pub rotation: f32,
}

impl Default for UvTransform {
    fn default() -> Self {
        Self {
            offset: [0.0, 0.0],
            scale: [1.0, 1.0],
            rotation: 0.0,
        }
    }
}

/// Parameters of the banded cel shading model.
///
/// Light arriving at a surface (`N·L`, wrapped by [`ToonParams::wrap`] and
/// multiplied by shadowing) is quantised into `bands` steps. Below the
/// first threshold the surface shows its shadow tone; each band above it
/// shows the matching entry of `band_levels`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToonParams {
    /// How many lit steps there are above the shadow tone, `1..=4`; zero
    /// shades smoothly between the shadow tone and full light.
    pub bands: u32,
    /// The light amount (`0..=1`) at which each band starts, ascending.
    pub thresholds: [f32; 4],
    /// Brightness of each band, `0..=1`; the last used one is usually one.
    pub band_levels: [f32; 4],
    /// Width of each band edge in light-amount units; zero is a hard edge.
    pub softness: f32,
    /// How far light wraps around the terminator: zero is plain Lambert,
    /// one is half-Lambert.
    pub wrap: f32,
    /// Colour multiplied into the base colour where no light arrives.
    pub shadow_tint: [f32; 3],
    /// Brightness of the unlit tone, `0..=1`.
    pub shadow_level: f32,
    /// Colour of the rim light.
    pub rim_color: [f32; 3],
    /// Strength of the rim light; zero turns it off.
    pub rim_strength: f32,
    /// How close to the silhouette (`1 - N·V`, `0..=1`) the rim starts.
    pub rim_threshold: f32,
    /// Width of the rim's edge; zero is a hard edge.
    pub rim_softness: f32,
    /// Whether the rim shows only on the lit side.
    pub rim_lit_only: bool,
    /// Colour of the stepped highlight.
    pub specular_color: [f32; 3],
    /// Size of the highlight, `0..=1` (portion of the hemisphere around
    /// the reflection direction).
    pub specular_size: f32,
    /// Width of the highlight's edge; zero is a hard edge.
    pub specular_softness: f32,
    /// Strength of the highlight; zero turns it off.
    pub specular_strength: f32,
    /// Whether the vertex colour's red channel shifts the light amount
    /// (`red - 0.5` is added), for painted shadow maps.
    pub vertex_color_shadow: bool,
    /// How much scene ambient light is added.
    pub ambient_strength: f32,
}

impl Default for ToonParams {
    fn default() -> Self {
        Self::bands(2)
    }
}

impl ToonParams {
    /// Evenly spaced bands: `count` lit steps (clamped to `0..=4`) with a
    /// soft edge, a neutral shadow tone and no rim or highlight.
    #[must_use]
    pub fn bands(count: u32) -> Self {
        let count = count.min(4);
        let mut thresholds = [1.0; 4];
        let mut band_levels = [1.0; 4];
        for band in 0..count {
            #[expect(clippy::cast_precision_loss, reason = "at most four bands")]
            let (index, total) = (band as f32, count as f32);
            thresholds[band as usize] = (index + 0.5) / (total + 0.5) * 0.9 + 0.02;
            band_levels[band as usize] = (index + 1.0) / total;
        }
        Self {
            bands: count,
            thresholds,
            band_levels,
            softness: 0.02,
            wrap: 0.0,
            shadow_tint: [0.55, 0.58, 0.75],
            shadow_level: 0.45,
            rim_color: [1.0, 1.0, 1.0],
            rim_strength: 0.0,
            rim_threshold: 0.65,
            rim_softness: 0.05,
            rim_lit_only: false,
            specular_color: [1.0, 1.0, 1.0],
            specular_size: 0.08,
            specular_softness: 0.01,
            specular_strength: 0.0,
            vertex_color_shadow: false,
            ambient_strength: 1.0,
        }
    }
}

/// What decides how far each vertex of a swaying surface moves.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum SwayWeight {
    /// Every vertex moves the full amplitude.
    #[default]
    Uniform,
    /// The vertex colour's alpha scales the movement: paint the trunk
    /// black and the leaf tips white.
    VertexAlpha,
    /// Movement grows with model-space height, from nothing at `base` to
    /// the full amplitude at `top` (quadratically, like a bending stem).
    Height {
        /// Model-space Y at and below which nothing moves.
        base: f32,
        /// Model-space Y at and above which movement is full.
        top: f32,
    },
}

/// Wind on a surface: a horizontal sway of its vertices, driven by
/// [`Frame::time`](crate::Frame::time).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sway {
    /// How far the most affected vertices move, metres.
    pub amplitude: f32,
    /// Gusts per second.
    pub frequency: f32,
    /// The horizontal direction of the wind, as world `x` and `z`.
    pub direction: [f32; 2],
    /// How quickly the phase changes across the world along the wind,
    /// radians per metre, so neighbours do not sway in step.
    pub spatial_frequency: f32,
    /// What decides how far each vertex moves.
    pub weight: SwayWeight,
}

impl Default for Sway {
    fn default() -> Self {
        Self {
            amplitude: 0.08,
            frequency: 0.6,
            direction: [1.0, 0.0],
            spatial_frequency: 0.8,
            weight: SwayWeight::Uniform,
        }
    }
}

/// Where an outline takes its colour from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum OutlineColor {
    /// One colour for the whole hull.
    Fixed([f32; 3]),
    /// The surface's own base colour (texture and tints included),
    /// multiplied by `factor` and with its saturation scaled.
    Darken {
        /// Brightness multiplier, usually well below one.
        factor: f32,
        /// Saturation multiplier; one leaves it unchanged.
        saturation: f32,
    },
}

/// An inverted-hull outline drawn around a material's meshes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outline {
    /// Thickness of the hull, metres.
    pub width: f32,
    /// The thickness never covers fewer pixels than this, however far away.
    pub min_pixels: f32,
    /// The thickness never covers more pixels than this, however close.
    pub max_pixels: f32,
    /// Where the colour comes from.
    pub color: OutlineColor,
    /// Extrude along the mesh's smoothed normal stream (see
    /// [`MeshOptions::smooth_outline_normals`](crate::MeshOptions)).
    pub use_smooth_normals: bool,
    /// Scale the thickness by the vertex colour's alpha, so an artist
    /// can thin or remove the line locally.
    pub vertex_color_width: bool,
}

impl Default for Outline {
    fn default() -> Self {
        Self {
            width: 0.015,
            min_pixels: 1.0,
            max_pixels: 6.0,
            color: OutlineColor::Fixed([0.02, 0.02, 0.03]),
            use_smooth_normals: true,
            vertex_color_width: false,
        }
    }
}

/// How a surface looks. Plain data: build one, hand it to
/// [`Renderer::create_material`](crate::Renderer::create_material).
#[derive(Clone, Copy, Debug, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "each flag is an independent property of the surface"
)]
pub struct Material {
    /// The lighting model.
    pub shading: Shading,
    /// Linear colour and straight alpha; multiplies the base colour
    /// texture, the vertex colour and the draw's colour.
    pub base_color: [f32; 4],
    /// sRGB colour texture multiplied into the base colour.
    pub base_color_texture: Option<TextureHandle>,
    /// `0` dielectric to `1` metal.
    pub metallic: f32,
    /// `0` mirror to `1` fully rough.
    pub roughness: f32,
    /// Linear texture: green scales roughness, blue scales metallic.
    pub metallic_roughness_texture: Option<TextureHandle>,
    /// Tangent-space normal map (linear, `+Y` up).
    pub normal_texture: Option<TextureHandle>,
    /// Scales the normal map's X and Y.
    pub normal_scale: f32,
    /// Linear texture whose red channel dims ambient light.
    pub occlusion_texture: Option<TextureHandle>,
    /// How strongly the occlusion texture applies, `0..=1`.
    pub occlusion_strength: f32,
    /// Linear emitted colour, before `emissive_strength`.
    pub emissive: [f32; 3],
    /// Multiplier on the emitted colour; above one makes it bloom.
    pub emissive_strength: f32,
    /// sRGB texture multiplied into the emitted colour.
    pub emissive_texture: Option<TextureHandle>,
    /// How alpha is used.
    pub alpha: AlphaMode,
    /// Draw both faces, lighting the back face with a flipped normal.
    pub double_sided: bool,
    /// Change applied to the first texture coordinate set.
    pub uv_transform: UvTransform,
    /// How the textures are read; `None` is the renderer's default sampler.
    pub sampler: Option<SamplerHandle>,
    /// Shade each triangle with its own face normal.
    pub flat_shading: bool,
    /// Multiply the base colour by the mesh's vertex colours.
    pub vertex_colors: bool,
    /// Whether shadows darken the surface.
    pub receive_shadows: bool,
    /// Whether the surface casts shadows.
    pub cast_shadows: bool,
    /// Whether scene fog applies.
    pub fog: bool,
    /// An outline hull around the meshes drawn with this material.
    pub outline: Option<Outline>,
    /// Pulls the surface towards the camera in depth, for decals and
    /// coplanar geometry; in depth-buffer units scaled by slope.
    pub depth_bias: f32,
    /// Wind: vertices swaying in the vertex stage, shadows and outlines included.
    pub sway: Option<Sway>,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            shading: Shading::Pbr,
            base_color: [1.0, 1.0, 1.0, 1.0],
            base_color_texture: None,
            metallic: 0.0,
            roughness: 0.5,
            metallic_roughness_texture: None,
            normal_texture: None,
            normal_scale: 1.0,
            occlusion_texture: None,
            occlusion_strength: 1.0,
            emissive: [0.0, 0.0, 0.0],
            emissive_strength: 1.0,
            emissive_texture: None,
            alpha: AlphaMode::Opaque,
            double_sided: false,
            uv_transform: UvTransform::default(),
            sampler: None,
            flat_shading: false,
            vertex_colors: true,
            receive_shadows: true,
            cast_shadows: true,
            fog: true,
            outline: None,
            depth_bias: 0.0,
            sway: None,
        }
    }
}

impl Material {
    /// A physically based material with no textures.
    #[must_use]
    pub fn pbr(base_color: [f32; 4], metallic: f32, roughness: f32) -> Self {
        Self {
            base_color,
            metallic,
            roughness,
            ..Self::default()
        }
    }

    /// An unlit material of one colour.
    #[must_use]
    pub fn unlit(color: [f32; 4]) -> Self {
        Self {
            shading: Shading::Unlit,
            base_color: color,
            ..Self::default()
        }
    }

    /// A cel-shaded material with no textures.
    #[must_use]
    pub fn toon(base_color: [f32; 4], toon: ToonParams) -> Self {
        Self {
            shading: Shading::Toon(toon),
            base_color,
            ..Self::default()
        }
    }
}

/// Bytes of one packed material record (sixteen `vec4` rows).
pub(crate) const MATERIAL_RECORD_BYTES: usize = 256;

/// Flag bits of a packed material, mirrored in `common.glsl`.
pub(crate) mod flag {
    pub(crate) const ALPHA_MASK: u32 = 1;
    pub(crate) const ALPHA_BLEND: u32 = 1 << 1;
    pub(crate) const DOUBLE_SIDED: u32 = 1 << 2;
    pub(crate) const FLAT: u32 = 1 << 3;
    pub(crate) const VERTEX_COLORS: u32 = 1 << 4;
    pub(crate) const RECEIVE_SHADOWS: u32 = 1 << 5;
    pub(crate) const FOG: u32 = 1 << 6;
    pub(crate) const NORMAL_MAP: u32 = 1 << 7;
    pub(crate) const VERTEX_COLOR_SHADOW: u32 = 1 << 8;
    pub(crate) const ADDITIVE: u32 = 1 << 9;
    pub(crate) const PREMULTIPLIED: u32 = 1 << 10;
    pub(crate) const RIM_LIT_ONLY: u32 = 1 << 11;
    pub(crate) const OUTLINE_DARKEN: u32 = 1 << 12;
    pub(crate) const OUTLINE_SMOOTH: u32 = 1 << 13;
    pub(crate) const OUTLINE_VERTEX_WIDTH: u32 = 1 << 14;
    pub(crate) const DITHER: u32 = 1 << 15;
    pub(crate) const SWAY: u32 = 1 << 16;
    pub(crate) const SWAY_VERTEX_ALPHA: u32 = 1 << 17;
    pub(crate) const SWAY_HEIGHT: u32 = 1 << 18;
}

impl Material {
    /// Writes the record the shaders read (see `struct Material` in
    /// `common.glsl`) into `out`, which holds [`MATERIAL_RECORD_BYTES`].
    ///
    /// Every number is made safe on the way: a value that is not finite
    /// or lies outside its range is replaced by the nearest bound (or its
    /// default when it is not a number). Returns how many were replaced.
    #[expect(clippy::too_many_lines, reason = "one record, row by row")]
    pub(crate) fn pack(&self, out: &mut [u8]) -> u32 {
        let mut fix = Repairs::default();
        let mut rows = [[0.0_f32; 4]; 16];
        let mut bits = 0_u32;
        let mut cutoff = 0.0;
        match self.alpha {
            AlphaMode::Opaque => {}
            AlphaMode::Mask { cutoff: at } => {
                bits |= flag::ALPHA_MASK;
                cutoff = fix.range(at, 0.0, 1.0, 0.5);
            }
            AlphaMode::Dithered => bits |= flag::DITHER,
            AlphaMode::Blend => bits |= flag::ALPHA_BLEND,
            AlphaMode::Additive => bits |= flag::ALPHA_BLEND | flag::ADDITIVE,
            AlphaMode::Premultiplied => bits |= flag::ALPHA_BLEND | flag::PREMULTIPLIED,
        }
        let mut set = |on: bool, bit: u32| {
            if on {
                bits |= bit;
            }
        };
        set(self.double_sided, flag::DOUBLE_SIDED);
        set(self.flat_shading, flag::FLAT);
        set(self.vertex_colors, flag::VERTEX_COLORS);
        set(self.receive_shadows, flag::RECEIVE_SHADOWS);
        set(self.fog, flag::FOG);
        set(self.normal_texture.is_some(), flag::NORMAL_MAP);

        rows[0] = fix.color_alpha(self.base_color);
        let glow = fix.range(self.emissive_strength, 0.0, MAX_RADIANCE, 1.0);
        let emissive = fix.color(self.emissive);
        rows[1] = [
            (emissive[0] * glow).min(MAX_RADIANCE),
            (emissive[1] * glow).min(MAX_RADIANCE),
            (emissive[2] * glow).min(MAX_RADIANCE),
            cutoff,
        ];
        rows[2] = [
            fix.range(self.metallic, 0.0, 1.0, 0.0),
            fix.range(self.roughness, 0.0, 1.0, 0.5),
            fix.range(self.normal_scale, -16.0, 16.0, 1.0),
            fix.range(self.occlusion_strength, 0.0, 1.0, 1.0),
        ];
        let (sin, cos) = fix
            .range(self.uv_transform.rotation, -1.0e4, 1.0e4, 0.0)
            .sin_cos();
        let sx = fix.range(self.uv_transform.scale[0], -1.0e4, 1.0e4, 1.0);
        let sy = fix.range(self.uv_transform.scale[1], -1.0e4, 1.0e4, 1.0);
        rows[3] = [cos * sx, -sin * sy, sin * sx, cos * sy];
        rows[4] = [
            fix.range(self.uv_transform.offset[0], -1.0e6, 1.0e6, 0.0),
            fix.range(self.uv_transform.offset[1], -1.0e6, 1.0e6, 0.0),
            1.0,
            0.0,
        ];
        let mut shading = 0_u32;
        let mut band_count = 0_u32;
        match self.shading {
            Shading::Pbr => {}
            Shading::Unlit => shading = 2,
            Shading::Toon(toon) => {
                shading = 1;
                band_count = toon.bands.min(4);
                if toon.vertex_color_shadow {
                    bits |= flag::VERTEX_COLOR_SHADOW;
                }
                if toon.rim_lit_only {
                    bits |= flag::RIM_LIT_ONLY;
                }
                rows[4][2] = fix.range(toon.ambient_strength, 0.0, 64.0, 1.0);
                rows[4][3] = fix.range(toon.wrap, 0.0, 1.0, 0.0);
                rows[6] = toon.thresholds.map(|at| fix.range(at, 0.0, 1.0, 1.0));
                rows[7] = toon
                    .band_levels
                    .map(|level| fix.range(level, 0.0, 16.0, 1.0));
                let tint = fix.color(toon.shadow_tint);
                rows[8] = [
                    tint[0],
                    tint[1],
                    tint[2],
                    fix.range(toon.shadow_level, 0.0, 16.0, 0.45),
                ];
                rows[9] = [
                    fix.range(toon.softness, 1.0e-4, 1.0, 0.02),
                    fix.range(toon.rim_threshold, 0.0, 1.0, 0.65),
                    fix.range(toon.rim_softness, 1.0e-4, 1.0, 0.05),
                    fix.range(toon.rim_strength, 0.0, MAX_RADIANCE, 0.0),
                ];
                let rim = fix.color(toon.rim_color);
                rows[10] = [rim[0], rim[1], rim[2], 0.0];
                let shine = fix.range(toon.specular_strength, 0.0, MAX_RADIANCE, 0.0);
                let highlight = fix.color(toon.specular_color);
                rows[11] = [
                    (highlight[0] * shine).min(MAX_RADIANCE),
                    (highlight[1] * shine).min(MAX_RADIANCE),
                    (highlight[2] * shine).min(MAX_RADIANCE),
                    fix.range(toon.specular_size, 0.0, 1.0, 0.08),
                ];
                rows[12] = [
                    fix.range(toon.specular_softness, 1.0e-4, 1.0, 0.01),
                    0.0,
                    0.0,
                    0.0,
                ];
            }
        }
        if let Some(outline) = self.outline {
            let width = fix.range(outline.width, 0.0, 1.0e3, 0.0);
            match outline.color {
                OutlineColor::Fixed(rgb) => {
                    let rgb = fix.color(rgb);
                    rows[13] = [rgb[0], rgb[1], rgb[2], width];
                }
                OutlineColor::Darken { factor, saturation } => {
                    bits |= flag::OUTLINE_DARKEN;
                    rows[13] = [
                        fix.range(factor, 0.0, 16.0, 0.3),
                        fix.range(saturation, 0.0, 16.0, 1.0),
                        0.0,
                        width,
                    ];
                }
            }
            if outline.use_smooth_normals {
                bits |= flag::OUTLINE_SMOOTH;
            }
            if outline.vertex_color_width {
                bits |= flag::OUTLINE_VERTEX_WIDTH;
            }
            let least = fix.range(outline.min_pixels, 0.0, 1.0e4, 1.0);
            rows[14] = [
                least,
                fix.range(outline.max_pixels, least, 1.0e4, least),
                0.0,
                0.0,
            ];
        }
        if let Some(sway) = self.sway {
            bits |= flag::SWAY;
            let x = fix.range(sway.direction[0], -1.0e6, 1.0e6, 1.0);
            let z = fix.range(sway.direction[1], -1.0e6, 1.0e6, 0.0);
            let length = (x * x + z * z).sqrt();
            let (x, z) = if length > 1.0e-6 {
                (x / length, z / length)
            } else {
                (1.0, 0.0)
            };
            let amplitude = fix.range(sway.amplitude, 0.0, 1.0e3, 0.0);
            // The wind's unit direction scaled by the amplitude, the
            // gust rate, and the phase change per metre.
            rows[15] = [
                x * amplitude,
                z * amplitude,
                fix.range(sway.frequency, 0.0, 1.0e3, 0.0),
                fix.range(sway.spatial_frequency, -1.0e3, 1.0e3, 0.0),
            ];
            match sway.weight {
                SwayWeight::Uniform => {}
                SwayWeight::VertexAlpha => bits |= flag::SWAY_VERTEX_ALPHA,
                SwayWeight::Height { base, top } => {
                    bits |= flag::SWAY_HEIGHT;
                    let base = fix.range(base, -1.0e6, 1.0e6, 0.0);
                    let top = fix.range(top, base, 2.0e6, base + 1.0);
                    // A span that survives rounding however large the base is.
                    let span = (top - base).max(1.0e-4 + base.abs() * 1.0e-5);
                    rows[14][2] = base;
                    rows[14][3] = 1.0 / span;
                }
            }
        }
        for (index, row) in rows.iter().enumerate() {
            let at = index * 16;
            if index == 5 {
                let words = [shading, bits, band_count, 0];
                for (slot, word) in words.iter().enumerate() {
                    out[at + slot * 4..at + slot * 4 + 4].copy_from_slice(&word.to_le_bytes());
                }
            } else {
                for (slot, value) in row.iter().enumerate() {
                    out[at + slot * 4..at + slot * 4 + 4].copy_from_slice(&value.to_le_bytes());
                }
            }
        }
        fix.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(bytes: &[u8], row: usize, slot: usize) -> u32 {
        let at = row * 16 + slot * 4;
        u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
    }

    #[test]
    fn packing_carries_the_model_the_flags_and_the_uv_rotation() {
        let mut bytes = [0_u8; MATERIAL_RECORD_BYTES];
        let mut material = Material::toon([1.0, 0.5, 0.25, 1.0], ToonParams::bands(3));
        material.alpha = AlphaMode::Mask { cutoff: 0.4 };
        material.double_sided = true;
        material.uv_transform.rotation = core::f32::consts::FRAC_PI_2;
        material.pack(&mut bytes);
        assert_eq!(word(&bytes, 5, 0), 1);
        assert_eq!(word(&bytes, 5, 2), 3);
        let bits = word(&bytes, 5, 1);
        assert_ne!(bits & flag::ALPHA_MASK, 0);
        assert_ne!(bits & flag::DOUBLE_SIDED, 0);
        assert_eq!(bits & flag::ALPHA_BLEND, 0);
        assert!((f32::from_bits(word(&bytes, 1, 3)) - 0.4).abs() < 1.0e-6);
        // A quarter turn maps +u to +v.
        assert!(f32::from_bits(word(&bytes, 3, 0)).abs() < 1.0e-6);
        assert!((f32::from_bits(word(&bytes, 3, 2)) - 1.0).abs() < 1.0e-6);
    }

    #[test]
    fn dithering_sway_and_outline_options_reach_the_flags() {
        let flags = |material: &Material| {
            let mut bytes = [0_u8; MATERIAL_RECORD_BYTES];
            assert_eq!(material.pack(&mut bytes), 0);
            (word(&bytes, 5, 1), bytes)
        };
        let (dithered, _) = flags(&Material {
            alpha: AlphaMode::Dithered,
            ..Material::default()
        });
        assert_ne!(dithered & flag::DITHER, 0);
        assert_eq!(dithered & (flag::ALPHA_BLEND | flag::ALPHA_MASK), 0);
        // The default wind: everything moves alike, along +X.
        let (uniform, bytes) = flags(&Material {
            sway: Some(Sway::default()),
            ..Material::default()
        });
        assert_ne!(uniform & flag::SWAY, 0);
        assert_eq!(uniform & (flag::SWAY_VERTEX_ALPHA | flag::SWAY_HEIGHT), 0);
        let row = |slot| f32::from_bits(word(&bytes, 15, slot));
        assert!((row(0) - 0.08).abs() < 1.0e-6 && row(1).abs() < 1.0e-6);
        assert!((row(2) - 0.6).abs() < 1.0e-6 && (row(3) - 0.8).abs() < 1.0e-6);
        let (by_alpha, _) = flags(&Material {
            sway: Some(Sway {
                weight: SwayWeight::VertexAlpha,
                ..Sway::default()
            }),
            ..Material::default()
        });
        assert_ne!(by_alpha & flag::SWAY_VERTEX_ALPHA, 0);
        assert_eq!(by_alpha & flag::SWAY_HEIGHT, 0);
        // An outline on the face normals, its width scaled by vertex colour.
        let (outline, _) = flags(&Material {
            outline: Some(Outline {
                use_smooth_normals: false,
                vertex_color_width: true,
                ..Outline::default()
            }),
            ..Material::default()
        });
        assert_ne!(outline & flag::OUTLINE_VERTEX_WIDTH, 0);
        assert_eq!(outline & flag::OUTLINE_SMOOTH, 0);
        let (smooth, _) = flags(&Material {
            outline: Some(Outline::default()),
            ..Material::default()
        });
        assert_ne!(smooth & flag::OUTLINE_SMOOTH, 0);
        assert_eq!(smooth & flag::OUTLINE_VERTEX_WIDTH, 0);
    }

    #[test]
    fn even_bands_ascend() {
        let toon = ToonParams::bands(4);
        assert!(toon.thresholds.windows(2).all(|pair| pair[0] < pair[1]));
        assert!((toon.band_levels[3] - 1.0).abs() < 1.0e-6);
    }
    #[test]
    fn hostile_material_numbers_pack_to_finite_values() {
        let hostile = [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            -1.0,
            1.0e30,
            f32::MAX,
        ];
        for (round, &bad) in hostile.iter().enumerate() {
            let material = Material {
                shading: Shading::Toon(ToonParams {
                    bands: u32::MAX,
                    thresholds: [bad; 4],
                    band_levels: [bad; 4],
                    softness: bad,
                    wrap: bad,
                    shadow_tint: [bad; 3],
                    shadow_level: bad,
                    rim_color: [bad; 3],
                    rim_strength: bad,
                    rim_threshold: bad,
                    rim_softness: bad,
                    rim_lit_only: true,
                    specular_color: [bad; 3],
                    specular_size: bad,
                    specular_softness: bad,
                    specular_strength: bad,
                    vertex_color_shadow: true,
                    ambient_strength: bad,
                }),
                base_color: [bad; 4],
                metallic: bad,
                roughness: bad,
                normal_scale: bad,
                occlusion_strength: bad,
                emissive: [bad; 3],
                emissive_strength: bad,
                alpha: AlphaMode::Mask { cutoff: bad },
                uv_transform: UvTransform {
                    offset: [bad; 2],
                    scale: [bad; 2],
                    rotation: bad,
                },
                outline: Some(Outline {
                    width: bad,
                    min_pixels: bad,
                    max_pixels: -bad,
                    color: OutlineColor::Darken {
                        factor: bad,
                        saturation: bad,
                    },
                    ..Outline::default()
                }),
                depth_bias: bad,
                sway: Some(Sway {
                    amplitude: bad,
                    frequency: bad,
                    direction: [bad, -bad],
                    spatial_frequency: bad,
                    weight: SwayWeight::Height {
                        base: bad,
                        top: -bad,
                    },
                }),
                ..Material::default()
            };
            let mut bytes = [0_u8; MATERIAL_RECORD_BYTES];
            let repaired = material.pack(&mut bytes);
            assert!(repaired > 10, "round {round}: {repaired} values replaced");
            for row in 0..16 {
                if row == 5 {
                    continue;
                }
                for slot in 0..4 {
                    let value = f32::from_bits(word(&bytes, row, slot));
                    assert!(
                        value.is_finite(),
                        "round {round}: row {row} slot {slot} is {value}"
                    );
                }
            }
            assert_eq!(word(&bytes, 5, 2), 4, "the band count is capped");
        }
        let mut bytes = [0_u8; MATERIAL_RECORD_BYTES];
        assert_eq!(
            Material::default().pack(&mut bytes),
            0,
            "a default material needs no repair"
        );
    }
}
