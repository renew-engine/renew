//! Sampling spawn shapes: a position and a heading in the emitter's
//! local frame per particle.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "an index drawn from a unit float is non-negative and bounded by the list it indexes"
)]

use core::f32::consts::TAU;

use renew_math::Vec3;

use crate::desc::SpawnShape;

/// A unit vector uniformly distributed over the sphere.
pub(crate) fn unit_sphere(unit: &mut impl FnMut() -> f32) -> Vec3 {
    let y = unit() * 2.0 - 1.0;
    let phi = unit() * TAU;
    let r = (1.0 - y * y).max(0.0).sqrt();
    Vec3::new(r * phi.cos(), y, r * phi.sin())
}

/// Two unit vectors perpendicular to the unit vector `n` and to each
/// other.
pub(crate) fn basis(n: Vec3) -> (Vec3, Vec3) {
    let helper = if n.y.abs() < 0.99 { Vec3::Y } else { Vec3::X };
    let tangent = normalize_or(helper.cross(n), Vec3::X);
    let bitangent = n.cross(tangent);
    (tangent, bitangent)
}

/// `v` scaled to unit length, or `fallback` when it has no direction.
#[inline]
pub(crate) fn normalize_or(v: Vec3, fallback: Vec3) -> Vec3 {
    let length_squared = v.length_squared();
    if length_squared > 1e-20 && length_squared.is_finite() {
        v * (1.0 / length_squared.sqrt())
    } else {
        fallback
    }
}

/// A direction within `angle` of `axis`, uniform over the cap's solid
/// angle.
pub(crate) fn cone_around(axis: Vec3, angle: f32, unit: &mut impl FnMut() -> f32) -> Vec3 {
    let cos_limit = angle.clamp(0.0, core::f32::consts::PI).cos();
    let cos_theta = 1.0 + (cos_limit - 1.0) * unit();
    let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
    let phi = unit() * TAU;
    let (tangent, bitangent) = basis(axis);
    tangent * (sin_theta * phi.cos()) + bitangent * (sin_theta * phi.sin()) + axis * cos_theta
}

/// Radius of a point uniform in the shell between `(1 - thickness) * r`
/// and `r` of a ball (`power` 3) or a disc (`power` 2).
fn shell_radius(radius: f32, thickness: f32, u: f32, power: i32) -> f32 {
    let inner = (1.0 - thickness.clamp(0.0, 1.0)).powi(power);
    let volume = inner + (1.0 - inner) * u;
    radius
        * if power == 3 {
            volume.cbrt()
        } else {
            volume.sqrt()
        }
}

