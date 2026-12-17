//! A digest of the layer's state: FNV-1a, fed the same bytes on every
//! machine and by every compiler.
//!
//! **Every field is fed explicitly**, through [`Digest`], rather than
//! through `derive(Hash)`. A derived hash feeds whatever the standard
//! library chooses — an integer array goes in as one block of
//! native-endian bytes, and the bytes fed for a length or a discriminant
//! are not promised to stay the same between toolchains — so a digest
//! stored in a recording could stop matching after a compiler upgrade, or
//! differ on a big-endian machine. Here each integer goes in
//! little-endian at a stated width, each enum as a stated tag, each
//! sequence as its length (64 bits) and then its items; implementations
//! destructure their type, so a field added later does not compile until
//! it is fed too.

use renew_event::{GamepadAxis, GamepadButton, GamepadId, KeyCode, PointerButton};

/// FNV-1a over 64 bits.
pub(crate) struct Fnv(u64);

impl Fnv {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;

    pub(crate) const fn new() -> Self {
        Self(Self::OFFSET)
    }

    pub(crate) const fn finish(&self) -> u64 {
        self.0
    }

    pub(crate) fn bytes(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = (self.0 ^ u64::from(*byte)).wrapping_mul(Self::PRIME);
        }
    }

    /// An enum's variant, as the tag its implementation states.
    pub(crate) fn tag(&mut self, tag: u8) {
        self.bytes(&[tag]);
    }

    /// A length or count, as 64 bits whatever the pointer width.
    pub(crate) fn len(&mut self, length: usize) {
        u64::try_from(length).unwrap_or(u64::MAX).feed(self);
    }
}

/// A value that can be fed into a [`Fnv`] the same way everywhere.
pub(crate) trait Digest {
    /// Feed every part of the value that can affect what happens next.
    fn feed(&self, hasher: &mut Fnv);
}

macro_rules! little_endian {
    ($($ty:ty),*) => {$(
        impl Digest for $ty {
            fn feed(&self, hasher: &mut Fnv) {
                hasher.bytes(&self.to_le_bytes());
            }
        }
    )*};
}

little_endian!(u8, u16, u32, u64, u128, i32, i64);

impl Digest for bool {
    fn feed(&self, hasher: &mut Fnv) {
        hasher.tag(u8::from(*self));
    }
}

impl Digest for str {
    fn feed(&self, hasher: &mut Fnv) {
        hasher.len(self.len());
        hasher.bytes(self.as_bytes());
    }
}

impl Digest for String {
    fn feed(&self, hasher: &mut Fnv) {
        self.as_str().feed(hasher);
    }
}

impl<T: Digest> Digest for [T] {
    fn feed(&self, hasher: &mut Fnv) {
        hasher.len(self.len());
        for item in self {
            item.feed(hasher);
        }
    }
}

impl<T: Digest, const N: usize> Digest for [T; N] {
    fn feed(&self, hasher: &mut Fnv) {
        self.as_slice().feed(hasher);
    }
}

impl<T: Digest> Digest for Vec<T> {
    fn feed(&self, hasher: &mut Fnv) {
        self.as_slice().feed(hasher);
    }
}

impl<T: Digest> Digest for Option<T> {
    fn feed(&self, hasher: &mut Fnv) {
        match self {
            None => hasher.tag(0),
            Some(value) => {
                hasher.tag(1);
                value.feed(hasher);
            }
        }
    }
}

impl<A: Digest, B: Digest> Digest for (A, B) {
    fn feed(&self, hasher: &mut Fnv) {
        self.0.feed(hasher);
        self.1.feed(hasher);
    }
}

impl Digest for KeyCode {
    fn feed(&self, hasher: &mut Fnv) {
        // Declaration order, which the language defines for a field-less
        // enum's conversion.
        (*self as u32).feed(hasher);
    }
}

