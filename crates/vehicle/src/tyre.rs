//! Tyre model: a magic-formula curve per direction, combined slip on a friction ellipse, load
//! sensitivity, rolling resistance and a relaxation length that carries the slip as contact
//! patch deflection.
//!
//! The model is usable on its own. Each tick a caller:
//! 1. reads the friction the tyre can give now with [`TyreDesc::friction`] (from the state the
//!    previous tick left), and limits the contact forces by it;
//! 2. after the forces are known, moves the state on with [`TyreState::advance`], passing the
//!    slip velocities the contact patch actually had.
//!
//! The slip is not read from the instantaneous velocities, which divide by the rolling speed
//! and blow up as a car stops. It is the deflection of the contact patch, a state that obeys
//! `σ·ds/dt + |Vx|·s = Vslip` (the first-order lag of a tyre carcass with relaxation length
//! `σ`). At speed it settles to the textbook slip ratio and slip angle within a fraction of a
//! metre of travel; near standstill it becomes the deflection of a spring that holds a parked
//! car instead of letting it creep.

use renew_fixed::{Angle, Fixed};

/// The largest slip ratio the state carries; the curves are flat long before it.
const MAX_SLIP_RATIO: Fixed = Fixed::from_int(8);
/// The largest tangent of the slip angle the state carries (about 86 degrees).
const MAX_SLIP_TAN: Fixed = Fixed::from_int(16);
/// Shortest relaxation length taken, metres.
const MIN_RELAXATION: Fixed = Fixed::from_ratio(1, 100);
/// A gripping patch carries this much more deflection than its force strictly needs, so a
/// force that wavers by less than the margin from one step to the next keeps gripping.
const HOLD_MARGIN: Fixed = Fixed::from_ratio(5, 4);
/// Smallest normalised combined slip treated as slip at all.
const MIN_COMBINED: Fixed = Fixed::from_bits(4);

/// A magic-formula curve `D·sin(C·atan(B·x − E·(B·x − atan(B·x))))`: friction coefficient
/// against slip.
///
/// `B` is the stiffness factor, `C` the shape (above 1 the curve peaks and falls away, the
/// fall being `sin(C·π/2)` of the peak at very large slip), `D` the peak friction coefficient
/// and `E` the curvature near the peak (at most 1; larger values are taken as 1). The curve is
/// odd: negative slip gives the negative value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MagicFormula {
    /// Stiffness factor.
    pub b: Fixed,
    /// Shape factor.
    pub c: Fixed,
    /// Peak value (friction coefficient).
    pub d: Fixed,
    /// Curvature factor, at most 1.
    pub e: Fixed,
}

impl MagicFormula {
    /// A curve from its four factors.
    #[must_use]
    pub const fn new(b: Fixed, c: Fixed, d: Fixed, e: Fixed) -> Self {
        Self { b, c, d, e }
    }

    /// A starting point for a road tyre against slip ratio: peak 1.0 near a slip ratio of
    /// 0.1, about 0.7 of the peak with the wheel locked or spinning.
    #[must_use]
    pub const fn longitudinal_default() -> Self {
        Self::new(
            Fixed::from_int(20),
            Fixed::from_ratio(3, 2),
            Fixed::ONE,
            Fixed::from_ratio(3, 10),
        )
    }

    /// A starting point for a road tyre against slip angle in radians: peak 1.0 near 9
    /// degrees, about 0.8 of the peak in a full slide.
    #[must_use]
    pub const fn lateral_default() -> Self {
        Self::new(
            Fixed::from_int(16),
            Fixed::from_ratio(7, 5),
            Fixed::ONE,
            Fixed::from_ratio(3, 10),
        )
    }

    /// The inner argument `B·x − E·(B·x − atan(B·x))`.
    fn inner(&self, slip: Fixed) -> Fixed {
        let bx = self.b * slip;
        let e = self.e.min(Fixed::ONE);
        bx - e * (bx - Angle::atan(bx).to_radians())
    }

