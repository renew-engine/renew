//! Second-order (L2) spherical harmonics: nine RGB coefficients that
//! hold the low-frequency part of the light arriving at a point — the
//! compact form of ambient and sky lighting.

use crate::Vec3;

// The real spherical-harmonic basis constants, bands 0..=2.
const Y0: f32 = 0.282_094_8; // 1 / (2 sqrt(pi))
const Y1: f32 = 0.488_602_5; // sqrt(3 / (4 pi))
const Y2_OFF: f32 = 1.092_548_4; // sqrt(15 / (4 pi))
const Y2_ZZ: f32 = 0.315_391_57; // sqrt(5 / (16 pi))
const Y2_XX_YY: f32 = 0.546_274_2; // sqrt(15 / (16 pi))

// The cosine lobe's zonal coefficients per band (Ramamoorthi and
// Hanrahan, "An Efficient Representation for Irradiance Environment
// Maps"): convolving radiance with them gives irradiance.
const COSINE_BAND_0: f32 = core::f32::consts::PI;
const COSINE_BAND_1: f32 = 2.0 * core::f32::consts::PI / 3.0;
const COSINE_BAND_2: f32 = core::f32::consts::PI / 4.0;

/// Nine RGB spherical-harmonic coefficients (bands 0, 1 and 2).
///
/// Build one by projecting **radiance** — [`add_sample`](Self::add_sample)
/// per direction, or the closed forms for a constant ambient colour and
/// a directional light — then read lighting back per surface normal
/// with [`irradiance`](Self::irradiance). Linear: probes add, scale and
/// blend coefficient by coefficient.
///
/// Coefficient order is `(l, m)` = `(0,0)`, `(1,-1)`, `(1,0)`, `(1,1)`,
/// `(2,-2)`, `(2,-1)`, `(2,0)`, `(2,1)`, `(2,2)`, with the basis written
/// in the direction's own `x, y, z`, so it holds in any coordinate
/// convention as long as projection and lookup share it.
///
/// `#[repr(C)]`: nine tightly packed RGB [`Vec3`]s, 108 bytes, in the
/// order of [`basis`](Self::basis). A std140 or std430 buffer pads each
/// to 16 bytes; [`to_array`](Self::to_array) is the plain form to copy
/// from.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SphericalHarmonics9 {
    /// The nine coefficients, RGB each.
    pub coefficients: [Vec3; 9],
}

impl SphericalHarmonics9 {
    /// No light at all.
    pub const ZERO: Self = Self {
        coefficients: [Vec3::ZERO; 9],
    };

    /// The nine basis functions evaluated in a unit `direction`.
    #[must_use]
    pub fn basis(direction: Vec3) -> [f32; 9] {
        let Vec3 { x, y, z } = direction;
        [
            Y0,
            Y1 * y,
            Y1 * z,
            Y1 * x,
            Y2_OFF * x * y,
            Y2_OFF * y * z,
            Y2_ZZ * (3.0 * z * z - 1.0),
            Y2_OFF * x * z,
            Y2_XX_YY * (x * x - y * y),
        ]
    }

    /// The light of a constant `radiance` arriving from every
    /// direction.
    #[must_use]
    pub fn from_ambient(radiance: Vec3) -> Self {
        let mut sh = Self::ZERO;
        // The integral of Y0 over the sphere is 4 pi Y0 = 2 sqrt(pi);
        // every other basis function integrates to zero.
        sh.coefficients[0] = radiance * (4.0 * core::f32::consts::PI * Y0);
        sh
    }

    /// Accumulate one radiance sample arriving from the unit
    /// `direction`, covering `solid_angle` steradians.
    ///
    /// For `n` directions spread evenly over the sphere each covers
    /// `4 PI / n`; for the texels of a cube map, each texel's own solid
    /// angle.
    pub fn add_sample(&mut self, direction: Vec3, radiance: Vec3, solid_angle: f32) {
        let basis = Self::basis(direction);
        for (coefficient, weight) in self.coefficients.iter_mut().zip(basis) {
            *coefficient += radiance * (weight * solid_angle);
        }
    }

    /// Accumulate a directional light: `direction_to_light` is the unit
    /// vector from the surface toward the light, and `irradiance` is
    /// what the light delivers onto a surface facing it squarely.
    pub fn add_directional_light(&mut self, direction_to_light: Vec3, irradiance: Vec3) {
        // A distant light is a spike of radiance; its projection is the
        // basis at that direction, weighted by what the spike integrates
        // to.
        self.add_sample(direction_to_light, irradiance, 1.0);
    }

    /// The radiance stored for a unit `direction`: the band-limited
    /// reconstruction of what was projected. Can ring slightly negative
    /// around a strong narrow source.
    #[must_use]
    pub fn evaluate(&self, direction: Vec3) -> Vec3 {
        let basis = Self::basis(direction);
        self.coefficients
            .iter()
            .zip(basis)
            .fold(Vec3::ZERO, |total, (&coefficient, weight)| {
                total + coefficient * weight
            })
    }

    /// The irradiance on a surface with unit `normal`: incoming
    /// radiance integrated against the clamped cosine. A diffuse
    /// surface's outgoing radiance is `albedo / PI` times this. Clamped
    /// at zero.
    #[must_use]
    pub fn irradiance(&self, normal: Vec3) -> Vec3 {
        self.cosine_convolved().evaluate(normal).max(Vec3::ZERO)
    }

    /// These coefficients convolved with the clamped-cosine lobe, so
    /// that [`evaluate`](Self::evaluate) on the result is irradiance —
    /// the form to upload when a shader does the lookup.
    #[must_use]
    pub fn cosine_convolved(&self) -> Self {
        let mut out = *self;
        for (index, coefficient) in out.coefficients.iter_mut().enumerate() {
            *coefficient *= match index {
                0 => COSINE_BAND_0,
                1..=3 => COSINE_BAND_1,
                _ => COSINE_BAND_2,
            };
        }
        out
    }

