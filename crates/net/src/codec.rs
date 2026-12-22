//! Bounds-checked readers and writers for the connection, transport,
//! replication and rollback protocols, and the precise refusal every one
//! of their parsers returns.
//!
//! Every byte read here may come from a hostile peer, so nothing in this
//! module indexes, panics or allocates: a read past the end is a
//! [`DecodeError`] naming the field and the byte offset, and a write past
//! the end is an [`EncodeError`] naming how much room was missing.
//!
//! Integers are little-endian. [`BitWriter`] and [`BitReader`] pack values
//! least significant bit first, which is what quantised state uses; both
//! insist on one spelling per value, so unused high bits of the last byte
//! must be zero and nothing may trail the last field.

use core::fmt;

/// Why a reader refused its input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeErrorKind {
    /// The input ended before the field did.
    Truncated {
        /// Bytes (or, for a bit reader, bits) the field needed.
        needed: usize,
        /// Bytes (or bits) that were left.
        available: usize,
    },
    /// A number was outside the range the format allows.
    OutOfRange {
        /// The value read.
        value: u64,
        /// The smallest legal value.
        min: u64,
        /// The largest legal value.
        max: u64,
    },
    /// A closed enumeration held a value it does not define.
    UnknownTag {
        /// The value read.
        value: u64,
    },
    /// A fixed value (magic, protocol, version, key) did not match.
    Mismatch {
        /// What this side requires.
        expected: u64,
        /// What arrived.
        found: u64,
    },
    /// A reserved or padding byte (or bit) was not zero.
    NonZeroPadding,
    /// Bytes remained after the last field.
    TrailingBytes {
        /// How many.
        count: usize,
    },
    /// The fields are individually legal but break a structural rule.
    Malformed {
        /// The rule that was broken.
        reason: &'static str,
    },
}

/// A refused input: where, which field, and why.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError {
    /// Byte offset of the field from the start of the buffer the reader
    /// was given.
    pub offset: usize,
    /// The field being read, as the format names it.
    pub field: &'static str,
    /// What was wrong with it.
    pub kind: DecodeErrorKind,
}

impl DecodeError {
    /// A refusal of `field` at `offset`.
    #[must_use]
    pub const fn new(offset: usize, field: &'static str, kind: DecodeErrorKind) -> Self {
        Self {
            offset,
            field,
            kind,
        }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} at byte {}: ", self.field, self.offset)?;
        match self.kind {
            DecodeErrorKind::Truncated { needed, available } => {
                write!(f, "truncated, needed {needed} and {available} remained")
            }
            DecodeErrorKind::OutOfRange { value, min, max } => {
                write!(f, "{value} is outside {min}..={max}")
            }
            DecodeErrorKind::UnknownTag { value } => write!(f, "unknown tag {value}"),
            DecodeErrorKind::Mismatch { expected, found } => {
                write!(f, "expected {expected:#x}, found {found:#x}")
            }
            DecodeErrorKind::NonZeroPadding => f.write_str("reserved bits are not zero"),
            DecodeErrorKind::TrailingBytes { count } => {
                write!(f, "{count} bytes follow the last field")
            }
            DecodeErrorKind::Malformed { reason } => f.write_str(reason),
        }
    }
}

impl core::error::Error for DecodeError {}

/// A writer ran out of room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodeError {
    /// Bytes the write needed.
    pub needed: usize,
    /// Bytes that were left in the output.
    pub available: usize,
}

impl fmt::Display for EncodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "output buffer too small: needed {} bytes, {} left",
            self.needed, self.available
        )
    }
}

impl core::error::Error for EncodeError {}

/// A little-endian writer over a caller's buffer.
#[derive(Debug)]
pub struct ByteWriter<'a> {
    out: &'a mut [u8],
    pos: usize,
}

impl<'a> ByteWriter<'a> {
    /// A writer that starts at the first byte of `out`.
    pub const fn new(out: &'a mut [u8]) -> Self {
        Self { out, pos: 0 }
    }