    /// The curve's value at `slip`.
    #[must_use]
    pub fn eval(&self, slip: Fixed) -> Fixed {
        let phi = Angle::atan(self.inner(slip)).scale(self.c);
        self.d * phi.sin()
    }

    /// The slope at zero slip, `B·C·D`: friction coefficient per unit of slip.
    #[must_use]
    pub fn stiffness(&self) -> Fixed {
        self.b * self.c * self.d
    }

    /// The slip at which the curve peaks. A curve with `C <= 1` rises for ever; it is given
    /// the slip at which it reaches 95% of the way (in angle) to its limit. Zero for a curve
    /// with no stiffness.
    #[must_use]
    pub fn peak_slip(&self) -> Fixed {
        if self.b <= Fixed::ZERO || self.c <= Fixed::ZERO {
            return Fixed::ZERO;
        }
        // The peak is where C·atan(inner) reaches a quarter turn.
        let target_angle = if self.c > Fixed::ONE {
            Angle::QUARTER.scale(Fixed::ONE.div_or(self.c, Fixed::ONE))
        } else {
            Angle::QUARTER.scale(Fixed::from_ratio(95, 100))
        };
        let target = target_angle.tan();
        // `inner` rises monotonically with slip for E <= 1: bisect.
        let mut low = Fixed::ZERO;
        let mut high = Fixed::from_int(64);
        for _ in 0..48 {
            let mid = (low + high) * Fixed::HALF;
            if self.inner(mid) < target {
                low = mid;
            } else {
                high = mid;
            }
        }
        high
    }
}

impl Default for MagicFormula {
    fn default() -> Self {
        Self::longitudinal_default()
    }
}

/// Everything that describes one tyre.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TyreDesc {
    /// Friction coefficient against slip ratio.
    pub longitudinal: MagicFormula,
    /// Friction coefficient against slip angle (radians).
    pub lateral: MagicFormula,
    /// Fraction of the friction lost per nominal load added (and gained per nominal load
    /// removed): the coefficient is multiplied by `1 − s·(Fz/F0 − 1)`, held within 0.5..=1.5.
    pub load_sensitivity: Fixed,
    /// The load the curves describe, N.
    pub nominal_load: Fixed,
    /// Distance rolled for the longitudinal slip to build up, metres.
    pub longitudinal_relaxation: Fixed,
    /// Distance rolled for the slip angle to build up, metres.
    pub lateral_relaxation: Fixed,
    /// Rolling resistance coefficient: resisting force over load.
    pub rolling_resistance: Fixed,
    /// Grip multiplier over both curves.
    pub friction: Fixed,
}

impl Default for TyreDesc {
    /// A road tyre: the default curves, 4 kN nominal load, 0.1 load sensitivity, relaxation
    /// lengths of 0.15 m and 0.4 m, rolling resistance 0.012.
    fn default() -> Self {
        Self {
            longitudinal: MagicFormula::longitudinal_default(),
            lateral: MagicFormula::lateral_default(),
            load_sensitivity: Fixed::from_ratio(1, 10),
            nominal_load: Fixed::from_int(4000),
            longitudinal_relaxation: Fixed::from_ratio(15, 100),
            lateral_relaxation: Fixed::from_ratio(2, 5),
            rolling_resistance: Fixed::from_ratio(12, 1000),
            friction: Fixed::ONE,
        }
    }
}

/// The friction a tyre can give at its present slip, as coefficients of the normal load.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TyreFriction {
    /// Longitudinal friction coefficient available (never negative).
    pub longitudinal: Fixed,
    /// Lateral friction coefficient available (never negative).
    pub lateral: Fixed,
    /// The slip ratio the coefficients were read at.
    pub slip_ratio: Fixed,
    /// The slip angle the coefficients were read at, radians.
    pub slip_angle: Fixed,
}

/// The peak slips of a tyre's two curves, computed once from its description.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TyrePeaks {
    /// Slip ratio at the longitudinal peak.
    pub slip_ratio: Fixed,
    /// Slip angle at the lateral peak, radians.
    pub slip_angle: Fixed,
}

