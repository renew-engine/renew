//! Explicit little-endian binary encoding.
//!
//! A [`Writer`] appends to a byte vector; a [`Reader`] walks a byte
//! slice and checks every step. Nothing depends on the machine's byte
//! order or on how a compiler lays out a struct: every value is written
//! field by field, in a stated width.
//!
//! # Growing a format without breaking old saves
//!
//! Wrap anything that may gain fields later in a **record**:
//! [`Writer::begin_record`] / [`Writer::end_record`] put a length in
//! front of it. A newer reader of an older record finds the record ends
//! early and uses defaults ([`Reader::optional`]); an older reader of a
//! newer record reads the fields it knows and the rest is skipped,
//! because [`Reader::record`] hands back a reader over exactly the
//! record's bytes and moves past all of them.
//!
//! ```
//! use renew_save::binary::{Reader, Writer};
//!
//! let mut writer = Writer::new();
//! let mark = writer.begin_record();
//! writer.u32(7);
//! writer.str("scout");
//! writer.f32(1.5); // a field added in a later version
//! writer.end_record(mark)?;
//! let bytes = writer.into_bytes();
//!
//! let mut reader = Reader::new(&bytes);
//! let mut record = reader.record()?;
//! let id = record.u32()?;
//! let name = record.str()?;
//! let speed = record.optional(Reader::f32)?.unwrap_or(1.0);
//! let armour = record.optional(Reader::u8)?.unwrap_or(0); // not written yet
//! assert_eq!((id, name, speed, armour), (7, "scout", 1.5, 0));
//! reader.finish()?;
//! # Ok::<(), renew_save::SaveError>(())
//! ```

pub use crate::codec::{Decode, Encode};
use crate::error::SaveError;

/// Where a record's length prefix lives, handed back by
/// [`Writer::begin_record`] for [`Writer::end_record`] to fill in.
#[derive(Debug)]
#[must_use = "a record that is never ended keeps a length of zero"]
pub struct RecordMark {
    /// Offset of the four length bytes.
    at: usize,
}

/// Appends little-endian values to a byte vector it owns.
#[derive(Clone, Debug, Default)]
pub struct Writer {
    bytes: Vec<u8>,
}

