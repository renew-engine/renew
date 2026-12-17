//! Environment maps: equirectangular panoramas, cube faces, and
//! second-order spherical harmonics for ambient light.
//!
//! Directions are right-handed with +Y up. In an equirectangular image the
//! top row is +Y, the centre column looks down −Z and +X is to its right:
//! `u = ½ + atan2(x, −z) / 2π`, `v = acos(y) / π`. Cube faces come in the
//! order +X, −X, +Y, −Y, +Z, −Z with the orientation Vulkan and OpenGL
//! give them.

use super::convert::Floats;
use super::resize::{Edge, Filter, resample};
use crate::{Error, Image};

use std::f32::consts::PI;

/// The direction through face `face` at `(u, v)` in −1..1, `v` growing
/// down the face. Not normalised.
fn face_direction(face: usize, u: f32, v: f32) -> [f32; 3] {
    match face {
        0 => [1.0, -v, -u],
        1 => [-1.0, -v, u],
        2 => [u, 1.0, v],
        3 => [u, -1.0, -v],
        4 => [u, -v, 1.0],
        _ => [-u, -v, -1.0],
    }
}

/// The face a direction leaves through and its `(u, v)` on that face.
fn direction_face(direction: [f32; 3]) -> (usize, f32, f32) {
    let [x, y, z] = direction;
    let (ax, ay, az) = (x.abs(), y.abs(), z.abs());
    if ax >= ay && ax >= az {
        if x > 0.0 {
            (0, -z / ax, -y / ax)
        } else {
            (1, z / ax, -y / ax)
        }
    } else if ay >= az {
        if y > 0.0 {
            (2, x / ay, z / ay)
        } else {
            (3, x / ay, -z / ay)
        }
    } else if z > 0.0 {
        (4, x / az, -y / az)
    } else {
        (5, -x / az, -y / az)
    }
}

fn normalise(v: [f32; 3]) -> [f32; 3] {
    let length = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2])
        .sqrt()
        .max(1.0e-20);
    [v[0] / length, v[1] / length, v[2] / length]
}

/// The direction of equirectangular coordinates `(u, v)` in 0..1.
fn equirect_direction(u: f32, v: f32) -> [f32; 3] {
    let (phi, theta) = ((u - 0.5) * 2.0 * PI, v * PI);
    [
        theta.sin() * phi.sin(),
        theta.cos(),
        -theta.sin() * phi.cos(),
    ]
}

/// Bilinear sample at pixel-centre coordinates `(x, y)`; `wrap_x` tiles
/// horizontally, everything else clamps.
fn sample(source: &Floats, x: f32, y: f32, wrap_x: bool) -> [f32; 4] {
    let (wide, tall) = (source.width as i64, source.height as i64);
    let (fx, fy) = (x.floor(), y.floor());
    let (tx, ty) = (x - fx, y - fy);
    let column = |index: i64| -> usize {
        (if wrap_x {
            index.rem_euclid(wide)
        } else {
            index.clamp(0, wide - 1)
        }) as usize
    };
    let row = |index: i64| -> usize { index.clamp(0, tall - 1) as usize };
    let (x0, x1) = (column(fx as i64), column(fx as i64 + 1));
    let (y0, y1) = (row(fy as i64), row(fy as i64 + 1));
    let pixel = |x: usize, y: usize| &source.data[(y * source.width + x) * 4..][..4];
    let (a, b, c, d) = (pixel(x0, y0), pixel(x1, y0), pixel(x0, y1), pixel(x1, y1));
    let mut out = [0.0f32; 4];
    for (channel, value) in out.iter_mut().enumerate() {
        let top = a[channel] + (b[channel] - a[channel]) * tx;
        let bottom = c[channel] + (d[channel] - c[channel]) * tx;
        *value = top + (bottom - top) * ty;
    }
    out
}