impl TyreDesc {
    /// The peak slips of both curves (a bisection each: compute once, not per tick).
    #[must_use]
    pub fn peaks(&self) -> TyrePeaks {
        TyrePeaks {
            slip_ratio: self.longitudinal.peak_slip(),
            slip_angle: self.lateral.peak_slip(),
        }
    }

    /// The multiplier load sensitivity gives at `load` N.
    #[must_use]
    pub fn load_factor(&self, load: Fixed) -> Fixed {
        if self.nominal_load <= Fixed::ZERO {
            return Fixed::ONE;
        }
        let excess = load.div_or_zero(self.nominal_load) - Fixed::ONE;
        (Fixed::ONE - self.load_sensitivity * excess).clamp(Fixed::HALF, Fixed::from_ratio(3, 2))
    }

    /// The friction available at the slip `state` holds, under `load` N, on a surface whose
    /// friction multiplier is `surface_friction`: unsigned coefficients for each direction,
    /// the bounds a constraint solver holds its friction within.
    ///
    /// Combined slip: both slips are normalised by their peak slips, the curves are read at
    /// the length of the normalised slip vector, and each direction takes its share of it. A
    /// tyre at its peak in both directions at once therefore lies on the ellipse of the two
    /// peak coefficients (the friction ellipse), and pure slip reduces to the single curve.
    #[must_use]
    pub fn friction(
        &self,
        peaks: &TyrePeaks,
        state: &TyreState,
        load: Fixed,
        surface_friction: Fixed,
    ) -> TyreFriction {
        let slip_ratio = state.slip_ratio(self);
        let slip_angle = state.slip_angle(self);
        let (fx, fy) = self.coefficients(peaks, slip_ratio, slip_angle, load, surface_friction);
        TyreFriction {
            longitudinal: fx.abs(),
            lateral: fy.abs(),
            slip_ratio,
            slip_angle,
        }
    }

    /// The force the tyre exerts on the vehicle at `slip_ratio` and `slip_angle` (radians)
    /// under `load` N on a surface of `surface_friction`: `(longitudinal, lateral)` in N.
    /// The longitudinal force pushes forward when the slip ratio is positive (driving) and
    /// back when negative (braking); the lateral force opposes the slip angle (a patch
    /// sliding left is pushed right). For a model that applies tyre forces itself.
    #[must_use]
    pub fn force(
        &self,
        peaks: &TyrePeaks,
        slip_ratio: Fixed,
        slip_angle: Fixed,
        load: Fixed,
        surface_friction: Fixed,
    ) -> (Fixed, Fixed) {
        let load = load.max(Fixed::ZERO);
        let (fx, fy) = self.coefficients(peaks, slip_ratio, slip_angle, load, surface_friction);
        (fx * load, -fy * load)
    }

    /// Signed combined-slip coefficients `(μx, μy)`, each with the sign of its slip.
    fn coefficients(
        &self,
        peaks: &TyrePeaks,
        slip_ratio: Fixed,
        slip_angle: Fixed,
        load: Fixed,
        surface_friction: Fixed,
    ) -> (Fixed, Fixed) {
        let scale = self.friction * surface_friction * self.load_factor(load);
        let sx = slip_ratio.div_or_zero(peaks.slip_ratio);
        let sy = slip_angle.div_or_zero(peaks.slip_angle);
        let rho = (sx * sx + sy * sy).sqrt();
        if rho < MIN_COMBINED || scale <= Fixed::ZERO {
            return (Fixed::ZERO, Fixed::ZERO);
        }
        let fx = self.longitudinal.eval(rho * peaks.slip_ratio).abs();
        let fy = self.lateral.eval(rho * peaks.slip_angle).abs();
        (sx.mul_div(fx, rho) * scale, sy.mul_div(fy, rho) * scale)
    }
}

