//! Quantisation: a fixed-point value to a few bits, and back.
//!
//! Every quantiser here is pure integer arithmetic over the raw bits of a
//! [`Fixed`], so a code computed on one machine decodes to the same value
//! on every other. Each documents its maximum error, and each refuses a
//! configuration with more codes than its range has raw values, which is
//! what makes `quantize(dequantize(code)) == code` hold for every code.

use core::fmt;
use core::num::NonZeroU128;

use renew_fixed::{Fixed, Quat, Vec3};

/// Raw bits of [`Fixed::ONE`].
const ONE_RAW: i64 = Fixed::ONE.to_bits();

/// `1/√2` in raw units, rounded up: no component of a unit quaternion
/// other than the largest can exceed it.
const HALF_SQRT2_RAW: i64 = 46_341;

/// Why a quantiser could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuantizeError {
    /// The bit count is outside what this quantiser supports.
    Bits {
        /// The bit count asked for.
        bits: u32,
        /// The fewest bits supported.
        min: u32,
        /// The most bits supported.
        max: u32,
    },
    /// The range is empty or inverted (`max <= min`, or a limit that is
    /// not positive).
    EmptyRange,
    /// The range holds fewer raw [`Fixed`] values than there are codes, so
    /// two codes would decode to the same value.
    FinerThanFixed {
        /// Raw units the range spans.
        span: u64,
        /// Codes the bit count asks for, less one.
        steps: u64,
    },
}

impl fmt::Display for QuantizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Self::Bits { bits, min, max } => {
                write!(f, "{bits} bits is outside the supported {min}..={max}")
            }
            Self::EmptyRange => f.write_str("the quantised range is empty"),
            Self::FinerThanFixed { span, steps } => write!(
                f,
                "{steps} steps over {span} raw units is finer than the fixed-point resolution"
            ),
        }
    }
}

impl core::error::Error for QuantizeError {}

/// The mask of the low `bits` bits, for `bits` in `0..=64`.
pub(crate) const fn low_mask(bits: u32) -> u64 {
    match 1u64.checked_shl(bits) {
        Some(bit) if bits < 64 => bit.wrapping_sub(1),
        _ => u64::MAX,
    }
}

/// Stores a signed integer in `bits` bits of two's complement, the form a
/// signed field takes in a snapshot. Bits above `bits` are dropped, so the
/// value must fit (see [`crate::codec::signed_fits`]).
#[must_use]
#[allow(
    clippy::cast_sign_loss,
    reason = "two's complement reinterpretation is the encoding"
)]
pub const fn signed_to_field(value: i64, bits: u32) -> u64 {
    (value as u64) & low_mask(bits)
}

/// Reads a field written by [`signed_to_field`]: sign-extends its low
/// `bits` bits.
#[must_use]
#[allow(
    clippy::cast_possible_wrap,
    reason = "two's complement reinterpretation is the encoding"
)]
pub const fn field_to_signed(field: u64, bits: u32) -> i64 {
    if bits == 0 {
        return 0;
    }
    if bits >= 64 {
        return field as i64;
    }
    let shift = 64u32.saturating_sub(bits);
    (field.wrapping_shl(shift) as i64).wrapping_shr(shift)
}

/// Checks a bit count against `min..=max`.
const fn check_bits(bits: u32, min: u32, max: u32) -> Result<(), QuantizeError> {
    if bits < min || bits > max {
        Err(QuantizeError::Bits { bits, min, max })
    } else {
        Ok(())
    }
}

/// `numerator / denominator`, rounded half up, for operands that fit a
/// `u128` product the callers prove.
fn div_round(numerator: u128, denominator: NonZeroU128) -> u128 {
    let half = denominator.get() >> 1;
    numerator.saturating_add(half) / denominator
}

/// A value in `[min, max]` as an unsigned code of `bits` bits.
///
/// Code `0` is `min`, code `2^bits - 1` is `max`, and codes between are
/// evenly spaced. Values outside the range clamp to its ends. Rounding is
/// to nearest (half up), both ways, so the round trip
/// `dequantize(quantize(v))` is within [`RangeQuantizer::max_error`] of
/// `v` clamped to the range, which is half a step plus half a raw unit,
/// rounded down to whole raw units. Every code decodes to a distinct value
/// and `quantize(dequantize(code)) == code` for every code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RangeQuantizer {
    min: i64,
    max: i64,
    span: u64,
    steps: u64,
    bits: u32,
}

impl RangeQuantizer {
    /// The widest code this quantiser produces.
    pub const MAX_BITS: u32 = 32;