    /// Bytes written so far.
    #[must_use]
    pub const fn position(&self) -> usize {
        self.pos
    }

    /// Bytes still free.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.out.len().saturating_sub(self.pos)
    }

    /// The bytes written so far.
    #[must_use]
    pub fn written(&self) -> &[u8] {
        self.out.get(..self.pos).unwrap_or(&[])
    }

    /// Reserves `len` bytes and returns them for the caller to fill.
    ///
    /// # Errors
    /// [`EncodeError`] when fewer than `len` bytes remain.
    pub fn reserve(&mut self, len: usize) -> Result<&mut [u8], EncodeError> {
        let available = self.remaining();
        let end = self
            .pos
            .checked_add(len)
            .filter(|_| len <= available)
            .ok_or(EncodeError {
                needed: len,
                available,
            })?;
        let start = self.pos;
        self.pos = end;
        self.out.get_mut(start..end).ok_or(EncodeError {
            needed: len,
            available,
        })
    }

    /// Writes raw bytes.
    ///
    /// # Errors
    /// [`EncodeError`] when the bytes do not fit.
    pub fn put_bytes(&mut self, bytes: &[u8]) -> Result<(), EncodeError> {
        self.reserve(bytes.len())?.copy_from_slice(bytes);
        Ok(())
    }

    /// Writes `len` zero bytes.
    ///
    /// # Errors
    /// [`EncodeError`] when they do not fit.
    pub fn put_zeros(&mut self, len: usize) -> Result<(), EncodeError> {
        self.reserve(len)?.fill(0);
        Ok(())
    }

    /// Writes one byte.
    ///
    /// # Errors
    /// [`EncodeError`] when it does not fit.
    pub fn put_u8(&mut self, value: u8) -> Result<(), EncodeError> {
        self.put_bytes(&[value])
    }

    /// Writes a little-endian `u16`.
    ///
    /// # Errors
    /// [`EncodeError`] when it does not fit.
    pub fn put_u16(&mut self, value: u16) -> Result<(), EncodeError> {
        self.put_bytes(&value.to_le_bytes())
    }

    /// Writes a little-endian `u32`.
    ///
    /// # Errors
    /// [`EncodeError`] when it does not fit.
    pub fn put_u32(&mut self, value: u32) -> Result<(), EncodeError> {
        self.put_bytes(&value.to_le_bytes())
    }

    /// Writes a little-endian `u64`.
    ///
    /// # Errors
    /// [`EncodeError`] when it does not fit.
    pub fn put_u64(&mut self, value: u64) -> Result<(), EncodeError> {
        self.put_bytes(&value.to_le_bytes())
    }

    /// Overwrites a `u16` already reserved at `offset` (a length that is
    /// only known once the body after it is written).
    ///
    /// # Errors
    /// [`EncodeError`] when `offset` does not name two written bytes.
    pub fn patch_u16(&mut self, offset: usize, value: u16) -> Result<(), EncodeError> {
        let end = offset.checked_add(2).filter(|end| *end <= self.pos);
        let slot = end.and_then(|end| self.out.get_mut(offset..end));
        match slot {
            Some(slot) => {
                slot.copy_from_slice(&value.to_le_bytes());
                Ok(())
            }
            None => Err(EncodeError {
                needed: 2,
                available: self.pos.saturating_sub(offset),
            }),
        }
    }
}

