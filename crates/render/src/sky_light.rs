//! Ambient light taken from a sky image: the picture's low-frequency
//! content projected onto nine spherical-harmonic coefficients, so what
//! lights the scene matches what is seen behind it.

use renew_math::{SphericalHarmonics9, Vec3, f16_to_f32, srgb_to_linear};

use crate::frame::Ambient;
use crate::texture::{CubeTextureDesc, TextureDesc, TextureFormat};

/// The most texels sampled from one image; larger images are stepped over.
const SAMPLE_BUDGET: usize = 1 << 18;

/// The linear colour of texel `index`, with channels that are not finite
/// (possible in float images) read as zero and the rest kept within what a
/// half-float target can hold.
fn texel(format: TextureFormat, bytes: &[u8], index: usize) -> Vec3 {
    let raw = raw_texel(format, bytes, index);
    let safe = |value: f32| {
        if value.is_finite() {
            value.clamp(0.0, 6.0e4)
        } else {
            0.0
        }
    };
    Vec3::new(safe(raw.x), safe(raw.y), safe(raw.z))
}

/// The linear colour of texel `index` of a level laid out in `format`.
fn raw_texel(format: TextureFormat, bytes: &[u8], index: usize) -> Vec3 {
    let at = index * format.bytes_per_texel();
    match format {
        TextureFormat::Rgba8Srgb => Vec3::new(
            srgb_to_linear(f32::from(bytes[at]) / 255.0),
            srgb_to_linear(f32::from(bytes[at + 1]) / 255.0),
            srgb_to_linear(f32::from(bytes[at + 2]) / 255.0),
        ),
        TextureFormat::Rgba8Unorm => Vec3::new(
            f32::from(bytes[at]) / 255.0,
            f32::from(bytes[at + 1]) / 255.0,
            f32::from(bytes[at + 2]) / 255.0,
        ),
        TextureFormat::Rgba16Float => {
            let half = |offset: usize| {
                f16_to_f32(u16::from_le_bytes([
                    bytes[at + offset],
                    bytes[at + offset + 1],
                ]))
            };
            Vec3::new(half(0), half(2), half(4))
        }
        TextureFormat::Rgba32Float => {
            let single = |offset: usize| {
                f32::from_le_bytes([
                    bytes[at + offset],
                    bytes[at + offset + 1],
                    bytes[at + offset + 2],
                    bytes[at + offset + 3],
                ])
            };
            Vec3::new(single(0), single(4), single(8))
        }
    }
}

/// A strength that is finite and not negative (one otherwise) and a turn
/// that is finite (none otherwise).
fn safe_parameters(intensity: f32, rotation_y: f32) -> (f32, f32) {
    (
        if intensity.is_finite() {
            intensity.clamp(0.0, 6.0e4)
        } else {
            1.0
        },
        if rotation_y.is_finite() {
            rotation_y
        } else {
            0.0
        },
    )
}

/// How many texels to step over so that at most the budget is sampled.
fn step_for(texels: usize) -> usize {
    let mut step = 1;
    while texels / (step * step) > SAMPLE_BUDGET {
        step += 1;
    }
    step
}

/// Turns a direction in the image's own frame into the world direction a
/// sky rotated by `rotation_y` shows it in.
fn unrotate(direction: Vec3, rotation_y: f32) -> Vec3 {
    let (sin, cos) = rotation_y.sin_cos();
    Vec3::new(
        cos * direction.x - sin * direction.z,
        direction.y,
        sin * direction.x + cos * direction.z,
    )
}

impl Ambient {
    /// Ambient light from nine spherical-harmonic radiance coefficients.
    #[must_use]
    pub fn from_harmonics(harmonics: &SphericalHarmonics9) -> Self {
        Self::SphericalHarmonics(harmonics.to_array())
    }

