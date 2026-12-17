//! A photo studio as a high-dynamic-range panorama, generated in code:
//! dark walls, a warm key softbox, a cool fill, two rim strips behind
//! the subject and a soft overhead panel. Used as the sky, it is what
//! metals and glossy surfaces reflect; the renderer also derives the
//! ambient light from it.

use renew_render::{Ambient, Mips, TextureDesc, TextureFormat};

/// Width of the panorama in texels; it is half as tall.
pub(crate) const WIDTH: u32 = 1024;
/// Height of the panorama in texels.
pub(crate) const HEIGHT: u32 = WIDTH / 2;

/// One rectangular light in the panorama, in degrees.
struct Panel {
    azimuth: f32,
    width: f32,
    low: f32,
    high: f32,
    color: [f32; 3],
    strength: f32,
}

/// How much of a soft-edged band `[low, high]` covers `x`.
fn band(x: f32, low: f32, high: f32, edge: f32) -> f32 {
    let rise = ((x - low) / edge + 0.5).clamp(0.0, 1.0);
    let fall = ((high - x) / edge + 0.5).clamp(0.0, 1.0);
    rise * fall
}

/// The panorama as little-endian RGBA `f32` bytes, `WIDTH x HEIGHT`,
/// top row first, in the engine's equirectangular layout (the centre
/// column looks down -Z).
pub(crate) fn pixels() -> Vec<u8> {
    let panels = [
        Panel {
            azimuth: -42.0,
            width: 44.0,
            low: 18.0,
            high: 58.0,
            color: [1.0, 0.93, 0.84],
            strength: 9.0,
        },
        Panel {
            azimuth: 75.0,
            width: 30.0,
            low: 5.0,
            high: 32.0,
            color: [0.78, 0.86, 1.0],
            strength: 1.8,
        },
        Panel {
            azimuth: 150.0,
            width: 7.0,
            low: -8.0,
            high: 62.0,
            color: [0.85, 0.92, 1.0],
            strength: 11.0,
        },
        Panel {
            azimuth: -150.0,
            width: 7.0,
            low: -8.0,
            high: 62.0,
            color: [1.0, 0.9, 0.8],
            strength: 8.0,
        },
    ];
    let mut out = Vec::with_capacity((WIDTH * HEIGHT * 16) as usize);
    for row in 0..HEIGHT {
        let elevation = 90.0 - (row as f32 + 0.5) / HEIGHT as f32 * 180.0;
        for column in 0..WIDTH {
            let azimuth = ((column as f32 + 0.5) / WIDTH as f32 - 0.5) * 360.0;
            // Walls: a dark warm grey, darker on the floor and toward the
            // ceiling, a little lighter at eye height.
            let wall = if elevation < 0.0 {
                0.03 + 0.095 * (1.0 + elevation / 90.0).powi(6)
            } else {
                0.035 + 0.09 * (1.0 - elevation / 90.0).powi(3)
            };
            let mut rgb = [wall * 1.04, wall, wall * 0.96];
            for panel in &panels {
                let mut offset = azimuth - panel.azimuth;
                if offset > 180.0 {
                    offset -= 360.0;
                }
                if offset < -180.0 {
                    offset += 360.0;
                }
                let cover = band(offset, -panel.width * 0.5, panel.width * 0.5, 3.0)
                    * band(elevation, panel.low, panel.high, 3.0);
                for (channel, color) in rgb.iter_mut().zip(panel.color) {
                    *channel += cover * color * panel.strength;
                }
            }
            // A soft round panel straight overhead.
            let overhead = ((elevation - 72.0) / 12.0).clamp(0.0, 1.0);
            for channel in &mut rgb {
                *channel += overhead * overhead * 2.2;
            }
            for value in [rgb[0], rgb[1], rgb[2], 1.0] {
                out.extend_from_slice(&value.to_le_bytes());
            }
        }
    }
    out
}

/// The texture description for `pixels`.
pub(crate) fn desc(pixels: &[u8]) -> TextureDesc<'_> {
    TextureDesc {
        width: WIDTH,
        height: HEIGHT,
        format: TextureFormat::Rgba32Float,
        mips: Mips::Generate,
        pixels,
    }
}

/// The ambient light the panorama casts, or a neutral grey if it could
/// not be derived.
pub(crate) fn ambient(pixels: &[u8], intensity: f32) -> Ambient {
    Ambient::from_panorama(&desc(pixels), intensity, 0.0)
        .unwrap_or(Ambient::Constant([0.08, 0.08, 0.09]))
}
