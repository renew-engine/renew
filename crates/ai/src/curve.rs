//! Response curves: map a normalised input in `[0, 1]` to a score in `[0, 1]`.

use renew_fixed::Fixed;

use crate::{AiError, unit};

/// One point of a [`Curve::Piecewise`] curve.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct CurvePoint {
    /// Input, in `[0, 1]`.
    pub x: Fixed,
    /// Output, in `[0, 1]`.
    pub y: Fixed,
}

impl CurvePoint {
    /// A point from two values.
    #[must_use]
    pub const fn new(x: Fixed, y: Fixed) -> Self {
        CurvePoint { x, y }
    }
}

/// A response curve. The input is clamped to `[0, 1]` before evaluation and the output after.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Curve {
    /// `y = slope * x + intercept`.
    Linear {
        /// Gradient (negative for a falling line).
        slope: Fixed,
        /// Value at `x = 0`.
        intercept: Fixed,
    },
    /// `y = slope * (x - x_shift)^exponent + y_shift`. A whole exponent keeps the sign of a
    /// negative base; a fractional exponent of a negative base gives zero.
    Polynomial {
        /// Power (2 = quadratic, 0.5 = square root).
        exponent: Fixed,
        /// Vertical scale (negative flips the curve).
        slope: Fixed,
        /// Horizontal shift.
        x_shift: Fixed,
        /// Vertical shift.
        y_shift: Fixed,
    },
    /// `y = scale / (1 + e^(-steepness * (x - midpoint))) + y_shift`: an S curve.
    Logistic {
        /// How sharp the S is (negative mirrors it).
        steepness: Fixed,
        /// Input at the half-way point.
        midpoint: Fixed,
        /// Height of the S.
        scale: Fixed,
        /// Vertical shift.
        y_shift: Fixed,
    },
    /// `y = slope * ln(u / (1 - u)) + 0.5` with `u = x - midpoint + 0.5`: the inverse of the
    /// S curve, flat in the middle and steep at the ends.
    Logit {
        /// Vertical scale.
        slope: Fixed,
        /// Input at the half-way point.
        midpoint: Fixed,
    },
    /// `y = e^(-((x - mean) / width)^2)`: one at `mean`, falling off on both sides.
    Bell {
        /// The peak.
        mean: Fixed,
        /// Distance from the peak at which the output is `1/e`. Must be positive.
        width: Fixed,
    },
    /// `below` for inputs under `threshold`, `above` from it on.
    Step {
        /// The switch point.
        threshold: Fixed,
        /// Output below the threshold.
        below: Fixed,
        /// Output at and above the threshold.
        above: Fixed,
    },
    /// Straight lines between points sorted by strictly increasing `x`; flat before the first
    /// point and after the last.
    Piecewise(Vec<CurvePoint>),
}

impl Curve {
    /// The identity: `y = x`.
    #[must_use]
    pub const fn linear() -> Self {
        Curve::Linear {
            slope: Fixed::ONE,
            intercept: Fixed::ZERO,
        }
    }

    /// `y = 1 - x`.
    #[must_use]
    pub fn inverse() -> Self {
        Curve::Linear {
            slope: -Fixed::ONE,
            intercept: Fixed::ONE,
        }
    }

    /// `y = x^2`: slow start, fast finish.
    #[must_use]
    pub fn quadratic() -> Self {
        Curve::Polynomial {
            exponent: Fixed::TWO,
            slope: Fixed::ONE,
            x_shift: Fixed::ZERO,
            y_shift: Fixed::ZERO,
        }
    }

    /// `y = (1 - x)^2`: falls fast, then levels off.
    #[must_use]
    pub fn inverse_quadratic() -> Self {
        Curve::Polynomial {
            exponent: Fixed::TWO,
            slope: Fixed::ONE,
            x_shift: Fixed::ONE,
            y_shift: Fixed::ZERO,
        }
    }

    /// An S curve from 0 to 1 centred on `midpoint`.
    #[must_use]
    pub fn logistic(steepness: Fixed, midpoint: Fixed) -> Self {
        Curve::Logistic {
            steepness,
            midpoint,
            scale: Fixed::ONE,
            y_shift: Fixed::ZERO,
        }
    }

    /// A piecewise-linear curve through `points`.
    ///
    /// # Errors
    /// [`AiError::InvalidCurve`] when `points` is empty or not strictly increasing in `x`.
    pub fn piecewise(points: &[CurvePoint]) -> Result<Self, AiError> {
        let c = Curve::Piecewise(points.to_vec());
        c.validate()?;
        Ok(c)
    }

    /// Check the parameters.
    ///
    /// # Errors
    /// [`AiError::InvalidCurve`] for an empty or unsorted piecewise curve or a bell of zero or
    /// negative width.
    pub fn validate(&self) -> Result<(), AiError> {
        match self {
            Curve::Piecewise(points) => {
                if points.is_empty() || points.windows(2).any(|w| w[1].x <= w[0].x) {
                    return Err(AiError::InvalidCurve);
                }
            }
            Curve::Bell { width, .. } if *width <= Fixed::ZERO => {
                return Err(AiError::InvalidCurve);
            }
            _ => {}
        }
        Ok(())
    }