/// A little-endian reader over untrusted bytes.
#[derive(Clone, Debug)]
pub struct ByteReader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> ByteReader<'a> {
    /// A reader positioned at the first byte of `bytes`.
    #[must_use]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, pos: 0 }
    }

    /// Offset of the next byte to be read.
    #[must_use]
    pub const fn position(&self) -> usize {
        self.pos
    }

    /// Bytes not yet read.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    /// Whether every byte has been read.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    /// A refusal of `field` at the current position.
    #[must_use]
    pub const fn error(&self, field: &'static str, kind: DecodeErrorKind) -> DecodeError {
        DecodeError::new(self.pos, field, kind)
    }

    /// Reads `len` raw bytes.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] when fewer remain.
    pub fn bytes(&mut self, len: usize, field: &'static str) -> Result<&'a [u8], DecodeError> {
        let available = self.remaining();
        let truncated = self.error(
            field,
            DecodeErrorKind::Truncated {
                needed: len,
                available,
            },
        );
        if len > available {
            return Err(truncated);
        }
        let end = self.pos.checked_add(len).ok_or(truncated)?;
        let slice = self.bytes.get(self.pos..end).ok_or(truncated)?;
        self.pos = end;
        Ok(slice)
    }

    /// Reads exactly `N` bytes as an array.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] when fewer remain.
    pub fn array<const N: usize>(&mut self, field: &'static str) -> Result<[u8; N], DecodeError> {
        let Some(array) = self
            .bytes
            .get(self.pos..)
            .and_then(<[u8]>::first_chunk::<N>)
        else {
            return Err(self.error(
                field,
                DecodeErrorKind::Truncated {
                    needed: N,
                    available: self.remaining(),
                },
            ));
        };
        self.pos = self.pos.saturating_add(N);
        Ok(*array)
    }

    /// Reads one byte.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] at the end of input.
    pub fn u8(&mut self, field: &'static str) -> Result<u8, DecodeError> {
        let [byte] = self.array::<1>(field)?;
        Ok(byte)
    }

    /// Reads a little-endian `u16`.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] when fewer than two bytes remain.
    pub fn u16(&mut self, field: &'static str) -> Result<u16, DecodeError> {
        Ok(u16::from_le_bytes(self.array(field)?))
    }

    /// Reads a little-endian `u32`.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] when fewer than four bytes remain.
    pub fn u32(&mut self, field: &'static str) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.array(field)?))
    }

    /// Reads a little-endian `u64`.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] when fewer than eight bytes remain.
    pub fn u64(&mut self, field: &'static str) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.array(field)?))
    }

    /// Reads one byte that must lie in `min..=max`.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] or [`DecodeErrorKind::OutOfRange`].
    pub fn u8_in(&mut self, field: &'static str, min: u8, max: u8) -> Result<u8, DecodeError> {
        let start = self.pos;
        let value = self.u8(field)?;
        if value < min || value > max {
            return Err(DecodeError::new(
                start,
                field,
                DecodeErrorKind::OutOfRange {
                    value: value.into(),
                    min: min.into(),
                    max: max.into(),
                },
            ));
        }
        Ok(value)
    }

    /// Reads a `u16` that must lie in `min..=max`.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] or [`DecodeErrorKind::OutOfRange`].
    pub fn u16_in(&mut self, field: &'static str, min: u16, max: u16) -> Result<u16, DecodeError> {
        let start = self.pos;
        let value = self.u16(field)?;
        if value < min || value > max {
            return Err(DecodeError::new(
                start,
                field,
                DecodeErrorKind::OutOfRange {
                    value: value.into(),
                    min: min.into(),
                    max: max.into(),
                },
            ));
        }
        Ok(value)
    }

    /// Reads a boolean byte, which must be exactly 0 or 1.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] or [`DecodeErrorKind::OutOfRange`].
    pub fn bool(&mut self, field: &'static str) -> Result<bool, DecodeError> {
        Ok(self.u8_in(field, 0, 1)? == 1)
    }

    /// Reads a `u64` that must equal `expected` (a magic, protocol or key).
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] or [`DecodeErrorKind::Mismatch`].
    pub fn expect_u64(&mut self, field: &'static str, expected: u64) -> Result<(), DecodeError> {
        let start = self.pos;
        let found = self.u64(field)?;
        if found == expected {
            Ok(())
        } else {
            Err(DecodeError::new(
                start,
                field,
                DecodeErrorKind::Mismatch { expected, found },
            ))
        }
    }

    /// Consumes `len` bytes that must all be zero.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] or [`DecodeErrorKind::NonZeroPadding`]
    /// (at the offset of the first non-zero byte).
    pub fn zeros(&mut self, len: usize, field: &'static str) -> Result<(), DecodeError> {
        let start = self.pos;
        let slice = self.bytes(len, field)?;
        match slice.iter().position(|byte| *byte != 0) {
            None => Ok(()),
            Some(at) => Err(DecodeError::new(
                start.saturating_add(at),
                field,
                DecodeErrorKind::NonZeroPadding,
            )),
        }
    }

    /// Succeeds only when every byte has been read.
    ///
    /// # Errors
    /// [`DecodeErrorKind::TrailingBytes`] otherwise.
    pub const fn finish(&self, field: &'static str) -> Result<(), DecodeError> {
        let count = self.remaining();
        if count == 0 {
            Ok(())
        } else {
            Err(self.error(field, DecodeErrorKind::TrailingBytes { count }))
        }
    }
}