    /// The ambient light a latitude-longitude panorama casts: its full-size
    /// level projected onto spherical harmonics, scaled by `intensity` and
    /// turned by `rotation_y` as [`Sky::Equirect`](crate::Sky::Equirect)
    /// would show it. `None` when the bytes do not hold the level or the
    /// size cannot be addressed. Texels that are not finite count as
    /// black; an `intensity` that is not finite counts as one and a
    /// `rotation_y` that is not finite as none.
    #[must_use]
    pub fn from_panorama(desc: &TextureDesc<'_>, intensity: f32, rotation_y: f32) -> Option<Self> {
        let (intensity, rotation_y) = safe_parameters(intensity, rotation_y);
        let (width, height) = (desc.width as usize, desc.height as usize);
        // Checked: a size whose byte count overflows names no image.
        let needed = width
            .checked_mul(height)
            .and_then(|texels| texels.checked_mul(desc.format.bytes_per_texel()))?;
        if width == 0 || height == 0 || desc.pixels.len() < needed {
            return None;
        }
        let step = step_for(width * height);
        let mut harmonics = SphericalHarmonics9::ZERO;
        #[expect(clippy::cast_precision_loss, reason = "image sizes are far below 2^24")]
        let (columns, rows) = (width as f32, height as f32);
        #[expect(clippy::cast_precision_loss, reason = "a small sampling step")]
        let cell = (core::f32::consts::PI / rows)
            * (core::f32::consts::TAU / columns)
            * (step * step) as f32;
        for row in (0..height).step_by(step) {
            #[expect(clippy::cast_precision_loss, reason = "image sizes are far below 2^24")]
            let polar = (row as f32 + 0.5) / rows * core::f32::consts::PI;
            let (sin_polar, cos_polar) = polar.sin_cos();
            for column in (0..width).step_by(step) {
                #[expect(clippy::cast_precision_loss, reason = "image sizes are far below 2^24")]
                let around = ((column as f32 + 0.5) / columns - 0.5) * core::f32::consts::TAU;
                let direction = Vec3::new(
                    sin_polar * around.sin(),
                    cos_polar,
                    -sin_polar * around.cos(),
                );
                let radiance = texel(desc.format, desc.pixels, row * width + column) * intensity;
                harmonics.add_sample(unrotate(direction, rotation_y), radiance, cell * sin_polar);
            }
        }
        Some(Self::from_harmonics(&harmonics))
    }

