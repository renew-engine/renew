//! Exp-Golomb codes over the shared bit writer and reader: the variable
//! width integers a snapshot spends on counts, entity id gaps, baseline
//! ages and tick deltas.
//!
//! An order-`k` code writes `n = (value >> k) + 1` as `len - 1` zero bits,
//! a one bit, the `len - 1` bits of `n` below its top bit, and then the low
//! `k` bits of `value`, where `len` is the bit length of `n`. Small values
//! cost few bits (`0` costs `k + 1`), every value has exactly one spelling,
//! and the reader refuses a prefix longer than any `u64` needs.

use crate::codec::{BitReader, BitWriter, DecodeError, DecodeErrorKind, EncodeError};

use super::quantize::low_mask;

/// Bit length of `(value >> k) + 1`, in `1..=65`.
fn prefix_len(value: u64, k: u32) -> u32 {
    let n = u128::from(value.checked_shr(k).unwrap_or(0)).saturating_add(1);
    128u32.saturating_sub(n.leading_zeros())
}

/// Bits an order-`k` code spends on `value`.
pub(crate) fn exp_golomb_len(value: u64, k: u32) -> u32 {
    prefix_len(value, k)
        .saturating_mul(2)
        .saturating_sub(1)
        .saturating_add(k)
}

/// Writes `value` as an order-`k` code.
pub(crate) fn put_exp_golomb(w: &mut BitWriter<'_>, value: u64, k: u32) -> Result<(), EncodeError> {
    let len = prefix_len(value, k);
    let payload_bits = len.saturating_sub(1);
    let n = u128::from(value.checked_shr(k).unwrap_or(0)).saturating_add(1);
    w.put_bits(0, payload_bits)?;
    w.put_bool(true)?;
    // The bits of `n` below its top one: at most 64 of them.
    let payload = u64::try_from(n & u128::from(low_mask(payload_bits))).unwrap_or(0);
    w.put_bits(payload, payload_bits)?;
    w.put_bits(value & low_mask(k), k)
}

/// Reads an order-`k` code that must not exceed `max`.
pub(crate) fn read_exp_golomb(
    r: &mut BitReader<'_>,
    k: u32,
    max: u64,
    field: &'static str,
) -> Result<u64, DecodeError> {
    let at = r.error(field, DecodeErrorKind::NonZeroPadding).offset;
    let mut zeros = 0u32;
    while !r.bool(field)? {
        zeros = zeros.saturating_add(1);
        if zeros > 64 {
            return Err(DecodeError::new(
                at,
                field,
                DecodeErrorKind::Malformed {
                    reason: "variable-length prefix longer than any 64-bit value needs",
                },
            ));
        }
    }
    let payload = r.bits(zeros, field)?;
    let n = 1u128.checked_shl(zeros).unwrap_or(0) | u128::from(payload);
    let high = n.saturating_sub(1);
    let low = r.bits(k, field)?;
    let value = high
        .checked_shl(k)
        .map(|shifted| shifted | u128::from(low))
        .and_then(|v| u64::try_from(v).ok());
    match value {
        Some(value) if value <= max => Ok(value),
        Some(value) => Err(DecodeError::new(
            at,
            field,
            DecodeErrorKind::OutOfRange { value, min: 0, max },
        )),
        None => Err(DecodeError::new(
            at,
            field,
            DecodeErrorKind::OutOfRange {
                value: u64::MAX,
                min: 0,
                max,
            },
        )),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

    use super::*;

    #[test]
    fn a_valid_length_can_still_overflow_the_value() {
        // n = 2^64 + 1 and k = 0 would decode to 2^64.
        let mut bytes = [0; 17];
        bytes[8] = 3;
        let mut reader = BitReader::new(&bytes, 9);
        let err = read_exp_golomb(&mut reader, 0, u64::MAX, "tick").unwrap_err();
        assert_eq!(err.offset, 9);
        assert!(matches!(err.kind, DecodeErrorKind::OutOfRange { .. }));
    }

    #[test]
    fn codes_round_trip_and_cost_what_they_say() {
        let values = [0u64, 1, 2, 3, 6, 7, 100, 1 << 31, u64::MAX >> 3, u64::MAX];
        for k in [0u32, 1, 2, 5] {
            let mut buf = [0u8; 64];
            let mut w = BitWriter::new(&mut buf);
            let mut expected = 0usize;
            for &v in &values {
                put_exp_golomb(&mut w, v, k).unwrap();
                expected += exp_golomb_len(v, k) as usize;
                assert_eq!(w.bits_written(), expected, "length of {v} at order {k}");
            }
            let len = w.finish();
            let mut r = BitReader::new(&buf[..len], 0);
            for &v in &values {
                assert_eq!(read_exp_golomb(&mut r, k, u64::MAX, "v").unwrap(), v);
            }
            r.finish("end").unwrap();
        }
        assert_eq!(exp_golomb_len(0, 0), 1);
        assert_eq!(exp_golomb_len(1, 0), 3);
    }

    #[test]
    fn an_endless_prefix_is_refused() {
        let zeros = [0u8; 16];
        let mut r = BitReader::new(&zeros, 0);
        let err = read_exp_golomb(&mut r, 0, u64::MAX, "v").unwrap_err();
        assert!(matches!(err.kind, DecodeErrorKind::Malformed { .. }));
        let mut buf = [0u8; 8];
        let mut w = BitWriter::new(&mut buf);
        put_exp_golomb(&mut w, 9, 0).unwrap();
        let len = w.finish();
        let mut r = BitReader::new(&buf[..len], 0);
        let err = read_exp_golomb(&mut r, 0, 8, "v").unwrap_err();
        assert_eq!(
            err.kind,
            DecodeErrorKind::OutOfRange {
                value: 9,
                min: 0,
                max: 8
            }
        );
    }
}
