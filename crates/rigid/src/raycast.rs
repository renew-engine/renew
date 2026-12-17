//! Rays and points against each shape kind.
//!
//! A ray is first brought up to the shape's own box, so every test below works on numbers
//! of the shape's size however far away the ray began. Quadratics (balls, capsule and
//! cylinder sides) and triangles are then evaluated at full width, without rounding, and
//! in forms that never subtract two nearly equal numbers.

use crate::Aabb;
use crate::math::{bits, div, normalize, sat};
use crate::mesh::Triangle;
use crate::shape::Shape;
use renew_fixed::{Fixed, Transform3, Vec3};

/// How far outside a shape's box a distant ray is brought before it is tested, metres.
const APPROACH: Fixed = Fixed::from_ratio(1, 64);

/// A direction with a component beyond this is not a direction, and hits nothing.
const MAX_DIRECTION: Fixed = Fixed::from_int(2);

/// How far the side and the caps of a cylinder reach past their shared rim, so that a
/// ray aimed exactly at the rim cannot pass between them.
const SEAM: Fixed = Fixed::from_bits(2);

type Wide3 = [i128; 3];

fn wide(v: Vec3) -> Wide3 {
    [bits(v.x), bits(v.y), bits(v.z)]
}

/// `a - b` for operands that came from `Fixed` values or one difference of them.
fn wide_sub(a: Wide3, b: Wide3) -> Wide3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

/// `a · b`, or `None` if it does not fit.
fn wide_dot(a: Wide3, b: Wide3) -> Option<i128> {
    a[0].checked_mul(b[0])?
        .checked_add(a[1].checked_mul(b[1])?)?
        .checked_add(a[2].checked_mul(b[2])?)
}

/// `a × b`, or `None` if it does not fit.
fn wide_cross(a: Wide3, b: Wide3) -> Option<Wide3> {
    let term =
        |p: i128, q: i128, r: i128, s: i128| p.checked_mul(q)?.checked_sub(r.checked_mul(s)?);
    Some([
        term(a[1], b[2], a[2], b[1])?,
        term(a[2], b[0], a[0], b[2])?,
        term(a[0], b[1], a[1], b[0])?,
    ])
}

/// `num / den` as a `Fixed`, for wide operands of one scale and a positive `den`.
fn wide_ratio(mut num: i128, mut den: i128) -> Fixed {
    let top = 128 - num.unsigned_abs().max(den.unsigned_abs()).leading_zeros();
    if top > 110 {
        num >>= top - 110;
        den >>= top - 110;
    }
    if den <= 0 {
        return if num >= 0 { Fixed::MAX } else { Fixed::MIN };
    }
    Fixed::from_bits(sat((num << 16) / den))
}

/// The smaller root of `a t² + 2 b t + c = 0` for a ray that starts outside (`c > 0`) and
/// approaches (`b < 0`); the three coefficients share one scale. `None` if the ray starts
/// inside, moves away, misses, or the numbers do not fit.
fn entry_root(a: i128, b: i128, c: i128) -> Option<Fixed> {
    if a <= 0 || b >= 0 || c <= 0 {
        return None;
    }
    let disc = b.checked_mul(b)?.checked_sub(a.checked_mul(c)?)?;
    if disc < 0 {
        return None;
    }
    // `c / (|b| + sqrt(disc))` is the near root written without a cancelling subtraction.
    let root = i128::try_from(disc.unsigned_abs().isqrt()).ok()?;
    Some(wide_ratio(c, root.checked_sub(b)?))
}

/// Whether `x² + z² <= r²`, exactly.
fn within_radius(x: Fixed, z: Fixed, r: Fixed) -> bool {
    let (x, z, r) = (bits(x), bits(z), bits(r));
    (x * x).checked_add(z * z).is_some_and(|s| s <= r * r)
}

