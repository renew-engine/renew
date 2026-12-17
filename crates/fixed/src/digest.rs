//! The state digest every simulation crate folds its state into.

use crate::{Affine3, Angle, Fixed, Mat3, Quat, Transform2, Transform3, Vec2, Vec3};

/// The FNV-1a 64-bit offset basis.
const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
/// The FNV-1a 64-bit prime.
const PRIME: u64 = 0x0000_0100_0000_01b3;

/// A running FNV-1a 64 hash, for comparing two simulation runs.
///
/// # Contract
///
/// - **Standard FNV-1a over a byte stream**: the result for a given sequence
///   of bytes is the published one, so a digest can be checked by any other
///   implementation.
/// - **Integers are written little-endian at their declared width**, on every
///   target. Nothing here writes a `usize` as itself: [`Digest::write_len`]
///   widens to 64 bits, so a digest never depends on the pointer width.
/// - **Order matters, and framing is the caller's.** `write_bytes` does not
///   record a length; a variable-length collection should write its length
///   first (`write_len`) so that `[ab][c]` and `[a][bc]` differ.
/// - Not cryptographic. It detects divergence; it does not resist intent.
///
/// A simulation's `digest()` writes every field that can affect future
/// behaviour, in a defined (index) order, and returns [`Digest::finish`].
///
/// # Example
///
/// ```
/// use renew_fixed::{Digest, Fixed, Vec3};
///
/// struct Body {
///     position: Vec3,
///     mass: Fixed,
///     asleep: bool,
/// }
///
/// fn digest(bodies: &[Body]) -> u64 {
///     let mut digest = Digest::new();
///     digest.write_len(bodies.len());
///     for body in bodies {
///         digest.write_vec3(body.position);
///         digest.write_fixed(body.mass);
///         digest.write_bool(body.asleep);
///     }
///     digest.finish()
/// }
///
/// let world = [Body { position: Vec3::X, mass: Fixed::ONE, asleep: false }];
/// let moved = [Body { position: Vec3::Y, mass: Fixed::ONE, asleep: false }];
/// assert_ne!(digest(&world), digest(&moved));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Digest(u64);

impl Default for Digest {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Digest {
    /// An empty digest.
    #[must_use]
    #[inline]
    pub const fn new() -> Self {
        Self(OFFSET_BASIS)
    }

    /// The digest of one byte string.
    #[must_use]
    pub const fn of_bytes(bytes: &[u8]) -> u64 {
        let mut digest = Self::new();
        digest.write_bytes(bytes);
        digest.finish()
    }

    /// Fold in raw bytes, in order. No length is recorded.
    #[inline]
    pub const fn write_bytes(&mut self, bytes: &[u8]) {
        let mut state = self.0;
        let mut index = 0;
        while index < bytes.len() {
            state = (state ^ bytes[index] as u64).wrapping_mul(PRIME);
            index += 1;
        }
        self.0 = state;
    }

    /// Fold in one byte.
    #[inline]
    pub const fn write_u8(&mut self, value: u8) {
        self.write_bytes(&[value]);
    }

    /// Fold in a `u16`, little-endian.
    #[inline]
    pub const fn write_u16(&mut self, value: u16) {
        self.write_bytes(&value.to_le_bytes());
    }

    /// Fold in a `u32`, little-endian.
    #[inline]
    pub const fn write_u32(&mut self, value: u32) {
        self.write_bytes(&value.to_le_bytes());
    }

    /// Fold in a `u64`, little-endian.
    #[inline]
    pub const fn write_u64(&mut self, value: u64) {
        self.write_bytes(&value.to_le_bytes());
    }

    /// Fold in an `i32`, little-endian two's complement.
    #[inline]
    pub const fn write_i32(&mut self, value: i32) {
        self.write_bytes(&value.to_le_bytes());
    }

    /// Fold in an `i64`, little-endian two's complement.
    #[inline]
    pub const fn write_i64(&mut self, value: i64) {
        self.write_bytes(&value.to_le_bytes());
    }

    /// Fold in a flag, as one byte: 1 or 0.
    #[inline]
    pub const fn write_bool(&mut self, value: bool) {
        self.write_u8(value as u8);
    }

    /// Fold in a length or index as 64 bits, whatever the pointer width.
    #[inline]
    pub const fn write_len(&mut self, value: usize) {
        self.write_u64(value as u64);
    }

    /// Fold in a string: its byte length, then its UTF-8 bytes.
    pub const fn write_str(&mut self, value: &str) {
        self.write_len(value.len());
        self.write_bytes(value.as_bytes());
    }

