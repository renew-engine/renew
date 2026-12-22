//! Swept queries: one shape translated against another (shape cast), and the
//! time of impact of two shapes that move and turn over a step.
//!
//! Both advance conservatively on the GJK distance: they never step past
//! the first time the shapes come within the target separation, and every
//! loop has an iteration cap. Fractions are carried at 32 fractional bits
//! while stepping, so a long sweep does not stall on the 2⁻¹⁶ resolution of
//! the reported fraction.

use renew_fixed::{Angle, Fine, Fixed, Rot2, Vec2};

use crate::distance::{DistanceInput, SimplexCache, shape_distance, support};
use crate::geometry::{MAX_POLYGON_VERTICES, ShapeProxy};
use crate::math::{Xf, radians_to_angle, round_shift, sat64};

/// The linear slop a shape cast aims to stop short of contact by: 0.005 m.
pub(crate) const LINEAR_SLOP: Fixed = Fixed::from_milli(5);

/// Most distance evaluations a shape cast takes.
const MAX_CAST_ITERATIONS: u32 = 20;

/// Most separating axes a time-of-impact query tries.
const MAX_TOI_ITERATIONS: u32 = 20;

/// Most steps of the one-dimensional root finder per axis.
const MAX_ROOT_ITERATIONS: u32 = 50;

/// A shape B translated against a shape A.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ShapeCastInput {
    pub proxy_a: ShapeProxy,
    pub proxy_b: ShapeProxy,
    pub xf_a: Xf,
    pub xf_b: Xf,
    /// How far B moves, world frame.
    pub translation_b: Vec2,
    /// The fraction of the translation to consider, usually one.
    pub max_fraction: Fixed,
    /// Lets a cast that starts within the target separation still advance
    /// by up to the linear slop instead of reporting a hit at once, provided
    /// the cores are more than twice the slop apart; a mover resting against
    /// a wall can then slide along it.
    pub can_encroach: bool,
}

/// The result of a shape cast.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct CastOutput {
    /// Unit normal on A's surface pointing toward B at impact, world frame.
    pub normal: Vec2,
    /// The contact point at impact, world frame.
    pub point: Vec2,
    /// The fraction of the translation travelled before impact.
    pub fraction: Fixed,
    pub iterations: u32,
    pub hit: bool,
}

/// `d · fraction` for a Q32 fraction, rounded once.
fn advance_q32(d: Vec2, fraction: i128) -> Vec2 {
    let s = |c: Fixed| Fixed::from_bits(sat64(round_shift(i128::from(c.to_bits()) * fraction, 32)));
    Vec2::new(s(d.x), s(d.y))
}

/// The midpoint of the two rounded surfaces at the closest points.
fn contact_point(pa: Vec2, pb: Vec2, normal: Vec2, ra: Fixed, rb: Fixed) -> Vec2 {
    let c1 = pa + normal * ra;
    let c2 = pb - normal * rb;
    c1 + (c2 - c1) * Fixed::HALF
}

/// Sweeps B along `translation_b` against A and reports the first fraction
/// at which the rounded shapes come within the linear slop of touching (or
/// overlap by the slop, for shapes rounded by more than twice the slop).
///
/// A start that already touches reports a hit at fraction zero, with the
/// GJK normal when the cores are apart and the direction opposing the
/// translation when they overlap. A sweep that has not reached the target
/// after the iteration cap (a long graze) reports no hit.
pub(crate) fn shape_cast(input: &ShapeCastInput) -> CastOutput {
    cast_with_limit(input, MAX_CAST_ITERATIONS)
}

