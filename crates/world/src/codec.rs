//! The byte format components, prefabs and snapshots are written in.
//!
//! Little-endian, no padding, no self-description: a value is decoded by the
//! same type that encoded it. [`Encode`] is the per-field trait, [`Component`]
//! adds the stable name a stored value is looked up by, and the
//! [`component!`](crate::component) macro writes both for a plain struct.

use core::fmt;

use renew_ecs::Entity;
use renew_fixed::{Angle, Fixed, Vec2, Vec3};

/// Why a stored value could not be read back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    /// The input ended before the value did.
    UnexpectedEnd,
    /// The bytes do not form a valid value; the text names what was wrong.
    Invalid(&'static str),
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedEnd => f.write_str("input ended inside a value"),
            Self::Invalid(what) => write!(f, "invalid stored value: {what}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// FNV-1a, 64-bit, folded a field at a time: the world's digest function.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fnv(pub(crate) u64);

impl Fnv {
    pub(crate) const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    pub(crate) const PRIME: u64 = 0x0000_0100_0000_01b3;

    /// Fold one word in. The multiply only carries bits upward, so the top
    /// bits of the word would reach nothing but the top bits of the hash;
    /// the shift-xor brings them back down, and the next multiply spreads
    /// them. Without it, two fields that differ only in their top bit cancel.
    fn fold(&mut self, word: u64) {
        let mixed = (self.0 ^ word).wrapping_mul(Self::PRIME);
        self.0 = mixed ^ (mixed >> 29);
    }

    /// Fold bytes in. A four- or eight-byte field is folded as one
    /// little-endian word rather than byte by byte: the digest walks
    /// megabytes of fixed-point fields, and one multiply per field instead
    /// of eight is most of its cost.
    pub(crate) fn write(&mut self, bytes: &[u8]) {
        if let Ok(word) = <[u8; 8]>::try_from(bytes) {
            self.fold(u64::from_le_bytes(word));
            return;
        }
        if let Ok(word) = <[u8; 4]>::try_from(bytes) {
            self.fold(u64::from(u32::from_le_bytes(word)));
            return;
        }
        for &byte in bytes {
            self.fold(u64::from(byte));
        }
    }
}

/// How many elements to reserve for a list whose stored count is `count`.
///
/// The count is input. Reserving for all of it would let a few bytes ask for
/// gigabytes before the first element failed to decode, so only a modest
/// number is reserved and the list grows as elements actually arrive.
pub(crate) fn reserve_for(count: usize) -> usize {
    count.min(4096)
}

/// Refuse a list whose elements take no bytes when it claims more of them
/// than any writer produces: otherwise a four-byte count could demand
/// billions of iterations.
pub(crate) fn refuse_endless_empties(
    before: usize,
    after: usize,
    count: usize,
) -> Result<(), DecodeError> {
    const MAX_EMPTY_ELEMENTS: usize = 1 << 16;
    if before == after && count > MAX_EMPTY_ELEMENTS {
        return Err(DecodeError::Invalid(
            "a list of more empty elements than any writer produces",
        ));
    }
    Ok(())
}

/// FNV-1a of a string, usable in constants: the hash behind [`crate::TagId`].
#[must_use]
pub const fn fnv1a_str(text: &str) -> u64 {
    let bytes = text.as_bytes();
    let mut hash = Fnv::OFFSET;
    let mut index = 0;
    while index < bytes.len() {
        hash ^= bytes[index] as u64;
        hash = hash.wrapping_mul(Fnv::PRIME);
        index += 1;
    }
    hash
}

/// Where encoded bytes go: a growing buffer, or straight into a digest.
#[derive(Debug)]
pub struct Writer {
    bytes: Vec<u8>,
    /// `Some` while digesting: bytes are hashed and not kept.
    hash: Option<Fnv>,
}

impl Default for Writer {
    fn default() -> Self {
        Self::new()
    }
}

impl Writer {
    /// An empty buffer.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bytes: Vec::new(),
            hash: None,
        }
    }

    /// A writer that hashes what it is given instead of storing it.
    pub(crate) const fn digesting() -> Self {
        Self {
            bytes: Vec::new(),
            hash: Some(Fnv(Fnv::OFFSET)),
        }
    }

    /// The digest so far (of a digesting writer), or of the buffered bytes.
    pub(crate) fn digest(&self) -> u64 {
        if let Some(hash) = self.hash {
            return hash.0;
        }
        let mut hash = Fnv(Fnv::OFFSET);
        hash.write(&self.bytes);
        hash.0
    }

    /// The bytes written so far.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The buffer, consumed.
    #[must_use]
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// How many bytes are buffered.
    #[must_use]
    pub fn len(&self) -> usize {
        self.bytes.len()
    }

    /// Whether nothing is buffered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// Forget the buffered bytes, keeping the allocation.
    pub fn clear(&mut self) {
        self.bytes.clear();
    }

    /// Append raw bytes, with no length prefix.
    pub fn raw(&mut self, bytes: &[u8]) {
        match &mut self.hash {
            Some(hash) => hash.write(bytes),
            None => self.bytes.extend_from_slice(bytes),
        }
    }

    /// One byte.
    pub fn u8(&mut self, value: u8) {
        self.raw(&[value]);
    }

    /// A `bool` as one byte, 0 or 1.
    pub fn bool(&mut self, value: bool) {
        self.u8(u8::from(value));
    }

    /// A `u16`, little-endian.
    pub fn u16(&mut self, value: u16) {
        self.raw(&value.to_le_bytes());
    }

    /// A `u32`, little-endian.
    pub fn u32(&mut self, value: u32) {
        self.raw(&value.to_le_bytes());
    }

    /// A `u64`, little-endian.
    pub fn u64(&mut self, value: u64) {
        self.raw(&value.to_le_bytes());
    }

    /// An `i32`, little-endian two's complement.
    pub fn i32(&mut self, value: i32) {
        self.raw(&value.to_le_bytes());
    }

    /// An `i64`, little-endian two's complement.
    pub fn i64(&mut self, value: i64) {
        self.raw(&value.to_le_bytes());
    }

    /// A length or count as a `u32`. Lengths past `u32::MAX` are clamped, and
    /// the reader then rejects the value as truncated rather than misreading it.
    pub fn len_prefix(&mut self, len: usize) {
        self.u32(u32::try_from(len).unwrap_or(u32::MAX));
    }

    /// A byte string with its length in front.
    pub fn bytes(&mut self, bytes: &[u8]) {
        self.len_prefix(bytes.len());
        self.raw(bytes);
    }

    /// A UTF-8 string with its byte length in front.
    pub fn str(&mut self, text: &str) {
        self.bytes(text.as_bytes());
    }

    /// Reserve a `u32` to be filled in by [`Writer::end_section`]. Returns the
    /// mark to hand back.
    pub(crate) fn begin_section(&mut self) -> usize {
        let mark = self.bytes.len();
        self.u32(0);
        mark
    }

    /// Fill the reserved length with the number of bytes written since. A
    /// digesting writer keeps no bytes and hashes the zero it was given, which
    /// is why a digest is not the hash of a snapshot.
    pub(crate) fn end_section(&mut self, mark: usize) {
        if self.hash.is_some() {
            return;
        }
        let len = self.bytes.len().saturating_sub(mark.saturating_add(4));
        let encoded = u32::try_from(len).unwrap_or(u32::MAX).to_le_bytes();
        let reserved = self.bytes.get_mut(mark..mark.saturating_add(4));
        let _ = reserved.map(|slot| slot.copy_from_slice(&encoded));
    }
}

