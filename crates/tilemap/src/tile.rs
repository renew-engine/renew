//! What a cell holds: a tile from one of the map's tile sets, placed with one of eight flips and
//! rotations.

use core::num::NonZeroU32;

/// One of the eight ways to place a tile: the identity, three rotations and four mirrors.
///
/// Stored as the three flags map editors use, applied in this order: the diagonal flip (swap x
/// and y), then the horizontal flip, then the vertical flip. Rotations by a quarter turn swap the
/// tile's width and height, so they are only meaningful for square tiles; nothing stops a caller
/// from using them on others.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TileTransform(u8);

impl TileTransform {
    const H: u8 = 1;
    const V: u8 = 2;
    const D: u8 = 4;

    /// No flip, no rotation.
    pub const IDENTITY: Self = Self(0);
    /// Mirrored left to right.
    pub const FLIP_H: Self = Self(Self::H);
    /// Mirrored top to bottom.
    pub const FLIP_V: Self = Self(Self::V);
    /// Mirrored about the diagonal from the top-left corner (x and y swapped).
    pub const FLIP_D: Self = Self(Self::D);
    /// A quarter turn clockwise, as seen on screen with rows going down.
    pub const ROTATE_90: Self = Self(Self::D | Self::H);
    /// A half turn.
    pub const ROTATE_180: Self = Self(Self::H | Self::V);
    /// A quarter turn counter-clockwise, as seen on screen with rows going down.
    pub const ROTATE_270: Self = Self(Self::D | Self::V);

    /// All eight, in the order of their bits.
    pub const ALL: [Self; 8] = [
        Self(0),
        Self(1),
        Self(2),
        Self(3),
        Self(4),
        Self(5),
        Self(6),
        Self(7),
    ];

    /// The transform from the three editor flags.
    #[must_use]
    pub const fn from_flags(flip_h: bool, flip_v: bool, flip_d: bool) -> Self {
        Self((flip_h as u8) | ((flip_v as u8) << 1) | ((flip_d as u8) << 2))
    }

