//! Compact encodings for vertex and texture data: half floats,
//! normalized integers, 10-10-10-2 words and octahedral unit vectors.
//!
//! Each `pack_*` rounds to nearest and clamps to the representable
//! range; each `unpack_*` is its exact inverse on the packed values.
//! NaN packs as zero.

// Packing is narrowing by definition. Every cast below acts on a value
// that was clamped or masked to the destination's range first.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    reason = "operands are clamped or masked to the destination range before each cast"
)]

use crate::{Vec2, Vec3};

/// Convert to IEEE 754 binary16 (half float), rounding to nearest with
/// ties to even. Values beyond the half range become infinity, values
/// too small become (signed) zero or a subnormal; NaN stays NaN.
#[must_use]
pub fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exponent = ((bits >> 23) & 0xFF).cast_signed();
    let mantissa = bits & 0x007F_FFFF;
    if exponent == 0xFF {
        // Infinity keeps a zero mantissa; NaN keeps its top payload bits
        // and is forced quiet so it cannot collapse to infinity.
        let payload = if mantissa == 0 {
            0
        } else {
            0x0200 | (mantissa >> 13) as u16
        };
        return sign | 0x7C00 | payload;
    }
    // Rebias from 127 to 15.
    let half_exponent = exponent - 112;
    if half_exponent >= 0x1F {
        return sign | 0x7C00;
    }
    if half_exponent <= 0 {
        // Below the smallest normal half: a subnormal, or zero.
        if half_exponent < -10 {
            return sign;
        }
        let significand = mantissa | 0x0080_0000;
        let shift = (14 - half_exponent).cast_unsigned();
        return sign | round_shift(significand, shift) as u16;
    }
    // A carry out of the mantissa bumps the exponent, and out of the
    // top exponent lands exactly on infinity — both are the right
    // answer, so the fields are simply added.
    let assembled = (half_exponent.cast_unsigned() << 10) + round_shift(mantissa, 13);
    sign | assembled as u16
}

/// `value >> shift`, rounded to nearest with ties to even.
fn round_shift(value: u32, shift: u32) -> u32 {
    let truncated = value >> shift;
    let remainder = value & ((1 << shift) - 1);
    let halfway = 1 << (shift - 1);
    if remainder > halfway || (remainder == halfway && truncated & 1 == 1) {
        truncated + 1
    } else {
        truncated
    }
}

/// Convert from IEEE 754 binary16 (half float). Exact: every half value
/// is representable as an `f32`.
#[must_use]
pub fn f16_to_f32(half: u16) -> f32 {
    let sign = (u32::from(half) & 0x8000) << 16;
    let exponent = u32::from(half >> 10) & 0x1F;
    let mantissa = u32::from(half) & 0x03FF;
    let magnitude = match exponent {
        // Zero and subnormals: mantissa * 2^-24, exact in f32.
        0 => (f32::from(half & 0x03FF) * (1.0 / 16_777_216.0)).to_bits(),
        0x1F => 0x7F80_0000 | (mantissa << 13),
        _ => ((exponent + 112) << 23) | (mantissa << 13),
    };
    f32::from_bits(sign | magnitude)
}

/// `[0, 1]` to an unsigned byte (UNORM8).
#[must_use]
pub fn pack_unorm8(value: f32) -> u8 {
    pack_unsigned(value, 255.0) as u8
}

/// An unsigned byte back to `[0, 1]`.
#[must_use]
pub fn unpack_unorm8(packed: u8) -> f32 {
    f32::from(packed) / 255.0
}

/// `[-1, 1]` to a signed byte (SNORM8): `-1` maps to `-127`, and `-128`
/// is never produced.
#[must_use]
pub fn pack_snorm8(value: f32) -> i8 {
    pack_signed(value, 127.0) as i8
}

/// A signed byte back to `[-1, 1]` (`-128` reads as `-1`, as the GPU
/// reads it).
#[must_use]
pub fn unpack_snorm8(packed: i8) -> f32 {
    (f32::from(packed) / 127.0).max(-1.0)
}

/// `[0, 1]` to an unsigned 16-bit integer (UNORM16).
#[must_use]
pub fn pack_unorm16(value: f32) -> u16 {
    pack_unsigned(value, 65535.0) as u16
}

/// An unsigned 16-bit integer back to `[0, 1]`.
#[must_use]
pub fn unpack_unorm16(packed: u16) -> f32 {
    f32::from(packed) / 65535.0
}

/// `[-1, 1]` to a signed 16-bit integer (SNORM16).
#[must_use]
pub fn pack_snorm16(value: f32) -> i16 {
    pack_signed(value, 32767.0) as i16
}

/// A signed 16-bit integer back to `[-1, 1]`.
#[must_use]
pub fn unpack_snorm16(packed: i16) -> f32 {
    (f32::from(packed) / 32767.0).max(-1.0)
}