/// Project an equirectangular panorama onto the six faces of a cube, each
/// `face_size` pixels square, in the source's format.
///
/// A panorama much larger than the faces is box-filtered down first, so
/// bright small features (a sun) keep their energy instead of flickering
/// in or out of the sample grid.
///
/// # Errors
///
/// [`Error::ZeroExtent`] or [`Error::TooLarge`] for the face size.
pub fn equirect_to_cube(equirect: &Image, face_size: u32) -> Result<[Image; 6], Error> {
    crate::image::byte_len(face_size, face_size, equirect.format())?;
    let mut source = Floats::from_image(equirect, true);
    let size = face_size as usize;
    if source.width > size * 8 && source.height > size * 4 {
        source = resample(&source, size * 4, size * 2, Filter::Box, Edge::Wrap, false)?;
    }
    let (wide, tall) = (source.width as f32, source.height as f32);
    let face = |face: usize| -> Result<Image, Error> {
        let mut out = Floats::new(size, size)?;
        for (index, pixel) in out.data.chunks_exact_mut(4).enumerate() {
            let u = ((index % size) as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let v = ((index / size) as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let [x, y, z] = normalise(face_direction(face, u, v));
            let s = 0.5 + x.atan2(-z) / (2.0 * PI);
            let t = y.clamp(-1.0, 1.0).acos() / PI;
            pixel.copy_from_slice(&sample(&source, s * wide - 0.5, t * tall - 0.5, true));
        }
        out.try_into_image(equirect.format(), equirect.is_srgb(), equirect.is_srgb())
    };
    Ok([face(0)?, face(1)?, face(2)?, face(3)?, face(4)?, face(5)?])
}

/// Unwrap six cube faces into an equirectangular panorama of `width` ×
/// `height`, in the first face's format.
///
/// # Errors
///
/// [`Error::SizeMismatch`] when the faces are not six equal squares of one
/// format, and [`Error::ZeroExtent`] or [`Error::TooLarge`] for the target.
pub fn cube_to_equirect(faces: &[Image; 6], width: u32, height: u32) -> Result<Image, Error> {
    let first = &faces[0];
    if faces.iter().any(|face| {
        face.width() != first.width()
            || face.height() != first.width()
            || face.format() != first.format()
            || face.is_srgb() != first.is_srgb()
    }) {
        return Err(Error::SizeMismatch);
    }
    crate::image::byte_len(width, height, first.format())?;
    let sources: Vec<Floats> = faces
        .iter()
        .map(|face| Floats::from_image(face, true))
        .collect();
    let size = first.width() as f32;
    let (wide, tall) = (width as usize, height as usize);
    let mut out = Floats::new(wide, tall)?;
    for (index, pixel) in out.data.chunks_exact_mut(4).enumerate() {
        let u = ((index % wide) as f32 + 0.5) / wide as f32;
        let v = ((index / wide) as f32 + 0.5) / tall as f32;
        let (face, s, t) = direction_face(equirect_direction(u, v));
        let (x, y) = (s.midpoint(1.0) * size - 0.5, t.midpoint(1.0) * size - 0.5);
        pixel.copy_from_slice(&sample(&sources[face], x, y, false));
    }
    out.try_into_image(first.format(), first.is_srgb(), first.is_srgb())
}

/// The nine real spherical-harmonic basis functions of bands 0 to 2 at a
/// unit direction, in the order `Y00, Y1-1, Y10, Y11, Y2-2, Y2-1, Y20,
/// Y21, Y22` with the direction's own `(x, y, z)`.
#[must_use]
pub fn sh9_basis(direction: [f32; 3]) -> [f32; 9] {
    let [x, y, z] = direction;
    [
        0.282_095,
        0.488_603 * y,
        0.488_603 * z,
        0.488_603 * x,
        1.092_548 * x * y,
        1.092_548 * y * z,
        0.315_392 * (3.0 * z * z - 1.0),
        1.092_548 * x * z,
        0.546_274 * (x * x - y * y),
    ]
}

/// Project the radiance of an equirectangular environment onto nine
/// spherical-harmonic coefficients per colour channel, in linear light.
///
/// Each pixel is weighted by the solid angle it covers, so the poles do
/// not dominate.
#[must_use]
pub fn sh9_from_equirect(equirect: &Image) -> [[f32; 3]; 9] {
    let source = Floats::from_image(equirect, true);
    let (wide, tall) = (source.width, source.height);
    let mut sums = [[0.0f64; 3]; 9];
    let mut total = 0.0f64;
    for (row, line) in source.data.chunks_exact(wide * 4).enumerate() {
        let v = (row as f32 + 0.5) / tall as f32;
        let weight = f64::from((v * PI).sin());
        for (column, pixel) in line.chunks_exact(4).enumerate() {
            let u = (column as f32 + 0.5) / wide as f32;
            let basis = sh9_basis(equirect_direction(u, v));
            for (sum, value) in sums.iter_mut().zip(basis) {
                for channel in 0..3 {
                    sum[channel] += f64::from(pixel[channel]) * f64::from(value) * weight;
                }
            }
            total += weight;
        }
    }
    // The weights stand for solid angles that sum to the whole sphere.
    let scale = if total > 0.0 {
        4.0 * std::f64::consts::PI / total
    } else {
        0.0
    };
    sums.map(|sum| sum.map(|value| (value * scale) as f32))
}

/// The radiance the coefficients reconstruct in a unit direction.
#[must_use]
pub fn sh9_radiance(sh: &[[f32; 3]; 9], direction: [f32; 3]) -> [f32; 3] {
    let basis = sh9_basis(direction);
    let mut out = [0.0f32; 3];
    for (coefficients, value) in sh.iter().zip(basis) {
        for (sum, coefficient) in out.iter_mut().zip(coefficients) {
            *sum += coefficient * value;
        }
    }
    out
}

/// The irradiance arriving at a surface with unit normal `normal`: the
/// environment convolved with the clamped cosine lobe. Multiply by
/// `albedo / π` for the diffuse light a Lambertian surface sends back.
#[must_use]
pub fn sh9_irradiance(sh: &[[f32; 3]; 9], normal: [f32; 3]) -> [f32; 3] {
    // The cosine lobe's zonal coefficients per band.
    const BAND: [f32; 9] = [
        PI,
        2.0 * PI / 3.0,
        2.0 * PI / 3.0,
        2.0 * PI / 3.0,
        PI / 4.0,
        PI / 4.0,
        PI / 4.0,
        PI / 4.0,
        PI / 4.0,
    ];
    let basis = sh9_basis(normal);
    let mut out = [0.0f32; 3];
    for ((coefficients, value), band) in sh.iter().zip(basis).zip(BAND) {
        for (sum, coefficient) in out.iter_mut().zip(coefficients) {
            *sum += coefficient * value * band;
        }
    }
    out.map(|value| value.max(0.0))
}