/// A ray from `o` along `d` against a ball of radius `r` at `centre`: distance and outward normal.
fn ray_sphere(o: Vec3, d: Vec3, centre: Vec3, r: Fixed) -> Option<(Fixed, Vec3)> {
    let rel = o - centre;
    let (wide_rel, wide_d) = (wide(rel), wide(d));
    let c = wide_dot(wide_rel, wide_rel)?.checked_sub(bits(r) * bits(r))?;
    if c <= 0 {
        return Some((Fixed::ZERO, -d));
    }
    let t = entry_root(wide_dot(wide_d, wide_d)?, wide_dot(wide_rel, wide_d)?, c)?;
    let n = normalize(rel + d * t).map_or(-d, |(u, _)| u);
    Some((t, n))
}

/// A ray against the side of a cylinder of radius `r` about the Y axis, for `|y| <= hh`,
/// entered from outside.
fn ray_tube(o: Vec3, d: Vec3, hh: Fixed, r: Fixed) -> Option<(Fixed, Vec3)> {
    let flat = |v: Vec3| Vec3::new(v.x, Fixed::ZERO, v.z);
    let (wide_o, wide_d) = (wide(flat(o)), wide(flat(d)));
    let c = wide_dot(wide_o, wide_o)?.checked_sub(bits(r) * bits(r))?;
    let t = entry_root(wide_dot(wide_d, wide_d)?, wide_dot(wide_o, wide_d)?, c)?;
    let y = o.y + d.y * t;
    if y.abs() > hh + SEAM {
        return None;
    }
    let n = normalize(flat(o + d * t)).map_or(-d, |(u, _)| u);
    Some((t, n))
}

fn nearer(a: Option<(Fixed, Vec3)>, b: Option<(Fixed, Vec3)>) -> Option<(Fixed, Vec3)> {
    match (a, b) {
        (Some(x), Some(y)) => Some(if y.0 < x.0 { y } else { x }),
        (x, None) => x,
        (None, y) => y,
    }
}

/// A ray against the front face of a triangle: the distance along the ray.
///
/// Decided with exact integer arithmetic on the ray as given: the side of each edge the
/// ray passes is the sign of one determinant, and two triangles that share an edge compute
/// the same determinant for it, so a ray cannot pass between them at any distance. A ray
/// through an edge or a corner hits. `None` also when the numbers are too large to
/// multiply, which callers avoid by bringing the ray up to the triangles' box first.
pub(crate) fn ray_triangle(o: Vec3, d: Vec3, tri: &Triangle) -> Option<Fixed> {
    let (o, d) = (wide(o), wide(d));
    let a = wide_sub(wide(tri.v[0]), o);
    let b = wide_sub(wide(tri.v[1]), o);
    let c = wide_sub(wide(tri.v[2]), o);
    // The front normal, not normalised.
    let normal = wide_cross(wide_sub(b, a), wide_sub(c, a))?;
    let facing = wide_dot(d, normal)?;
    if facing >= 0 {
        return None;
    }
    // Negative while the origin is in front of the triangle's plane.
    let behind = wide_dot(a, normal)?;
    if behind > 0 {
        return None;
    }
    for (p, q) in [(a, b), (b, c), (c, a)] {
        if wide_dot(d, wide_cross(p, q)?)? > 0 {
            return None;
        }
    }
    Some(wide_ratio(-behind, -facing))
}

/// The part of the ray `o + d t`, `t` in `[0, max_t]`, inside `bounds`: the distances at
/// which it enters and leaves.
fn clip_to_box(o: Vec3, d: Vec3, max_t: Fixed, bounds: &Aabb) -> Option<(Fixed, Fixed)> {
    let (mut enter, mut leave) = (Fixed::ZERO, max_t);
    for (oc, dc, lo, hi) in [
        (o.x, d.x, bounds.min.x, bounds.max.x),
        (o.y, d.y, bounds.min.y, bounds.max.y),
        (o.z, d.z, bounds.min.z, bounds.max.z),
    ] {
        if dc == Fixed::ZERO {
            if oc < lo || oc > hi {
                return None;
            }
            continue;
        }
        let (near, far) = if dc > Fixed::ZERO {
            (div(lo - oc, dc), div(hi - oc, dc))
        } else {
            (div(hi - oc, dc), div(lo - oc, dc))
        };
        enter = enter.max(near);
        leave = leave.min(far);
        if enter > leave {
            return None;
        }
    }
    Some((enter, leave))
}

