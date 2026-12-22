//! Mass properties of each shape: mass, centre of mass and rotational
//! inertia.
//!
//! Every shape with an area is a convex core grown by a radius (a circle is
//! a point grown by its radius, a capsule a segment), so one routine
//! integrates them all exactly: the core polygon as a fan of triangles, a
//! rectangle of the radius's width along each edge, and a circular sector
//! at each corner whose angles sum to a full turn. The integrals are summed
//! at full width with 32 fractional bits and rounded once at the end, so a
//! centimetre-scale shape keeps its inertia and a large one cannot
//! overflow.

use renew_fixed::{Fine, Fixed, Vec2};

use crate::geometry::{Geometry, MAX_POLYGON_VERTICES, MassData};
use crate::math::{round_shift, sat64, tau};

/// Raw `Fixed` bits widened.
#[inline]
fn raw(value: Fixed) -> i128 {
    i128::from(value.to_bits())
}

/// `numerator / denominator` rounded to nearest, ties away from zero, for a
/// positive denominator.
#[inline]
fn div_round(numerator: i128, denominator: i128) -> i128 {
    let half = denominator / 2;
    if numerator >= 0 {
        numerator.saturating_add(half) / denominator
    } else {
        -(numerator.saturating_neg().saturating_add(half) / denominator)
    }
}

/// `a · b` shifted down by `shift` bits, rounded.
#[inline]
fn mul_shift(a: i128, b: i128, shift: u32) -> i128 {
    round_shift(a.saturating_mul(b), shift)
}

/// Area integrals of a region about a reference point, each with 32
/// fractional bits: the area (m²), the first moment (m³) and the polar
/// second moment (m⁴).
#[derive(Clone, Copy, Debug, Default)]
struct Integrals {
    area: i128,
    moment_x: i128,
    moment_y: i128,
    polar: i128,
}

impl Integrals {
    fn add(&mut self, other: Self) {
        self.area = self.area.saturating_add(other.area);
        self.moment_x = self.moment_x.saturating_add(other.moment_x);
        self.moment_y = self.moment_y.saturating_add(other.moment_y);
        self.polar = self.polar.saturating_add(other.polar);
    }

    /// The mass data of this region at `density` (kg/m²), the integrals
    /// having been taken about `origin`.
    fn finish(self, density: Fixed, origin: Vec2) -> MassData {
        let fine = self.finish_fine(density, origin);
        MassData {
            mass: fine.mass.to_fixed(),
            center: fine.center,
            rotational_inertia: fine.inertia.to_fixed(),
        }
    }

    /// [`Integrals::finish`] with the mass and inertia kept at 32
    /// fractional bits.
    fn finish_fine(self, density: Fixed, origin: Vec2) -> FineMass {
        let density = raw(density.max(Fixed::ZERO));
        if self.area <= 0 || density == 0 {
            return FineMass {
                mass: Fine::ZERO,
                center: origin,
                inertia: Fine::ZERO,
            };
        }
        let mass = Fine::from_bits(sat64(mul_shift(density, self.area, 16)));
        let offset = Vec2::new(
            Fixed::from_bits(sat64(div_round(
                self.moment_x.saturating_mul(1 << 16),
                self.area,
            ))),
            Fixed::from_bits(sat64(div_round(
                self.moment_y.saturating_mul(1 << 16),
                self.area,
            ))),
        );
        // Parallel axis theorem without forming the rounded centre:
        // J_c = J_o − |M|² / A.
        let moment_sq = self
            .moment_x
            .saturating_mul(self.moment_x)
            .saturating_add(self.moment_y.saturating_mul(self.moment_y));
        let polar = self
            .polar
            .saturating_sub(div_round(moment_sq, self.area))
            .max(0);
        FineMass {
            mass,
            center: origin + offset,
            inertia: Fine::from_bits(sat64(mul_shift(density, polar, 16))),
        }
    }
}

/// Mass properties with the mass and inertia at 32 fractional bits, for
/// the solver: the inertia of a 10 cm box at density 1 is 1.7e-5 kg·m²,
/// about one raw unit of a `Fixed`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FineMass {
    /// kg.
    pub mass: Fine,
    /// Centre of mass, body frame.
    pub center: Vec2,
    /// About the centre of mass, kg·m².
    pub inertia: Fine,
}