/// The mask of the low `bits` bits of a `u64`, for `bits` in `0..=64`.
const fn low_mask(bits: u32) -> u64 {
    if bits >= 64 {
        u64::MAX
    } else {
        (1u64 << bits).wrapping_sub(1)
    }
}

/// The position of bit `bit` inside its byte, `0..8`.
#[allow(
    clippy::cast_possible_truncation,
    reason = "masked to three bits on the same line"
)]
const fn bit_in_byte(bit: usize) -> u32 {
    (bit & 7) as u32
}

/// A bit-packing writer over a caller's buffer, least significant bit
/// first.
#[derive(Debug)]
pub struct BitWriter<'a> {
    out: &'a mut [u8],
    /// Bits written so far.
    bit: usize,
}

impl<'a> BitWriter<'a> {
    /// A writer that starts at the first bit of `out`. The buffer is
    /// cleared as bits are written, so it need not start zeroed.
    pub const fn new(out: &'a mut [u8]) -> Self {
        Self { out, bit: 0 }
    }

    /// Bits written so far.
    #[must_use]
    pub const fn bits_written(&self) -> usize {
        self.bit
    }

    /// Whole bytes the written bits occupy.
    #[must_use]
    pub const fn bytes_written(&self) -> usize {
        self.bit.div_ceil(8)
    }

    /// Bits still free.
    #[must_use]
    pub const fn bits_remaining(&self) -> usize {
        self.out.len().saturating_mul(8).saturating_sub(self.bit)
    }

    /// Writes the low `bits` bits of `value`; `bits` is at most 64. Bits
    /// of `value` above `bits` are ignored.
    ///
    /// # Errors
    /// [`EncodeError`] (in bytes) when the bits do not fit.
    pub fn put_bits(&mut self, value: u64, bits: u32) -> Result<(), EncodeError> {
        let bits = bits.min(64);
        let wanted = bits as usize;
        let too_short = EncodeError {
            needed: wanted.div_ceil(8),
            available: self.bits_remaining() / 8,
        };
        if wanted > self.bits_remaining() {
            return Err(too_short);
        }
        let mut value = value & low_mask(bits);
        let mut left = bits;
        while left > 0 {
            let byte_index = self.bit / 8;
            let offset = bit_in_byte(self.bit);
            let room = 8u32.saturating_sub(offset);
            let take = room.min(left);
            let byte = self.out.get_mut(byte_index).ok_or(too_short)?;
            if offset == 0 {
                *byte = 0;
            }
            #[allow(
                clippy::cast_possible_truncation,
                reason = "masked to at most eight bits on the same line"
            )]
            let chunk = (value & low_mask(take)) as u8;
            *byte |= chunk.wrapping_shl(offset);
            value = value.checked_shr(take).unwrap_or(0);
            left = left.saturating_sub(take);
            self.bit = self.bit.saturating_add(take as usize);
        }
        Ok(())
    }

    /// Writes one bit.
    ///
    /// # Errors
    /// [`EncodeError`] when it does not fit.
    pub fn put_bool(&mut self, value: bool) -> Result<(), EncodeError> {
        self.put_bits(u64::from(value), 1)
    }

    /// Writes a signed value in `bits` bits, two's complement. The value
    /// must fit; see [`signed_fits`].
    ///
    /// # Errors
    /// [`EncodeError`] when the bits do not fit in the buffer.
    #[allow(
        clippy::cast_sign_loss,
        reason = "two's complement reinterpretation is the encoding"
    )]
    pub fn put_signed(&mut self, value: i64, bits: u32) -> Result<(), EncodeError> {
        self.put_bits(value as u64, bits)
    }

    /// Ends the stream: returns the number of whole bytes used. The unused
    /// high bits of the last byte are zero.
    #[must_use]
    pub const fn finish(self) -> usize {
        self.bytes_written()
    }
}

