//! Composable encoding: teach a type to write and read itself once, and
//! collections of it come for free.
//!
//! [`Encode`] and [`Decode`] are implemented here for the fixed-width
//! primitives, strings, `Option`, `Vec`, slices, arrays, tuples and
//! `BTreeMap`. A game implements them for its own types by listing the
//! fields in order:
//!
//! ```
//! use renew_save::SaveError;
//! use renew_save::binary::{Decode, Encode, Reader, Writer};
//!
//! #[derive(Debug, PartialEq)]
//! struct Item {
//!     id: u32,
//!     name: String,
//!     charges: Option<u8>,
//! }
//!
//! impl Encode for Item {
//!     fn encode(&self, writer: &mut Writer) {
//!         writer.put(&self.id).put(&self.name).put(&self.charges);
//!     }
//! }
//!
//! impl<'a> Decode<'a> for Item {
//!     const MIN_BYTES: usize = 6;
//!     fn decode(reader: &mut Reader<'a>) -> Result<Self, SaveError> {
//!         Ok(Self { id: reader.get()?, name: reader.get()?, charges: reader.get()? })
//!     }
//! }
//!
//! let bag = vec![
//!     Item { id: 1, name: "rope".to_owned(), charges: None },
//!     Item { id: 2, name: "wand".to_owned(), charges: Some(7) },
//! ];
//! let mut writer = Writer::new();
//! writer.put(&bag);
//! let back: Vec<Item> = Reader::new(writer.as_bytes()).get()?;
//! assert_eq!(back, bag);
//! # Ok::<(), SaveError>(())
//! ```
//!
//! The encoding of each type is fixed and documented on its
//! implementation, so a file written through these traits can be read
//! field by field with the plain [`Reader`] methods, and the other way
//! round. For a type that will gain fields, wrap its fields in a record
//! ([`Writer::begin_record`]) inside its own `encode`.

use crate::binary::{Reader, Writer};
use crate::error::SaveError;
use std::collections::BTreeMap;

/// A type that can write itself to a [`Writer`].
pub trait Encode {
    /// Append this value's encoding.
    fn encode(&self, writer: &mut Writer);
}

/// A type that can read itself from a [`Reader`].
pub trait Decode<'a>: Sized {
    /// The fewest bytes any value of this type occupies. A collection
    /// uses it to refuse an element count that the remaining data could
    /// not possibly hold, before reserving memory for it. It must not be
    /// an overestimate; 1 is always safe.
    const MIN_BYTES: usize;

    /// Read one value.
    ///
    /// # Errors
    ///
    /// Any [`SaveError`] the data earns.
    fn decode(reader: &mut Reader<'a>) -> Result<Self, SaveError>;
}

impl Writer {
    /// Append `value` in its [`Encode`] form. Chainable.
    pub fn put<T: Encode + ?Sized>(&mut self, value: &T) -> &mut Self {
        value.encode(self);
        self
    }
}

impl<'a> Reader<'a> {
    /// Read a value in its [`Decode`] form.
    ///
    /// # Errors
    ///
    /// Any [`SaveError`] the data earns.
    pub fn get<T: Decode<'a>>(&mut self) -> Result<T, SaveError> {
        T::decode(self)
    }
}

/// How many elements of `T` to reserve for a declared `count` with
/// `remaining` input bytes left: never more memory than the input that
/// is actually there.
pub(crate) fn bounded_capacity<T>(count: usize, remaining: usize) -> usize {
    count.min(remaining / size_of::<T>().max(1))
}

macro_rules! primitive_codecs {
    ($($kind:ident),*) => {$(
        /// Fixed width, little-endian.
        impl Encode for $kind {
            fn encode(&self, writer: &mut Writer) {
                writer.$kind(*self);
            }
        }

        /// Fixed width, little-endian.
        impl Decode<'_> for $kind {
            const MIN_BYTES: usize = size_of::<$kind>();

            fn decode(reader: &mut Reader<'_>) -> Result<Self, SaveError> {
                reader.$kind()
            }
        }
    )*};
}