/// One spawn position and heading (unit length) from `shape`.
pub(crate) fn sample(shape: &SpawnShape, unit: &mut impl FnMut() -> f32) -> (Vec3, Vec3) {
    match shape {
        SpawnShape::Point => (Vec3::ZERO, Vec3::Y),
        SpawnShape::Sphere { radius, thickness } => {
            let direction = unit_sphere(unit);
            let r = shell_radius(*radius, *thickness, unit(), 3);
            (direction * r, direction)
        }
        SpawnShape::Hemisphere { radius, thickness } => {
            let mut direction = unit_sphere(unit);
            direction.y = direction.y.abs();
            let r = shell_radius(*radius, *thickness, unit(), 3);
            (direction * r, direction)
        }
        SpawnShape::Cone {
            angle,
            radius,
            length,
        } => {
            let phi = unit() * TAU;
            let (cos_phi, sin_phi) = (phi.cos(), phi.sin());
            let (base, tilt) = if *radius > 0.0 {
                let u = unit().sqrt();
                (
                    Vec3::new(radius * u * cos_phi, 0.0, radius * u * sin_phi),
                    angle * u,
                )
            } else {
                // A point source: uniform over the cone's solid angle.
                let cos_theta = 1.0 + (angle.cos() - 1.0) * unit();
                (Vec3::ZERO, cos_theta.clamp(-1.0, 1.0).acos())
            };
            let (sin_tilt, cos_tilt) = (tilt.sin(), tilt.cos());
            let direction = Vec3::new(sin_tilt * cos_phi, cos_tilt, sin_tilt * sin_phi);
            let along = if *length > 0.0 { length * unit() } else { 0.0 };
            (base + direction * along, direction)
        }
        SpawnShape::Box {
            half_extents,
            shell,
        } => {
            let h = *half_extents;
            let mut p = [
                (unit() * 2.0 - 1.0) * h[0],
                (unit() * 2.0 - 1.0) * h[1],
                (unit() * 2.0 - 1.0) * h[2],
            ];
            if *shell {
                // Choose a face pair in proportion to its area, then a side.
                let areas = [h[1] * h[2], h[0] * h[2], h[0] * h[1]];
                let total = areas[0] + areas[1] + areas[2];
                let pick = unit() * total;
                let axis = if pick < areas[0] {
                    0
                } else if pick < areas[0] + areas[1] {
                    1
                } else {
                    2
                };
                p[axis] = if unit() < 0.5 { -h[axis] } else { h[axis] };
            }
            (Vec3::new(p[0], p[1], p[2]), Vec3::Y)
        }
        SpawnShape::Circle {
            radius,
            thickness,
            arc,
        } => {
            let phi = unit() * arc;
            let direction = Vec3::new(phi.cos(), 0.0, phi.sin());
            let r = shell_radius(*radius, *thickness, unit(), 2);
            (direction * r, direction)
        }
        SpawnShape::Line { length } => (Vec3::new((unit() - 0.5) * length, 0.0, 0.0), Vec3::Y),
        SpawnShape::Points(points) => {
            if points.is_empty() {
                return (Vec3::ZERO, Vec3::Y);
            }
            let index = ((unit() * points.len() as f32) as usize).min(points.len() - 1);
            let point = points[index];
            let [x, y, z] = point.position;
            let [nx, ny, nz] = point.normal;
            (
                Vec3::new(x, y, z),
                normalize_or(Vec3::new(nx, ny, nz), Vec3::Y),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counter() -> impl FnMut() -> f32 {
        let mut state = 0x1234_5678u32;
        move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (state >> 8) as f32 / 16_777_216.0
        }
    }

    #[test]
    fn every_shape_stays_inside_its_own_extent() {
        let mut unit = counter();
        for _ in 0..500 {
            let (p, d) = sample(
                &SpawnShape::Sphere {
                    radius: 2.0,
                    thickness: 0.25,
                },
                &mut unit,
            );
            assert!(
                (1.5 - 1e-3..=2.0 + 1e-3).contains(&p.length()),
                "sphere shell {p:?}"
            );
            assert!((d.length() - 1.0).abs() < 1e-4);

            let (p, _) = sample(
                &SpawnShape::Hemisphere {
                    radius: 1.0,
                    thickness: 1.0,
                },
                &mut unit,
            );
            assert!(p.y >= 0.0 && p.length() <= 1.0 + 1e-4, "hemisphere {p:?}");

            let (p, d) = sample(
                &SpawnShape::Cone {
                    angle: 0.5,
                    radius: 1.0,
                    length: 0.0,
                },
                &mut unit,
            );
            assert!(
                p.y.abs() < 1e-6 && p.length() <= 1.0 + 1e-4,
                "cone base {p:?}"
            );
            assert!(d.y >= 0.5f32.cos() - 1e-4, "cone heading {d:?}");

            let (p, _) = sample(
                &SpawnShape::Box {
                    half_extents: [1.0, 2.0, 3.0],
                    shell: true,
                },
                &mut unit,
            );
            let on_face = (p.x.abs() - 1.0).abs() < 1e-6
                || (p.y.abs() - 2.0).abs() < 1e-6
                || (p.z.abs() - 3.0).abs() < 1e-6;
            assert!(on_face, "box shell {p:?}");

            let (p, _) = sample(
                &SpawnShape::Circle {
                    radius: 3.0,
                    thickness: 0.0,
                    arc: TAU,
                },
                &mut unit,
            );
            assert!((p.length() - 3.0).abs() < 1e-3 && p.y == 0.0, "ring {p:?}");

            let d = cone_around(Vec3::X, 0.2, &mut unit);
            assert!(d.x >= 0.2f32.cos() - 1e-4, "spread cone {d:?}");
        }
    }
}