/// A cursor over stored bytes. Every read is bounds-checked.
#[derive(Clone, Debug)]
pub struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    /// A cursor at the start of `bytes`.
    #[must_use]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes }
    }

    /// How many bytes are left.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.bytes.len()
    }

    /// Whether every byte has been consumed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// The next `count` bytes, with no length prefix.
    ///
    /// # Errors
    ///
    /// [`DecodeError::UnexpectedEnd`] when fewer than `count` bytes remain.
    pub fn raw(&mut self, count: usize) -> Result<&'a [u8], DecodeError> {
        let (head, tail) = self
            .bytes
            .split_at_checked(count)
            .ok_or(DecodeError::UnexpectedEnd)?;
        self.bytes = tail;
        Ok(head)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], DecodeError> {
        let mut out = [0_u8; N];
        out.copy_from_slice(self.raw(N)?);
        Ok(out)
    }

    /// One byte.
    ///
    /// # Errors
    ///
    /// [`DecodeError::UnexpectedEnd`] at the end of the input.
    pub fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.array::<1>()?[0])
    }

    /// A `bool`; any byte other than 0 or 1 is rejected.
    ///
    /// # Errors
    ///
    /// [`DecodeError`] at the end of the input or for another byte value.
    pub fn bool(&mut self) -> Result<bool, DecodeError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(DecodeError::Invalid("a bool that is neither 0 nor 1")),
        }
    }

    /// A little-endian `u16`.
    ///
    /// # Errors
    ///
    /// [`DecodeError::UnexpectedEnd`] when the input is too short.
    pub fn u16(&mut self) -> Result<u16, DecodeError> {
        Ok(u16::from_le_bytes(self.array()?))
    }

    /// A little-endian `u32`.
    ///
    /// # Errors
    ///
    /// [`DecodeError::UnexpectedEnd`] when the input is too short.
    pub fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// A little-endian `u64`.
    ///
    /// # Errors
    ///
    /// [`DecodeError::UnexpectedEnd`] when the input is too short.
    pub fn u64(&mut self) -> Result<u64, DecodeError> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    /// A little-endian `i32`.
    ///
    /// # Errors
    ///
    /// [`DecodeError::UnexpectedEnd`] when the input is too short.
    pub fn i32(&mut self) -> Result<i32, DecodeError> {
        Ok(i32::from_le_bytes(self.array()?))
    }

    /// A little-endian `i64`.
    ///
    /// # Errors
    ///
    /// [`DecodeError::UnexpectedEnd`] when the input is too short.
    pub fn i64(&mut self) -> Result<i64, DecodeError> {
        Ok(i64::from_le_bytes(self.array()?))
    }

    /// A count written by [`Writer::len_prefix`], checked against what is
    /// left: a count larger than the remaining bytes cannot be honest (every
    /// element takes at least `min_element_bytes`), and is refused before
    /// anything is allocated for it.
    ///
    /// # Errors
    ///
    /// [`DecodeError`] when the input is too short for the count it declares.
    pub fn count(&mut self, min_element_bytes: usize) -> Result<usize, DecodeError> {
        let count = self.u32()? as usize;
        if count.saturating_mul(min_element_bytes.max(1)) > self.remaining() {
            return Err(DecodeError::UnexpectedEnd);
        }
        Ok(count)
    }

    /// A length-prefixed byte string.
    ///
    /// # Errors
    ///
    /// [`DecodeError::UnexpectedEnd`] when the input is shorter than the prefix says.
    pub fn bytes(&mut self) -> Result<&'a [u8], DecodeError> {
        let len = self.u32()? as usize;
        self.raw(len)
    }

    /// A length-prefixed UTF-8 string.
    ///
    /// # Errors
    ///
    /// [`DecodeError`] when the input is short or the bytes are not UTF-8.
    pub fn str(&mut self) -> Result<&'a str, DecodeError> {
        core::str::from_utf8(self.bytes()?)
            .map_err(|_| DecodeError::Invalid("a string that is not UTF-8"))
    }

    /// A length-prefixed section as its own cursor.
    pub(crate) fn section(&mut self) -> Result<Reader<'a>, DecodeError> {
        Ok(Reader::new(self.bytes()?))
    }
}

