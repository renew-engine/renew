//! The float boundary.
//!
//! **For import and presentation only — never inside a simulation step.**
//! A simulation reads its constants from integers ([`Fixed::from_ratio`],
//! [`Fixed::from_milli`]) and never needs these. They exist for the two
//! places a float legitimately meets fixed point: bringing authored data in
//! (a mesh, a curve, an animation clip) and handing a finished state to the
//! renderer.
//!
//! No float arithmetic happens here, so the crate-wide denial stands without
//! an exemption. A conversion is a change of representation: the IEEE-754
//! bit pattern is taken apart or put together with integer shifts, which is
//! specified exactly and is the same on every target. (`as` between an
//! integer and a float is likewise exactly specified by the language:
//! round-to-nearest-even going in, truncation coming out.)

use crate::scalar::narrow;
use crate::{Fixed, Quat, Transform3, Vec2, Vec3, saturation};

impl Fixed {
    /// From an `f64`, rounded to nearest with ties away from zero.
    /// **Import and presentation only.**
    ///
    /// NaN becomes zero; infinities and values beyond the range saturate
    /// (and are counted). The same input gives the same bits on every
    /// target: the float is decoded with integer operations.
    #[must_use]
    pub fn from_f64(v: f64) -> Self {
        const FRACTION_MASK: u64 = (1 << 52) - 1;
        let bits = v.to_bits();
        let negative = bits >> 63 != 0;
        // An eleven-bit field, so the cast is value-preserving.
        let exponent = ((bits >> 52) & 0x7ff) as i32;
        let fraction = bits & FRACTION_MASK;
        if exponent == 0x7ff {
            if fraction != 0 {
                return Self::ZERO;
            }
            saturation::record();
            return if negative { Self::MIN } else { Self::MAX };
        }
        // value = mantissa · 2^power; the raw pattern is that times 2¹⁶.
        let (mantissa, power) = if exponent == 0 {
            (fraction, -1074)
        } else {
            (fraction | (1 << 52), exponent - 1075)
        };
        let shift = power + 16;
        let magnitude: i128 = if shift >= 0 {
            if shift > 64 {
                i128::MAX
            } else {
                i128::from(mantissa) << shift
            }
        } else if shift < -54 {
            0
        } else {
            let down = shift.unsigned_abs();
            (i128::from(mantissa) + (1i128 << (down - 1))) >> down
        };
        Self::from_bits(narrow(if negative {
            magnitude.saturating_neg()
        } else {
            magnitude
        }))
    }

    /// As an `f64`. **Import and presentation only.**
    ///
    /// Exact for every value whose raw pattern is below 2⁵³ in magnitude
    /// (anything under 1.3 × 10¹¹); rounded to nearest-even beyond.
    #[must_use]
    #[inline]
    pub fn to_f64(self) -> f64 {
        let raw = self.to_bits();
        if raw == 0 {
            return 0.0;
        }
        // The raw integer as a float is at least 1 in magnitude, so its
        // exponent field is at least 1023: taking sixteen from it divides by
        // 2¹⁶ exactly and cannot reach the subnormals.
        #[expect(
            clippy::cast_precision_loss,
            reason = "rounding to the nearest double is the documented behaviour"
        )]
        let scaled = raw as f64;
        f64::from_bits(scaled.to_bits() - (16 << 52))
    }

    /// From an `f32`. **Import and presentation only.** See
    /// [`Fixed::from_f64`]; widening an `f32` first is exact.
    #[must_use]
    pub fn from_f32(v: f32) -> Self {
        Self::from_f64(f64::from(v))
    }

    /// As an `f32`, rounded once to nearest-even. **Import and presentation
    /// only.**
    #[must_use]
    #[inline]
    pub fn to_f32(self) -> f32 {
        let raw = self.to_bits();
        if raw == 0 {
            return 0.0;
        }
        // The raw integer straight to a single (one rounding, where going
        // through a double would round twice), then divided by 2¹⁶ by taking
        // sixteen from the exponent field: at least 127 for a magnitude of
        // one or more, so the subnormals are out of reach.
        #[expect(
            clippy::cast_precision_loss,
            reason = "rounding to the nearest single is the documented behaviour"
        )]
        let scaled = raw as f32;
        f32::from_bits(scaled.to_bits() - (16 << 23))
    }
}

impl Vec2 {
    /// From `[x, y]` floats. **Import and presentation only.**
    #[must_use]
    pub fn from_f32(v: [f32; 2]) -> Self {
        Self::new(Fixed::from_f32(v[0]), Fixed::from_f32(v[1]))
    }

    /// As `[x, y]` floats. **Import and presentation only.**
    #[must_use]
    #[inline]
    pub fn to_f32(self) -> [f32; 2] {
        [self.x.to_f32(), self.y.to_f32()]
    }
}

impl Vec3 {
    /// From `[x, y, z]` floats. **Import and presentation only.**
    #[must_use]
    pub fn from_f32(v: [f32; 3]) -> Self {
        Self::new(
            Fixed::from_f32(v[0]),
            Fixed::from_f32(v[1]),
            Fixed::from_f32(v[2]),
        )
    }

    /// As `[x, y, z]` floats. **Import and presentation only.**
    #[must_use]
    #[inline]
    pub fn to_f32(self) -> [f32; 3] {
        [self.x.to_f32(), self.y.to_f32(), self.z.to_f32()]
    }
}

impl Quat {
    /// From `[x, y, z, w]` floats, normalised. **Import and presentation
    /// only.** A quaternion with no length becomes the identity.
    #[must_use]
    pub fn from_f32(v: [f32; 4]) -> Self {
        Self::new(
            Fixed::from_f32(v[0]),
            Fixed::from_f32(v[1]),
            Fixed::from_f32(v[2]),
            Fixed::from_f32(v[3]),
        )
        .normalize()
    }

    /// As `[x, y, z, w]` floats. **Import and presentation only.**
    #[must_use]
    #[inline]
    pub fn to_f32(self) -> [f32; 4] {
        [
            self.x.to_f32(),
            self.y.to_f32(),
            self.z.to_f32(),
            self.w.to_f32(),
        ]
    }
}

impl Transform3 {
    /// From a translation and an `[x, y, z, w]` rotation in floats.
    /// **Import and presentation only.**
    #[must_use]
    pub fn from_f32(translation: [f32; 3], rotation: [f32; 4]) -> Self {
        Self::new(Vec3::from_f32(translation), Quat::from_f32(rotation))
    }

    /// As `(translation, rotation)` floats, the rotation in `x, y, z, w`
    /// order. **Import and presentation only.**
    #[must_use]
    #[inline]
    pub fn to_f32(self) -> ([f32; 3], [f32; 4]) {
        (self.translation.to_f32(), self.rotation.to_f32())
    }
}

impl crate::Angle {
    /// From radians as a float, wrapping. **Import and presentation only.**
    #[must_use]
    pub fn from_radians_f32(radians: f32) -> Self {
        Self::from_radians(Fixed::from_f32(radians))
    }

    /// In radians as a float, in `(−π, π]`. **Import and presentation only.**
    #[must_use]
    pub fn to_radians_f32(self) -> f32 {
        self.to_radians().to_f32()
    }
}