fn cast_with_limit(input: &ShapeCastInput, max_iterations: u32) -> CastOutput {
    let mut output = CastOutput {
        fraction: input.max_fraction,
        ..CastOutput::default()
    };
    let xf_a = input.xf_a;
    // B in A's frame, so the sweep is a pure translation there.
    let rel = xf_a.inv_mul(&input.xf_b);
    let mut proxy_b = input.proxy_b;
    let nb = proxy_b.count.min(MAX_POLYGON_VERTICES);
    for p in &mut proxy_b.points[..nb] {
        *p = rel.apply(*p);
    }
    let (ra, rb) = (input.proxy_a.radius, proxy_b.radius);
    let delta = xf_a.inv_rotate(input.translation_b);
    let slop = LINEAR_SLOP;
    let mut target = (ra + rb - slop).max(slop);
    let tolerance = Fixed::from_bits(slop.to_bits() / 4);
    let max_q32 = i128::from(input.max_fraction.to_bits()) << 16;

    let mut cache = SimplexCache::default();
    let mut query = DistanceInput {
        proxy_a: input.proxy_a,
        proxy_b,
        xf_a: Xf::IDENTITY,
        xf_b: Xf::IDENTITY,
        use_radii: false,
    };
    let mut alpha: i128 = 0;
    for iteration in 0..max_iterations {
        output.iterations += 1;
        let d = shape_distance(&query, &mut cache);
        if d.distance < target + tolerance {
            if iteration == 0 && input.can_encroach && d.distance > slop * Fixed::TWO {
                target = d.distance - slop;
            } else {
                let normal = if d.normal == Vec2::ZERO {
                    (-delta).normalize().unwrap_or(Vec2::ZERO)
                } else {
                    d.normal
                };
                output.hit = true;
                output.fraction = Fixed::from_bits(sat64(alpha >> 16));
                output.normal = xf_a.rotate(normal);
                output.point = xf_a.apply(contact_point(d.point_a, d.point_b, normal, ra, rb));
                return output;
            }
        }
        // Moving apart or sideways: nothing ahead.
        let approach = delta.dot_wide(d.normal).to_bits();
        if approach >= 0 {
            return output;
        }
        // The cores close at most `-approach` per unit fraction, so this
        // step cannot pass the target. Floored, and at least one unit so the
        // sweep always advances.
        let gap = i128::from((d.distance - target).to_bits());
        alpha += ((gap << 48) / -approach).max(1);
        if alpha >= max_q32 {
            return output;
        }
        query.xf_b = Xf::new(advance_q32(delta, alpha), Angle::ZERO);
    }
    output
}

/// The motion of a body over a step: its centre of mass moves in a straight
/// line while it turns at a constant rate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sweep {
    /// The centre of mass in the body's frame.
    pub local_center: Vec2,
    /// World centre of mass at the start of the step.
    pub c1: Vec2,
    /// World centre of mass at the end of the step.
    pub c2: Vec2,
    /// The body's angle at the start.
    pub a1: Angle,
    /// Radians turned over the step, counter-clockwise positive.
    pub delta_angle: Fine,
}

impl Sweep {
    /// The pose of the body origin at fraction `t` of the step.
    pub(crate) fn transform_at(&self, t: Fixed) -> Xf {
        let center = self.c1 + (self.c2 - self.c1) * t;
        let angle = self.a1 + radians_to_angle(self.delta_angle.scale(t));
        let q = Rot2::from_angle(angle);
        Xf {
            p: center - q.rotate(self.local_center),
            angle,
            q,
        }
    }
}

/// Two swept shapes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ToiInput {
    pub proxy_a: ShapeProxy,
    pub proxy_b: ShapeProxy,
    pub sweep_a: Sweep,
    pub sweep_b: Sweep,
    /// The fraction of the sweep to consider, usually one.
    pub max_fraction: Fixed,
}

/// How a time-of-impact query ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ToiState {
    /// The iteration caps were reached; the fraction is safe but early.
    Failed,
    /// The cores overlap at the start.
    Overlapped,
    /// The shapes reach the target separation at the fraction.
    Hit,
    /// The shapes stay apart over the whole sweep.
    Separated,
}

/// The result of a time-of-impact query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ToiOutput {
    pub state: ToiState,
    pub fraction: Fixed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Axis {
    /// Between two points; the axis is fixed in the world.
    Points,
    /// Along a face normal of A, fixed in A's frame.
    FaceA,
    /// Along a face normal of B, fixed in B's frame.
    FaceB,
}

/// The separation of the two shapes along an axis chosen from the closest
/// features at the start of a sub-sweep, as a function of time.
struct Separation<'a> {
    a: &'a [Vec2],
    b: &'a [Vec2],
    sweep_a: Sweep,
    sweep_b: Sweep,
    kind: Axis,
    axis: Vec2,
    local_point: Vec2,
}