    /// Fold in another digest's result, for composing sub-state digests.
    #[inline]
    pub const fn write_digest(&mut self, value: u64) {
        self.write_u64(value);
    }

    /// Fold in a [`Fixed`], as its raw `i64`.
    #[inline]
    pub const fn write_fixed(&mut self, value: Fixed) {
        self.write_i64(value.to_bits());
    }

    /// Fold in a [`crate::Fine`], as its raw `i64`.
    #[inline]
    pub const fn write_fine(&mut self, value: crate::Fine) {
        self.write_i64(value.to_bits());
    }

    /// Fold in a [`crate::FineQuat`]: its four Q62 components, `x, y, z, w`.
    #[inline]
    pub const fn write_fine_quat(&mut self, value: crate::FineQuat) {
        let [x, y, z, w] = value.to_bits();
        self.write_i64(x);
        self.write_i64(y);
        self.write_i64(z);
        self.write_i64(w);
    }

    /// Fold in an [`Angle`], as its raw `u32`.
    #[inline]
    pub const fn write_angle(&mut self, value: Angle) {
        self.write_u32(value.to_bits());
    }

    /// Fold in a [`Vec2`]: x, then y.
    #[inline]
    pub const fn write_vec2(&mut self, value: Vec2) {
        self.write_fixed(value.x);
        self.write_fixed(value.y);
    }

    /// Fold in a [`Vec3`]: x, y, z.
    #[inline]
    pub const fn write_vec3(&mut self, value: Vec3) {
        self.write_fixed(value.x);
        self.write_fixed(value.y);
        self.write_fixed(value.z);
    }

    /// Fold in a [`Quat`]: x, y, z, w — as stored, so `q` and `-q` differ.
    #[inline]
    pub const fn write_quat(&mut self, value: Quat) {
        self.write_fixed(value.x);
        self.write_fixed(value.y);
        self.write_fixed(value.z);
        self.write_fixed(value.w);
    }

    /// Fold in a [`Mat3`], column by column.
    #[inline]
    pub const fn write_mat3(&mut self, value: &Mat3) {
        self.write_vec3(value.cols[0]);
        self.write_vec3(value.cols[1]);
        self.write_vec3(value.cols[2]);
    }

    /// Fold in a [`Transform3`]: translation, then rotation.
    #[inline]
    pub const fn write_transform(&mut self, value: &Transform3) {
        self.write_vec3(value.translation);
        self.write_quat(value.rotation);
    }

    /// Fold in a [`Transform2`]: translation, then rotation.
    #[inline]
    pub const fn write_transform2(&mut self, value: &Transform2) {
        self.write_vec2(value.translation);
        self.write_angle(value.rotation);
    }

    /// Fold in an [`Affine3`]: the linear part, then the translation.
    #[inline]
    pub const fn write_affine(&mut self, value: &Affine3) {
        self.write_mat3(&value.linear);
        self.write_vec3(value.translation);
    }

    /// The hash of everything written so far. Writing may continue after.
    #[must_use]
    #[inline]
    pub const fn finish(&self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::Digest;
    use crate::{Fixed, Vec3};

    /// The published FNV-1a 64 test vectors: a digest another implementation
    /// can check is the only kind worth comparing across machines.
    #[test]
    fn the_hash_is_standard_fnv_1a() {
        assert_eq!(Digest::new().finish(), 0xcbf2_9ce4_8422_2325);
        assert_eq!(Digest::of_bytes(b"a"), 0xaf63_dc4c_8601_ec8c);
        assert_eq!(Digest::of_bytes(b"foobar"), 0x8594_4171_f739_67e8);
    }

    #[test]
    fn typed_writes_are_little_endian_bytes_in_order() {
        let mut typed = Digest::new();
        typed.write_u32(0x0403_0201);
        typed.write_bool(true);
        typed.write_fixed(Fixed::from_bits(-2));
        typed.write_len(3);
        let mut raw = Digest::new();
        raw.write_bytes(&[1, 2, 3, 4, 1]);
        raw.write_bytes(&(-2i64).to_le_bytes());
        raw.write_bytes(&3u64.to_le_bytes());
        assert_eq!(typed.finish(), raw.finish());

        // Order is part of the value.
        let mut forwards = Digest::new();
        forwards.write_vec3(Vec3::from_ints(1, 2, 3));
        let mut backwards = Digest::new();
        backwards.write_vec3(Vec3::from_ints(3, 2, 1));
        assert_ne!(forwards.finish(), backwards.finish());
    }
}