/// Whether `value` survives a round trip through `bits` bits of two's
/// complement.
#[must_use]
pub const fn signed_fits(value: i64, bits: u32) -> bool {
    if bits == 0 {
        return value == 0;
    }
    if bits >= 64 {
        return true;
    }
    let shift = 64u32.saturating_sub(bits);
    // A value fits when sign-extending its low bits gives it back.
    value.wrapping_shl(shift).wrapping_shr(shift) == value
}

/// A bit-unpacking reader over untrusted bytes, least significant bit
/// first.
#[derive(Clone, Debug)]
pub struct BitReader<'a> {
    bytes: &'a [u8],
    bit: usize,
    /// Byte offset of `bytes` inside the enclosing datagram, so errors name
    /// positions a reader of the whole packet can find.
    base: usize,
}

impl<'a> BitReader<'a> {
    /// A reader at the first bit of `bytes`; `base` is the offset of
    /// `bytes` inside the enclosing datagram, used in error positions.
    #[must_use]
    pub const fn new(bytes: &'a [u8], base: usize) -> Self {
        Self {
            bytes,
            bit: 0,
            base,
        }
    }

    /// Bits read so far.
    #[must_use]
    pub const fn bits_read(&self) -> usize {
        self.bit
    }

    /// Bits not yet read.
    #[must_use]
    pub const fn bits_remaining(&self) -> usize {
        self.bytes.len().saturating_mul(8).saturating_sub(self.bit)
    }

    /// A refusal of `field` at the byte holding the next bit.
    #[must_use]
    pub const fn error(&self, field: &'static str, kind: DecodeErrorKind) -> DecodeError {
        DecodeError::new(self.base.saturating_add(self.bit / 8), field, kind)
    }

    /// Reads `bits` bits (at most 64) as an unsigned value.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] (in bits) at the end of input.
    pub fn bits(&mut self, bits: u32, field: &'static str) -> Result<u64, DecodeError> {
        let bits = bits.min(64);
        let wanted = bits as usize;
        let available = self.bits_remaining();
        let truncated = self.error(
            field,
            DecodeErrorKind::Truncated {
                needed: wanted,
                available,
            },
        );
        if wanted > available {
            return Err(truncated);
        }
        let mut value = 0u64;
        let mut got = 0u32;
        while got < bits {
            let offset = bit_in_byte(self.bit);
            let take = 8u32.saturating_sub(offset).min(bits.saturating_sub(got));
            let byte = self.bytes.get(self.bit / 8).copied().ok_or(truncated)?;
            let chunk = u64::from(byte.checked_shr(offset).unwrap_or(0)) & low_mask(take);
            value |= chunk.checked_shl(got).unwrap_or(0);
            got = got.saturating_add(take);
            self.bit = self.bit.saturating_add(take as usize);
        }
        Ok(value)
    }