    /// The score for input `x`, both in `[0, 1]`.
    #[must_use]
    pub fn evaluate(&self, x: Fixed) -> Fixed {
        let x = unit(x);
        let y = match self {
            Curve::Linear { slope, intercept } => *slope * x + *intercept,
            Curve::Polynomial {
                exponent,
                slope,
                x_shift,
                y_shift,
            } => *slope * (x - *x_shift).pow(*exponent) + *y_shift,
            Curve::Logistic {
                steepness,
                midpoint,
                scale,
                y_shift,
            } => {
                let e = (-(*steepness * (x - *midpoint))).exp();
                scale.mul_div(Fixed::ONE, Fixed::ONE + e) + *y_shift
            }
            Curve::Logit { slope, midpoint } => {
                // Keep u inside (0, 1) so the logarithm stays finite.
                let lo = Fixed::from_bits(1 << 6);
                let u = (x - *midpoint + Fixed::HALF).clamp(lo, Fixed::ONE - lo);
                let ratio = u.mul_div(Fixed::ONE, Fixed::ONE - u);
                *slope * ratio.ln() + Fixed::HALF
            }
            Curve::Bell { mean, width } => {
                let d = (x - *mean).checked_div(*width).unwrap_or(Fixed::MAX);
                (-d.saturating_mul(d)).exp()
            }
            Curve::Step {
                threshold,
                below,
                above,
            } => {
                if x < *threshold {
                    *below
                } else {
                    *above
                }
            }
            Curve::Piecewise(points) => piecewise(points, x),
        };
        unit(y)
    }
}

fn piecewise(points: &[CurvePoint], x: Fixed) -> Fixed {
    let Some(first) = points.first() else {
        return Fixed::ZERO;
    };
    if x <= first.x {
        return first.y;
    }
    for w in points.windows(2) {
        let (a, b) = (w[0], w[1]);
        if x <= b.x {
            let t = (x - a.x).mul_div(Fixed::ONE, b.x - a.x);
            return a.y + (b.y - a.y) * t;
        }
    }
    points.last().map_or(Fixed::ZERO, |p| p.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(milli: i32) -> Fixed {
        Fixed::from_milli(milli)
    }

    fn near(a: Fixed, b: Fixed) -> bool {
        (a - b).abs() <= f(2)
    }

    #[test]
    fn standard_shapes() {
        assert_eq!(Curve::linear().evaluate(f(300)), f(300));
        assert_eq!(Curve::inverse().evaluate(f(300)), f(700));
        assert!(near(Curve::quadratic().evaluate(f(500)), f(250)));
        assert!(near(Curve::inverse_quadratic().evaluate(f(250)), f(563)));
        // Inputs and outputs are clamped.
        assert_eq!(Curve::linear().evaluate(f(1500)), Fixed::ONE);
        assert_eq!(Curve::inverse().evaluate(f(-500)), Fixed::ONE);
        let s = Curve::logistic(Fixed::from_int(10), f(500));
        assert!(near(s.evaluate(f(500)), f(500)));
        assert!(s.evaluate(f(100)) < f(20));
        assert!(s.evaluate(f(900)) > f(980));
        let bell = Curve::Bell {
            mean: f(500),
            width: f(200),
        };
        assert_eq!(bell.evaluate(f(500)), Fixed::ONE);
        assert!(near(bell.evaluate(f(700)), f(368)));
        let logit = Curve::Logit {
            slope: f(100),
            midpoint: f(500),
        };
        assert!(near(logit.evaluate(f(500)), f(500)));
        assert!(logit.evaluate(f(900)) > f(700));
    }

    #[test]
    fn piecewise_interpolates_and_validates() {
        let c = Curve::piecewise(&[
            CurvePoint::new(f(200), f(0)),
            CurvePoint::new(f(600), f(1000)),
            CurvePoint::new(f(800), f(500)),
        ])
        .unwrap();
        assert_eq!(c.evaluate(f(100)), Fixed::ZERO);
        assert!(near(c.evaluate(f(400)), f(500)));
        assert!(near(c.evaluate(f(700)), f(750)));
        assert!(near(c.evaluate(f(950)), f(500)));
        assert_eq!(
            Curve::piecewise(&[CurvePoint::new(f(5), f(0)), CurvePoint::new(f(5), f(1))]),
            Err(AiError::InvalidCurve)
        );
        assert_eq!(Curve::piecewise(&[]), Err(AiError::InvalidCurve));
    }

    #[test]
    fn negative_base_with_whole_exponent_keeps_sign() {
        let cubic = Curve::Polynomial {
            exponent: Fixed::from_int(3),
            slope: f(4000),
            x_shift: f(500),
            y_shift: f(500),
        };
        assert!(near(cubic.evaluate(f(250)), f(438)));
        assert!(near(cubic.evaluate(f(750)), f(563)));
    }

    #[test]
    fn step_includes_its_threshold_and_degenerate_curves_are_refused() {
        let step = Curve::Step {
            threshold: Fixed::HALF,
            below: Fixed::ZERO,
            above: Fixed::ONE,
        };
        assert_eq!(
            step.evaluate(Fixed::HALF - Fixed::from_bits(1)),
            Fixed::ZERO
        );
        assert_eq!(step.evaluate(Fixed::HALF), Fixed::ONE);
        let flat = Curve::Bell {
            mean: Fixed::ZERO,
            width: Fixed::ZERO,
        };
        assert_eq!(flat.validate(), Err(AiError::InvalidCurve));
        assert_eq!(piecewise(&[], Fixed::HALF), Fixed::ZERO);
    }
}