impl Digest for PointerButton {
    fn feed(&self, hasher: &mut Fnv) {
        match self {
            Self::Left => hasher.tag(0),
            Self::Right => hasher.tag(1),
            Self::Middle => hasher.tag(2),
            Self::Back => hasher.tag(3),
            Self::Forward => hasher.tag(4),
            Self::Other(index) => {
                hasher.tag(5);
                index.feed(hasher);
            }
        }
    }
}

impl Digest for GamepadButton {
    fn feed(&self, hasher: &mut Fnv) {
        self.bit().feed(hasher);
    }
}

impl Digest for GamepadAxis {
    fn feed(&self, hasher: &mut Fnv) {
        u64::try_from(self.index()).unwrap_or(u64::MAX).feed(hasher);
    }
}

impl Digest for GamepadId {
    fn feed(&self, hasher: &mut Fnv) {
        self.0.feed(hasher);
    }
}

/// Helpers the other modules' tests share.
#[cfg(test)]
pub(crate) mod check {
    use super::{Digest, Fnv};

    /// The digest of one value on its own.
    pub(crate) fn of<T: Digest + ?Sized>(value: &T) -> u64 {
        let mut hasher = Fnv::new();
        value.feed(&mut hasher);
        hasher.finish()
    }

    /// Every value feeds the hasher differently from every other: a
    /// variant whose tag or payload was left out would collide here.
    pub(crate) fn assert_all_distinct<T: Digest + core::fmt::Debug>(values: &[T]) {
        for (at, first) in values.iter().enumerate() {
            for second in values.iter().skip(at + 1) {
                assert_ne!(of(first), of(second), "{first:?} and {second:?} collide");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::check::assert_all_distinct;
    use super::*;

    fn digest(value: &dyn Fn(&mut Fnv)) -> u64 {
        let mut hasher = Fnv::new();
        value(&mut hasher);
        hasher.finish()
    }

    #[test]
    fn it_is_fnv_1a_and_widths_and_byte_order_are_stated() {
        // The published test vectors for the empty input and for "a".
        assert_eq!(Fnv::new().finish(), 0xcbf2_9ce4_8422_2325);
        assert_eq!(digest(&|h| h.bytes(b"a")), 0xaf63_dc4c_8601_ec8c);
        // Integers go in little-endian, arrays element by element after
        // their length, whatever the machine.
        assert_eq!(
            digest(&|h| 0x0102_0304u32.feed(h)),
            digest(&|h| h.bytes(&[4, 3, 2, 1]))
        );
        assert_eq!(
            digest(&|h| [1i32, -2].feed(h)),
            digest(&|h| {
                h.bytes(&2u64.to_le_bytes());
                h.bytes(&[1, 0, 0, 0, 0xfe, 0xff, 0xff, 0xff]);
            })
        );
        assert_eq!(digest(&|h| h.len(7)), digest(&|h| 7u64.feed(h)));
    }

    #[test]
    fn device_vocabulary_values_are_told_apart() {
        assert_all_distinct(&[
            PointerButton::Left,
            PointerButton::Right,
            PointerButton::Middle,
            PointerButton::Back,
            PointerButton::Forward,
            PointerButton::Other(0),
            PointerButton::Other(1),
        ]);
        assert_all_distinct(&GamepadButton::ALL);
        assert_all_distinct(&GamepadAxis::ALL);
        assert_all_distinct(&[GamepadId(0), GamepadId(1), GamepadId(7)]);
        assert_all_distinct(&[KeyCode::Space, KeyCode::Enter, KeyCode::KeyA]);
    }

    #[test]
    fn options_and_strings_carry_their_content_and_their_shape() {
        assert_all_distinct(&[None, Some(0u8), Some(1u8)]);
        assert_all_distinct(&[true, false]);
        assert_all_distinct(&[String::new(), "a".to_string(), "b".to_string()]);
        // A length is part of the feed, so splitting text between two
        // strings is not the same as one string.
        assert_ne!(
            check::of(&("ab".to_string(), String::new())),
            check::of(&("a".to_string(), "b".to_string()))
        );
    }
}