    /// Reads `bits` bits that must lie in `min..=max`.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] or [`DecodeErrorKind::OutOfRange`].
    pub fn bits_in(
        &mut self,
        bits: u32,
        field: &'static str,
        min: u64,
        max: u64,
    ) -> Result<u64, DecodeError> {
        let at = self.error(field, DecodeErrorKind::NonZeroPadding).offset;
        let value = self.bits(bits, field)?;
        if value < min || value > max {
            return Err(DecodeError::new(
                at,
                field,
                DecodeErrorKind::OutOfRange { value, min, max },
            ));
        }
        Ok(value)
    }

    /// Reads one bit.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] at the end of input.
    pub fn bool(&mut self, field: &'static str) -> Result<bool, DecodeError> {
        Ok(self.bits(1, field)? == 1)
    }

    /// Reads a two's-complement value of `bits` bits and sign-extends it.
    ///
    /// # Errors
    /// [`DecodeErrorKind::Truncated`] at the end of input.
    #[allow(
        clippy::cast_possible_wrap,
        reason = "two's complement reinterpretation is the encoding"
    )]
    pub fn signed(&mut self, bits: u32, field: &'static str) -> Result<i64, DecodeError> {
        let raw = self.bits(bits, field)?;
        if bits == 0 {
            return Ok(0);
        }
        let shift = 64u32.saturating_sub(bits.min(64));
        Ok((raw as i64).wrapping_shl(shift).wrapping_shr(shift))
    }

    /// Succeeds only when the stream ends here: the rest of the current
    /// byte is zero and no whole byte follows.
    ///
    /// # Errors
    /// [`DecodeErrorKind::NonZeroPadding`] or
    /// [`DecodeErrorKind::TrailingBytes`].
    pub fn finish(&self, field: &'static str) -> Result<(), DecodeError> {
        let used = self.bit.div_ceil(8);
        let trailing = self.bytes.len().saturating_sub(used);
        if trailing > 0 {
            return Err(DecodeError::new(
                self.base.saturating_add(used),
                field,
                DecodeErrorKind::TrailingBytes { count: trailing },
            ));
        }
        let offset = bit_in_byte(self.bit);
        if offset != 0 {
            let last = self.bytes.get(self.bit / 8).copied().unwrap_or(0);
            if last.checked_shr(offset).unwrap_or(0) != 0 {
                return Err(self.error(field, DecodeErrorKind::NonZeroPadding));
            }
        }
        Ok(())
    }
}

/// SipHash-2-4 of `data` under a 128-bit `key`: a keyed pseudorandom
/// function, used here to mint challenge tokens and session keys that an
/// off-path attacker cannot forge without the key.
///
/// Implemented from the published specification (Aumasson and Bernstein,
/// 2012) and checked against its test vectors.
#[must_use]
pub fn siphash24(key: &[u8; 16], data: &[u8]) -> u64 {
    let [
        a0,
        a1,
        a2,
        a3,
        a4,
        a5,
        a6,
        a7,
        b0,
        b1,
        b2,
        b3,
        b4,
        b5,
        b6,
        b7,
    ] = *key;
    let k0 = u64::from_le_bytes([a0, a1, a2, a3, a4, a5, a6, a7]);
    let k1 = u64::from_le_bytes([b0, b1, b2, b3, b4, b5, b6, b7]);
    let mut v = [
        k0 ^ 0x736f_6d65_7073_6575,
        k1 ^ 0x646f_7261_6e64_6f6d,
        k0 ^ 0x6c79_6765_6e65_7261,
        k1 ^ 0x7465_6462_7974_6573,
    ];
    let (words, tail) = data.as_chunks::<8>();
    for word in words {
        let m = u64::from_le_bytes(*word);
        v[3] ^= m;
        sip_round(&mut v);
        sip_round(&mut v);
        v[0] ^= m;
    }
    let mut last = [0u8; 8];
    for (slot, byte) in last.iter_mut().zip(tail) {
        *slot = *byte;
    }
    #[allow(
        clippy::cast_possible_truncation,
        reason = "SipHash folds the length modulo 256 into the last word by definition"
    )]
    let length_byte = data.len() as u8;
    last[7] = length_byte;
    let m = u64::from_le_bytes(last);
    v[3] ^= m;
    sip_round(&mut v);
    sip_round(&mut v);
    v[0] ^= m;
    v[2] ^= 0xff;
    for _ in 0..4 {
        sip_round(&mut v);
    }
    v[0] ^ v[1] ^ v[2] ^ v[3]
}