/// Old handle to new handle, for values copied into fresh entities.
///
/// A prefab stores handles that name its own nodes; instantiating it gives
/// every node a new entity, and each stored handle has to follow.
#[derive(Clone, Debug, Default)]
pub struct EntityMap {
    /// Sorted by the old handle.
    pairs: Vec<(Entity, Entity)>,
}

impl EntityMap {
    /// An empty map: every handle maps to itself.
    #[must_use]
    pub const fn new() -> Self {
        Self { pairs: Vec::new() }
    }

    /// A map from pairs in any order; a later pair for the same old handle
    /// wins. Sorting once is what makes building a large map cheap.
    #[must_use]
    pub fn from_pairs(mut pairs: Vec<(Entity, Entity)>) -> Self {
        // Stable, so "later wins" survives the sort.
        pairs.sort_by_key(|pair| pair.0);
        pairs.reverse();
        pairs.dedup_by_key(|pair| pair.0);
        pairs.reverse();
        Self { pairs }
    }

    /// Record that `old` became `new`.
    pub fn insert(&mut self, old: Entity, new: Entity) {
        match self.pairs.binary_search_by(|(key, _)| key.cmp(&old)) {
            Ok(found) => {
                let pair = self.pairs.get_mut(found);
                let _ = pair.map(|pair| pair.1 = new);
            }
            Err(at) => self.pairs.insert(at, (old, new)),
        }
    }