    /// A quantiser of `[min, max]` to `bits` bits.
    ///
    /// # Errors
    /// [`QuantizeError::Bits`] outside `1..=32`,
    /// [`QuantizeError::EmptyRange`] unless `min < max`, and
    /// [`QuantizeError::FinerThanFixed`] when the range spans fewer raw
    /// units than `2^bits - 1`.
    pub fn new(min: Fixed, max: Fixed, bits: u32) -> Result<Self, QuantizeError> {
        check_bits(bits, 1, Self::MAX_BITS)?;
        let (low, high) = (min.to_bits(), max.to_bits());
        if high <= low {
            return Err(QuantizeError::EmptyRange);
        }
        let span = high.abs_diff(low);
        let steps = low_mask(bits);
        if span < steps {
            return Err(QuantizeError::FinerThanFixed { span, steps });
        }
        Ok(Self {
            min: low,
            max: high,
            span,
            steps,
            bits,
        })
    }

    /// Bits per code.
    #[must_use]
    pub const fn bits(&self) -> u32 {
        self.bits
    }

    /// The value code `0` stands for.
    #[must_use]
    pub const fn min(&self) -> Fixed {
        Fixed::from_bits(self.min)
    }

    /// The value the largest code stands for.
    #[must_use]
    pub const fn max(&self) -> Fixed {
        Fixed::from_bits(self.max)
    }

    /// The largest code, `2^bits - 1`.
    #[must_use]
    pub const fn max_code(&self) -> u64 {
        self.steps
    }

    /// The largest distance between a value in range and the value its
    /// code decodes to: `floor((span + steps) / (2 * steps))` raw units,
    /// which is half a step plus half a raw unit.
    #[must_use]
    pub fn max_error(&self) -> Fixed {
        let doubled = u128::from(self.steps).saturating_mul(2);
        let bound = NonZeroU128::new(doubled).map_or(0, |d| {
            u128::from(self.span).saturating_add(u128::from(self.steps)) / d
        });
        Fixed::from_bits(i64::try_from(bound).unwrap_or(i64::MAX))
    }

    /// The code for `value`, clamped to the range and rounded to nearest.
    #[must_use]
    pub fn quantize(&self, value: Fixed) -> u64 {
        let raw = value.to_bits().clamp(self.min, self.max);
        let offset = u128::from(raw.abs_diff(self.min));
        // offset ≤ span < 2^64 and steps < 2^32: the product fits 96 bits.
        let scaled = offset.saturating_mul(u128::from(self.steps));
        let code = NonZeroU128::new(u128::from(self.span)).map_or(0, |d| div_round(scaled, d));
        u64::try_from(code).unwrap_or(self.steps).min(self.steps)
    }

    /// The value `code` stands for. Codes above [`RangeQuantizer::max_code`]
    /// read as the largest.
    #[must_use]
    pub fn dequantize(&self, code: u64) -> Fixed {
        let code = u128::from(code.min(self.steps));
        let scaled = code.saturating_mul(u128::from(self.span));
        let offset = NonZeroU128::new(u128::from(self.steps)).map_or(0, |d| div_round(scaled, d));
        let offset = u64::try_from(offset).unwrap_or(self.span);
        Fixed::from_bits(self.min.saturating_add_unsigned(offset))
    }
}

/// A value in `[-limit, limit]` as a signed code, symmetric about zero.
///
/// Codes run over `-(2^(bits-1) - 1) ..= 2^(bits-1) - 1`, so zero is exact,
/// negation commutes with quantisation, and the most negative two's
/// complement pattern is never produced. Rounding is to nearest with ties
/// away from zero. The round trip is within
/// [`SignedQuantizer::max_error`]: half a step plus half a raw unit,
/// rounded down to whole raw units. Fit for velocities and other
/// quantities centred on rest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SignedQuantizer {
    limit: u64,
    half: u64,
    bits: u32,
}

impl SignedQuantizer {
    /// The widest code this quantiser produces, sign included.
    pub const MAX_BITS: u32 = 32;

    /// A quantiser of `[-limit, limit]` to `bits` bits, sign included.
    ///
    /// # Errors
    /// [`QuantizeError::Bits`] outside `2..=32`,
    /// [`QuantizeError::EmptyRange`] unless `limit` is positive, and
    /// [`QuantizeError::FinerThanFixed`] when `limit` spans fewer raw units
    /// than `2^(bits-1) - 1`.
    pub fn new(limit: Fixed, bits: u32) -> Result<Self, QuantizeError> {
        check_bits(bits, 2, Self::MAX_BITS)?;
        let limit_raw = limit.to_bits();
        if limit_raw <= 0 {
            return Err(QuantizeError::EmptyRange);
        }
        let limit = limit_raw.unsigned_abs();
        let half = low_mask(bits.saturating_sub(1));
        if limit < half {
            return Err(QuantizeError::FinerThanFixed {
                span: limit,
                steps: half,
            });
        }
        Ok(Self { limit, half, bits })
    }

