//! Curves through points: Bézier, Catmull–Rom and Hermite segments, and the
//! easing shapes a tween is driven by.
//!
//! # Exact weights
//!
//! A cubic segment is a weighted sum of four values, with weights that are
//! cubic polynomials in the parameter. Here the weights are formed as exact
//! integers at Q48 — a sixteen-bit parameter cubed loses nothing — and the
//! sum is taken at full width and rounded once. Two things follow that the
//! obvious chain of `lerp`s does not give: a segment passes through its end
//! points bit for bit, and moving every control point by the same offset
//! moves the curve by exactly that offset (the weights sum to exactly one),
//! so a path does not wobble as the world it is in gets large.

use crate::numeric::round_shift_by;
use crate::scalar::narrow;
use crate::{Angle, Fixed, Vec2, Vec3};

/// One at Q48.
const ONE_Q48: i128 = 1 << 48;

/// The parameter clamped to `[0, 1]`, as a raw Q16 integer, with its square
/// at Q32 and cube at Q48.
fn powers(t: Fixed) -> (i128, i128, i128) {
    let t = i128::from(t.clamp(Fixed::ZERO, Fixed::ONE).to_bits());
    (t, t * t, t * t * t)
}

/// `Σ value·weight` for weights at a scale of `2^shift`, rounded once.
fn weighted(values: [Fixed; 4], weights: [i128; 4], shift: u32) -> Fixed {
    let total = (0..4).fold(0i128, |total, i| {
        total.saturating_add(i128::from(values[i].to_bits()).saturating_mul(weights[i]))
    });
    Fixed::from_bits(narrow(round_shift_by(total, shift)))
}

/// The Bernstein weights of a cubic Bézier segment, at Q48.
fn bezier_weights(t: Fixed) -> [i128; 4] {
    let (t1, t2, t3) = powers(t);
    let s1 = (1 << 16) - t1;
    let (s2, s3) = (s1 * s1, s1 * s1 * s1);
    [s3, 3 * s2 * t1, 3 * s1 * t2, t3]
}

/// Twice the weights of a uniform Catmull–Rom segment, at Q48.
fn catmull_rom_weights(t: Fixed) -> [i128; 4] {
    let (t1, t2, t3) = powers(t);
    let (t1, t2) = (t1 << 32, t2 << 16);
    [
        -t1 + 2 * t2 - t3,
        2 * ONE_Q48 - 5 * t2 + 3 * t3,
        t1 + 4 * t2 - 3 * t3,
        -t2 + t3,
    ]
}

/// The Hermite basis `[h00, h10, h01, h11]`, at Q48.
fn hermite_weights(t: Fixed) -> [i128; 4] {
    let (t1, t2, t3) = powers(t);
    let (t1, t2) = (t1 << 32, t2 << 16);
    [
        2 * t3 - 3 * t2 + ONE_Q48,
        t3 - 2 * t2 + t1,
        -2 * t3 + 3 * t2,
        t3 - t2,
    ]
}

impl Fixed {
    /// A cubic Bézier segment through `p0` and `p3`, pulled towards `p1` and
    /// `p2`, at parameter `t` (clamped to `[0, 1]`). Exact at both ends.
    #[must_use]
    pub fn cubic_bezier(p0: Self, p1: Self, p2: Self, p3: Self, t: Self) -> Self {
        weighted([p0, p1, p2, p3], bezier_weights(t), 48)
    }

    /// A quadratic Bézier segment from `p0` to `p2`, pulled towards `p1`.
    #[must_use]
    pub fn quadratic_bezier(p0: Self, p1: Self, p2: Self, t: Self) -> Self {
        let (t1, t2, _) = powers(t);
        let s1 = (1 << 16) - t1;
        weighted([p0, p1, p2, Self::ZERO], [s1 * s1, 2 * s1 * t1, t2, 0], 32)
    }

    /// A uniform Catmull–Rom segment: the curve from `p1` to `p2` that also
    /// heads away from `p0` and on towards `p3`. Chaining segments over a run
    /// of points gives a smooth path through every one of them. Exact at
    /// both ends.
    #[must_use]
    pub fn catmull_rom(p0: Self, p1: Self, p2: Self, p3: Self, t: Self) -> Self {
        weighted([p0, p1, p2, p3], catmull_rom_weights(t), 49)
    }