    /// The transform from its three-bit code (`h | v << 1 | d << 2`); higher bits are ignored.
    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits & 7)
    }

    /// The three-bit code (`h | v << 1 | d << 2`).
    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Whether the horizontal flip is set.
    #[must_use]
    pub const fn flip_h(self) -> bool {
        self.0 & Self::H != 0
    }

    /// Whether the vertical flip is set.
    #[must_use]
    pub const fn flip_v(self) -> bool {
        self.0 & Self::V != 0
    }

    /// Whether the diagonal flip (x and y swapped) is set.
    #[must_use]
    pub const fn flip_d(self) -> bool {
        self.0 & Self::D != 0
    }

    /// Whether this transform mirrors (reverses winding) rather than only rotating.
    #[must_use]
    pub const fn is_mirror(self) -> bool {
        // Each flag is one reflection; an odd count of them mirrors.
        (self.0.count_ones() & 1) == 1
    }

    /// The 2x2 signed permutation this transform applies to a vector, as `[[xx, xy], [yx, yy]]`
    /// with `x' = xx * x + xy * y` and `y' = yx * x + yy * y`.
    #[must_use]
    pub const fn matrix(self) -> [[i32; 2]; 2] {
        let sx = if self.flip_h() { -1 } else { 1 };
        let sy = if self.flip_v() { -1 } else { 1 };
        if self.flip_d() {
            [[0, sx], [sy, 0]]
        } else {
            [[sx, 0], [0, sy]]
        }
    }

    const fn from_matrix(m: [[i32; 2]; 2]) -> Self {
        let d = m[0][0] == 0;
        let (sx, sy) = if d {
            (m[0][1], m[1][0])
        } else {
            (m[0][0], m[1][1])
        };
        Self::from_flags(sx < 0, sy < 0, d)
    }

    /// Apply `self` first, then `next`.
    #[must_use]
    pub const fn then(self, next: Self) -> Self {
        let a = self.matrix();
        let b = next.matrix();
        let mut m = [[0; 2]; 2];
        let mut i = 0;
        while i < 2 {
            let mut j = 0;
            while j < 2 {
                m[i][j] = b[i][0] * a[0][j] + b[i][1] * a[1][j];
                j += 1;
            }
            i += 1;
        }
        Self::from_matrix(m)
    }

    /// The transform that undoes this one.
    #[must_use]
    pub const fn inverse(self) -> Self {
        let m = self.matrix();
        // A signed permutation's inverse is its transpose.
        Self::from_matrix([[m[0][0], m[1][0]], [m[0][1], m[1][1]]])
    }

    /// This transform followed by a quarter turn clockwise.
    #[must_use]
    pub const fn rotated_cw(self) -> Self {
        self.then(Self::ROTATE_90)
    }

    /// This transform followed by a quarter turn counter-clockwise.
    #[must_use]
    pub const fn rotated_ccw(self) -> Self {
        self.then(Self::ROTATE_270)
    }

    /// The size of a `width` x `height` box after this transform (swapped by the diagonal flip).
    #[must_use]
    pub const fn transformed_size(self, width: i32, height: i32) -> (i32, i32) {
        if self.flip_d() {
            (height, width)
        } else {
            (width, height)
        }
    }

    /// Where a point of a `width` x `height` tile box (layout units, y down, origin at the box's
    /// top-left) lands once the tile is placed with this transform. The result is in the
    /// transformed box ([`transformed_size`](Self::transformed_size)).
    #[must_use]
    pub const fn apply(self, point: [i32; 2], width: i32, height: i32) -> [i32; 2] {
        let (mut x, mut y, mut w, mut h) = (point[0], point[1], width, height);
        if self.flip_d() {
            (x, y, w, h) = (y, x, h, w);
        }
        if self.flip_h() {
            x = w - x;
        }
        if self.flip_v() {
            y = h - y;
        }
        [x, y]
    }

    /// [`apply`](Self::apply) on 64-bit values, for coordinates already scaled up.
    pub(crate) const fn apply_wide(self, point: [i64; 2], width: i64, height: i64) -> [i64; 2] {
        let (mut x, mut y, mut w, mut h) = (point[0], point[1], width, height);
        if self.flip_d() {
            (x, y, w, h) = (y, x, h, w);
        }
        if self.flip_h() {
            x = w - x;
        }
        if self.flip_v() {
            y = h - y;
        }
        [x, y]
    }
}

/// A placed tile: which tile set, which tile in it, and how it is flipped or rotated.
///
/// Four bytes, and `Option<Tile>` is four bytes too, which is what a chunk stores per cell.
/// Tile set indices go up to [`Tile::MAX_SET`] and tile ids up to [`Tile::MAX_ID`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Tile(NonZeroU32);

impl Tile {
    const ID_BITS: u32 = 20;
    const SET_BITS: u32 = 9;
    const ID_MASK: u32 = (1 << Self::ID_BITS) - 1;
    const SET_MASK: u32 = (1 << Self::SET_BITS) - 1;

    /// The largest tile id a tile can carry.
    pub const MAX_ID: u32 = Self::ID_MASK;
    /// The largest tile set index a tile can carry.
    pub const MAX_SET: u16 = (Self::SET_MASK - 1) as u16;