    /// Bits per code, sign included.
    #[must_use]
    pub const fn bits(&self) -> u32 {
        self.bits
    }

    /// The largest magnitude a code stands for.
    #[must_use]
    #[allow(
        clippy::cast_possible_wrap,
        reason = "built from a positive i64, so it is below 2^63"
    )]
    pub const fn limit(&self) -> Fixed {
        Fixed::from_bits(self.limit as i64)
    }

    /// The largest code magnitude, `2^(bits-1) - 1`.
    #[must_use]
    pub const fn max_code(&self) -> u64 {
        self.half
    }

    /// The largest distance between a value in range and the value its
    /// code decodes to, in the same form as [`RangeQuantizer::max_error`].
    #[must_use]
    pub fn max_error(&self) -> Fixed {
        let doubled = u128::from(self.half).saturating_mul(2);
        let bound = NonZeroU128::new(doubled).map_or(0, |d| {
            u128::from(self.limit).saturating_add(u128::from(self.half)) / d
        });
        Fixed::from_bits(i64::try_from(bound).unwrap_or(i64::MAX))
    }

    /// The signed code for `value`, clamped to the range.
    #[must_use]
    pub fn quantize(&self, value: Fixed) -> i64 {
        let raw = value.to_bits();
        let magnitude = u128::from(raw.unsigned_abs().min(self.limit));
        let scaled = magnitude.saturating_mul(u128::from(self.half));
        let code = NonZeroU128::new(u128::from(self.limit)).map_or(0, |d| div_round(scaled, d));
        let code = i64::try_from(code.min(u128::from(self.half))).unwrap_or(0);
        if raw < 0 { code.saturating_neg() } else { code }
    }

    /// The value a signed code stands for; magnitudes above
    /// [`SignedQuantizer::max_code`] read as the largest.
    #[must_use]
    pub fn dequantize(&self, code: i64) -> Fixed {
        let magnitude = u128::from(code.unsigned_abs().min(self.half));
        let scaled = magnitude.saturating_mul(u128::from(self.limit));
        let raw = NonZeroU128::new(u128::from(self.half)).map_or(0, |d| div_round(scaled, d));
        let raw = i64::try_from(raw).unwrap_or(i64::MAX);
        Fixed::from_bits(if code < 0 { raw.saturating_neg() } else { raw })
    }

    /// The code for `value` in field form: `bits` bits of two's complement.
    #[must_use]
    pub fn encode(&self, value: Fixed) -> u64 {
        signed_to_field(self.quantize(value), self.bits)
    }

    /// The value a field written by [`SignedQuantizer::encode`] stands for.
    #[must_use]
    pub fn decode(&self, field: u64) -> Fixed {
        self.dequantize(field_to_signed(field, self.bits))
    }
}

/// A [`Vec3`] quantised per axis, each axis with its own range and width.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Vec3Quantizer {
    /// The x axis.
    pub x: RangeQuantizer,
    /// The y axis.
    pub y: RangeQuantizer,
    /// The z axis.
    pub z: RangeQuantizer,
}

impl Vec3Quantizer {
    /// The same range and width on all three axes.
    #[must_use]
    pub const fn uniform(axis: RangeQuantizer) -> Self {
        Self {
            x: axis,
            y: axis,
            z: axis,
        }
    }

    /// The three codes, in `x, y, z` order.
    #[must_use]
    pub fn quantize(&self, value: Vec3) -> [u64; 3] {
        [
            self.x.quantize(value.x),
            self.y.quantize(value.y),
            self.z.quantize(value.z),
        ]
    }

    /// The vector three codes stand for.
    #[must_use]
    pub fn dequantize(&self, codes: [u64; 3]) -> Vec3 {
        let [x, y, z] = codes;
        Vec3::new(
            self.x.dequantize(x),
            self.y.dequantize(y),
            self.z.dequantize(z),
        )
    }
}