    /// A cubic Hermite segment from `p0` to `p1` leaving with tangent `m0`
    /// and arriving with tangent `m1` (both per unit of `t`). Exact at both
    /// ends.
    #[must_use]
    pub fn hermite(p0: Self, m0: Self, p1: Self, m1: Self, t: Self) -> Self {
        weighted([p0, m0, p1, m1], hermite_weights(t), 48)
    }
}

/// The same curve applied to each component of a vector type.
macro_rules! vector_curves {
    ($vector:ident { $($field:ident),+ }) => {
        impl $vector {
            /// A cubic Bézier segment. See [`Fixed::cubic_bezier`].
            #[must_use]
            pub fn cubic_bezier(p0: Self, p1: Self, p2: Self, p3: Self, t: Fixed) -> Self {
                let weights = bezier_weights(t);
                Self { $($field: weighted([p0.$field, p1.$field, p2.$field, p3.$field], weights, 48)),+ }
            }

            /// The direction of travel along a cubic Bézier segment: its
            /// derivative with respect to `t`, not normalised.
            #[must_use]
            pub fn cubic_bezier_tangent(p0: Self, p1: Self, p2: Self, p3: Self, t: Fixed) -> Self {
                // Three times the quadratic Bézier of the control polygon's
                // edges.
                let (t1, t2, _) = powers(t);
                let s1 = (1 << 16) - t1;
                let weights = [3 * s1 * s1, 6 * s1 * t1, 3 * t2, 0];
                Self { $($field: weighted(
                    [p1.$field - p0.$field, p2.$field - p1.$field, p3.$field - p2.$field, Fixed::ZERO],
                    weights,
                    32,
                )),+ }
            }

            /// A quadratic Bézier segment. See [`Fixed::quadratic_bezier`].
            #[must_use]
            pub fn quadratic_bezier(p0: Self, p1: Self, p2: Self, t: Fixed) -> Self {
                Self { $($field: Fixed::quadratic_bezier(p0.$field, p1.$field, p2.$field, t)),+ }
            }

            /// A uniform Catmull–Rom segment from `p1` to `p2`. See
            /// [`Fixed::catmull_rom`].
            #[must_use]
            pub fn catmull_rom(p0: Self, p1: Self, p2: Self, p3: Self, t: Fixed) -> Self {
                let weights = catmull_rom_weights(t);
                Self { $($field: weighted([p0.$field, p1.$field, p2.$field, p3.$field], weights, 49)),+ }
            }

            /// A cubic Hermite segment. See [`Fixed::hermite`].
            #[must_use]
            pub fn hermite(p0: Self, m0: Self, p1: Self, m1: Self, t: Fixed) -> Self {
                let weights = hermite_weights(t);
                Self { $($field: weighted([p0.$field, m0.$field, p1.$field, m1.$field], weights, 48)),+ }
            }
        }
    };
}

vector_curves!(Vec2 { x, y });
vector_curves!(Vec3 { x, y, z });

/// The shape of a transition from 0 to 1: how far along a tween is, given
/// how much of its time has passed.
///
/// Every shape maps 0 to exactly 0 and 1 to exactly 1, and clamps its input
/// to `[0, 1]`. The `In` shapes start slowly, the `Out` shapes end slowly,
/// and the `InOut` shapes do both; `Back` and `Elastic` overshoot on the way.
///
/// A plain enum, so a tween can be described in data and hashed with the
/// state it belongs to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Ease {
    /// Constant speed.
    #[default]
    Linear,
    /// `t²`.
    QuadIn,
    /// The mirror of [`Ease::QuadIn`].
    QuadOut,
    /// Quadratic at both ends.
    QuadInOut,
    /// `t³`.
    CubicIn,
    /// The mirror of [`Ease::CubicIn`].
    CubicOut,
    /// Cubic at both ends.
    CubicInOut,
    /// `t⁴`.
    QuartIn,
    /// The mirror of [`Ease::QuartIn`].
    QuartOut,
    /// Quartic at both ends.
    QuartInOut,
    /// `t⁵`.
    QuintIn,
    /// The mirror of [`Ease::QuintIn`].
    QuintOut,
    /// Quintic at both ends.
    QuintInOut,
    /// A quarter of a cosine wave.
    SineIn,
    /// A quarter of a sine wave.
    SineOut,
    /// Half a cosine wave.
    SineInOut,
    /// `2^(10(t − 1))`: almost nothing, then everything.
    ExpoIn,
    /// The mirror of [`Ease::ExpoIn`].
    ExpoOut,
    /// Exponential at both ends.
    ExpoInOut,
    /// A quarter circle: `1 − √(1 − t²)`.
    CircIn,
    /// The mirror of [`Ease::CircIn`].
    CircOut,
    /// Circular at both ends.
    CircInOut,
    /// Pulls back below 0 before going forward.
    BackIn,
    /// Overshoots past 1 and settles back.
    BackOut,
    /// Pulls back, then overshoots.
    BackInOut,
    /// Winds up with growing oscillations.
    ElasticIn,
    /// Arrives and rings down like a released spring.
    ElasticOut,
    /// Elastic at both ends.
    ElasticInOut,
    /// The mirror of [`Ease::BounceOut`].
    BounceIn,
    /// Arrives and bounces to rest like a dropped ball.
    BounceOut,
    /// Bounces at both ends.
    BounceInOut,
}