/// Clamp to `[0, 1]`, scale and round to nearest; NaN is zero.
fn pack_unsigned(value: f32, scale: f32) -> u32 {
    // The cast saturates and maps NaN to zero; the operand is already
    // inside the target range.
    (crate::clamp01(value) * scale + 0.5) as u32
}

/// Clamp to `[-1, 1]`, scale and round to nearest; NaN is zero.
fn pack_signed(value: f32, scale: f32) -> i32 {
    let clamped = if value.is_nan() {
        0.0
    } else {
        value.clamp(-1.0, 1.0)
    };
    (clamped * scale).round() as i32
}

/// Four `[0, 1]` values to a 10-10-10-2 unsigned word: `r` in bits
/// 0..10, `g` in 10..20, `b` in 20..30, `a` in 30..32 — the
/// `A2B10G10R10_UNORM_PACK32` layout.
#[must_use]
pub fn pack_rgb10a2(rgba: [f32; 4]) -> u32 {
    pack_unsigned(rgba[0], 1023.0)
        | (pack_unsigned(rgba[1], 1023.0) << 10)
        | (pack_unsigned(rgba[2], 1023.0) << 20)
        | (pack_unsigned(rgba[3], 3.0) << 30)
}

/// A 10-10-10-2 unsigned word back to four `[0, 1]` values.
#[must_use]
pub fn unpack_rgb10a2(packed: u32) -> [f32; 4] {
    let field = |shift: u32| ((packed >> shift) & 0x3FF) as f32 / 1023.0;
    [field(0), field(10), field(20), (packed >> 30) as f32 / 3.0]
}

/// Four `[-1, 1]` values to a 10-10-10-2 signed word (two's complement
/// fields, same bit positions as [`pack_rgb10a2`]) — the
/// `A2B10G10R10_SNORM_PACK32` layout, the usual home of a packed normal
/// or tangent with a handedness sign in `a`.
#[must_use]
pub fn pack_rgb10a2_snorm(xyzw: [f32; 4]) -> u32 {
    let field =
        |value: f32, scale: f32, mask: u32| pack_signed(value, scale).cast_unsigned() & mask;
    field(xyzw[0], 511.0, 0x3FF)
        | (field(xyzw[1], 511.0, 0x3FF) << 10)
        | (field(xyzw[2], 511.0, 0x3FF) << 20)
        | (field(xyzw[3], 1.0, 0x3) << 30)
}

/// A 10-10-10-2 signed word back to four `[-1, 1]` values.
#[must_use]
pub fn unpack_rgb10a2_snorm(packed: u32) -> [f32; 4] {
    // Shift the field to the top of the word and back down as a signed
    // value to sign-extend it.
    let field = |shift: u32, bits: u32, scale: f32| {
        let extended = ((packed >> shift) << (32 - bits)).cast_signed() >> (32 - bits);
        (extended as f32 / scale).max(-1.0)
    };
    [
        field(0, 10, 511.0),
        field(10, 10, 511.0),
        field(20, 10, 511.0),
        field(30, 2, 1.0),
    ]
}

/// A unit vector as a point of the square `[-1, 1]^2`, by unfolding
/// the octahedron (Meyer et al., "On Floating-Point Normal Vectors").
///
/// Two components instead of three with near-uniform precision over
/// the sphere — the standard encoding for normals in a G-buffer or a
/// compact vertex. Store the result with [`pack_snorm16`] /
/// [`pack_snorm8`] or as two UNORM channels after `* 0.5 + 0.5`.
#[must_use]
pub fn octahedral_encode(normal: Vec3) -> Vec2 {
    let sum = normal.x.abs() + normal.y.abs() + normal.z.abs();
    if sum <= 0.0 || !sum.is_finite() {
        return Vec2::ZERO;
    }
    let p = Vec2::new(normal.x / sum, normal.y / sum);
    if normal.z >= 0.0 {
        p
    } else {
        // The lower hemisphere folds outward over the corners.
        Vec2::new(
            (1.0 - p.y.abs()).copysign(p.x),
            (1.0 - p.x.abs()).copysign(p.y),
        )
    }
}

/// The unit vector an octahedral point stands for — the inverse of
/// [`octahedral_encode`].
#[must_use]
pub fn octahedral_decode(encoded: Vec2) -> Vec3 {
    let z = 1.0 - encoded.x.abs() - encoded.y.abs();
    let fold = (-z).max(0.0);
    Vec3::new(
        encoded.x - fold.copysign(encoded.x),
        encoded.y - fold.copysign(encoded.y),
        z,
    )
    .normalize()
}

/// A unit vector as two signed 16-bit octahedral coordinates.
#[must_use]
pub fn pack_octahedral_snorm16(normal: Vec3) -> [i16; 2] {
    let encoded = octahedral_encode(normal);
    [pack_snorm16(encoded.x), pack_snorm16(encoded.y)]
}