impl<'a> Separation<'a> {
    fn new(
        cache: SimplexCache,
        a: &'a [Vec2],
        b: &'a [Vec2],
        sweep_a: Sweep,
        sweep_b: Sweep,
        t: Fixed,
    ) -> Self {
        let xf_a = sweep_a.transform_at(t);
        let xf_b = sweep_b.transform_at(t);
        let pick = |points: &[Vec2], i: u8| points[usize::from(i).min(points.len() - 1)];
        let mut f = Self {
            a,
            b,
            sweep_a,
            sweep_b,
            kind: Axis::Points,
            axis: Vec2::X,
            local_point: Vec2::ZERO,
        };
        let face = |p1: Vec2, p2: Vec2| {
            let e = p2 - p1;
            Vec2::new(e.y, -e.x).normalize()
        };
        if cache.count >= 2 && cache.index_a[0] == cache.index_a[1] {
            let (b1, b2) = (pick(b, cache.index_b[0]), pick(b, cache.index_b[1]));
            if let Some(axis) = face(b1, b2) {
                f.kind = Axis::FaceB;
                f.local_point = b1 + (b2 - b1) * Fixed::HALF;
                let normal = xf_b.rotate(axis);
                let pb = xf_b.apply(f.local_point);
                let pa = xf_a.apply(pick(a, cache.index_a[0]));
                f.axis = if (pa - pb).dot(normal) < Fixed::ZERO {
                    -axis
                } else {
                    axis
                };
                return f;
            }
        } else if cache.count >= 2 {
            let (a1, a2) = (pick(a, cache.index_a[0]), pick(a, cache.index_a[1]));
            if let Some(axis) = face(a1, a2) {
                f.kind = Axis::FaceA;
                f.local_point = a1 + (a2 - a1) * Fixed::HALF;
                let normal = xf_a.rotate(axis);
                let pa = xf_a.apply(f.local_point);
                let pb = xf_b.apply(pick(b, cache.index_b[0]));
                f.axis = if (pb - pa).dot(normal) < Fixed::ZERO {
                    -axis
                } else {
                    axis
                };
                return f;
            }
        }
        let pa = xf_a.apply(pick(a, cache.index_a[0]));
        let pb = xf_b.apply(pick(b, cache.index_b[0]));
        f.axis = (pb - pa).normalize().unwrap_or(Vec2::X);
        f
    }

    /// The deepest pair of points along the axis at `t`, and their
    /// separation.
    fn find_min(&self, t: Fixed) -> (usize, usize, Fixed) {
        let xf_a = self.sweep_a.transform_at(t);
        let xf_b = self.sweep_b.transform_at(t);
        match self.kind {
            Axis::Points => {
                let ia = support(self.a, xf_a.inv_rotate(self.axis));
                let ib = support(self.b, xf_b.inv_rotate(-self.axis));
                let s = (xf_b.apply(self.b[ib]) - xf_a.apply(self.a[ia])).dot(self.axis);
                (ia, ib, s)
            }
            Axis::FaceA => {
                let normal = xf_a.rotate(self.axis);
                let ib = support(self.b, xf_b.inv_rotate(-normal));
                let s = (xf_b.apply(self.b[ib]) - xf_a.apply(self.local_point)).dot(normal);
                (0, ib, s)
            }
            Axis::FaceB => {
                let normal = xf_b.rotate(self.axis);
                let ia = support(self.a, xf_a.inv_rotate(-normal));
                let s = (xf_a.apply(self.a[ia]) - xf_b.apply(self.local_point)).dot(normal);
                (ia, 0, s)
            }
        }
    }

    /// The separation of a given pair of points along the axis at `t`.
    fn evaluate(&self, ia: usize, ib: usize, t: Fixed) -> Fixed {
        let xf_a = self.sweep_a.transform_at(t);
        let xf_b = self.sweep_b.transform_at(t);
        match self.kind {
            Axis::Points => (xf_b.apply(self.b[ib]) - xf_a.apply(self.a[ia])).dot(self.axis),
            Axis::FaceA => {
                let normal = xf_a.rotate(self.axis);
                (xf_b.apply(self.b[ib]) - xf_a.apply(self.local_point)).dot(normal)
            }
            Axis::FaceB => {
                let normal = xf_b.rotate(self.axis);
                (xf_a.apply(self.a[ia]) - xf_b.apply(self.local_point)).dot(normal)
            }
        }
    }
}