    /// What `old` became, or `old` itself when it was not remapped (a handle
    /// to something outside the copied set keeps pointing there).
    #[must_use]
    pub fn get(&self, old: Entity) -> Entity {
        self.pairs
            .binary_search_by(|(key, _)| key.cmp(&old))
            .ok()
            .and_then(|found| self.pairs.get(found))
            .map_or(old, |pair| pair.1)
    }
}

/// A value that can be written to bytes and read back identically.
pub trait Encode: Sized {
    /// Append this value.
    fn encode(&self, out: &mut Writer);

    /// Read a value written by [`Encode::encode`].
    ///
    /// # Errors
    ///
    /// [`DecodeError`] when the bytes are short or do not form a valid value.
    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError>;

    /// Rewrite any entity handles held inside. The default holds none.
    fn map_entities(&mut self, _map: &EntityMap) {}
}

/// A described component (or resource, or event): an [`Encode`] value with a
/// stable name. Described types are what a snapshot, a digest and a prefab
/// see.
///
/// By hand it is an [`Encode`] impl plus one line —
/// `impl Component for Health { const NAME: &'static str = "Health"; }` — or
/// let [`component!`](crate::component) write both.
pub trait Component: Encode + Clone + 'static {
    /// The name stored data is matched by. Must not change between builds
    /// that are expected to read each other's data, and must be unique in a
    /// world.
    const NAME: &'static str;

    /// The revision of this type's encoding, stored beside every saved
    /// value. Raise it when [`Encode::encode`] changes what it writes, and
    /// override [`Component::decode_revision`] to keep reading the old form.
    const REVISION: u32 = 0;

    /// Read a value written at `revision`. This is where a type migrates its
    /// own old saves: match on the revision, read the old layout, and build
    /// today's value from it. The default reads the current revision with
    /// [`Encode::decode`] and refuses any other.
    ///
    /// # Errors
    ///
    /// [`DecodeError`] when the revision is not one this build reads, or the
    /// bytes are short or malformed.
    fn decode_revision(input: &mut Reader<'_>, revision: u32) -> Result<Self, DecodeError> {
        if revision == Self::REVISION {
            Self::decode(input)
        } else {
            Err(DecodeError::Invalid(
                "a component revision this build does not read",
            ))
        }
    }
}

macro_rules! encode_int {
    ($($ty:ty),*) => {$(
        impl Encode for $ty {
            fn encode(&self, out: &mut Writer) {
                out.raw(&self.to_le_bytes());
            }
            fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
                Ok(<$ty>::from_le_bytes(input.array()?))
            }
        }
    )*};
}
encode_int!(u8, u16, u32, u64, i8, i16, i32, i64);

impl Encode for bool {
    fn encode(&self, out: &mut Writer) {
        out.bool(*self);
    }
    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        input.bool()
    }
}

impl Encode for Fixed {
    fn encode(&self, out: &mut Writer) {
        out.i64(self.to_bits());
    }
    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self::from_bits(input.i64()?))
    }
}

impl Encode for Angle {
    fn encode(&self, out: &mut Writer) {
        out.u32(self.to_bits());
    }
    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self::from_bits(input.u32()?))
    }
}

impl Encode for Vec2 {
    fn encode(&self, out: &mut Writer) {
        self.x.encode(out);
        self.y.encode(out);
    }
    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self::new(Fixed::decode(input)?, Fixed::decode(input)?))
    }
}

impl Encode for Vec3 {
    fn encode(&self, out: &mut Writer) {
        self.x.encode(out);
        self.y.encode(out);
        self.z.encode(out);
    }
    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self::new(
            Fixed::decode(input)?,
            Fixed::decode(input)?,
            Fixed::decode(input)?,
        ))
    }
}

impl Encode for Entity {
    fn encode(&self, out: &mut Writer) {
        out.u64(self.to_bits());
    }
    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(Self::from_bits(input.u64()?))
    }
    fn map_entities(&mut self, map: &EntityMap) {
        *self = map.get(*self);
    }
}