    /// Tile `id` of tile set `set`, untransformed; `None` when either is past its maximum.
    #[must_use]
    pub const fn new(set: u16, id: u32) -> Option<Self> {
        if set > Self::MAX_SET || id > Self::MAX_ID {
            return None;
        }
        let packed = id | ((set as u32 + 1) << Self::ID_BITS);
        match NonZeroU32::new(packed) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    /// The tile set index.
    #[must_use]
    pub const fn set(self) -> u16 {
        (((self.0.get() >> Self::ID_BITS) & Self::SET_MASK) - 1) as u16
    }

    /// The tile id inside its set.
    #[must_use]
    pub const fn id(self) -> u32 {
        self.0.get() & Self::ID_MASK
    }

    /// How the tile is flipped or rotated.
    #[must_use]
    pub const fn transform(self) -> TileTransform {
        TileTransform::from_bits((self.0.get() >> (Self::ID_BITS + Self::SET_BITS)) as u8)
    }

    /// The same tile with another transform.
    #[must_use]
    pub const fn with_transform(self, transform: TileTransform) -> Self {
        let keep = self.0.get() & ((1 << (Self::ID_BITS + Self::SET_BITS)) - 1);
        let packed = keep | ((transform.bits() as u32) << (Self::ID_BITS + Self::SET_BITS));
        match NonZeroU32::new(packed) {
            Some(v) => Self(v),
            None => self,
        }
    }

    /// The same tile with `transform` applied after its current one.
    #[must_use]
    pub const fn transformed(self, transform: TileTransform) -> Self {
        self.with_transform(self.transform().then(transform))
    }

    /// The same set and transform, another id; `None` when `id` is past [`Tile::MAX_ID`].
    #[must_use]
    pub const fn with_id(self, id: u32) -> Option<Self> {
        match Self::new(self.set(), id) {
            Some(t) => Some(t.with_transform(self.transform())),
            None => None,
        }
    }

    /// The packed representation (never zero), for digests and storage.
    #[must_use]
    pub const fn to_bits(self) -> u32 {
        self.0.get()
    }

    /// A tile from [`to_bits`](Self::to_bits); `None` when the set field is zero (no tile).
    /// Every other bit pattern is a tile: the set field holds the set index plus one, up to
    /// [`Tile::MAX_SET`] plus one.
    #[must_use]
    pub const fn from_bits(bits: u32) -> Option<Self> {
        let set_field = (bits >> Self::ID_BITS) & Self::SET_MASK;
        if set_field == 0 {
            return None;
        }
        match NonZeroU32::new(bits) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }
}

/// The bits of an optional tile, zero for an empty cell.
pub(crate) const fn cell_bits(cell: Option<Tile>) -> u32 {
    match cell {
        Some(t) => t.to_bits(),
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tile_packs_and_unpacks() {
        let t = Tile::new(3, 1234).expect("in range");
        assert_eq!(
            (t.set(), t.id(), t.transform()),
            (3, 1234, TileTransform::IDENTITY)
        );
        let r = t.with_transform(TileTransform::ROTATE_90);
        assert_eq!(
            (r.set(), r.id(), r.transform()),
            (3, 1234, TileTransform::ROTATE_90)
        );
        assert_eq!(Tile::from_bits(r.to_bits()), Some(r));
        let top = Tile::new(Tile::MAX_SET, Tile::MAX_ID).expect("maximum");
        assert_eq!((top.set(), top.id()), (Tile::MAX_SET, Tile::MAX_ID));
        assert!(Tile::new(Tile::MAX_SET + 1, 0).is_none());
        assert!(Tile::new(0, Tile::MAX_ID + 1).is_none());
        assert_eq!(size_of::<Option<Tile>>(), 4);
    }

    #[test]
    fn transforms_form_the_dihedral_group() {
        let r = TileTransform::ROTATE_90;
        assert_eq!(r.then(r), TileTransform::ROTATE_180);
        assert_eq!(r.then(r).then(r), TileTransform::ROTATE_270);
        assert_eq!(r.then(r).then(r).then(r), TileTransform::IDENTITY);
        for a in TileTransform::ALL {
            assert_eq!(a.then(a.inverse()), TileTransform::IDENTITY);
            for b in TileTransform::ALL {
                // Composition agrees with applying one after the other to a point.
                let p = [1, 0];
                let (w, h) = (4, 4);
                let step = b.apply(a.apply(p, w, h), w, h);
                assert_eq!(a.then(b).apply(p, w, h), step, "{a:?} then {b:?}");
            }
        }
        // A quarter turn clockwise takes the top-left corner to the top-right.
        assert_eq!(r.apply([0, 0], 16, 16), [16, 0]);
        assert_eq!(TileTransform::ROTATE_270.apply([0, 0], 16, 16), [0, 16]);
        assert!(TileTransform::FLIP_H.is_mirror() && !r.is_mirror());
    }
}