fn sip_round(v: &mut [u64; 4]) {
    let [mut v0, mut v1, mut v2, mut v3] = *v;
    v0 = v0.wrapping_add(v1);
    v1 = v1.rotate_left(13);
    v1 ^= v0;
    v0 = v0.rotate_left(32);
    v2 = v2.wrapping_add(v3);
    v3 = v3.rotate_left(16);
    v3 ^= v2;
    v0 = v0.wrapping_add(v3);
    v3 = v3.rotate_left(21);
    v3 ^= v0;
    v2 = v2.wrapping_add(v1);
    v1 = v1.rotate_left(17);
    v1 ^= v2;
    v2 = v2.rotate_left(32);
    *v = [v0, v1, v2, v3];
}

#[cfg(test)]
mod tests {
    #![allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]

    use super::*;

    #[test]
    fn refusals_identify_the_field_offset_and_fault() {
        use DecodeErrorKind::{
            Malformed, Mismatch, NonZeroPadding, OutOfRange, TrailingBytes, Truncated, UnknownTag,
        };
        for (kind, reason) in [
            (
                Truncated {
                    needed: 3,
                    available: 2,
                },
                "truncated, needed 3 and 2 remained",
            ),
            (
                OutOfRange {
                    value: 4,
                    min: 0,
                    max: 2,
                },
                "4 is outside 0..=2",
            ),
            (UnknownTag { value: 7 }, "unknown tag 7"),
            (
                Mismatch {
                    expected: 32,
                    found: 64,
                },
                "expected 0x20, found 0x40",
            ),
            (NonZeroPadding, "reserved bits are not zero"),
            (TrailingBytes { count: 2 }, "2 bytes follow the last field"),
            (
                Malformed {
                    reason: "duplicate id",
                },
                "duplicate id",
            ),
        ] {
            assert_eq!(
                DecodeError::new(8, "payload", kind).to_string(),
                format!("payload at byte 8: {reason}")
            );
        }
    }

    #[test]
    fn byte_flags_are_canonical_and_a_partial_patch_preserves_the_body() {
        let mut r = ByteReader::new(&[1, 0, 2]);
        assert!(r.bool("active").unwrap());
        assert!(!r.bool("idle").unwrap());
        assert_eq!(r.u16("missing").unwrap_err().offset, 2);
        assert_eq!(r.bool("bad").unwrap_err().offset, 2);
        let mut out = [0; 8];
        let mut w = ByteWriter::new(&mut out);
        w.put_u16(42).unwrap();
        let err = w.patch_u16(1, 1000).unwrap_err();
        assert_eq!(
            err.to_string(),
            "output buffer too small: needed 2 bytes, 1 left"
        );
        assert!(w.patch_u16(usize::MAX, 1).is_err());
        assert_eq!(w.written(), &[42, 0]);
    }

    #[test]
    fn a_failed_bit_write_leaves_the_tail_usable() {
        let mut out = [0xff];
        let mut w = BitWriter::new(&mut out);
        w.put_bool(true).unwrap();
        assert_eq!(
            w.put_bits(255, 8),
            Err(EncodeError {
                needed: 1,
                available: 0
            })
        );
        w.put_bits(3, 7).unwrap();
        assert_eq!(out, [7]);
        let mut r = BitReader::new(&out, 0);
        assert_eq!(r.signed(0, "empty"), Ok(0));
        assert_eq!(r.bits_read(), 0);
        assert_eq!(r.bits(8, "payload"), Ok(7));
        assert_eq!(r.bits_read(), 8);
        assert!(signed_fits(i64::MIN, 64));
    }