primitive_codecs!(u8, u16, u32, u64, i8, i16, i32, i64, f32, f64);

/// One byte, 0 or 1.
impl Encode for bool {
    fn encode(&self, writer: &mut Writer) {
        writer.bool(*self);
    }
}

/// One byte, which must be 0 or 1.
impl Decode<'_> for bool {
    const MIN_BYTES: usize = 1;

    fn decode(reader: &mut Reader<'_>) -> Result<Self, SaveError> {
        reader.bool()
    }
}

/// A variable-length byte count, then UTF-8.
impl Encode for str {
    fn encode(&self, writer: &mut Writer) {
        writer.str(self);
    }
}

/// A variable-length byte count, then UTF-8.
impl Encode for String {
    fn encode(&self, writer: &mut Writer) {
        writer.str(self);
    }
}

/// A variable-length byte count, then UTF-8, copied out.
impl Decode<'_> for String {
    const MIN_BYTES: usize = 1;

    fn decode(reader: &mut Reader<'_>) -> Result<Self, SaveError> {
        reader.str().map(str::to_owned)
    }
}

/// A variable-length byte count, then UTF-8, borrowed from the data.
impl<'a> Decode<'a> for &'a str {
    const MIN_BYTES: usize = 1;

    fn decode(reader: &mut Reader<'a>) -> Result<Self, SaveError> {
        reader.str()
    }
}

/// A reference encodes as what it points to.
impl<T: Encode + ?Sized> Encode for &T {
    fn encode(&self, writer: &mut Writer) {
        (**self).encode(writer);
    }
}

/// A presence byte (0 or 1), then the value if present.
impl<T: Encode> Encode for Option<T> {
    fn encode(&self, writer: &mut Writer) {
        writer.bool(self.is_some());
        if let Some(value) = self {
            value.encode(writer);
        }
    }
}

/// A presence byte (0 or 1), then the value if present.
impl<'a, T: Decode<'a>> Decode<'a> for Option<T> {
    const MIN_BYTES: usize = 1;

    fn decode(reader: &mut Reader<'a>) -> Result<Self, SaveError> {
        if reader.bool()? {
            T::decode(reader).map(Some)
        } else {
            Ok(None)
        }
    }
}

/// A variable-length element count, then each element.
impl<T: Encode> Encode for [T] {
    fn encode(&self, writer: &mut Writer) {
        writer.array_len(self.len());
        for element in self {
            element.encode(writer);
        }
    }
}

/// A variable-length element count, then each element.
impl<T: Encode> Encode for Vec<T> {
    fn encode(&self, writer: &mut Writer) {
        self.as_slice().encode(writer);
    }
}

/// A variable-length element count, then each element. A count the
/// remaining data cannot hold is refused before anything is reserved,
/// and the memory reserved up front is never more than the bytes left
/// in the input: a count that passes that check but is still wrong
/// (each element larger in memory than on disk) grows the vector only
/// as elements actually decode.
impl<'a, T: Decode<'a>> Decode<'a> for Vec<T> {
    const MIN_BYTES: usize = 1;

    fn decode(reader: &mut Reader<'a>) -> Result<Self, SaveError> {
        let mut elements = Self::new();
        decode_into(reader, &mut elements)?;
        Ok(elements)
    }
}

/// The body of `Vec<T>`'s [`Decode`]: a count, then that many elements
/// appended to `out`, which keeps what it reserved and decoded when an
/// error stops it — so what a hostile count makes it reserve can be
/// observed.
fn decode_into<'a, T: Decode<'a>>(
    reader: &mut Reader<'a>,
    out: &mut Vec<T>,
) -> Result<(), SaveError> {
    let count = reader.array_len(T::MIN_BYTES)?;
    out.reserve(bounded_capacity::<T>(count, reader.remaining()));
    for _ in 0..count {
        out.push(T::decode(reader)?);
    }
    Ok(())
}

/// Each element in order, with no count: the length is the type's.
impl<T: Encode, const N: usize> Encode for [T; N] {
    fn encode(&self, writer: &mut Writer) {
        for element in self {
            element.encode(writer);
        }
    }
}