/// The unit vector of two signed 16-bit octahedral coordinates.
#[must_use]
pub fn unpack_octahedral_snorm16(packed: [i16; 2]) -> Vec3 {
    octahedral_decode(Vec2::new(
        unpack_snorm16(packed[0]),
        unpack_snorm16(packed[1]),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_floats_convert_exactly_and_round_to_even() {
        for (value, half) in [
            (0.0_f32, 0x0000_u16),
            (-0.0, 0x8000),
            (1.0, 0x3C00),
            (-2.0, 0xC000),
            (0.5, 0x3800),
            (65504.0, 0x7BFF),        // largest finite half
            (6.103_515_6e-5, 0x0400), // smallest normal half, 2^-14
            (5.960_464_5e-8, 0x0001), // smallest subnormal half, 2^-24
            (f32::INFINITY, 0x7C00),
            (f32::NEG_INFINITY, 0xFC00),
        ] {
            assert_eq!(f32_to_f16(value), half, "{value}");
            assert_eq!(f16_to_f32(half).to_bits(), value.to_bits(), "{half:#06x}");
        }
        assert_eq!(f32_to_f16(1.0e6), 0x7C00, "overflow is infinity");
        assert_eq!(f32_to_f16(65520.0), 0x7C00, "rounds up into infinity");
        assert_eq!(f32_to_f16(1.0e-10), 0x0000, "underflow is zero");
        assert!(f16_to_f32(f32_to_f16(f32::NAN)).is_nan());
        // 1 + 2^-11 is exactly halfway between two halves: ties to even.
        assert_eq!(f32_to_f16(1.0 + 1.0 / 2048.0), 0x3C00);
        assert_eq!(f32_to_f16(1.0 + 3.0 / 2048.0), 0x3C02);
        // Every finite half survives the round trip.
        for half in 0..=u16::MAX {
            let value = f16_to_f32(half);
            if !value.is_nan() {
                assert_eq!(f32_to_f16(value), half);
            }
        }
    }

    #[test]
    fn normalized_integers_round_trip_and_clamp() {
        for byte in 0..=u8::MAX {
            assert_eq!(pack_unorm8(unpack_unorm8(byte)), byte);
        }
        for byte in -127..=127_i8 {
            assert_eq!(pack_snorm8(unpack_snorm8(byte)), byte);
        }
        assert_eq!(pack_unorm8(2.0), 255);
        assert_eq!(pack_unorm8(-1.0), 0);
        assert_eq!(pack_unorm8(f32::NAN), 0);
        assert_eq!(pack_snorm8(-5.0), -127);
        assert_eq!(pack_snorm8(f32::NAN), 0);
        assert_eq!(unpack_snorm8(-128).to_bits(), (-1.0_f32).to_bits());
        assert_eq!(pack_unorm16(1.0), u16::MAX);
        assert_eq!(pack_snorm16(-1.0), -32767);
        assert_eq!(pack_snorm16(unpack_snorm16(12345)), 12345);

        let word = pack_rgb10a2([1.0, 0.0, 0.5, 1.0]);
        assert_eq!(word, 0x3FF | (512 << 20) | (3 << 30));
        let back = unpack_rgb10a2(word);
        assert!((back[2] - 0.5).abs() < 1e-3 && back[0] >= 1.0 && back[3] >= 1.0);
        let signed = pack_rgb10a2_snorm([-1.0, 0.25, 1.0, -1.0]);
        let back = unpack_rgb10a2_snorm(signed);
        assert!((back[0] + 1.0).abs() < 1e-6 && (back[1] - 0.25).abs() < 2e-3);
        assert!((back[2] - 1.0).abs() < 1e-6 && (back[3] + 1.0).abs() < 1e-6);
    }

    #[test]
    fn octahedral_normals_survive_encoding() {
        let mut worst = 0.0_f32;
        for i in 0..400 {
            // A spiral over the whole sphere.
            let z = 1.0 - (i as f32 + 0.5) / 200.0;
            let radius = (1.0 - z * z).sqrt();
            let angle = i as f32 * 2.399_963;
            let n = Vec3::new(radius * angle.cos(), radius * angle.sin(), z);
            let encoded = octahedral_encode(n);
            assert!(encoded.x.abs() <= 1.0 && encoded.y.abs() <= 1.0);
            assert!((octahedral_decode(encoded) - n).length() < 1e-5, "{n:?}");
            worst = worst.max((unpack_octahedral_snorm16(pack_octahedral_snorm16(n)) - n).length());
        }
        assert!(worst < 1e-4, "16-bit octahedral error {worst}");
        for axis in [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z] {
            assert!((octahedral_decode(octahedral_encode(axis)) - axis).length() < 1e-6);
        }
        assert_eq!(octahedral_encode(Vec3::ZERO), Vec2::ZERO);
    }
}