    #[test]
    fn siphash_matches_the_published_vectors() {
        let key: [u8; 16] = core::array::from_fn(|i| u8::try_from(i).unwrap());
        let message: Vec<u8> = (0u8..15).collect();
        assert_eq!(siphash24(&key, &message), 0xa129_ca61_49be_45e5);
        assert_eq!(siphash24(&key, &[]), 0x726f_db47_dd0e_0e31);
        // Eight bytes: exercises a full word and an empty tail.
        let eight: Vec<u8> = (0u8..8).collect();
        assert_eq!(siphash24(&key, &eight), 0x93f5_f579_9a93_2462);
    }

    #[test]
    fn bits_round_trip_and_refuse_trailing_garbage() {
        let mut buf = [0xffu8; 16];
        let mut w = BitWriter::new(&mut buf);
        w.put_bits(5, 3).unwrap();
        w.put_bool(true).unwrap();
        w.put_signed(-3, 5).unwrap();
        w.put_bits(0xdead_beef, 32).unwrap();
        w.put_bits(u64::MAX, 64).unwrap();
        let len = w.finish();
        assert_eq!(len, (3 + 1 + 5 + 32 + 64usize).div_ceil(8));
        let mut r = BitReader::new(&buf[..len], 0);
        assert_eq!(r.bits(3, "a").unwrap(), 5);
        assert!(r.bool("b").unwrap());
        assert_eq!(r.signed(5, "c").unwrap(), -3);
        assert_eq!(r.bits(32, "d").unwrap(), 0xdead_beef);
        assert_eq!(r.bits(64, "e").unwrap(), u64::MAX);
        r.finish("end").unwrap();

        // A stray high bit in the final byte is a second spelling.
        let mut bad = buf;
        bad[len - 1] |= 0x80;
        let mut r = BitReader::new(&bad[..len], 0);
        r.bits(3, "a").unwrap();
        r.bits(1, "b").unwrap();
        r.bits(5, "c").unwrap();
        r.bits(32, "d").unwrap();
        r.bits(64, "e").unwrap();
        assert_eq!(
            r.finish("end").unwrap_err().kind,
            DecodeErrorKind::NonZeroPadding
        );
    }

    #[test]
    fn signed_fit_is_exact_at_the_edges() {
        assert!(signed_fits(-16, 5));
        assert!(signed_fits(15, 5));
        assert!(!signed_fits(16, 5));
        assert!(!signed_fits(-17, 5));
        assert!(signed_fits(0, 0));
        assert!(!signed_fits(1, 0));
    }

    #[test]
    fn byte_reader_names_field_and_offset() {
        let bytes = [1u8, 2, 3];
        let mut r = ByteReader::new(&bytes);
        assert_eq!(r.u8("first").unwrap(), 1);
        let err = r.u32("second").unwrap_err();
        assert_eq!(err.offset, 1);
        assert_eq!(err.field, "second");
        assert_eq!(
            err.kind,
            DecodeErrorKind::Truncated {
                needed: 4,
                available: 2
            }
        );
        let mut r = ByteReader::new(&[0, 0, 7, 0]);
        let err = r.zeros(4, "pad").unwrap_err();
        assert_eq!(err.offset, 2);
        assert_eq!(err.kind, DecodeErrorKind::NonZeroPadding);
    }

    #[test]
    fn writer_refuses_rather_than_truncating() {
        let mut buf = [0u8; 3];
        let mut w = ByteWriter::new(&mut buf);
        w.put_u16(7).unwrap();
        assert_eq!(
            w.put_u16(9).unwrap_err(),
            EncodeError {
                needed: 2,
                available: 1
            }
        );
        assert_eq!(w.position(), 2);
        w.patch_u16(0, 0x0102).unwrap();
        assert_eq!(w.written(), &[2, 1]);
    }
}