/// The families the shapes come in: each is defined by its `In` curve, and
/// `Out` and `InOut` are built from that the same way for all of them.
#[derive(Clone, Copy)]
enum Family {
    Power(u32),
    Sine,
    Expo,
    Circ,
    Back,
    Elastic,
    Bounce,
}

impl Family {
    /// The `In` curve on `[0, 1]`.
    fn ease_in(self, t: Fixed) -> Fixed {
        let one = Fixed::ONE;
        match self {
            Self::Power(degree) => {
                // Exact integer power, rounded once.
                let raw = i128::from(t.to_bits());
                let mut power = raw;
                for _ in 1..degree {
                    power *= raw;
                }
                Fixed::from_bits(narrow(round_shift_by(power, 16 * (degree - 1))))
            }
            // 1 − cos(t · quarter turn); a `Fixed` in [0, 1] shifted up
            // fourteen bits is that fraction of a quarter turn exactly.
            Self::Sine => one - quarter_turn(t).sin_cos_precise().1,
            // 2^(10t − 10), with the offset that makes it start at zero
            // removed and the curve rescaled to still end at one.
            Self::Expo => {
                let floor = Fixed::from_ratio(1, 1024);
                let curve = ((t - one) * Fixed::from_int(10) * Fixed::LN_2).exp();
                (curve - floor).mul_div(one, one - floor)
            }
            Self::Circ => one - (one.wide_mul(one) - t.wide_mul(t)).sqrt(),
            // (c + 1)·t³ − c·t², with the customary overshoot c = 1.70158.
            Self::Back => {
                let overshoot = Fixed::from_ratio(170_158, 100_000);
                t * t * ((overshoot + one) * t - overshoot)
            }
            // −2^(10t − 10) · sin((10t − 10.75) · ⅓ turn).
            Self::Elastic => {
                let scaled = t * Fixed::from_int(10);
                let growth = ((scaled - Fixed::from_int(10)) * Fixed::LN_2).exp();
                let phase = Angle::from_turn_ratio(1, 3).scale(scaled - Fixed::from_ratio(43, 4));
                -(growth * phase.sin_cos_precise().0)
            }
            Self::Bounce => one - bounce_out(one - t),
        }
    }
}

/// A `Fixed` in `[0, 1]` as that fraction of a quarter turn. Exact.
fn quarter_turn(t: Fixed) -> Angle {
    Angle::from_signed_bits(t.to_bits() << 14)
}

/// A dropped ball: four parabolic arcs of shrinking height.
fn bounce_out(t: Fixed) -> Fixed {
    // Arc boundaries at 4/11, 8/11 and 10/11 of the way; each arc is
    // 7.5625·(t − centre)² + rest height.
    let gravity = Fixed::from_ratio(121, 16);
    let eleventh = |count: i32| Fixed::from_ratio(count, 11);
    let arc = |centre: Fixed, rest: Fixed| {
        let offset = t - centre;
        gravity * offset * offset + rest
    };
    let height = if t < eleventh(4) {
        arc(Fixed::ZERO, Fixed::ZERO)
    } else if t < eleventh(8) {
        arc(eleventh(6), Fixed::from_ratio(3, 4))
    } else if t < eleventh(10) {
        arc(eleventh(9), Fixed::from_ratio(15, 16))
    } else {
        arc(Fixed::from_ratio(21, 22), Fixed::from_ratio(63, 64))
    };
    // The rounded constants put the arcs' tops a raw unit above one; the
    // ball never rises above where it is dropped from.
    height.clamp(Fixed::ZERO, Fixed::ONE)
}

/// Which part of a family a shape is.
#[derive(Clone, Copy)]
enum Part {
    In,
    Out,
    InOut,
}