/// A unit [`Vec3`] in two codes, by the octahedral mapping.
///
/// The sphere is projected onto the octahedron `|x| + |y| + |z| = 1`, the
/// lower half folded over the upper, and the resulting square quantised
/// at `bits` per axis, symmetrically about zero (two's complement codes,
/// so the six axis directions are exact). The error is close to uniform over the sphere, and
/// at worst about `4 / 2^bits` radians: under a degree at 8 bits per axis
/// and about a twentieth of a degree at 12. The zero vector encodes as
/// `+z`. Decoded vectors are unit length to the last place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitVec3Quantizer {
    axis: SignedQuantizer,
}

impl UnitVec3Quantizer {
    /// The widest code per axis: past it, the square has more codes than
    /// `[-1, 1]` has raw values.
    pub const MAX_BITS: u32 = 16;

    /// A unit-vector quantiser at `bits` per axis.
    ///
    /// # Errors
    /// [`QuantizeError::Bits`] outside `2..=16`.
    pub fn new(bits: u32) -> Result<Self, QuantizeError> {
        check_bits(bits, 2, Self::MAX_BITS)?;
        Ok(Self {
            axis: SignedQuantizer::new(Fixed::ONE, bits)?,
        })
    }

    /// Bits per axis; a vector takes twice this.
    #[must_use]
    pub const fn bits(&self) -> u32 {
        self.axis.bits()
    }

    /// The two codes for `value`'s direction.
    #[must_use]
    #[allow(
        clippy::many_single_char_names,
        reason = "the coordinates of the octahedral mapping"
    )]
    pub fn quantize(&self, value: Vec3) -> [u64; 2] {
        let (x, y, z) = (value.x.to_bits(), value.y.to_bits(), value.z.to_bits());
        let l1 = u128::from(x.unsigned_abs())
            .saturating_add(u128::from(y.unsigned_abs()))
            .saturating_add(u128::from(z.unsigned_abs()));
        let Some(l1) = NonZeroU128::new(l1) else {
            return [self.axis.encode(Fixed::ZERO), self.axis.encode(Fixed::ZERO)];
        };
        // Onto the octahedron: each coordinate divided by the L1 norm.
        let project = |c: i64| -> i64 {
            let scaled = u128::from(c.unsigned_abs()).saturating_mul(ONE_RAW.unsigned_abs().into());
            let magnitude = i64::try_from(div_round(scaled, l1)).unwrap_or(ONE_RAW);
            if c < 0 {
                magnitude.saturating_neg()
            } else {
                magnitude
            }
        };
        let (mut u, mut v) = (project(x), project(y));
        if z < 0 {
            (u, v) = (fold(v, u), fold(u, v));
        }
        [
            self.axis.encode(Fixed::from_bits(u)),
            self.axis.encode(Fixed::from_bits(v)),
        ]
    }

    /// The unit vector two codes stand for.
    #[must_use]
    #[allow(
        clippy::many_single_char_names,
        reason = "the coordinates of the octahedral mapping"
    )]
    pub fn dequantize(&self, codes: [u64; 2]) -> Vec3 {
        let [cu, cv] = codes;
        let u = self.axis.decode(cu).to_bits();
        let v = self.axis.decode(cv).to_bits();
        let z = ONE_RAW
            .saturating_sub(u.saturating_abs())
            .saturating_sub(v.saturating_abs());
        let (x, y) = if z < 0 {
            (fold(v, u), fold(u, v))
        } else {
            (u, v)
        };
        Vec3::new(
            Fixed::from_bits(x),
            Fixed::from_bits(y),
            Fixed::from_bits(z),
        )
        .unit_or(Vec3::Z)
    }
}

/// The octahedral fold: `(1 - |other|)` carrying the sign of `own`
/// (positive for zero).
const fn fold(other: i64, own: i64) -> i64 {
    let magnitude = ONE_RAW.saturating_sub(other.saturating_abs());
    if own < 0 {
        magnitude.saturating_neg()
    } else {
        magnitude
    }
}

/// A rotation in `2 + 3 * bits` bits by the smallest-three method.
///
/// The largest of the four components (by magnitude, the first on a tie)
/// is dropped and its index kept in two bits; the quaternion is negated
/// first if that component is negative, which names the same rotation.
/// The other three lie in `[-1/√2, 1/√2]` and are quantised at `bits`
/// each, symmetrically about zero (two's complement codes, so a zero
/// component and the identity are exact); the dropped one is rebuilt as
/// `√(1 - a² - b² - c²)` and the result normalised. The per-component
/// error before normalisation is [`QuatQuantizer::max_component_error`];
/// at 10 bits the rotation is off by at most about a fifth of a degree,
/// at 16 bits by under a hundredth.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QuatQuantizer {
    component: SignedQuantizer,
}