/// The integrals of the convex counter-clockwise core `vertices` grown by
/// `radius`, about `origin`. One vertex is a disc, two a capsule.
fn rounded_integrals(vertices: &[Vec2], radius: Fixed, origin: Vec2) -> Integrals {
    let n = vertices.len();
    let mut total = Integrals::default();
    if n == 0 {
        return total;
    }
    let r = raw(radius.max(Fixed::ZERO));
    let r2 = r * r; // Q32
    let rel = |i: usize| vertices[i] - origin;

    // The core polygon, as a fan of triangles from the origin. Signed, so
    // the origin may lie anywhere.
    if n >= 3 {
        let (mut area2, mut m6x, mut m6y, mut i12) = (0i128, 0i128, 0i128, 0i128);
        for i in 0..n {
            let a = rel(i);
            let b = rel(if i + 1 < n { i + 1 } else { 0 });
            let (ax, ay, bx, by) = (raw(a.x), raw(a.y), raw(b.x), raw(b.y));
            let d = ax * by - ay * bx; // twice the triangle's area, Q32
            area2 += d;
            m6x = m6x.saturating_add(d.saturating_mul(ax + bx));
            m6y = m6y.saturating_add(d.saturating_mul(ay + by));
            let second = ax * ax + ax * bx + bx * bx + ay * ay + ay * by + by * by;
            i12 = i12.saturating_add(d.saturating_mul(second));
        }
        total.add(Integrals {
            area: div_round(area2, 2),
            moment_x: div_round(m6x, 6 << 16),
            moment_y: div_round(m6y, 6 << 16),
            polar: div_round(i12, 12i128 << 32),
        });
    }
    if r == 0 {
        return total;
    }

    // A rectangle of width `radius` outside each edge. With `e` the edge,
    // `L` its length and `m` its midpoint: area L·r, first moment
    // L·r·m + r²/2·perp(e), polar moment L·r·(L²/12 + r²/3 + |m|²) +
    // r²·(m · perp(e)), where perp(e) = L·n is the unnormalised outward
    // normal.
    let mut edge_starts = [0usize; MAX_POLYGON_VERTICES];
    let mut edge_normals = [Vec2::ZERO; MAX_POLYGON_VERTICES];
    let mut edge_vectors = [Vec2::ZERO; MAX_POLYGON_VERTICES];
    let mut edges = 0usize;
    if n >= 2 {
        for i in 0..n.min(MAX_POLYGON_VERTICES) {
            let a = rel(i);
            let b = rel(if i + 1 < n { i + 1 } else { 0 });
            let e = b - a;
            let (ex, ey) = (raw(e.x), raw(e.y));
            let len2 = ex * ex + ey * ey; // Q32
            if len2 == 0 {
                continue;
            }
            let length = (len2.unsigned_abs() << 32).isqrt() as i128; // Q32
            let area = mul_shift(length, r, 16); // Q32
            let (mx2, my2) = (raw(a.x) + raw(b.x), raw(a.y) + raw(b.y)); // twice the midpoint
            let (px, py) = (ey, -ex);
            let bracket = len2 + 4 * r2 + 3 * div_round(mx2 * mx2 + my2 * my2, 4);
            let m_dot_perp2 = mx2 * px + my2 * py; // twice m · perp(e), Q32
            total.add(Integrals {
                area,
                moment_x: mul_shift(area, mx2, 17).saturating_add(mul_shift(r2, px, 17)),
                moment_y: mul_shift(area, my2, 17).saturating_add(mul_shift(r2, py, 17)),
                polar: div_round(area.saturating_mul(bracket), 12i128 << 32)
                    .saturating_add(mul_shift(r2, m_dot_perp2, 33)),
            });
            edge_starts[edges] = i;
            edge_normals[edges] = Vec2::new(e.y, -e.x).normalize().unwrap_or(Vec2::X);
            edge_vectors[edges] = e;
            edges += 1;
        }
    }

    // A circular sector at each corner, spanning the turn between the
    // normals of the edges that meet there; the turns sum to one full turn,
    // so the sectors make up exactly one disc. About its apex a sector of
    // angle θ has area θr²/2, first moment r³/3·(Δn.y, −Δn.x) and polar
    // moment θr⁴/4, where Δn is the change of normal across the corner.
    let tau_q32 = i128::from(tau().to_bits());
    let r3 = r2 * r; // Q48
    let r4 = round_shift(r2.saturating_mul(r2), 32); // Q32
    let corners = edges.max(1);
    let mut turn_left: i128 = 1 << 32; // binary angle units in a full turn
    for k in 0..corners {
        let (apex_index, turn_units, delta_n) = if edges == 0 {
            (0, turn_left, Vec2::ZERO)
        } else {
            let prev = if k == 0 { edges - 1 } else { k - 1 };
            let units = if k + 1 == corners {
                // The last corner takes what is left of the full turn, so
                // the corners sum to a disc exactly.
                turn_left
            } else {
                i128::from(
                    edge_vectors[prev]
                        .signed_angle_to(edge_vectors[k])
                        .signed_bits()
                        .max(0),
                )
            };
            (edge_starts[k], units, edge_normals[k] - edge_normals[prev])
        };
        let turn_units = turn_units.clamp(0, turn_left);
        turn_left -= turn_units;
        let theta = round_shift(turn_units * tau_q32, 32); // radians, Q32
        let w = rel(apex_index);
        let (wx, wy) = (raw(w.x), raw(w.y));
        let area = mul_shift(theta, r2, 33); // Q32
        let (dx, dy) = (raw(delta_n.x), raw(delta_n.y));
        let w_dot = wx * dy - wy * dx; // w · (Δn.y, −Δn.x), Q32
        total.add(Integrals {
            area,
            moment_x: mul_shift(area, wx, 16)
                .saturating_add(div_round(r3.saturating_mul(dy), 3i128 << 32)),
            moment_y: mul_shift(area, wy, 16)
                .saturating_sub(div_round(r3.saturating_mul(dx), 3i128 << 32)),
            polar: mul_shift(theta, r4, 34)
                .saturating_add(div_round(
                    r3.saturating_mul(w_dot).saturating_mul(2),
                    3i128 << 48,
                ))
                .saturating_add(mul_shift(area, wx * wx + wy * wy, 32)),
        });
    }
    total
}