impl Encode for String {
    fn encode(&self, out: &mut Writer) {
        out.str(self);
    }
    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        Ok(input.str()?.to_owned())
    }
}

impl<T: Encode> Encode for Option<T> {
    fn encode(&self, out: &mut Writer) {
        match self {
            None => out.u8(0),
            Some(value) => {
                out.u8(1);
                value.encode(out);
            }
        }
    }
    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        match input.u8()? {
            0 => Ok(None),
            1 => Ok(Some(T::decode(input)?)),
            _ => Err(DecodeError::Invalid(
                "an option tag that is neither 0 nor 1",
            )),
        }
    }
    fn map_entities(&mut self, map: &EntityMap) {
        let _ = self.as_mut().map(|value| value.map_entities(map));
    }
}

impl<T: Encode> Encode for Vec<T> {
    fn encode(&self, out: &mut Writer) {
        out.len_prefix(self.len());
        for value in self {
            value.encode(out);
        }
    }
    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        // The count is input: see `reserve_for`.
        let count = input.u32()? as usize;
        let mut out = Self::with_capacity(reserve_for(count));
        for _ in 0..count {
            let before = input.remaining();
            out.push(T::decode(input)?);
            refuse_endless_empties(before, input.remaining(), count)?;
        }
        Ok(out)
    }
    fn map_entities(&mut self, map: &EntityMap) {
        for value in self {
            value.map_entities(map);
        }
    }
}

impl<T: Encode, const N: usize> Encode for [T; N] {
    fn encode(&self, out: &mut Writer) {
        for value in self {
            value.encode(out);
        }
    }
    fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
        let mut values = Vec::with_capacity(N);
        for _ in 0..N {
            values.push(T::decode(input)?);
        }
        Self::try_from(values).map_err(|_| DecodeError::Invalid("an array of the wrong length"))
    }
    fn map_entities(&mut self, map: &EntityMap) {
        for value in self {
            value.map_entities(map);
        }
    }
}

macro_rules! encode_tuple {
    ($($name:ident $index:tt),+) => {
        impl<$($name: Encode),+> Encode for ($($name,)+) {
            fn encode(&self, out: &mut Writer) {
                $(self.$index.encode(out);)+
            }
            fn decode(input: &mut Reader<'_>) -> Result<Self, DecodeError> {
                Ok(($($name::decode(input)?,)+))
            }
            fn map_entities(&mut self, map: &EntityMap) {
                $(self.$index.map_entities(map);)+
            }
        }
    };
}
encode_tuple!(A 0, B 1);
encode_tuple!(A 0, B 1, C 2);
encode_tuple!(A 0, B 1, C 2, D 3);