impl QuatQuantizer {
    /// The widest code per component: past it, `[-1/√2, 1/√2]` has fewer
    /// raw values than codes.
    pub const MAX_BITS: u32 = 16;

    /// A quaternion quantiser at `bits` per kept component.
    ///
    /// # Errors
    /// [`QuantizeError::Bits`] outside `2..=16`.
    pub fn new(bits: u32) -> Result<Self, QuantizeError> {
        check_bits(bits, 2, Self::MAX_BITS)?;
        Ok(Self {
            component: SignedQuantizer::new(Fixed::from_bits(HALF_SQRT2_RAW), bits)?,
        })
    }

    /// Bits per kept component.
    #[must_use]
    pub const fn bits(&self) -> u32 {
        self.component.bits()
    }

    /// Bits in the packed form: two for the index and three components.
    #[must_use]
    pub const fn packed_bits(&self) -> u32 {
        self.component.bits().saturating_mul(3).saturating_add(2)
    }

    /// The largest error in a kept component.
    #[must_use]
    pub fn max_component_error(&self) -> Fixed {
        self.component.max_error()
    }

    /// The index of the dropped component (`0..4` for `x, y, z, w`) and
    /// the codes of the other three, in order. Fit for a schema that gives
    /// each its own field and delta.
    #[must_use]
    pub fn to_parts(&self, rotation: Quat) -> (u64, [u64; 3]) {
        let q = rotation.normalize();
        let raw = [q.x.to_bits(), q.y.to_bits(), q.z.to_bits(), q.w.to_bits()];
        let mut largest = 0usize;
        let mut largest_abs = 0u64;
        for (index, component) in raw.iter().enumerate() {
            if component.unsigned_abs() > largest_abs {
                largest_abs = component.unsigned_abs();
                largest = index;
            }
        }
        let negate = raw.get(largest).is_some_and(|c| *c < 0);
        let mut codes = [0u64; 3];
        let kept = raw
            .iter()
            .enumerate()
            .filter(|(index, _)| *index != largest);
        for (code, (_, component)) in codes.iter_mut().zip(kept) {
            let component = if negate {
                component.saturating_neg()
            } else {
                *component
            };
            *code = self.component.encode(Fixed::from_bits(component));
        }
        (largest as u64, codes)
    }

    /// The rotation an index and three codes stand for. Only the low two
    /// bits of `index` are read.
    #[must_use]
    pub fn from_parts(&self, index: u64, codes: [u64; 3]) -> Quat {
        let kept = codes.map(|code| self.component.decode(code).to_bits());
        // Each kept component is at most 46341 raw, so each square is below
        // 2^31 and the sum below 2^33.
        let sum: u64 = kept
            .iter()
            .map(|c| c.unsigned_abs().saturating_mul(c.unsigned_abs()))
            .fold(0u64, u64::saturating_add);
        let one_q32 = 1u64 << 32;
        let largest = i64::try_from(one_q32.saturating_sub(sum).isqrt()).unwrap_or(ONE_RAW);
        let mut raw = [0i64; 4];
        let mut kept = kept.into_iter();
        for (slot, value) in raw.iter_mut().enumerate() {
            *value = if slot as u64 == index & 3 {
                largest
            } else {
                kept.next().unwrap_or(0)
            };
        }
        let [x, y, z, w] = raw.map(Fixed::from_bits);
        Quat::new(x, y, z, w).normalize()
    }

    /// The rotation in one packed code of [`QuatQuantizer::packed_bits`]
    /// bits: the index in the low two bits, then the three components.
    #[must_use]
    pub fn pack(&self, rotation: Quat) -> u64 {
        let (index, [a, b, c]) = self.to_parts(rotation);
        let bits = self.bits();
        index
            | a.checked_shl(2).unwrap_or(0)
            | b.checked_shl(bits.saturating_add(2)).unwrap_or(0)
            | c.checked_shl(bits.saturating_mul(2).saturating_add(2))
                .unwrap_or(0)
    }

    /// The rotation a packed code stands for.
    #[must_use]
    pub fn unpack(&self, packed: u64) -> Quat {
        let bits = self.bits();
        let mask = low_mask(bits);
        let part = |shift: u32| packed.checked_shr(shift).unwrap_or(0) & mask;
        self.from_parts(
            packed & 3,
            [
                part(2),
                part(bits.saturating_add(2)),
                part(bits.saturating_mul(2).saturating_add(2)),
            ],
        )
    }
}