impl Geometry {
    /// The mass, centre of mass and rotational inertia of this geometry at
    /// `density`, in kilograms per square metre (a negative density counts
    /// as zero).
    ///
    /// The mass is in kilograms, the centre in the body's local frame in
    /// metres, and the rotational inertia in kg·m² about that centre. The
    /// results are exact to the final rounding: a capsule is its rectangle
    /// plus two half discs, and a rounded polygon is its core plus a
    /// rectangle along each edge plus a circular sector at each corner.
    /// Segments and chain segments have no area and so no mass.
    #[must_use]
    pub fn mass_data(&self, density: Fixed) -> MassData {
        match self.integrals() {
            Some((integrals, origin)) => integrals.finish(density, origin),
            None => MassData::default(),
        }
    }

    /// [`Geometry::mass_data`] with the mass and inertia at 32 fractional
    /// bits.
    pub(crate) fn mass_fine(&self, density: Fixed) -> FineMass {
        match self.integrals() {
            Some((integrals, origin)) => integrals.finish_fine(density, origin),
            None => FineMass::default(),
        }
    }

    fn integrals(&self) -> Option<(Integrals, Vec2)> {
        match self {
            Self::Circle(c) => Some((rounded_integrals(&[c.center], c.radius, c.center), c.center)),
            Self::Capsule(c) => {
                let origin = c.center1 + (c.center2 - c.center1) * Fixed::HALF;
                Some((
                    rounded_integrals(&[c.center1, c.center2], c.radius, origin),
                    origin,
                ))
            }
            Self::Polygon(p) => {
                let origin = p.centroid;
                Some((rounded_integrals(p.vertices(), p.radius, origin), origin))
            }
            Self::Segment(_) | Self::ChainSegment(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{Capsule, Circle, Polygon, Segment};
    use renew_fixed::Angle;

    fn close(actual: Fixed, expected: Fixed, tolerance_raw: i64) {
        assert!(
            (actual - expected).abs() <= Fixed::from_bits(tolerance_raw),
            "{actual:?} is not within {tolerance_raw} raw of {expected:?}"
        );
    }

    #[test]
    fn mass_of_unit_box() {
        let g = Geometry::Polygon(Polygon::new_box(Fixed::HALF, Fixed::HALF));
        let m = g.mass_data(Fixed::ONE);
        assert_eq!(m.mass, Fixed::ONE);
        assert_eq!(m.center, Vec2::ZERO);
        close(m.rotational_inertia, Fixed::from_ratio(1, 6), 1);
    }

    #[test]
    fn mass_of_offset_turned_box_is_about_its_centre() {
        let center = Vec2::from_ints(3, -2);
        let p = Polygon::new_offset_box(Fixed::ONE, Fixed::HALF, center, Angle::from_degrees(30));
        let m = Geometry::Polygon(p).mass_data(Fixed::from_int(2));
        // 2 x 1 box, density 2: mass 4, I = m (w² + h²) / 12 = 4 · 5 / 12.
        close(m.mass, Fixed::from_int(4), 2);
        close(m.center.x, center.x, 2);
        close(m.center.y, center.y, 2);
        close(m.rotational_inertia, Fixed::from_ratio(5, 3), 4);
    }

    #[test]
    fn mass_of_circle() {
        let g = Geometry::Circle(Circle::new(Fixed::from_int(2)).at(Vec2::from_ints(1, 1)));
        let m = g.mass_data(Fixed::ONE);
        // π r² = 4π; I = m r² / 2 = 8π.
        close(m.mass, Fixed::PI * Fixed::from_int(4), 4);
        assert_eq!(m.center, Vec2::from_ints(1, 1));
        close(m.rotational_inertia, Fixed::PI * Fixed::from_int(8), 8);
    }

    #[test]
    fn mass_of_capsule() {
        let g = Geometry::Capsule(Capsule::horizontal(Fixed::ONE, Fixed::HALF));
        let m = g.mass_data(Fixed::ONE);
        // Rectangle 2 x 1 plus a disc of radius 0.5.
        close(m.mass, Fixed::from_milli(2785) + Fixed::from_bits(26), 2);
        assert_eq!(m.center, Vec2::ZERO);
        // Box 2·(2² + 1²)/12 plus two half discs moved out by the
        // semicircle centroid: 0.833333 + 1.216907.
        close(
            m.rotational_inertia,
            Fixed::from_milli(2050) + Fixed::from_bits(16),
            3,
        );
        // The same capsule upright has the same inertia.
        let upright = Geometry::Capsule(Capsule::vertical(Fixed::ONE, Fixed::HALF));
        let u = upright.mass_data(Fixed::ONE);
        assert_eq!(u.mass, m.mass);
        close(u.rotational_inertia, m.rotational_inertia, 1);
    }

    #[test]
    fn rounded_box_lies_between_core_and_bounds() {
        let core =
            Geometry::Polygon(Polygon::new_box(Fixed::HALF, Fixed::HALF)).mass_data(Fixed::ONE);
        let bounds = Geometry::Polygon(Polygon::new_box(
            Fixed::from_milli(600),
            Fixed::from_milli(600),
        ))
        .mass_data(Fixed::ONE);
        let rounded = Geometry::Polygon(Polygon::new_rounded_box(
            Fixed::HALF,
            Fixed::HALF,
            Fixed::from_milli(100),
        ))
        .mass_data(Fixed::ONE);
        // Area 1 + 4·0.1 + π·0.01.
        close(
            rounded.mass,
            Fixed::from_milli(1431) + Fixed::from_bits(27),
            2,
        );
        assert!(rounded.mass > core.mass && rounded.mass < bounds.mass);
        assert!(rounded.rotational_inertia > core.rotational_inertia);
        assert!(rounded.rotational_inertia < bounds.rotational_inertia);
        close(rounded.center.x, Fixed::ZERO, 1);
        close(rounded.center.y, Fixed::ZERO, 1);
    }

    #[test]
    fn rounded_two_point_polygon_matches_capsule() {
        let a = Vec2::from_ints(-1, 0);
        let b = Vec2::from_ints(1, 0);
        let poly =
            Geometry::Polygon(Polygon::from_convex_ccw(&[a, b], Fixed::HALF)).mass_data(Fixed::ONE);
        let capsule = Geometry::Capsule(Capsule::new(a, b, Fixed::HALF)).mass_data(Fixed::ONE);
        close(poly.mass, capsule.mass, 1);
        close(poly.rotational_inertia, capsule.rotational_inertia, 2);
    }

    #[test]
    fn small_box_keeps_its_inertia() {
        // A 1/32 m box at 8000 kg/m²: m = 7.8125 kg exactly, and
        // I = m · 2 / 32² / 12 = 0.0012716 kg·m², which is 83.3 raw units.
        let half = Fixed::from_ratio(1, 64);
        let g = Geometry::Polygon(Polygon::new_box(half, half));
        let m = g.mass_data(Fixed::from_int(8000));
        assert_eq!(m.mass, Fixed::from_bits(7 * 65_536 + 53_248));
        assert_eq!(m.rotational_inertia, Fixed::from_bits(83));
    }

    #[test]
    fn segments_have_no_mass() {
        let g = Geometry::Segment(Segment::new(Vec2::ZERO, Vec2::from_ints(1, 0)));
        assert_eq!(g.mass_data(Fixed::ONE), MassData::default());
    }

    #[test]
    fn empty_and_zero_density_shapes_are_massless() {
        let edge = Geometry::Segment(Segment::new(Vec2::ZERO, Vec2::X));
        assert_eq!(edge.mass_fine(Fixed::ONE).mass, Fine::ZERO);
        assert_eq!(rounded_integrals(&[], Fixed::HALF, Vec2::ZERO).area, 0);
        let circle = Geometry::Circle(Circle::new(Fixed::ONE).at(Vec2::X));
        let light = circle.mass_fine(Fixed::ZERO);
        assert_eq!(light.mass, Fine::ZERO);
        assert_eq!(light.inertia, Fine::ZERO);
        assert_eq!(light.center, Vec2::X);
    }
}