/// The first fraction of the sweeps at which the shapes come within the
/// target separation, `total radius + linear_slop` (the surfaces a slop
/// apart, so the contact that follows is speculative and stops the body
/// rigidly rather than as an overlap), to within a quarter of the slop:
/// conservative advancement on separating axes, each solved by a mix of
/// bisection and the secant rule.
///
/// Turning is followed through the sweeps, so a spinning bar is caught
/// before it swings through a wall. When the reported fraction cannot be
/// refined further at the fraction's resolution, the last fraction known
/// to be clear is reported as the hit.
pub(crate) fn time_of_impact(input: &ToiInput, linear_slop: Fixed) -> ToiOutput {
    impact_with_limits(input, linear_slop, MAX_TOI_ITERATIONS, MAX_ROOT_ITERATIONS)
}

fn impact_with_limits(
    input: &ToiInput,
    linear_slop: Fixed,
    max_iterations: u32,
    root_iterations: u32,
) -> ToiOutput {
    let t_max = input.max_fraction;
    let na = input.proxy_a.count.clamp(1, MAX_POLYGON_VERTICES);
    let nb = input.proxy_b.count.clamp(1, MAX_POLYGON_VERTICES);
    let a = &input.proxy_a.points[..na];
    let b = &input.proxy_b.points[..nb];
    let total_radius = input.proxy_a.radius + input.proxy_b.radius;
    let slop = linear_slop.max(Fixed::EPSILON);
    let target = total_radius + slop;
    let tolerance = Fixed::from_bits(slop.to_bits() / 4).max(Fixed::EPSILON);

    let mut cache = SimplexCache::default();
    let mut query = DistanceInput {
        proxy_a: input.proxy_a,
        proxy_b: input.proxy_b,
        xf_a: Xf::IDENTITY,
        xf_b: Xf::IDENTITY,
        use_radii: false,
    };
    let mut t1 = Fixed::ZERO;
    let done = |state, fraction| ToiOutput { state, fraction };
    for _ in 0..max_iterations {
        query.xf_a = input.sweep_a.transform_at(t1);
        query.xf_b = input.sweep_b.transform_at(t1);
        let d = shape_distance(&query, &mut cache);
        if d.distance <= Fixed::ZERO {
            return done(ToiState::Overlapped, Fixed::ZERO);
        }
        if d.distance < target + tolerance {
            return done(ToiState::Hit, t1);
        }

        let f = Separation::new(cache, a, b, input.sweep_a, input.sweep_b, t1);
        // Resolve the deepest points on this axis one after another until
        // the axis is clear at the end of the sweep or a root is found.
        let mut t2 = t_max;
        for _ in 0..MAX_POLYGON_VERTICES {
            let (ia, ib, s2) = f.find_min(t2);
            if s2 > target + tolerance {
                return done(ToiState::Separated, t_max);
            }
            if s2 > target - tolerance {
                t1 = t2;
                break;
            }
            let s1 = f.evaluate(ia, ib, t1);
            if s1 < target - tolerance {
                return done(ToiState::Failed, t1);
            }
            if s1 <= target + tolerance {
                return done(ToiState::Hit, t1);
            }
            // s(a1) > target > s(a2): find the crossing.
            let (mut a1, mut a2, mut s1, mut s2) = (t1, t2, s1, s2);
            let mut found = false;
            for k in 0..root_iterations {
                if a2 - a1 <= Fixed::EPSILON {
                    // No fraction between the two: the last clear one is
                    // the impact.
                    return done(ToiState::Hit, a1);
                }
                let t = if k & 1 == 1 {
                    a1 + (target - s1).mul_div(a2 - a1, s2 - s1)
                } else {
                    a1 + (a2 - a1) * Fixed::HALF
                };
                let s = f.evaluate(ia, ib, t);
                if (s - target).abs() < tolerance {
                    t2 = t;
                    found = true;
                    break;
                }
                if s > target {
                    a1 = t;
                    s1 = s;
                } else {
                    a2 = t;
                    s2 = s;
                }
            }
            if !found {
                // Do not treat the last clear sample on this axis as the
                // end of the sweep: other features can still cross it.
                return done(ToiState::Failed, t1);
            }
        }
    }
    done(ToiState::Failed, t1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::{Circle, Geometry, Polygon};

    fn v(x: i32, y: i32) -> Vec2 {
        Vec2::from_ints(x, y)
    }

    fn close(actual: Fixed, expected: Fixed, tolerance_raw: i64) {
        assert!(
            (actual - expected).abs() <= Fixed::from_bits(tolerance_raw),
            "{actual:?} is not within {tolerance_raw} raw of {expected:?}"
        );
    }

    fn still(at: Vec2) -> Sweep {
        Sweep {
            local_center: Vec2::ZERO,
            c1: at,
            c2: at,
            a1: Angle::ZERO,
            delta_angle: Fine::ZERO,
        }
    }

    fn cast(
        a: &Geometry,
        b: &Geometry,
        from: Vec2,
        translation: Vec2,
        can_encroach: bool,
    ) -> CastOutput {
        shape_cast(&ShapeCastInput {
            proxy_a: a.proxy(),
            proxy_b: b.proxy(),
            xf_a: Xf::IDENTITY,
            xf_b: Xf::new(from, Angle::ZERO),
            translation_b: translation,
            max_fraction: Fixed::ONE,
            can_encroach,
        })
    }

    #[test]
    fn circle_cast_into_box() {
        let wall = Geometry::Polygon(Polygon::new_box(Fixed::ONE, Fixed::ONE));
        let ball = Geometry::Circle(Circle::new(Fixed::HALF));
        let out = cast(&wall, &ball, v(-5, 0), v(10, 0), false);
        assert!(out.hit);
        // The centre stops at x = −1 − 0.495 (radius less the slop): 0.3505.
        close(
            out.fraction,
            Fixed::from_milli(350) + Fixed::from_bits(33),
            10,
        );
        close(out.normal.x, -Fixed::ONE, 1);
        close(out.point.x, -Fixed::ONE, 200);
        // Pointing away misses; stopping short misses.
        assert!(!cast(&wall, &ball, v(-5, 0), v(-10, 0), false).hit);
        assert!(!cast(&wall, &ball, v(-5, 0), v(3, 0), false).hit);
        // A glancing pass above the box misses.
        assert!(!cast(&wall, &ball, v(-5, 2), v(10, 0), false).hit);
    }

    #[test]
    fn cast_from_contact() {
        let floor = Geometry::Polygon(Polygon::new_box(Fixed::from_int(10), Fixed::ONE));
        let ball = Geometry::Circle(Circle::new(Fixed::HALF));
        // Resting at the cast's own stopping distance: a hit at once...
        let rest = Vec2::new(Fixed::ZERO, Fixed::ONE + Fixed::HALF - LINEAR_SLOP);
        let down = Vec2::new(Fixed::ZERO, -Fixed::ONE);
        let out = cast(&floor, &ball, rest, down, false);
        assert!(out.hit);
        assert_eq!(out.fraction, Fixed::ZERO);
        close(out.normal.y, Fixed::ONE, 1);
        // ...unless it may encroach, when it sinks by at most the slop.
        let out = cast(&floor, &ball, rest, down, true);
        assert!(out.hit);
        assert!(out.fraction > Fixed::ZERO && out.fraction <= LINEAR_SLOP + Fixed::from_bits(90));
        // Overlapping cores: a hit at zero against the motion.
        let inside = cast(
            &floor,
            &ball,
            v(0, 0),
            Vec2::new(Fixed::ONE, Fixed::ZERO),
            false,
        );
        assert!(inside.hit);
        assert_eq!(inside.fraction, Fixed::ZERO);
        assert_eq!(inside.normal, -Vec2::X);
    }

    #[test]
    fn fast_box_stops_before_thin_wall() {
        let wall = Geometry::Polygon(Polygon::new_box(Fixed::from_milli(50), Fixed::TWO));
        let bullet = Geometry::Polygon(Polygon::new_box(
            Fixed::from_milli(100),
            Fixed::from_milli(100),
        ));
        let mut sweep_b = still(v(-5, 0));
        sweep_b.c2 = v(5, 0);
        let input = ToiInput {
            proxy_a: wall.proxy(),
            proxy_b: bullet.proxy(),
            sweep_a: still(Vec2::ZERO),
            sweep_b,
            max_fraction: Fixed::ONE,
        };
        let out = time_of_impact(&input, LINEAR_SLOP);
        assert_eq!(out.state, ToiState::Hit);
        // Faces 0.005 apart when the centre is at −0.155: 0.4845.
        close(
            out.fraction,
            Fixed::from_milli(484) + Fixed::from_bits(33),
            12,
        );
        let x = sweep_b.transform_at(out.fraction).p.x;
        assert!(x + Fixed::from_milli(100) < -Fixed::from_milli(50));
    }

    #[test]
    fn spinning_bar_is_caught_by_box() {
        let bar = Geometry::Polygon(Polygon::new_box(Fixed::TWO, Fixed::from_milli(50)));
        let block = Geometry::Polygon(Polygon::new_box(Fixed::HALF, Fixed::HALF));
        let mut sweep_a = still(Vec2::ZERO);
        sweep_a.delta_angle = Fine::from_ratio(3, 2); // most of a quarter turn
        let input = ToiInput {
            proxy_a: bar.proxy(),
            proxy_b: block.proxy(),
            sweep_a,
            sweep_b: still(Vec2::new(Fixed::ZERO, Fixed::from_ratio(3, 2))),
            max_fraction: Fixed::ONE,
        };
        let out = time_of_impact(&input, LINEAR_SLOP);
        assert_eq!(out.state, ToiState::Hit);
        assert!(out.fraction > Fixed::HALF && out.fraction < Fixed::ONE);
        // At the reported fraction the cores are at the target separation.
        let d = shape_distance(
            &DistanceInput {
                proxy_a: input.proxy_a,
                proxy_b: input.proxy_b,
                xf_a: sweep_a.transform_at(out.fraction),
                xf_b: input.sweep_b.transform_at(out.fraction),
                use_radii: false,
            },
            &mut SimplexCache::default(),
        );
        close(d.distance, LINEAR_SLOP, 82);
    }

    #[test]
    fn passing_shapes_are_separated() {
        let block = Geometry::Polygon(Polygon::new_box(Fixed::HALF, Fixed::HALF));
        let mut sweep_b = still(v(-5, 3));
        sweep_b.c2 = v(5, 3);
        let input = ToiInput {
            proxy_a: block.proxy(),
            proxy_b: block.proxy(),
            sweep_a: still(Vec2::ZERO),
            sweep_b,
            max_fraction: Fixed::ONE,
        };
        let out = time_of_impact(&input, LINEAR_SLOP);
        assert_eq!(out.state, ToiState::Separated);
        assert_eq!(out.fraction, Fixed::ONE);
    }

    /// A deterministic stream of test configurations.
    struct Stream(u64);

    impl Stream {
        fn next(&mut self) -> u32 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 33) as u32
        }

        /// Thousandths in `[low, high)`.
        fn milli(&mut self, low: i32, high: i32) -> Fixed {
            Fixed::from_milli(low + (self.next() % (high - low) as u32) as i32)
        }

        fn angle(&mut self) -> Angle {
            Angle::from_bits(self.next() << 1)
        }

        fn geometry(&mut self) -> Geometry {
            let r = self.milli(0, 300);
            match self.next() % 4 {
                0 => Geometry::Circle(Circle::new(self.milli(50, 600))),
                1 => Geometry::Capsule(crate::geometry::Capsule::horizontal(
                    self.milli(0, 800),
                    self.milli(50, 400),
                )),
                _ => loop {
                    let n = 3 + (self.next() % 6) as usize;
                    let points: Vec<Vec2> = (0..n)
                        .map(|_| Vec2::new(self.milli(-800, 800), self.milli(-800, 800)))
                        .collect();
                    if let Ok(p) = Polygon::from_points(&points, r) {
                        break Geometry::Polygon(p);
                    }
                },
            }
        }
    }

    fn core_distance(a: &Geometry, xa: Xf, b: &Geometry, xb: Xf) -> Fixed {
        shape_distance(
            &DistanceInput {
                proxy_a: a.proxy(),
                proxy_b: b.proxy(),
                xf_a: xa,
                xf_b: xb,
                use_radii: false,
            },
            &mut SimplexCache::default(),
        )
        .distance
    }

    fn target_of(a: &Geometry, b: &Geometry) -> Fixed {
        (a.proxy().radius + b.proxy().radius - LINEAR_SLOP).max(LINEAR_SLOP)
    }

    #[test]
    fn shape_cast_stops_at_the_target_on_random_shapes() {
        let mut stream = Stream(11);
        let tolerance = Fixed::from_bits(LINEAR_SLOP.to_bits() / 4);
        let mut hits = 0;
        for _ in 0..300 {
            let (a, b) = (stream.geometry(), stream.geometry());
            let xa = Xf::new(
                Vec2::new(stream.milli(-500, 500), stream.milli(-500, 500)),
                stream.angle(),
            );
            let dir = Vec2::from_angle(stream.angle());
            let side = dir.perpendicular() * stream.milli(-1500, 1500);
            let start = xa.p + dir * Fixed::from_int(6) + side;
            let translation = dir * Fixed::from_int(-12);
            let angle_b = stream.angle();
            let out = shape_cast(&ShapeCastInput {
                proxy_a: a.proxy(),
                proxy_b: b.proxy(),
                xf_a: xa,
                xf_b: Xf::new(start, angle_b),
                translation_b: translation,
                max_fraction: Fixed::ONE,
                can_encroach: false,
            });
            let target = target_of(&a, &b);
            let at = |t: Fixed| Xf::new(start + translation * t, angle_b);
            if out.hit {
                hits += 1;
                assert!(out.fraction > Fixed::ZERO && out.fraction < Fixed::ONE);
                let d = core_distance(&a, xa, &b, at(out.fraction));
                assert!(d >= target - Fixed::from_bits(4), "{d:?} below {target:?}");
                assert!(
                    d <= target + tolerance + Fixed::from_bits(24),
                    "{d:?} short of {target:?}"
                );
                close(out.normal.length(), Fixed::ONE, 4);
            } else {
                for k in 0..=32 {
                    let d = core_distance(&a, xa, &b, at(Fixed::from_ratio(k, 32)));
                    assert!(d >= target - tolerance, "missed a contact: {d:?} at {k}/32");
                }
            }
        }
        assert!(hits > 100, "too few hits: {hits}");
    }

    #[test]
    fn time_of_impact_never_tunnels_on_random_sweeps() {
        let mut stream = Stream(5);
        let tolerance = Fixed::from_bits(LINEAR_SLOP.to_bits() / 4);
        let (mut hits, mut separated) = (0, 0);
        for _ in 0..300 {
            let (a, b) = (stream.geometry(), stream.geometry());
            let c1 = Vec2::new(stream.milli(-500, 500), stream.milli(-500, 500));
            let sweep_a = Sweep {
                local_center: Vec2::new(stream.milli(-200, 200), stream.milli(-200, 200)),
                c1,
                c2: c1 + Vec2::new(stream.milli(-500, 500), stream.milli(-500, 500)),
                a1: stream.angle(),
                delta_angle: Fine::from_fixed(stream.milli(-1000, 1000)),
            };
            let dir = Vec2::from_angle(stream.angle());
            let start =
                c1 + dir * Fixed::from_int(6) + dir.perpendicular() * stream.milli(-1500, 1500);
            let sweep_b = Sweep {
                local_center: Vec2::new(stream.milli(-200, 200), stream.milli(-200, 200)),
                c1: start,
                c2: start - dir * Fixed::from_int(12),
                a1: stream.angle(),
                delta_angle: Fine::from_fixed(stream.milli(-1000, 1000)),
            };
            let input = ToiInput {
                proxy_a: a.proxy(),
                proxy_b: b.proxy(),
                sweep_a,
                sweep_b,
                max_fraction: Fixed::ONE,
            };
            let out = time_of_impact(&input, LINEAR_SLOP);
            let target = target_of(&a, &b);
            let at =
                |t: Fixed| core_distance(&a, sweep_a.transform_at(t), &b, sweep_b.transform_at(t));
            assert_ne!(
                out.state,
                ToiState::Overlapped,
                "the sweeps start six metres apart"
            );
            assert!(out.state != ToiState::Failed || at(out.fraction) > Fixed::ZERO);
            if out.state == ToiState::Hit {
                hits += 1;
                assert!(at(out.fraction) >= target - tolerance - Fixed::from_bits(4));
                for k in 0..16 {
                    let t = out.fraction * Fixed::from_ratio(k, 16);
                    assert!(at(t) > Fixed::ZERO, "overlap before the impact at {t:?}");
                }
            }
            if out.state == ToiState::Separated {
                separated += 1;
                for k in 0..=32 {
                    let t = Fixed::from_ratio(k, 32);
                    assert!(at(t) > Fixed::ZERO, "tunnelled at {t:?}");
                }
            }
        }
        assert!(
            hits > 80 && separated > 30,
            "hits {hits}, separated {separated}"
        );
    }

    #[test]
    fn overlapping_cores_and_sweeps_shorter_than_one_fraction() {
        let body = Geometry::Polygon(Polygon::new_box(Fixed::ONE, Fixed::ONE));
        let mut input = ToiInput {
            proxy_a: body.proxy(),
            proxy_b: body.proxy(),
            sweep_a: still(Vec2::ZERO),
            sweep_b: still(Vec2::ZERO),
            max_fraction: Fixed::ONE,
        };
        let overlap = time_of_impact(&input, LINEAR_SLOP);
        assert_eq!(overlap.state, ToiState::Overlapped);
        assert_eq!(overlap.fraction, Fixed::ZERO);
        input.sweep_b = still(v(4, 0));
        input.sweep_b.c2 = v(-500_000, 0);
        let fast = time_of_impact(&input, LINEAR_SLOP);
        assert_eq!(fast.state, ToiState::Hit);
        assert_eq!(fast.fraction, Fixed::ZERO);
    }

    #[test]
    fn iteration_caps_do_not_invent_contacts_or_advance_beyond_impact() {
        let proxy = Geometry::Circle(Circle::new(Fixed::HALF)).proxy();
        let short = cast_with_limit(
            &ShapeCastInput {
                proxy_a: proxy,
                proxy_b: proxy,
                xf_a: Xf::IDENTITY,
                xf_b: Xf::new(v(5, 0), Angle::ZERO),
                translation_b: v(-6, 0),
                max_fraction: Fixed::ONE,
                can_encroach: false,
            },
            1,
        );
        assert!(!short.hit);
        assert_eq!(short.iterations, 1);
        let mut input = ToiInput {
            proxy_a: proxy,
            proxy_b: proxy,
            sweep_a: still(Vec2::ZERO),
            sweep_b: still(v(5, 0)),
            max_fraction: Fixed::ONE,
        };
        input.sweep_b.c2 = v(-1, 0);
        let exact = time_of_impact(&input, LINEAR_SLOP);
        assert_eq!(exact.state, ToiState::Hit);
        for roots in [1, MAX_ROOT_ITERATIONS] {
            let early = impact_with_limits(&input, LINEAR_SLOP, 1, roots);
            assert_eq!(early.state, ToiState::Failed);
            assert!(early.fraction <= exact.fraction);
        }
    }

    #[test]
    fn rounded_projection_near_the_target_never_advances_into_overlap() {
        // For a large radius, quantizing the unit axis by one bit can
        // change its projection by more than the separation tolerance.
        let mut conservative = false;
        for i in 1..=64 {
            let start = v(1000, i);
            let slop = LINEAR_SLOP;
            let radius = start.length() - slop - Fixed::from_bits(slop.to_bits() / 4);
            let mut input = ToiInput {
                proxy_a: Geometry::Circle(Circle::new(radius - Fixed::ONE)).proxy(),
                proxy_b: Geometry::Circle(Circle::new(Fixed::ONE)).proxy(),
                sweep_a: still(Vec2::ZERO),
                sweep_b: still(start),
                max_fraction: Fixed::ONE,
            };
            input.sweep_b.c2 = Vec2::ZERO;
            let out = time_of_impact(&input, slop);
            assert!(matches!(out.state, ToiState::Hit | ToiState::Failed));
            assert_eq!(out.fraction, Fixed::ZERO);
            conservative |= out.state == ToiState::Failed;
        }
        assert!(conservative);
    }

    #[test]
    fn zero_length_cached_features_revert_to_a_point_axis() {
        let origin = [Vec2::ZERO; 2];
        for (index_a, index_b) in [([0, 0, 0], [0, 1, 0]), ([0, 1, 0], [0, 0, 0])] {
            let cache = SimplexCache {
                count: 2,
                index_a,
                index_b,
            };
            let sep = Separation::new(
                cache,
                &origin,
                &origin,
                still(Vec2::ZERO),
                still(v(2, 0)),
                Fixed::ZERO,
            );
            assert!(sep.kind == Axis::Points);
            assert_eq!(sep.find_min(Fixed::ONE).2, Fixed::TWO);
        }
    }

    #[test]
    fn swept_disc_hits_an_offset_convex_hull() {
        // This stream begins with a nearly collinear triangle, then
        // yields a valid convex hull after the weld rejects that triangle.
        let hull = Stream(35_252_356_986_977).geometry();
        let disc = Geometry::Circle(Circle::new(Fixed::HALF));
        let out = cast(&hull, &disc, v(-3, 0), v(6, 0), false);
        assert!(out.hit);
        assert!(out.normal.x < Fixed::ZERO);
        assert!(out.fraction > Fixed::ZERO && out.fraction < Fixed::ONE);
    }
}