/// The first point where the ray from `origin` along `unit_dir` meets `shape` placed at
/// `pose`, within `max_distance`: the distance and the unit surface normal (world space,
/// facing the origin). A ray that starts inside a solid shape reports distance zero with
/// the normal `-unit_dir`. Mesh and height-field triangles are hit on their front only.
///
/// Total for any arguments: a negative `max_distance`, a direction with a component
/// beyond 2 in size, or coordinates too large to compute with report no hit; a zero
/// direction hits only what the origin is inside of. The work is bounded by the shape,
/// never by `max_distance`.
pub(crate) fn ray_shape(
    shape: &Shape,
    pose: &Transform3,
    origin: Vec3,
    unit_dir: Vec3,
    max_distance: Fixed,
) -> Option<(Fixed, Vec3)> {
    if max_distance < Fixed::ZERO {
        return None;
    }
    let mut o = pose.inverse_apply(origin);
    let d = pose.rotation.inverse_rotate(unit_dir);
    if d.x.abs() > MAX_DIRECTION || d.y.abs() > MAX_DIRECTION || d.z.abs() > MAX_DIRECTION {
        return None;
    }
    // Bring the ray up to the shape's box: the tests then see coordinates of the shape's
    // own size, and whatever lies beyond the box's far side is never visited.
    let mut start = Fixed::ZERO;
    let mut reach = max_distance;
    if !matches!(shape, Shape::Plane) {
        let near = shape.local_aabb().expanded(APPROACH);
        let (enter, leave) = clip_to_box(o, d, max_distance, &near)?;
        if enter > Fixed::ZERO {
            start = enter;
            o += d * enter;
            // Out-of-range arithmetic lands nowhere near the box; such a ray hits nothing.
            if !near.expanded(APPROACH).contains(o) {
                return None;
            }
        }
        reach = (leave - start).max(Fixed::ZERO);
    }
    let hit = match shape {
        Shape::Sphere { radius } => ray_sphere(o, d, Vec3::ZERO, *radius),
        Shape::Capsule {
            half_height,
            radius,
        } => {
            let up = Vec3::new(Fixed::ZERO, *half_height, Fixed::ZERO);
            if within_radius(o.x, o.z, *radius) && o.y.abs() <= *half_height {
                Some((Fixed::ZERO, -d))
            } else {
                nearer(
                    ray_tube(o, d, *half_height, *radius),
                    nearer(
                        ray_sphere(o, d, up, *radius),
                        ray_sphere(o, d, -up, *radius),
                    ),
                )
            }
        }
        Shape::Cylinder {
            half_height,
            radius,
        } => {
            if within_radius(o.x, o.z, *radius) && o.y.abs() <= *half_height {
                Some((Fixed::ZERO, -d))
            } else {
                let mut best = ray_tube(o, d, *half_height, *radius);
                if d.y != Fixed::ZERO {
                    // Only the cap facing the ray can be entered.
                    let cap = if d.y < Fixed::ZERO {
                        *half_height
                    } else {
                        -*half_height
                    };
                    let t = div(cap - o.y, d.y);
                    let (x, z) = (o.x + d.x * t, o.z + d.z * t);
                    if t >= Fixed::ZERO && within_radius(x, z, *radius + SEAM) {
                        let n = Vec3::new(
                            Fixed::ZERO,
                            if d.y < Fixed::ZERO {
                                Fixed::ONE
                            } else {
                                -Fixed::ONE
                            },
                            Fixed::ZERO,
                        );
                        best = nearer(best, Some((t, n)));
                    }
                }
                best
            }
        }
        Shape::Box { half_extents } => {
            let (mut enter, mut exit) = (Fixed::MIN, Fixed::MAX);
            let mut normal = -d;
            let mut miss = false;
            for axis in 0..3 {
                let (oc, dc, hc) = match axis {
                    0 => (o.x, d.x, half_extents.x),
                    1 => (o.y, d.y, half_extents.y),
                    _ => (o.z, d.z, half_extents.z),
                };
                if dc == Fixed::ZERO {
                    miss |= oc.abs() > hc;
                    continue;
                }
                let (near, far, sign) = if dc > Fixed::ZERO {
                    (div(-hc - oc, dc), div(hc - oc, dc), -Fixed::ONE)
                } else {
                    (div(hc - oc, dc), div(-hc - oc, dc), Fixed::ONE)
                };
                if near > enter {
                    enter = near;
                    normal = match axis {
                        0 => Vec3::new(sign, Fixed::ZERO, Fixed::ZERO),
                        1 => Vec3::new(Fixed::ZERO, sign, Fixed::ZERO),
                        _ => Vec3::new(Fixed::ZERO, Fixed::ZERO, sign),
                    };
                }
                exit = exit.min(far);
            }
            if miss || enter > exit || exit < Fixed::ZERO {
                None
            } else if enter <= Fixed::ZERO {
                Some((Fixed::ZERO, -d))
            } else {
                Some((enter, normal))
            }
        }
        Shape::Convex(hull) => {
            let (mut enter, mut exit) = (Fixed::MIN, Fixed::MAX);
            let mut normal = -d;
            let mut miss = false;
            for face in &hull.faces {
                let height = face.normal.dot(o) - face.offset;
                let rate = face.normal.dot(d);
                match rate.cmp(&Fixed::ZERO) {
                    core::cmp::Ordering::Equal => miss |= height > Fixed::ZERO,
                    core::cmp::Ordering::Less => {
                        let t = div(height, -rate);
                        if t > enter {
                            enter = t;
                            normal = face.normal;
                        }
                    }
                    core::cmp::Ordering::Greater => exit = exit.min(div(-height, rate)),
                }
            }
            if miss || enter > exit || exit < Fixed::ZERO {
                None
            } else if enter <= Fixed::ZERO {
                Some((Fixed::ZERO, -d))
            } else {
                Some((enter, normal))
            }
        }
        Shape::Plane => {
            if o.y <= Fixed::ZERO {
                Some((Fixed::ZERO, -d))
            } else if d.y < Fixed::ZERO {
                Some((div(o.y, -d.y), Vec3::Y))
            } else {
                None
            }
        }
        Shape::Mesh(mesh) => {
            let mut best: Option<(Fixed, Vec3)> = None;
            mesh.triangles_along(o, d, reach, |tri, limit| match ray_triangle(o, d, tri) {
                Some(t) if t <= limit && best.is_none_or(|(b, _)| t < b) => {
                    best = Some((t, tri.normal));
                    t
                }
                _ => limit,
            });
            best
        }
        Shape::HeightField(field) => field.ray(o, d, reach),
    };
    let (t, n) = hit?;
    let inside = t == Fixed::ZERO && start == Fixed::ZERO;
    let t = t + start;
    (t <= max_distance).then(|| {
        (
            t,
            if inside {
                -unit_dir
            } else {
                pose.rotation.rotate(n)
            },
        )
    })
}