    /// The ambient light a cube texture casts: the full-size level of its
    /// six faces projected onto spherical harmonics, scaled by `intensity`
    /// and turned by `rotation_y` as [`Sky::Cube`](crate::Sky::Cube) would
    /// show it. `None` when a face's bytes do not hold the level or the
    /// size cannot be addressed; texels and parameters that are not
    /// finite are treated as in [`from_panorama`](Self::from_panorama).
    #[must_use]
    pub fn from_cube(desc: &CubeTextureDesc<'_>, intensity: f32, rotation_y: f32) -> Option<Self> {
        let (intensity, rotation_y) = safe_parameters(intensity, rotation_y);
        let size = desc.size as usize;
        let needed = size
            .checked_mul(size)
            .and_then(|texels| texels.checked_mul(desc.format.bytes_per_texel()))?;
        if size == 0 || desc.faces.iter().any(|face| face.len() < needed) {
            return None;
        }
        let step = step_for(size * size * 6);
        let mut harmonics = SphericalHarmonics9::ZERO;
        #[expect(clippy::cast_precision_loss, reason = "image sizes are far below 2^24")]
        let edge = size as f32;
        #[expect(clippy::cast_precision_loss, reason = "a small sampling step")]
        let cell = 4.0 / (edge * edge) * (step * step) as f32;
        for (face, bytes) in desc.faces.iter().enumerate() {
            for row in (0..size).step_by(step) {
                #[expect(clippy::cast_precision_loss, reason = "image sizes are far below 2^24")]
                let t = (row as f32 + 0.5) / edge * 2.0 - 1.0;
                for column in (0..size).step_by(step) {
                    #[expect(
                        clippy::cast_precision_loss,
                        reason = "image sizes are far below 2^24"
                    )]
                    let s = (column as f32 + 0.5) / edge * 2.0 - 1.0;
                    // Where each face's texel points, by the cube map convention.
                    let toward = match face {
                        0 => Vec3::new(1.0, -t, -s),
                        1 => Vec3::new(-1.0, -t, s),
                        2 => Vec3::new(s, 1.0, t),
                        3 => Vec3::new(s, -1.0, -t),
                        4 => Vec3::new(s, -t, 1.0),
                        _ => Vec3::new(-s, -t, -1.0),
                    };
                    let distance_squared = toward.length_squared();
                    let solid_angle = cell / (distance_squared * distance_squared.sqrt());
                    let radiance = texel(desc.format, bytes, row * size + column) * intensity;
                    harmonics.add_sample(
                        unrotate(toward.normalize(), rotation_y),
                        radiance,
                        solid_angle,
                    );
                }
            }
        }
        Some(Self::from_harmonics(&harmonics))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compose::ambient_coefficients;
    use crate::texture::Mips;

    /// Evaluates the ambient polynomial the way the shaders do.
    fn lit(ambient: &Ambient, n: [f32; 3]) -> [f32; 3] {
        let coefficients = ambient_coefficients(ambient);
        let [x, y, z] = n;
        let terms = [
            1.0,
            y,
            z,
            x,
            x * y,
            y * z,
            3.0 * z * z - 1.0,
            x * z,
            x * x - y * y,
        ];
        let mut out = [0.0; 3];
        for (coefficient, term) in coefficients.iter().zip(terms) {
            for channel in 0..3 {
                out[channel] += coefficient[channel] * term;
            }
        }
        out
    }

    fn panorama(width: u32, height: u32, color: impl Fn(u32, u32) -> [f32; 3]) -> Vec<u8> {
        let mut bytes = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let [r, g, b] = color(x, y);
                for channel in [r, g, b, 1.0] {
                    bytes.extend_from_slice(&channel.to_le_bytes());
                }
            }
        }
        bytes
    }

    fn desc(width: u32, height: u32, pixels: &[u8]) -> TextureDesc<'_> {
        TextureDesc {
            width,
            height,
            format: TextureFormat::Rgba32Float,
            mips: Mips::None,
            pixels,
        }
    }

    #[test]
    fn a_uniform_sky_lights_every_side_with_its_own_colour() {
        let pixels = panorama(64, 32, |_, _| [0.5, 0.25, 1.0]);
        let ambient = Ambient::from_panorama(&desc(64, 32, &pixels), 1.0, 0.0).unwrap();
        for n in [[0.0, 1.0, 0.0], [0.0, -1.0, 0.0], [0.6, 0.0, 0.8]] {
            let color = lit(&ambient, n);
            assert!(
                (color[0] - 0.5).abs() < 0.02
                    && (color[1] - 0.25).abs() < 0.02
                    && (color[2] - 1.0).abs() < 0.03,
                "{color:?}"
            );
        }
        assert!(Ambient::from_panorama(&desc(64, 64, &pixels), 1.0, 0.0).is_none());
    }

    #[test]
    fn a_bright_upper_half_lights_from_above_in_both_layouts() {
        // Panorama: the top rows are up.
        let pixels = panorama(64, 32, |_, y| if y < 16 { [1.0; 3] } else { [0.0; 3] });
        let from_panorama = Ambient::from_panorama(&desc(64, 32, &pixels), 1.0, 0.0).unwrap();
        // Cube: only the +Y face is bright.
        let bright = [255_u8; 8 * 8 * 4];
        let dark = [0_u8; 8 * 8 * 4];
        let from_cube = Ambient::from_cube(
            &CubeTextureDesc {
                size: 8,
                format: TextureFormat::Rgba8Unorm,
                mips: Mips::None,
                faces: [&dark, &dark, &bright, &dark, &dark, &dark],
            },
            1.0,
            0.0,
        )
        .unwrap();
        for ambient in [from_panorama, from_cube] {
            let up = lit(&ambient, [0.0, 1.0, 0.0])[0];
            let down = lit(&ambient, [0.0, -1.0, 0.0])[0];
            let side = lit(&ambient, [1.0, 0.0, 0.0])[0];
            assert!(
                up > side && side > down,
                "up {up}, side {side}, down {down}"
            );
        }
    }

    #[test]
    fn sizes_that_overflow_are_refused_not_indexed() {
        let empty: [u8; 0] = [];
        let huge = TextureDesc {
            width: u32::MAX,
            height: u32::MAX,
            format: TextureFormat::Rgba32Float,
            mips: Mips::None,
            pixels: &empty,
        };
        assert!(Ambient::from_panorama(&huge, 1.0, 0.0).is_none());
        let cube = CubeTextureDesc {
            size: u32::MAX,
            format: TextureFormat::Rgba32Float,
            mips: Mips::None,
            faces: [&empty; 6],
        };
        assert!(Ambient::from_cube(&cube, 1.0, 0.0).is_none());
        // Hostile strengths and turns give finite light.
        let pixels = panorama(8, 4, |_, _| [f32::NAN, f32::INFINITY, 1.0]);
        let ambient =
            Ambient::from_panorama(&desc(8, 4, &pixels), f32::NAN, f32::INFINITY).unwrap();
        assert!(
            matches!(ambient, Ambient::SphericalHarmonics(coefficients)
                if coefficients.iter().flatten().all(|value| value.is_finite())),
            "{ambient:?}"
        );
        // A face short of its bytes names no image.
        let full = [0_u8; 2 * 2 * 4];
        let short = [0_u8; 2 * 2 * 4 - 1];
        let cube = CubeTextureDesc {
            size: 2,
            format: TextureFormat::Rgba8Unorm,
            mips: Mips::None,
            faces: [&full, &full, &full, &short, &full, &full],
        };
        assert!(Ambient::from_cube(&cube, 1.0, 0.0).is_none());
    }

    #[test]
    fn every_texel_format_reads_as_the_same_light() {
        // Linear 0.5 grey in each of the four layouts.
        let half = renew_math::f32_to_f16(0.5).to_le_bytes();
        let one = renew_math::f32_to_f16(1.0).to_le_bytes();
        let float16: Vec<u8> = [half, half, half, one].concat().repeat(16 * 8);
        let float32 = panorama(16, 8, |_, _| [0.5; 3]);
        let unorm = [128_u8, 128, 128, 255].repeat(16 * 8);
        // sRGB 188 decodes to linear 0.503.
        let srgb = [188_u8, 188, 188, 255].repeat(16 * 8);
        for (format, pixels, expected) in [
            (TextureFormat::Rgba16Float, &float16, 0.5),
            (TextureFormat::Rgba32Float, &float32, 0.5),
            (TextureFormat::Rgba8Unorm, &unorm, 128.0 / 255.0),
            (
                TextureFormat::Rgba8Srgb,
                &srgb,
                srgb_to_linear(188.0 / 255.0),
            ),
        ] {
            let desc = TextureDesc {
                format,
                ..desc(16, 8, pixels)
            };
            let ambient = Ambient::from_panorama(&desc, 1.0, 0.0).unwrap();
            let up = lit(&ambient, [0.0, 1.0, 0.0]);
            assert!(
                up.iter().all(|channel| (channel - expected).abs() < 0.02),
                "{format:?}: {up:?} against {expected}"
            );
        }
    }

    #[test]
    fn a_panorama_past_the_sample_budget_is_stepped_over_to_the_same_light() {
        // 1024 x 512 is twice the budget: every other row and column.
        let (width, height) = (1024, 512);
        let mut pixels = Vec::with_capacity(width * height * 4);
        for y in 0..height {
            let value = if y < height / 2 { 255 } else { 0 };
            for _ in 0..width {
                pixels.extend_from_slice(&[value, value, value, 255]);
            }
        }
        assert_eq!(step_for(width * height), 2);
        let large = Ambient::from_panorama(
            &TextureDesc {
                format: TextureFormat::Rgba8Unorm,
                ..desc(1024, 512, &pixels)
            },
            1.0,
            0.0,
        )
        .unwrap();
        let small_pixels = panorama(64, 32, |_, y| if y < 16 { [1.0; 3] } else { [0.0; 3] });
        let small = Ambient::from_panorama(&desc(64, 32, &small_pixels), 1.0, 0.0).unwrap();
        for n in [[0.0, 1.0, 0.0], [0.0, -1.0, 0.0], [1.0, 0.0, 0.0]] {
            let (a, b) = (lit(&large, n)[0], lit(&small, n)[0]);
            assert!((a - b).abs() < 0.03, "{n:?}: {a} against {b}");
        }
    }

    #[test]
    fn each_cube_face_lights_the_side_it_is_named_for() {
        let bright = [255_u8; 4 * 4 * 4];
        let dark = [0_u8; 4 * 4 * 4];
        let axes = [
            [1.0, 0.0, 0.0],
            [-1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, -1.0, 0.0],
            [0.0, 0.0, 1.0],
            [0.0, 0.0, -1.0],
        ];
        for (face, axis) in axes.iter().enumerate() {
            let mut faces: [&[u8]; 6] = [&dark; 6];
            faces[face] = &bright;
            let ambient = Ambient::from_cube(
                &CubeTextureDesc {
                    size: 4,
                    format: TextureFormat::Rgba8Unorm,
                    mips: Mips::None,
                    faces,
                },
                1.0,
                0.0,
            )
            .unwrap();
            let toward = lit(&ambient, *axis)[0];
            let away = lit(&ambient, axis.map(|component| -component))[0];
            assert!(
                toward > 0.3 && toward > away + 0.3,
                "face {face}: {toward} against {away}"
            );
        }
    }

    #[test]
    fn a_bright_patch_ahead_follows_the_sky_rotation() {
        // Bright where the panorama's centre column points: -Z.
        let pixels = panorama(64, 32, |x, _| {
            if (28..36).contains(&x) {
                [4.0; 3]
            } else {
                [0.0; 3]
            }
        });
        let ambient = Ambient::from_panorama(&desc(64, 32, &pixels), 1.0, 0.0).unwrap();
        assert!(lit(&ambient, [0.0, 0.0, -1.0])[0] > lit(&ambient, [0.0, 0.0, 1.0])[0]);
        // The shaders look a rotated sky up at rotate_y(direction): a quarter
        // turn brings the patch from -Z round to an X side.
        let turned =
            Ambient::from_panorama(&desc(64, 32, &pixels), 1.0, core::f32::consts::FRAC_PI_2)
                .unwrap();
        let (toward_x, away_x) = (
            lit(&turned, [1.0, 0.0, 0.0])[0],
            lit(&turned, [-1.0, 0.0, 0.0])[0],
        );
        assert!(toward_x - away_x > 0.2, "{toward_x} against {away_x}");
        assert!(
            (lit(&turned, [0.0, 0.0, -1.0])[0] - lit(&turned, [0.0, 0.0, 1.0])[0]).abs() < 0.05
        );
    }
}