/// Define a struct and describe it as a [`Component`] in one go.
///
/// Works for named-field structs, tuple structs and unit structs whose fields
/// all implement [`Encode`]. The component's stable name is the struct's name
/// unless `as "name"` follows the definition. The struct also gets `Clone` and
/// [`Encode`], so it can be a field of another described type.
///
/// ```
/// use renew_world::{component, Component};
///
/// component! {
///     /// Hit points.
///     #[derive(Debug, PartialEq)]
///     pub struct Health { pub current: i32, pub max: i32 }
/// }
/// component! { pub struct Team(pub u8); as "game.team" }
/// component! { pub struct Asleep; }
///
/// assert_eq!(Health::NAME, "Health");
/// assert_eq!(Team::NAME, "game.team");
/// ```
///
/// For a type defined elsewhere, list its fields instead:
/// `component!(impl Health { current, max });`, `component!(impl Team(0));`.
#[macro_export]
macro_rules! component {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident { $($(#[$fmeta:meta])* $fvis:vis $field:ident : $fty:ty),* $(,)? }
        $(as $stable:literal)?
    ) => {
        $(#[$meta])*
        #[derive(Clone)]
        $vis struct $name { $($(#[$fmeta])* $fvis $field : $fty),* }
        $crate::component!(impl $name { $($field),* } $(as $stable)?);
    };
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident ( $($(#[$fmeta:meta])* $fvis:vis $fty:ty),* $(,)? );
        $(as $stable:literal)?
    ) => {
        $(#[$meta])*
        #[derive(Clone)]
        $vis struct $name ( $($(#[$fmeta])* $fvis $fty),* );
        $crate::component!(@tuple $name [] [$($fty),*] [0 1 2 3 4 5 6 7 8 9 10 11] $(as $stable)?);
    };
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident ;
        $(as $stable:literal)?
    ) => {
        $(#[$meta])*
        #[derive(Clone)]
        $vis struct $name;
        $crate::component!(impl $name {} $(as $stable)?);
    };
    // Pair each tuple field with its index, then describe it.
    (@tuple $name:ident [$($done:tt)*] [] [$($rest:tt)*] $(as $stable:literal)?) => {
        $crate::component!(impl $name ( $($done),* ) $(as $stable)?);
    };
    (@tuple $name:ident [$($done:tt)*] [$head:ty $(, $tail:ty)*] [$index:tt $($rest:tt)*] $(as $stable:literal)?) => {
        $crate::component!(@tuple $name [$($done)* $index] [$($tail),*] [$($rest)*] $(as $stable)?);
    };
    (impl $name:ident { $($field:ident),* $(,)? } $(as $stable:literal)?) => {
        impl $crate::Encode for $name {
            #[allow(unused_variables)]
            fn encode(&self, out: &mut $crate::Writer) {
                $($crate::Encode::encode(&self.$field, out);)*
            }
            #[allow(unused_variables)]
            fn decode(input: &mut $crate::Reader<'_>) -> ::core::result::Result<Self, $crate::DecodeError> {
                ::core::result::Result::Ok(Self { $($field: $crate::Encode::decode(input)?),* })
            }
            #[allow(unused_variables)]
            fn map_entities(&mut self, map: &$crate::EntityMap) {
                $($crate::Encode::map_entities(&mut self.$field, map);)*
            }
        }
        $crate::component!(@component $name $(as $stable)?);
    };
    (impl $name:ident ( $($index:tt),* $(,)? ) $(as $stable:literal)?) => {
        impl $crate::Encode for $name {
            #[allow(unused_variables)]
            fn encode(&self, out: &mut $crate::Writer) {
                $($crate::Encode::encode(&self.$index, out);)*
            }
            #[allow(unused_variables)]
            fn decode(input: &mut $crate::Reader<'_>) -> ::core::result::Result<Self, $crate::DecodeError> {
                ::core::result::Result::Ok(Self { $($index: $crate::Encode::decode(input)?),* })
            }
            #[allow(unused_variables)]
            fn map_entities(&mut self, map: &$crate::EntityMap) {
                $($crate::Encode::map_entities(&mut self.$index, map);)*
            }
        }
        $crate::component!(@component $name $(as $stable)?);
    };
    (@component $name:ident) => {
        $crate::component!(@component $name as stringify!($name));
    };
    (@component $name:ident as $stable:expr) => {
        impl $crate::Component for $name {
            const NAME: &'static str = $stable;
        }
    };
}

/// Describe a field-less enum as an [`Encode`] value stored in one byte, so it
/// can be a field of a described component or a persisted game state.
///
/// ```
/// use renew_world::encode_enum;
///
/// #[derive(Clone, Copy, PartialEq, Eq, Debug)]
/// pub enum Mode { Menu, Playing, Paused }
/// encode_enum!(Mode { Menu = 0, Playing = 1, Paused = 2 });
/// ```
///
/// The numbers are the stored form: keep them when variants are reordered.
#[macro_export]
macro_rules! encode_enum {
    ($name:ident { $($variant:ident = $value:literal),+ $(,)? }) => {
        impl $crate::Encode for $name {
            fn encode(&self, out: &mut $crate::Writer) {
                out.u8(match self { $(Self::$variant => $value),+ });
            }
            fn decode(input: &mut $crate::Reader<'_>) -> ::core::result::Result<Self, $crate::DecodeError> {
                match input.u8()? {
                    $($value => ::core::result::Result::Ok(Self::$variant),)+
                    _ => ::core::result::Result::Err($crate::DecodeError::Invalid(
                        concat!("an unknown ", stringify!($name), " variant"),
                    )),
                }
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_buffered_writer_digests_the_bytes_it_holds_like_a_digesting_one() {
        let mut buffered = Writer::new();
        buffered.raw(b"abc");
        let mut digesting = Writer::digesting();
        digesting.raw(b"abc");
        assert_eq!(buffered.digest(), digesting.digest());
        assert_ne!(buffered.digest(), Fnv::OFFSET);
    }
}