    /// The average radiance over all directions.
    #[must_use]
    pub fn average(&self) -> Vec3 {
        self.coefficients[0] * Y0
    }

    /// Every coefficient multiplied by `factor`.
    #[must_use]
    pub fn scaled(&self, factor: f32) -> Self {
        let mut out = *self;
        for coefficient in &mut out.coefficients {
            *coefficient *= factor;
        }
        out
    }

    /// Blend toward `other`, coefficient by coefficient — the
    /// interpolation between two light probes.
    #[must_use]
    pub fn lerp(&self, other: &Self, t: f32) -> Self {
        let mut out = *self;
        for (coefficient, &target) in out.coefficients.iter_mut().zip(&other.coefficients) {
            *coefficient = coefficient.lerp(target, t);
        }
        out
    }

    /// The 27 floats in coefficient order, RGB each — a flat upload.
    #[must_use]
    pub fn to_array(&self) -> [[f32; 3]; 9] {
        self.coefficients.map(Vec3::to_array)
    }
}

impl Default for SphericalHarmonics9 {
    /// No light.
    fn default() -> Self {
        Self::ZERO
    }
}

impl core::ops::Add for SphericalHarmonics9 {
    type Output = Self;

    /// The light of both together.
    fn add(mut self, other: Self) -> Self {
        for (coefficient, addend) in self.coefficients.iter_mut().zip(other.coefficients) {
            *coefficient += addend;
        }
        self
    }
}

impl core::ops::AddAssign for SphericalHarmonics9 {
    fn add_assign(&mut self, other: Self) {
        *self = *self + other;
    }
}

impl core::ops::Mul<f32> for SphericalHarmonics9 {
    type Output = Self;

    fn mul(self, factor: f32) -> Self {
        self.scaled(factor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::PI;

    /// Directions spread evenly over the sphere (a golden-angle
    /// spiral), each standing for the same solid angle.
    fn sphere_directions(count: u16) -> impl Iterator<Item = Vec3> {
        (0..count).map(move |i| {
            let z = 1.0 - (f32::from(i) + 0.5) * 2.0 / f32::from(count);
            let radius = (1.0 - z * z).sqrt();
            let angle = f32::from(i) * 2.399_963;
            Vec3::new(radius * angle.cos(), radius * angle.sin(), z)
        })
    }

    /// Under a uniform sky of radiance L every surface receives
    /// irradiance PI L, whichever way it faces.
    #[test]
    fn a_uniform_sky_lights_every_normal_equally() {
        let sky = Vec3::new(0.5, 1.0, 2.0);
        let closed_form = SphericalHarmonics9::from_ambient(sky);
        let mut sampled = SphericalHarmonics9::ZERO;
        for direction in sphere_directions(4000) {
            sampled.add_sample(direction, sky, 4.0 * PI / 4000.0);
        }
        for normal in [Vec3::X, -Vec3::Y, Vec3::new(0.6, 0.0, -0.8)] {
            assert!((closed_form.irradiance(normal) - sky * PI).length() < 1e-4);
            assert!((sampled.irradiance(normal) - sky * PI).length() < 2e-2);
            assert!((closed_form.evaluate(normal) - sky).length() < 1e-5);
        }
        assert!((closed_form.average() - sky).length() < 1e-5);
    }

    /// A sky that is white above the horizon and black below it: a
    /// surface facing up receives PI, one facing down nothing, and one
    /// facing sideways half — the classic hemisphere-light answers,
    /// which L2 reproduces to within its band limit.
    #[test]
    fn a_hemisphere_sky_gives_the_hemisphere_light_gradient() {
        let mut sh = SphericalHarmonics9::ZERO;
        for direction in sphere_directions(8000) {
            if direction.y > 0.0 {
                sh.add_sample(direction, Vec3::ONE, 4.0 * PI / 8000.0);
            }
        }
        let up = sh.irradiance(Vec3::Y).x;
        let side = sh.irradiance(Vec3::X).x;
        let down = sh.irradiance(-Vec3::Y).x;
        assert!((up - PI).abs() < 0.08, "{up}");
        assert!((side - PI / 2.0).abs() < 0.08, "{side}");
        assert!(down < 0.08, "{down}");
    }

    #[test]
    fn a_directional_light_is_brightest_facing_it_and_probes_blend() {
        let to_light = Vec3::new(0.0, 0.6, 0.8);
        let mut sh = SphericalHarmonics9::ZERO;
        sh.add_directional_light(to_light, Vec3::splat(2.0));
        let facing = sh.irradiance(to_light).x;
        // The L2 reconstruction of a clamped cosine peaks at 17/16 of
        // the true value.
        assert!((facing - 2.0 * 17.0 / 16.0).abs() < 1e-3, "{facing}");
        // Nine coefficients cannot hold a hard cut-off: side-on and
        // facing away, a little light leaks — 3/32 and 1/16 of the
        // light's irradiance, the known L2 residue.
        assert!((sh.irradiance(Vec3::X).x - 2.0 * 3.0 / 32.0).abs() < 1e-3);
        assert!((sh.irradiance(-to_light).x - 2.0 / 16.0).abs() < 1e-3);
        let dark = SphericalHarmonics9::ZERO;
        let half = dark.lerp(&sh, 0.5);
        assert!((half.irradiance(to_light).x - facing * 0.5).abs() < 1e-4);
        assert_eq!((sh + sh).coefficients, (sh * 2.0).coefficients);
        assert_eq!(
            sh.to_array()[0][0].to_bits(),
            sh.coefficients[0].x.to_bits()
        );
    }
}