/// Whether the world point `p` is inside (or on) the solid `shape` placed at `pose`.
/// Meshes and height fields have no inside. Total for any point: one too far away to
/// compute with is outside.
pub(crate) fn contains_point(shape: &Shape, pose: &Transform3, p: Vec3) -> bool {
    let q = pose.inverse_apply(p);
    match shape {
        Shape::Sphere { radius } => {
            let wide_q = wide(q);
            wide_dot(wide_q, wide_q).is_some_and(|s| s <= bits(*radius) * bits(*radius))
        }
        Shape::Capsule {
            half_height,
            radius,
        } => {
            let y = q.y.max(-*half_height).min(*half_height);
            let off = wide(q - Vec3::new(Fixed::ZERO, y, Fixed::ZERO));
            wide_dot(off, off).is_some_and(|s| s <= bits(*radius) * bits(*radius))
        }
        Shape::Cylinder {
            half_height,
            radius,
        } => q.y.abs() <= *half_height && within_radius(q.x, q.z, *radius),
        Shape::Box { half_extents } => {
            q.x.abs() <= half_extents.x
                && q.y.abs() <= half_extents.y
                && q.z.abs() <= half_extents.z
        }
        Shape::Convex(hull) => hull.faces.iter().all(|f| f.normal.dot(q) <= f.offset),
        Shape::Plane => q.y <= Fixed::ZERO,
        Shape::Mesh(_) | Shape::HeightField(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ConvexHull;
    use std::sync::Arc;

    fn cast(shape: &Shape, origin: Vec3, dir: Vec3) -> Option<(Fixed, Vec3)> {
        ray_shape(
            shape,
            &Transform3::IDENTITY,
            origin,
            dir,
            Fixed::from_int(10),
        )
    }

    #[test]
    fn a_ray_starting_inside_a_solid_hits_at_once_facing_back_along_itself() {
        let hull = ConvexHull::from_points(&[
            Vec3::ZERO,
            Vec3::from_ints(1, 0, 0),
            Vec3::from_ints(0, 1, 0),
            Vec3::from_ints(0, 0, 1),
        ])
        .unwrap();
        let shapes = [
            Shape::Sphere { radius: Fixed::ONE },
            Shape::Capsule {
                half_height: Fixed::ONE,
                radius: Fixed::HALF,
            },
            Shape::Cylinder {
                half_height: Fixed::ONE,
                radius: Fixed::HALF,
            },
            Shape::Convex(Arc::new(hull)),
        ];
        let inside = Vec3::new(
            Fixed::from_ratio(1, 8),
            Fixed::from_ratio(1, 8),
            Fixed::from_ratio(1, 8),
        );
        for shape in &shapes {
            assert_eq!(
                cast(shape, inside, Vec3::X),
                Some((Fixed::ZERO, -Vec3::X)),
                "{shape:?}"
            );
        }
    }

    #[test]
    fn a_ray_through_a_hulls_box_but_past_its_slanted_face_misses() {
        let hull = Shape::Convex(Arc::new(
            ConvexHull::from_points(&[
                Vec3::ZERO,
                Vec3::from_ints(1, 0, 0),
                Vec3::from_ints(0, 1, 0),
                Vec3::from_ints(0, 0, 1),
            ])
            .unwrap(),
        ));
        let corner = Vec3::new(
            Fixed::from_ratio(9, 10),
            Fixed::from_ratio(9, 10),
            -Fixed::ONE,
        );
        assert_eq!(cast(&hull, corner, Vec3::Z), None, "x + y > 1 is outside");
        let through = Vec3::new(
            Fixed::from_ratio(1, 10),
            Fixed::from_ratio(1, 10),
            -Fixed::ONE,
        );
        let (t, n) = cast(&hull, through, Vec3::Z).unwrap();
        assert_eq!(
            (t, n),
            (Fixed::ONE, -Vec3::Z),
            "enters through the z = 0 face"
        );
    }

    #[test]
    fn rays_outside_the_contract_hit_nothing() {
        let ball = Shape::Sphere { radius: Fixed::ONE };
        let origin = Vec3::from_ints(-5, 0, 0);
        assert!(ray_shape(&ball, &Transform3::IDENTITY, origin, Vec3::X, -Fixed::ONE).is_none());
        let long = Vec3::from_ints(3, 0, 0);
        assert!(
            cast(&ball, origin, long).is_none(),
            "direction beyond 2 in size"
        );
    }

    #[test]
    fn a_wide_ratio_keeps_its_value_when_shortened_and_saturates_when_it_cannot() {
        let big = 1i128 << 115;
        assert_eq!(wide_ratio(3 * big, big), Fixed::from_int(3));
        // The denominator vanishes when brought down to the working width: the ratio is
        // beyond any `Fixed`, so it saturates with the numerator's sign.
        assert_eq!(wide_ratio(1i128 << 120, 1), Fixed::MAX);
        assert_eq!(wide_ratio(-(1i128 << 120), 1), Fixed::MIN);
    }
}