impl Ease {
    /// Every shape, in declaration order.
    pub const ALL: [Self; 31] = [
        Self::Linear,
        Self::QuadIn,
        Self::QuadOut,
        Self::QuadInOut,
        Self::CubicIn,
        Self::CubicOut,
        Self::CubicInOut,
        Self::QuartIn,
        Self::QuartOut,
        Self::QuartInOut,
        Self::QuintIn,
        Self::QuintOut,
        Self::QuintInOut,
        Self::SineIn,
        Self::SineOut,
        Self::SineInOut,
        Self::ExpoIn,
        Self::ExpoOut,
        Self::ExpoInOut,
        Self::CircIn,
        Self::CircOut,
        Self::CircInOut,
        Self::BackIn,
        Self::BackOut,
        Self::BackInOut,
        Self::ElasticIn,
        Self::ElasticOut,
        Self::ElasticInOut,
        Self::BounceIn,
        Self::BounceOut,
        Self::BounceInOut,
    ];

    /// The family and part of a shape; `None` for [`Ease::Linear`].
    const fn parts(self) -> Option<(Family, Part)> {
        Some(match self {
            Self::Linear => return None,
            Self::QuadIn => (Family::Power(2), Part::In),
            Self::QuadOut => (Family::Power(2), Part::Out),
            Self::QuadInOut => (Family::Power(2), Part::InOut),
            Self::CubicIn => (Family::Power(3), Part::In),
            Self::CubicOut => (Family::Power(3), Part::Out),
            Self::CubicInOut => (Family::Power(3), Part::InOut),
            Self::QuartIn => (Family::Power(4), Part::In),
            Self::QuartOut => (Family::Power(4), Part::Out),
            Self::QuartInOut => (Family::Power(4), Part::InOut),
            Self::QuintIn => (Family::Power(5), Part::In),
            Self::QuintOut => (Family::Power(5), Part::Out),
            Self::QuintInOut => (Family::Power(5), Part::InOut),
            Self::SineIn => (Family::Sine, Part::In),
            Self::SineOut => (Family::Sine, Part::Out),
            Self::SineInOut => (Family::Sine, Part::InOut),
            Self::ExpoIn => (Family::Expo, Part::In),
            Self::ExpoOut => (Family::Expo, Part::Out),
            Self::ExpoInOut => (Family::Expo, Part::InOut),
            Self::CircIn => (Family::Circ, Part::In),
            Self::CircOut => (Family::Circ, Part::Out),
            Self::CircInOut => (Family::Circ, Part::InOut),
            Self::BackIn => (Family::Back, Part::In),
            Self::BackOut => (Family::Back, Part::Out),
            Self::BackInOut => (Family::Back, Part::InOut),
            Self::ElasticIn => (Family::Elastic, Part::In),
            Self::ElasticOut => (Family::Elastic, Part::Out),
            Self::ElasticInOut => (Family::Elastic, Part::InOut),
            Self::BounceIn => (Family::Bounce, Part::In),
            Self::BounceOut => (Family::Bounce, Part::Out),
            Self::BounceInOut => (Family::Bounce, Part::InOut),
        })
    }

    /// The eased progress for a linear progress `t`, which is clamped to
    /// `[0, 1]`. Exactly 0 at 0 and exactly 1 at 1 for every shape.
    ///
    /// An `Out` shape is its `In` shape turned about the centre,
    /// `1 − in(1 − t)`, and an `InOut` shape is the `In` shape scaled into
    /// the first half followed by its mirror — so the three members of a
    /// family agree with each other exactly where they should.
    #[must_use]
    pub fn apply(self, t: Fixed) -> Fixed {
        let (zero, one) = (Fixed::ZERO, Fixed::ONE);
        let t = t.clamp(zero, one);
        if t == zero || t == one {
            return t;
        }
        let Some((family, part)) = self.parts() else {
            return t;
        };
        match part {
            Part::In => family.ease_in(t),
            Part::Out => one - family.ease_in(one - t),
            Part::InOut => {
                if t < Fixed::HALF {
                    family.ease_in(t + t) * Fixed::HALF
                } else {
                    one - family.ease_in(one - t + (one - t)) * Fixed::HALF
                }
            }
        }
    }

    /// A value eased from `from` to `to` as `t` goes from 0 to 1. Shapes
    /// that overshoot take the value outside the range on the way.
    #[must_use]
    pub fn interpolate(self, from: Fixed, to: Fixed, t: Fixed) -> Fixed {
        from.lerp_unclamped(to, self.apply(t))
    }
}
