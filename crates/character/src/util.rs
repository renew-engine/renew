//! Small vector helpers shared by the core and the movement layer.

use renew_fixed::{Angle, Fixed, Quat, Vec3};

/// Moves shorter than this on every axis are not attempted, metres.
pub(crate) const MIN_MOVE: Fixed = Fixed::from_bits(4);

/// Dot-product tolerance when testing a motion against blocking planes.
const CLIP_EPS: Fixed = Fixed::from_bits(3);

/// The part of `v` perpendicular to the unit vector `up`.
pub(crate) fn horizontal(v: Vec3, up: Vec3) -> Vec3 {
    v - up * v.dot(up)
}

/// `v / dt`, zero for a zero `dt`.
pub(crate) fn per_second(v: Vec3, dt: Fixed) -> Vec3 {
    Vec3::new(
        v.x.div_or_zero(dt),
        v.y.div_or_zero(dt),
        v.z.div_or_zero(dt),
    )
}

/// Whether every component of `v` is below [`MIN_MOVE`].
pub(crate) fn is_tiny(v: Vec3) -> bool {
    v.x.abs() <= MIN_MOVE && v.y.abs() <= MIN_MOVE && v.z.abs() <= MIN_MOVE
}

/// The signed rotation of `q` about the unit axis `up` (its twist), as an angle.
pub(crate) fn twist_angle(q: Quat, up: Vec3) -> Angle {
    let s = Vec3::new(q.x, q.y, q.z).dot(up);
    let half = Angle::atan2(s, q.w);
    Angle::from_bits(half.to_bits().wrapping_mul(2))
}

/// The motion closest to `v` that does not run into any of the unit `normals` (each a plane
/// through the origin that the motion must stay on the positive side of): `v` itself, else
/// `v` slid along one plane, else along the crease of two, else nothing.
pub(crate) fn clip_to_planes(v: Vec3, normals: &[Vec3]) -> Vec3 {
    let clear = |x: Vec3| normals.iter().all(|n| x.dot(*n) >= -CLIP_EPS);
    if clear(v) {
        return v;
    }
    for n in normals {
        let into = v.dot(*n);
        if into < -CLIP_EPS {
            let slid = v - *n * into;
            if clear(slid) {
                return slid;
            }
        }
    }
    for (i, a) in normals.iter().enumerate() {
        for b in &normals[i + 1..] {
            if let Some(crease) = a.cross_unit(*b) {
                let along = crease * v.dot(crease);
                if clear(along) {
                    return along;
                }
            }
        }
    }
    Vec3::ZERO
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipping_slides_along_one_wall_and_stops_in_a_corner() {
        let v = Vec3::new(Fixed::ONE, Fixed::ZERO, Fixed::ONE);
        let wall = Vec3::new(-Fixed::ONE, Fixed::ZERO, Fixed::ZERO);
        let slid = clip_to_planes(v, &[wall]);
        assert_eq!(slid, Vec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::ONE));
        let other = Vec3::new(Fixed::ZERO, Fixed::ZERO, -Fixed::ONE);
        assert_eq!(clip_to_planes(v, &[wall, other]), Vec3::ZERO);
        // Moving away from a plane is left alone.
        assert_eq!(clip_to_planes(-v, &[wall]), -v);
    }

    #[test]
    fn clipping_follows_the_crease_of_a_v() {
        // Two walls meeting in a V that opens toward -Z; the floor of the crease runs along Y.
        let a = Vec3::new(Fixed::ONE, Fixed::ZERO, -Fixed::ONE).unit_or(Vec3::X);
        let b = Vec3::new(-Fixed::ONE, Fixed::ZERO, -Fixed::ONE).unit_or(Vec3::X);
        let v = Vec3::new(Fixed::ZERO, Fixed::ONE, Fixed::ONE);
        let out = clip_to_planes(v, &[a, b]);
        assert_eq!(out.x, Fixed::ZERO);
        assert!(out.z.abs() <= Fixed::from_bits(4));
        assert!(out.y > Fixed::from_milli(990));
    }

    #[test]
    fn twist_reads_yaw_about_up() {
        let q = Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(30));
        let yaw = twist_angle(q, Vec3::Y);
        let err = (yaw - Angle::from_degrees(30)).signed_bits().abs();
        assert!(err < 1 << 18, "{err}");
        let neg = twist_angle(-q, Vec3::Y);
        assert!((neg - yaw).signed_bits().abs() < 1 << 18);
    }

    #[test]
    fn clipping_against_parallel_planes_and_a_closed_corner_stops_motion() {
        let v = -Vec3::X - Vec3::Y - Vec3::Z;
        assert_eq!(
            clip_to_planes(v, &[Vec3::X, Vec3::X, Vec3::Y, Vec3::Z]),
            Vec3::ZERO
        );
        assert_eq!(clip_to_planes(v, &[-Vec3::Z, Vec3::X, Vec3::Y]), -Vec3::Z);
    }
}