macro_rules! write_slices {
    ($($(#[$doc:meta])* $name:ident: $kind:ty),* $(,)?) => {$(
        $(#[$doc])*
        pub fn $name(&mut self, values: &[$kind]) {
            self.len_prefix(values.len());
            self.bytes.reserve(size_of_val(values));
            for value in values {
                self.bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
    )*};
}

macro_rules! read_vecs {
    ($($(#[$doc:meta])* $name:ident: $kind:ty),* $(,)?) => {$(
        $(#[$doc])*
        ///
        /// # Errors
        ///
        /// [`SaveError::UnexpectedEnd`] if the count is more than the
        /// data left can hold; nothing is allocated for such a count.
        pub fn $name(&mut self) -> Result<Vec<$kind>, SaveError> {
            let count = self.array_len(size_of::<$kind>())?;
            let bytes = self.take(count * size_of::<$kind>())?;
            let (elements, _) = bytes.as_chunks::<{ size_of::<$kind>() }>();
            Ok(elements
                .iter()
                .map(|element| <$kind>::from_le_bytes(*element))
                .collect())
        }
    )*};
}

macro_rules! write_primitives {
    ($($(#[$doc:meta])* $name:ident: $kind:ty),* $(,)?) => {$(
        $(#[$doc])*
        pub fn $name(&mut self, value: $kind) {
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
    )*};
}

impl Writer {
    /// An empty writer.
    #[must_use]
    pub const fn new() -> Self {
        Self { bytes: Vec::new() }
    }

    /// An empty writer with room for `capacity` bytes.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            bytes: Vec::with_capacity(capacity),
        }
    }

    /// A writer that appends to `bytes`.
    #[must_use]
    pub const fn from_vec(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    /// The bytes written.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// The bytes written so far.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// How many bytes have been written.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether nothing has been written.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Forget everything written, keeping the allocation.
    pub fn clear(&mut self) {
        self.bytes.clear();
    }

    write_primitives! {
        /// One byte.
        u8: u8,
        /// Two bytes, little-endian.
        u16: u16,
        /// Four bytes, little-endian.
        u32: u32,
        /// Eight bytes, little-endian.
        u64: u64,
        /// One byte, two's complement.
        i8: i8,
        /// Two bytes, little-endian two's complement.
        i16: i16,
        /// Four bytes, little-endian two's complement.
        i32: i32,
        /// Eight bytes, little-endian two's complement.
        i64: i64,
        /// The four bytes of the IEEE 754 bit pattern, little-endian.
        /// Every bit is kept, NaN payloads included.
        f32: f32,
        /// The eight bytes of the IEEE 754 bit pattern, little-endian.
        f64: f64,
    }

    /// One byte: 1 for `true`, 0 for `false`.
    pub fn bool(&mut self, value: bool) {
        self.bytes.push(u8::from(value));
    }

    /// An unsigned integer in one to ten bytes: seven bits per byte, low
    /// bits first, the top bit of each byte saying another follows.
    /// Small values take one byte.
    pub fn var_u64(&mut self, mut value: u64) {
        while value >= 0x80 {
            self.bytes.push((value & 0x7F) as u8 | 0x80);
            value >>= 7;
        }
        #[expect(clippy::cast_possible_truncation, reason = "below 0x80")]
        self.bytes.push(value as u8);
    }

    /// A signed integer as a variable-length integer, zigzag encoded so
    /// that values near zero of either sign stay short.
    pub fn var_i64(&mut self, value: i64) {
        self.var_u64(zigzag(value));
    }

    /// A length: [`var_u64`](Self::var_u64) of a `usize`.
    pub fn len_prefix(&mut self, len: usize) {
        self.var_u64(len as u64);
    }

    /// Bytes with their length in front.
    pub fn bytes(&mut self, bytes: &[u8]) {
        self.len_prefix(bytes.len());
        self.bytes.extend_from_slice(bytes);
    }

    /// UTF-8 text with its byte length in front.
    pub fn str(&mut self, text: &str) {
        self.bytes(text.as_bytes());
    }

    /// Bytes exactly as given, with no length; the reader must know how
    /// many to take ([`Reader::raw`]).
    pub fn raw(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    /// The element count of an array whose elements follow.
    pub fn array_len(&mut self, count: usize) {
        self.len_prefix(count);
    }

    /// A fixed-point value, as the eight bytes of its raw bits (for the
    /// engine's Q47.16 `Fixed`, `to_bits()`). Exact: no float is
    /// involved.
    pub fn fixed(&mut self, bits: i64) {
        self.i64(bits);
    }

    /// A run of fixed-point values: the count, then each value as the
    /// zigzag variable-length difference from the one before it.
    ///
    /// Positions, timers and other slowly varying quantities differ
    /// little from their neighbours, so a value close to the one before
    /// it takes a byte or two instead of eight.
    pub fn fixed_slice(&mut self, bits: &[i64]) {
        self.len_prefix(bits.len());
        let mut previous = 0_i64;
        for &value in bits {
            self.var_i64(value.wrapping_sub(previous));
            previous = value;
        }
    }

    write_slices! {
        /// A counted array of `u16`: the count, then each value in two
        /// little-endian bytes.
        slice_u16: u16,
        /// A counted array of `u32`, four little-endian bytes each.
        slice_u32: u32,
        /// A counted array of `u64`, eight little-endian bytes each.
        slice_u64: u64,
        /// A counted array of `i16`, two little-endian bytes each.
        slice_i16: i16,
        /// A counted array of `i32`, four little-endian bytes each.
        slice_i32: i32,
        /// A counted array of `i64`, eight little-endian bytes each
        /// (for fixed-point values that do not vary slowly; see
        /// [`fixed_slice`](Self::fixed_slice) for those that do).
        slice_i64: i64,
        /// A counted array of `f32` bit patterns, four bytes each.
        slice_f32: f32,
        /// A counted array of `f64` bit patterns, eight bytes each.
        slice_f64: f64,
    }

    /// Start a length-prefixed record. Everything written until the
    /// matching [`end_record`](Self::end_record) belongs to it.
    pub fn begin_record(&mut self) -> RecordMark {
        let at = self.bytes.len();
        self.bytes.extend_from_slice(&[0; 4]);
        RecordMark { at }
    }

    /// End the record `mark` started, filling in its length. Records
    /// nest: end the inner one first.
    ///
    /// # Errors
    ///
    /// [`SaveError::RecordTooLarge`] if the record's contents are larger
    /// than 4 GiB.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "taking the mark by value means a record cannot be ended twice"
    )]
    pub fn end_record(&mut self, mark: RecordMark) -> Result<(), SaveError> {
        let body = self.bytes.len().saturating_sub(mark.at + 4);
        let len = u32::try_from(body).map_err(|_| SaveError::RecordTooLarge { len: body })?;
        self.bytes
            .get_mut(mark.at..mark.at + 4)
            .into_iter()
            .for_each(|prefix| prefix.copy_from_slice(&len.to_le_bytes()));
        Ok(())
    }
}

/// Map a signed integer to an unsigned one so small magnitudes stay
/// small: 0, -1, 1, -2 become 0, 1, 2, 3.
#[expect(clippy::cast_sign_loss, reason = "a bit-for-bit reinterpretation")]
const fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

/// The inverse of [`zigzag`].
#[expect(clippy::cast_possible_wrap, reason = "a bit-for-bit reinterpretation")]
const fn unzigzag(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

/// Walks a byte slice, checking every read against what is left.
#[derive(Clone, Debug)]
pub struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

macro_rules! read_primitives {
    ($($(#[$doc:meta])* $name:ident: $kind:ty),* $(,)?) => {$(
        $(#[$doc])*
        ///
        /// # Errors
        ///
        /// [`SaveError::UnexpectedEnd`] if the data is too short.
        pub fn $name(&mut self) -> Result<$kind, SaveError> {
            let mut buffer = [0_u8; size_of::<$kind>()];
            buffer.copy_from_slice(self.take(size_of::<$kind>())?);
            Ok(<$kind>::from_le_bytes(buffer))
        }
    )*};
}

impl<'a> Reader<'a> {
    /// A reader at the start of `bytes`.
    #[must_use]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    /// How many bytes are left.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }

    /// Whether everything has been read.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.remaining() == 0
    }

    /// How many bytes have been read.
    #[must_use]
    pub const fn position(&self) -> usize {
        self.at
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], SaveError> {
        let end = self
            .at
            .checked_add(len)
            .filter(|&end| end <= self.bytes.len());
        let Some(end) = end else {
            return Err(SaveError::UnexpectedEnd {
                at: self.at,
                wanted: len,
            });
        };
        let taken = self.bytes.get(self.at..end).unwrap_or(&[]);
        self.at = end;
        Ok(taken)
    }

    read_primitives! {
        /// One byte.
        u8: u8,
        /// Two bytes, little-endian.
        u16: u16,
        /// Four bytes, little-endian.
        u32: u32,
        /// Eight bytes, little-endian.
        u64: u64,
        /// One byte, two's complement.
        i8: i8,
        /// Two bytes, little-endian two's complement.
        i16: i16,
        /// Four bytes, little-endian two's complement.
        i32: i32,
        /// Eight bytes, little-endian two's complement.
        i64: i64,
        /// Four bytes as an IEEE 754 bit pattern.
        f32: f32,
        /// Eight bytes as an IEEE 754 bit pattern.
        f64: f64,
    }

    /// One byte that must be 0 or 1.
    ///
    /// # Errors
    ///
    /// [`SaveError::InvalidBool`] for any other byte, and
    /// [`SaveError::UnexpectedEnd`] if the data is too short.
    pub fn bool(&mut self) -> Result<bool, SaveError> {
        let at = self.at;
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(SaveError::InvalidBool { at }),
        }
    }

    /// A variable-length unsigned integer.
    ///
    /// # Errors
    ///
    /// [`SaveError::InvalidVarint`] if it runs past 64 bits or is padded
    /// with a redundant final zero byte (each value has one spelling),
    /// and [`SaveError::UnexpectedEnd`] if the data is too short.
    pub fn var_u64(&mut self) -> Result<u64, SaveError> {
        let start = self.at;
        let mut value = 0_u64;
        let mut shift = 0_u32;
        loop {
            let byte = self.u8()?;
            let low = u64::from(byte & 0x7F);
            // The tenth byte holds the one remaining bit.
            if shift == 63 && low > 1 {
                return Err(SaveError::InvalidVarint { at: start });
            }
            value |= low << shift;
            if byte & 0x80 == 0 {
                if byte == 0 && shift != 0 {
                    return Err(SaveError::InvalidVarint { at: start });
                }
                return Ok(value);
            }
            shift += 7;
            if shift > 63 {
                return Err(SaveError::InvalidVarint { at: start });
            }
        }
    }

    /// A zigzag variable-length signed integer.
    ///
    /// # Errors
    ///
    /// As [`var_u64`](Self::var_u64).
    pub fn var_i64(&mut self) -> Result<i64, SaveError> {
        self.var_u64().map(unzigzag)
    }

    /// A length prefix, refused if the data left cannot hold that many
    /// bytes.
    fn len_prefix(&mut self) -> Result<usize, SaveError> {
        let at = self.at;
        let len = self.var_u64()?;
        usize::try_from(len)
            .ok()
            .filter(|&len| len <= self.remaining())
            .ok_or(SaveError::UnexpectedEnd {
                at,
                wanted: usize::try_from(len).unwrap_or(usize::MAX),
            })
    }

    /// Length-prefixed bytes, borrowed from the data.
    ///
    /// # Errors
    ///
    /// [`SaveError::UnexpectedEnd`] if the length is more than is left.
    pub fn bytes(&mut self) -> Result<&'a [u8], SaveError> {
        let len = self.len_prefix()?;
        self.take(len)
    }

    /// Length-prefixed UTF-8 text, borrowed from the data.
    ///
    /// # Errors
    ///
    /// [`SaveError::InvalidUtf8`] if the bytes are not text, and
    /// [`SaveError::UnexpectedEnd`] if the length is more than is left.
    pub fn str(&mut self) -> Result<&'a str, SaveError> {
        let len = self.len_prefix()?;
        let at = self.at;
        core::str::from_utf8(self.take(len)?).map_err(|_| SaveError::InvalidUtf8 { at })
    }

    /// Exactly `len` bytes, borrowed from the data.
    ///
    /// # Errors
    ///
    /// [`SaveError::UnexpectedEnd`] if fewer are left.
    pub fn raw(&mut self, len: usize) -> Result<&'a [u8], SaveError> {
        self.take(len)
    }

    /// The element count of an array.
    ///
    /// `min_element_bytes` is the fewest bytes one element can occupy
    /// (at least 1). A count the remaining data cannot hold is refused
    /// here, so the caller can size a collection from the answer without
    /// trusting the file.
    ///
    /// # Errors
    ///
    /// [`SaveError::UnexpectedEnd`] for a count too large for the data
    /// left.
    pub fn array_len(&mut self, min_element_bytes: usize) -> Result<usize, SaveError> {
        let at = self.at;
        let count = self.var_u64()?;
        let needed = usize::try_from(count)
            .ok()
            .and_then(|count| count.checked_mul(min_element_bytes.max(1)));
        match needed {
            Some(needed) if needed <= self.remaining() => Ok(needed / min_element_bytes.max(1)),
            _ => Err(SaveError::UnexpectedEnd {
                at,
                wanted: needed.unwrap_or(usize::MAX),
            }),
        }
    }

    /// A fixed-point value's raw bits.
    ///
    /// # Errors
    ///
    /// [`SaveError::UnexpectedEnd`] if the data is too short.
    pub fn fixed(&mut self) -> Result<i64, SaveError> {
        self.i64()
    }

    /// A run of fixed-point values written by
    /// [`Writer::fixed_slice`], appended to `out`.
    ///
    /// # Errors
    ///
    /// Any error of [`array_len`](Self::array_len) and
    /// [`var_i64`](Self::var_i64); `out` keeps what was decoded before
    /// the error.
    pub fn fixed_into(&mut self, out: &mut Vec<i64>) -> Result<(), SaveError> {
        let count = self.array_len(1)?;
        // Each value takes at least one byte on disk and eight in
        // memory: reserve no more than the input left can back.
        out.reserve(crate::codec::bounded_capacity::<i64>(
            count,
            self.remaining(),
        ));
        let mut previous = 0_i64;
        for _ in 0..count {
            previous = previous.wrapping_add(self.var_i64()?);
            out.push(previous);
        }
        Ok(())
    }

    /// A run of fixed-point values written by [`Writer::fixed_slice`].
    ///
    /// # Errors
    ///
    /// As [`fixed_into`](Self::fixed_into).
    pub fn fixed_vec(&mut self) -> Result<Vec<i64>, SaveError> {
        let mut out = Vec::new();
        self.fixed_into(&mut out)?;
        Ok(out)
    }

    read_vecs! {
        /// A counted array written by [`Writer::slice_u16`].
        vec_u16: u16,
        /// A counted array written by [`Writer::slice_u32`].
        vec_u32: u32,
        /// A counted array written by [`Writer::slice_u64`].
        vec_u64: u64,
        /// A counted array written by [`Writer::slice_i16`].
        vec_i16: i16,
        /// A counted array written by [`Writer::slice_i32`].
        vec_i32: i32,
        /// A counted array written by [`Writer::slice_i64`].
        vec_i64: i64,
        /// A counted array written by [`Writer::slice_f32`].
        vec_f32: f32,
        /// A counted array written by [`Writer::slice_f64`].
        vec_f64: f64,
    }

    /// A length-prefixed record: a reader over exactly its bytes. This
    /// reader moves past the whole record whatever the returned one goes
    /// on to read, which is what lets an older reader skip fields a
    /// newer writer added.
    ///
    /// # Errors
    ///
    /// [`SaveError::UnexpectedEnd`] if the record's length is more than
    /// is left.
    pub fn record(&mut self) -> Result<Reader<'a>, SaveError> {
        let len = self.u32()?;
        let len = usize::try_from(len).unwrap_or(usize::MAX);
        Ok(Reader::new(self.take(len)?))
    }

    /// Read a field that older writers did not write: `None` if the data
    /// (normally a record) has already ended, otherwise whatever `read`
    /// reads.
    ///
    /// # Errors
    ///
    /// Whatever `read` returns. A record that ends in the *middle* of
    /// the field is an error, not an absence.
    pub fn optional<T>(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<T, SaveError>,
    ) -> Result<Option<T>, SaveError> {
        if self.is_empty() {
            Ok(None)
        } else {
            read(self).map(Some)
        }
    }

    /// Declare the data fully read.
    ///
    /// # Errors
    ///
    /// [`SaveError::TrailingBytes`] if any is left.
    pub fn finish(self) -> Result<(), SaveError> {
        match self.remaining() {
            0 => Ok(()),
            count => Err(SaveError::TrailingBytes { count }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_primitive_round_trips_in_little_endian() {
        let mut writer = Writer::new();
        writer.u8(0xAB);
        writer.u16(0x1234);
        writer.u32(0xDEAD_BEEF);
        writer.u64(u64::MAX - 1);
        writer.i8(-2);
        writer.i16(i16::MIN);
        writer.i32(-123_456);
        writer.i64(i64::MIN);
        writer.f32(-0.0);
        writer.f64(f64::from_bits(0x7FF8_0000_0000_1234));
        writer.bool(true);
        writer.str("ğüşiöç İı");
        writer.bytes(&[1, 2, 3]);
        writer.raw(&[9, 9]);
        writer.fixed(-(1 << 40));
        let bytes = writer.into_bytes();
        // Little-endian on every machine.
        assert_eq!(&bytes[..3], [0xAB, 0x34, 0x12]);

        let mut reader = Reader::new(&bytes);
        assert_eq!(reader.u8().unwrap(), 0xAB);
        assert_eq!(reader.u16().unwrap(), 0x1234);
        assert_eq!(reader.u32().unwrap(), 0xDEAD_BEEF);
        assert_eq!(reader.u64().unwrap(), u64::MAX - 1);
        assert_eq!(reader.i8().unwrap(), -2);
        assert_eq!(reader.i16().unwrap(), i16::MIN);
        assert_eq!(reader.i32().unwrap(), -123_456);
        assert_eq!(reader.i64().unwrap(), i64::MIN);
        assert_eq!(reader.f32().unwrap().to_bits(), (-0.0_f32).to_bits());
        assert_eq!(reader.f64().unwrap().to_bits(), 0x7FF8_0000_0000_1234);
        assert!(reader.bool().unwrap());
        assert_eq!(reader.str().unwrap(), "ğüşiöç İı");
        assert_eq!(reader.bytes().unwrap(), [1, 2, 3]);
        assert_eq!(reader.raw(2).unwrap(), [9, 9]);
        assert_eq!(reader.fixed().unwrap(), -(1 << 40));
        assert!(matches!(
            reader.u8(),
            Err(SaveError::UnexpectedEnd { wanted: 1, .. })
        ));
        reader.finish().unwrap();
    }

    #[test]
    fn varints_are_short_canonical_and_bounded() {
        let values = [
            0,
            1,
            127,
            128,
            300,
            16_383,
            16_384,
            u64::from(u32::MAX),
            u64::MAX,
        ];
        let lengths = [1, 1, 1, 2, 2, 2, 3, 5, 10];
        for (value, len) in values.into_iter().zip(lengths) {
            let mut writer = Writer::new();
            writer.var_u64(value);
            assert_eq!(writer.len(), len, "{value}");
            assert_eq!(Reader::new(writer.as_bytes()).var_u64().unwrap(), value);
        }
        for value in [0, -1, 1, -64, 63, 64, i64::MIN, i64::MAX] {
            let mut writer = Writer::new();
            writer.var_i64(value);
            assert_eq!(Reader::new(writer.as_bytes()).var_i64().unwrap(), value);
        }
        let refuse = |bytes: &[u8]| Reader::new(bytes).var_u64();
        // Padded, eleven bytes long, and overflowing the tenth byte.
        assert!(matches!(
            refuse(&[0x80, 0x00]),
            Err(SaveError::InvalidVarint { at: 0 })
        ));
        assert!(matches!(
            refuse(&[0xFF; 11]),
            Err(SaveError::InvalidVarint { .. })
        ));
        assert!(matches!(
            refuse(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x02]),
            Err(SaveError::InvalidVarint { .. })
        ));
        assert!(matches!(
            refuse(&[0x80]),
            Err(SaveError::UnexpectedEnd { .. })
        ));

        let fixed = [0, 65_536, 65_600, 65_536, -1 << 30, i64::MAX, i64::MIN];
        let mut writer = Writer::new();
        writer.fixed_slice(&fixed);
        assert!(writer.len() < fixed.len() * 8);
        assert_eq!(Reader::new(writer.as_bytes()).fixed_vec().unwrap(), fixed);

        // Typed arrays: a count, then fixed-width little-endian values.
        let mut writer = Writer::new();
        writer.slice_u16(&[1, 0xABCD]);
        writer.slice_i32(&[-1, i32::MIN]);
        writer.slice_f32(&[1.5, -0.0]);
        writer.slice_u64(&[]);
        writer.slice_i64(&[i64::MIN]);
        assert_eq!(&writer.as_bytes()[..5], [2, 1, 0, 0xCD, 0xAB]);
        let mut reader = Reader::new(writer.as_bytes());
        assert_eq!(reader.vec_u16().unwrap(), [1, 0xABCD]);
        assert_eq!(reader.vec_i32().unwrap(), [-1, i32::MIN]);
        let floats = reader.vec_f32().unwrap();
        assert_eq!(floats.len(), 2);
        assert_eq!(floats[1].to_bits(), (-0.0_f32).to_bits());
        assert_eq!(reader.vec_u64().unwrap(), Vec::<u64>::new());
        assert_eq!(reader.vec_i64().unwrap(), [i64::MIN]);
        reader.finish().unwrap();
        // A count the data cannot hold is refused before allocating.
        assert!(matches!(
            Reader::new(&[0xFF, 0xFF, 0xFF, 0x7F, 1, 2]).vec_u32(),
            Err(SaveError::UnexpectedEnd { .. })
        ));
    }

    #[test]
    fn hostile_lengths_and_bad_bytes_are_refused() {
        // A string claiming more bytes than exist.
        let mut writer = Writer::new();
        writer.var_u64(1_000_000);
        writer.raw(b"abc");
        assert!(matches!(
            Reader::new(writer.as_bytes()).str(),
            Err(SaveError::UnexpectedEnd { .. })
        ));
        // An array claiming more elements than the data could hold.
        assert!(matches!(
            Reader::new(writer.as_bytes()).array_len(4),
            Err(SaveError::UnexpectedEnd { .. })
        ));
        assert!(matches!(
            Reader::new(&[0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x01])
                .array_len(16),
            Err(SaveError::UnexpectedEnd { .. })
        ));
        let mut counted = Writer::new();
        counted.array_len(2);
        counted.u32(1);
        counted.u32(2);
        assert_eq!(Reader::new(counted.as_bytes()).array_len(4).unwrap(), 2);

        assert!(matches!(
            Reader::new(&[2]).bool(),
            Err(SaveError::InvalidBool { at: 0 })
        ));
        assert!(matches!(
            Reader::new(&[2, 0xFF, 0xFE]).str(),
            Err(SaveError::InvalidUtf8 { at: 1 })
        ));
        assert!(matches!(
            Reader::new(&[10, 0, 0, 0, 1]).record(),
            Err(SaveError::UnexpectedEnd { .. })
        ));
        assert!(matches!(
            Reader::new(&[1, 2]).finish(),
            Err(SaveError::TrailingBytes { count: 2 })
        ));
    }

    #[test]
    fn records_let_old_and_new_formats_read_each_other() {
        // Version 2 writes three fields; nested records work too.
        let mut writer = Writer::new();
        let outer = writer.begin_record();
        writer.u32(7);
        let inner = writer.begin_record();
        writer.str("inner");
        writer.end_record(inner).unwrap();
        writer.u16(99); // added in version 2
        writer.end_record(outer).unwrap();
        writer.u8(0xEE); // whatever follows the record
        let bytes = writer.into_bytes();

        // A version-1 reader knows only the first two fields.
        let mut reader = Reader::new(&bytes);
        let mut record = reader.record().unwrap();
        assert_eq!(record.u32().unwrap(), 7);
        assert_eq!(record.record().unwrap().str().unwrap(), "inner");
        // ... and never looks at the rest, yet the outer reader is past
        // the whole record.
        assert_eq!(reader.u8().unwrap(), 0xEE);
        reader.finish().unwrap();

        // A version-3 reader wants a fourth field the data lacks.
        let mut reader = Reader::new(&bytes);
        let mut record = reader.record().unwrap();
        record.u32().unwrap();
        record.record().unwrap();
        assert_eq!(record.optional(Reader::u16).unwrap(), Some(99));
        assert_eq!(record.optional(Reader::f64).unwrap(), None);
        // A record cut in the middle of a field is damage, not age.
        let mut cut = Reader::new(&[1, 0, 0, 0, 5]);
        let mut record = cut.record().unwrap();
        assert!(record.optional(Reader::u32).is_err());
    }

    #[test]
    fn writer_reports_length_and_clears_keeping_nothing_written() {
        let mut writer = Writer::new();
        assert!(writer.is_empty());
        writer.u8(7);
        assert!(!writer.is_empty());
        assert_eq!(writer.len(), 1);
        writer.clear();
        assert!(writer.is_empty());
        assert_eq!(writer.as_bytes(), []);
    }

    #[test]
    fn reader_position_follows_what_was_read() {
        let mut reader = Reader::new(&[1, 2, 3]);
        assert_eq!(reader.position(), 0);
        assert_eq!(reader.u8().unwrap(), 1);
        assert_eq!(reader.position(), 1);
        assert_eq!(reader.remaining(), 2);
    }

    #[test]
    fn varint_whose_tenth_byte_continues_is_refused() {
        let mut bytes = vec![0x80; 9];
        bytes.push(0x81);
        bytes.push(0x00);
        assert!(matches!(
            Reader::new(&bytes).var_u64(),
            Err(SaveError::InvalidVarint { at: 0 })
        ));
    }
}