/// The deflection of a tyre's contact patch: the state behind its relaxed slip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct TyreState {
    /// Longitudinal deflection, metres (positive: the tread runs ahead of the ground, as when
    /// driving).
    pub longitudinal: Fixed,
    /// Lateral deflection, metres (positive: the patch slides toward the wheel's left).
    pub lateral: Fixed,
}

impl TyreState {
    /// Moves the deflection on by `dt` seconds.
    ///
    /// `slip_velocity` is the tread speed minus the ground speed along the wheel's heading
    /// (`ω·r − Vx`, m/s), `lateral_velocity` the patch's speed across the heading toward the
    /// wheel's left (m/s), `rolling_speed` the wheel centre's speed along its heading over the
    /// ground (m/s, sign ignored). Integrated implicitly, so any step is stable.
    pub fn advance(
        &mut self,
        desc: &TyreDesc,
        slip_velocity: Fixed,
        lateral_velocity: Fixed,
        rolling_speed: Fixed,
        dt: Fixed,
    ) {
        let speed = rolling_speed.abs();
        let sigma_x = desc.longitudinal_relaxation.max(MIN_RELAXATION);
        let sigma_y = desc.lateral_relaxation.max(MIN_RELAXATION);
        let ux = self.longitudinal + slip_velocity * dt;
        let uy = self.lateral + lateral_velocity * dt;
        let kx = Fixed::ONE + speed.mul_div(dt, sigma_x);
        let ky = Fixed::ONE + speed.mul_div(dt, sigma_y);
        let limit_x = sigma_x * MAX_SLIP_RATIO;
        let limit_y = sigma_y * MAX_SLIP_TAN;
        self.longitudinal = ux.div_or_zero(kx).clamp(-limit_x, limit_x);
        self.lateral = uy.div_or_zero(ky).clamp(-limit_y, limit_y);
    }

    /// While the patch grips (the force it carries is below what its slip allows), its
    /// deflection is at least what carrying that force takes: the elastic relation of the
    /// tread, read from the curves' slopes at zero slip and capped at the peak slips. Pass
    /// the longitudinal and lateral force (N, as [`TyreDesc::force`] signs them) of each
    /// direction that grips, `None` for one that slides.
    ///
    /// Without this a gripping patch relaxes toward zero slip every step and the friction it
    /// offers falls below the force it must carry, so the force alternates between gripping
    /// and slipping from step to step.
    pub fn hold_force(
        &mut self,
        desc: &TyreDesc,
        peaks: &TyrePeaks,
        longitudinal: Option<Fixed>,
        lateral: Option<Fixed>,
        load: Fixed,
        surface_friction: Fixed,
    ) {
        let scale = desc.friction * surface_friction * desc.load_factor(load);
        let grip = load.max(Fixed::ZERO) * scale;
        if grip <= Fixed::ZERO {
            return;
        }
        let carry = |current: Fixed, force: Fixed, stiffness: Fixed, peak: Fixed, sigma: Fixed| {
            let slip = (force.abs().div_or_zero(grip * stiffness) * HOLD_MARGIN).min(peak);
            let needed = sigma.max(MIN_RELAXATION) * slip;
            let signed = if force < Fixed::ZERO { -needed } else { needed };
            if current.signum() == signed.signum() && current.abs() >= needed {
                current
            } else {
                signed
            }
        };
        if let Some(fx) = longitudinal {
            self.longitudinal = carry(
                self.longitudinal,
                fx,
                desc.longitudinal.stiffness(),
                peaks.slip_ratio,
                desc.longitudinal_relaxation,
            );
        }
        if let Some(fy) = lateral {
            // A lateral force to the left comes from a patch deflected to the right. Small
            // angles: the tangent the state carries is taken as the angle.
            self.lateral = carry(
                self.lateral,
                -fy,
                desc.lateral.stiffness(),
                peaks.slip_angle,
                desc.lateral_relaxation,
            );
        }
    }

    /// The relaxed slip ratio (`(ω·r − Vx)/|Vx|` once settled).
    #[must_use]
    pub fn slip_ratio(&self, desc: &TyreDesc) -> Fixed {
        self.longitudinal
            .div_or_zero(desc.longitudinal_relaxation.max(MIN_RELAXATION))
    }