/// Each element in order, with no count: the length is the type's.
impl<'a, T: Decode<'a> + Copy + Default, const N: usize> Decode<'a> for [T; N] {
    const MIN_BYTES: usize = T::MIN_BYTES * N;

    fn decode(reader: &mut Reader<'a>) -> Result<Self, SaveError> {
        let mut elements = [T::default(); N];
        for slot in &mut elements {
            *slot = T::decode(reader)?;
        }
        Ok(elements)
    }
}

macro_rules! tuple_codecs {
    ($(($($name:ident),+)),*) => {$(
        /// Each member in order.
        impl<$($name: Encode),+> Encode for ($($name,)+) {
            fn encode(&self, writer: &mut Writer) {
                #[expect(non_snake_case, reason = "the type names double as bindings")]
                let ($($name,)+) = self;
                $($name.encode(writer);)+
            }
        }

        /// Each member in order.
        impl<'a, $($name: Decode<'a>),+> Decode<'a> for ($($name,)+) {
            const MIN_BYTES: usize = 0 $(+ $name::MIN_BYTES)+;

            fn decode(reader: &mut Reader<'a>) -> Result<Self, SaveError> {
                Ok(($($name::decode(reader)?,)+))
            }
        }
    )*};
}

tuple_codecs!(
    (A, B),
    (A, B, C),
    (A, B, C, D),
    (A, B, C, D, E),
    (A, B, C, D, E, F),
    (A, B, C, D, E, F, G),
    (A, B, C, D, E, F, G, H)
);

/// A variable-length entry count, then each key and value, in key
/// order — so the same map always produces the same bytes.
impl<K: Encode, V: Encode> Encode for BTreeMap<K, V> {
    fn encode(&self, writer: &mut Writer) {
        writer.array_len(self.len());
        for (key, value) in self {
            key.encode(writer);
            value.encode(writer);
        }
    }
}

/// A variable-length entry count, then each key and value. A key that
/// appears twice keeps its last value.
impl<'a, K: Decode<'a> + Ord, V: Decode<'a>> Decode<'a> for BTreeMap<K, V> {
    const MIN_BYTES: usize = 1;

    fn decode(reader: &mut Reader<'a>) -> Result<Self, SaveError> {
        let count = reader.array_len(K::MIN_BYTES + V::MIN_BYTES)?;
        let mut map = Self::new();
        for _ in 0..count {
            let key = K::decode(reader)?;
            map.insert(key, V::decode(reader)?);
        }
        Ok(map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn composed_values_round_trip_and_match_the_plain_methods() {
        type Composite<'a> = (
            u8,
            Vec<(u16, String)>,
            Option<i64>,
            [f32; 3],
            BTreeMap<String, Vec<bool>>,
            &'a str,
        );
        let mut map = BTreeMap::new();
        map.insert("flags".to_owned(), vec![true, false]);
        map.insert("empty".to_owned(), vec![]);
        let value: Composite<'_> = (
            7,
            vec![(1, "one".to_owned()), (2, "iki".to_owned())],
            Some(-5),
            [1.0, -2.5, 0.0],
            map,
            "son",
        );
        let mut writer = Writer::new();
        writer.put(&value).put(&None::<u32>).put("tail");
        let bytes = writer.into_bytes();

        let mut reader = Reader::new(&bytes);
        let back: Composite<'_> = reader.get().unwrap();
        assert_eq!(back, value);
        assert_eq!(reader.get::<Option<u32>>().unwrap(), None);
        assert_eq!(reader.get::<&str>().unwrap(), "tail");
        reader.finish().unwrap();

        // The same bytes, read with the plain methods.
        let mut plain = Reader::new(&bytes);
        assert_eq!(plain.u8().unwrap(), 7);
        assert_eq!(plain.array_len(3).unwrap(), 2);
        assert_eq!((plain.u16().unwrap(), plain.str().unwrap()), (1, "one"));
    }