    /// The relaxed slip angle in radians (`atan(Vy/|Vx|)` once settled; positive when the
    /// patch slides toward the wheel's left).
    #[must_use]
    pub fn slip_angle(&self, desc: &TyreDesc) -> Fixed {
        let tan = self
            .lateral
            .div_or_zero(desc.lateral_relaxation.max(MIN_RELAXATION));
        Angle::atan(tan).to_radians()
    }
}

#[cfg(test)]
#[allow(clippy::float_arithmetic)]
mod tests {
    use super::*;

    fn f(v: Fixed) -> f64 {
        v.to_f64()
    }

    #[test]
    fn curve_shape_and_peak() {
        let lon = MagicFormula::longitudinal_default();
        let peak = lon.peak_slip();
        assert!((0.07..0.13).contains(&f(peak)), "peak slip {}", f(peak));
        let at_peak = lon.eval(peak);
        assert!(f(at_peak) > 0.99, "peak value {}", f(at_peak));
        // Falls away past the peak, odd in slip.
        let locked = lon.eval(Fixed::from_int(-1));
        assert!((-0.8..-0.6).contains(&f(locked)), "locked {}", f(locked));
        assert_eq!(lon.eval(Fixed::ZERO), Fixed::ZERO);
        let lat = MagicFormula::lateral_default();
        let alpha = lat.peak_slip();
        assert!((0.12..0.2).contains(&f(alpha)), "peak angle {}", f(alpha));
    }

    #[test]
    fn relaxed_slip_settles_to_the_textbook_values() {
        let desc = TyreDesc::default();
        let mut s = TyreState::default();
        let dt = Fixed::from_ratio(1, 64);
        // 20 m/s, tread 2 m/s faster (slip ratio 0.1), sliding left at 1 m/s.
        for _ in 0..64 {
            s.advance(
                &desc,
                Fixed::from_int(2),
                Fixed::ONE,
                Fixed::from_int(20),
                dt,
            );
        }
        assert!((f(s.slip_ratio(&desc)) - 0.1).abs() < 1e-3);
        assert!((f(s.slip_angle(&desc)) - 0.049_958_395).abs() < 1e-3);
        // Combined slip lies within the friction ellipse.
        let peaks = desc.peaks();
        let mu = desc.friction(&peaks, &s, desc.nominal_load, Fixed::ONE);
        let ex = f(mu.longitudinal) / 1.0;
        let ey = f(mu.lateral) / 1.0;
        assert!(ex * ex + ey * ey <= 1.0 + 1e-3, "{ex} {ey}");
        assert!(ex > 0.5 && ey > 0.2);
    }

    #[test]
    fn force_is_signed_by_the_slip() {
        let desc = TyreDesc::default();
        let peaks = desc.peaks();
        let load = desc.nominal_load;
        let (locked, _) = desc.force(&peaks, -Fixed::ONE, Fixed::ZERO, load, Fixed::ONE);
        assert!(f(locked) < -0.6 * f(load), "{}", f(locked));
        let (drive, _) = desc.force(&peaks, peaks.slip_ratio, Fixed::ZERO, load, Fixed::ONE);
        assert!(f(drive) > 0.95 * f(load));
        // A patch sliding left (positive slip angle) is pushed right.
        let (_, side) = desc.force(
            &peaks,
            Fixed::ZERO,
            Fixed::from_ratio(1, 10),
            load,
            Fixed::ONE,
        );
        assert!(f(side) < -0.5 * f(load));
    }

    #[test]
    fn load_sensitivity_lowers_grip_under_load() {
        let desc = TyreDesc::default();
        assert_eq!(desc.load_factor(desc.nominal_load), Fixed::ONE);
        assert!(desc.load_factor(desc.nominal_load * Fixed::TWO) < Fixed::ONE);
        assert!(desc.load_factor(desc.nominal_load * Fixed::HALF) > Fixed::ONE);
    }
}