    #[test]
    fn hostile_counts_are_refused_before_anything_is_reserved() {
        // A count of 2^62 strings in a ten-byte input.
        let huge = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x3F, 0x00];
        assert!(matches!(
            Reader::new(&huge).get::<Vec<String>>(),
            Err(SaveError::UnexpectedEnd { .. })
        ));
        assert!(matches!(
            Reader::new(&huge).get::<BTreeMap<u64, u64>>(),
            Err(SaveError::UnexpectedEnd { .. })
        ));
        // A plausible count whose elements then run out.
        assert!(matches!(
            Reader::new(&[3, 1, 0, 0, 0]).get::<Vec<u32>>(),
            Err(SaveError::UnexpectedEnd { .. })
        ));
        assert!(matches!(
            Reader::new(&[2]).get::<Option<u8>>(),
            Err(SaveError::InvalidBool { .. })
        ));
        assert!(matches!(
            Reader::new(&[1, 2, 3]).get::<[u16; 2]>(),
            Err(SaveError::UnexpectedEnd { .. })
        ));
        assert_eq!(<(u8, u32, [u16; 2])>::MIN_BYTES, 9);
    }

    /// 200 bytes in memory, as little as one on disk.
    struct Wide([u8; 200]);

    impl<'a> Decode<'a> for Wide {
        const MIN_BYTES: usize = 1;
        fn decode(reader: &mut Reader<'a>) -> Result<Self, SaveError> {
            reader.var_u64()?;
            Ok(Self([0; 200]))
        }
    }

    #[test]
    fn a_plausible_but_wrong_count_reserves_no_more_than_the_input() {
        // A count of a million, and a megabyte of data behind it that
        // stops decoding after one element.
        let mut bytes = Writer::new();
        bytes.var_u64(1_000_000);
        bytes.raw(&[0]);
        bytes.raw(&vec![0xFF; 1 << 20]);
        let bytes = bytes.into_bytes();
        assert!(matches!(
            Reader::new(&bytes).get::<Vec<Wide>>(),
            Err(SaveError::InvalidVarint { .. })
        ));
        // What decoding actually reserved for it, observed through the
        // vector it decodes into: at most the bytes that were there (a
        // reservation for the declared count would be 200 MB).
        let mut out: Vec<Wide> = Vec::new();
        assert!(matches!(
            decode_into(&mut Reader::new(&bytes), &mut out),
            Err(SaveError::InvalidVarint { .. })
        ));
        assert_eq!(out.len(), 1, "one element decoded before the error");
        let reserved = out.capacity() * size_of::<Wide>();
        assert!(
            reserved <= bytes.len(),
            "{reserved} for {} bytes",
            bytes.len()
        );
        // The fixed-point runs, through the caller's own vector: a count
        // the input could hold at a byte each, eight bytes each in memory.
        let mut run = Writer::new();
        run.var_u64(60_000);
        run.raw(&[0]);
        run.raw(&vec![0xFF; 1 << 16]);
        let run = run.into_bytes();
        let mut fixed_out = Vec::new();
        assert!(Reader::new(&run).fixed_into(&mut fixed_out).is_err());
        assert!(
            fixed_out.capacity() * size_of::<i64>() <= run.len(),
            "{} values reserved for {} bytes",
            fixed_out.capacity(),
            run.len()
        );
        assert_eq!(bounded_capacity::<()>(5, 3), 3);
        assert_eq!(bounded_capacity::<u64>(2, 1000), 2);
        // A valid vector of them still decodes whole.
        let mut ok = Writer::new();
        ok.var_u64(3);
        ok.raw(&[1, 2, 3]);
        let wide = Reader::new(ok.as_bytes()).get::<Vec<Wide>>().unwrap();
        assert_eq!(wide.len(), 3);
        assert!(wide.iter().all(|value| value.0 == [0; 200]));
        // The fixed-point runs follow the same rule.
        let mut fixed = Writer::new();
        fixed.fixed_slice(&[1, -5, 1 << 40, 7]);
        let mut out = Vec::new();
        Reader::new(fixed.as_bytes()).fixed_into(&mut out).unwrap();
        assert_eq!(out, [1, -5, 1 << 40, 7]);
    }
}
