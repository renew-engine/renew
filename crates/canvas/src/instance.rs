//! The per-instance record and the per-page uniform tables, as bytes.
//!
//! The shader's attribute list (`shaders/canvas.vert`), the layout slice in
//! `gpu.rs` and the encoders here describe the same bytes; change one and
//! the others in the same change.

/// Bytes in one instance record.
pub(crate) const INSTANCE_STRIDE: usize = 184;

/// Bytes in one uniform page: a 64-byte header (the viewport), 64 gradient
/// ramps, 95 clip masks. Exactly the guaranteed uniform block size, and a
/// multiple of every uniform offset alignment a device may ask for, so
/// pages sit back to back in one buffer.
pub(crate) const PAGE_BYTES: usize = RAMP_BASE + RAMP_COUNT * RAMP_BYTES + MASK_COUNT * MASK_BYTES;
/// Gradient ramps per page.
pub(crate) const RAMP_COUNT: usize = 64;
/// Clip masks per page.
pub(crate) const MASK_COUNT: usize = 95;
/// Bytes in one ramp: eight offsets then eight colours.
pub(crate) const RAMP_BYTES: usize = 160;
/// Bytes in one clip mask.
pub(crate) const MASK_BYTES: usize = 64;
/// Where the ramps start in a page.
pub(crate) const RAMP_BASE: usize = 64;
const MASK_BASE: usize = RAMP_BASE + RAMP_COUNT * RAMP_BYTES;

pub(crate) const KIND_ROUND_BOX: u32 = 0;
pub(crate) const KIND_ELLIPSE: u32 = 1;
pub(crate) const KIND_ARC: u32 = 2;
pub(crate) const KIND_SHADOW: u32 = 3;
pub(crate) const KIND_IMAGE: u32 = 4;
pub(crate) const KIND_GLYPH: u32 = 5;
pub(crate) const KIND_SDF_GLYPH: u32 = 6;
pub(crate) const KIND_TRIANGLE: u32 = 7;
/// A screen cell of a stroke composited once (`cells.rs`): its fragment
/// stage reads the cell's triangles from the cell storage buffer.
pub(crate) const KIND_CELL: u32 = 8;
/// A filled triangle or convex quadrilateral, covered by the exact area
/// of each pixel inside its edges (no corner is too sharp for it).
pub(crate) const KIND_CONVEX: u32 = 9;
/// Bytes per triangle corner in the cell storage buffer: x, y, strip
/// distance, end distance.
pub(crate) const CELL_CORNER_BYTES: usize = 16;
/// The most corners one frame's cell buffer holds; a corner's index then
/// stays exact as a float.
pub(crate) const MAX_CELL_CORNERS: usize = 1 << 22;

pub(crate) const PAINT_SHIFT: u32 = 4;
pub(crate) const PAINT_LINEAR: u32 = 1;
pub(crate) const PAINT_RADIAL: u32 = 2;
pub(crate) const PAINT_SWEEP: u32 = 3;
pub(crate) const SPREAD_SHIFT: u32 = 6;

pub(crate) const FLAG_ROUND_CAPS: u32 = 1 << 8;
pub(crate) const FLAG_INNER: u32 = 1 << 9;
pub(crate) const FLAG_TILED: u32 = 1 << 10;
pub(crate) const FLAG_PREMULTIPLIED: u32 = 1 << 11;
pub(crate) const FLAG_RADIAL_FILL: u32 = 1 << 12;
pub(crate) const FLAG_TEXTURED: u32 = 1 << 13;
pub(crate) const FLAG_ADDITIVE: u32 = 1 << 14;
pub(crate) const FLAG_WOBBLE: u32 = 1 << 15;
pub(crate) const FLAG_FULL_CIRCLE: u32 = 1 << 16;
pub(crate) const FLAG_KNOCKOUT: u32 = 1 << 17;
pub(crate) const FLAG_ALPHA_ONLY: u32 = 1 << 18;
pub(crate) const FLAG_NO_PAD: u32 = 1 << 19;
pub(crate) const FLAG_MSDF: u32 = 1 << 20;
pub(crate) const FLAG_FLAT: u32 = 1 << 21;
pub(crate) const FLAG_PAD_LEFT: u32 = 1 << 22;
pub(crate) const FLAG_PAD_TOP: u32 = 1 << 23;
pub(crate) const FLAG_PAD_RIGHT: u32 = 1 << 24;
pub(crate) const FLAG_PAD_BOTTOM: u32 = 1 << 25;
pub(crate) const FLAG_RAMP_SRGB: u32 = 1 << 26;
/// A straight rule cut into dashes by the fragment stage.
pub(crate) const FLAG_DASHED: u32 = 1 << 27;

/// Which of the renderer's pipelines a batch is drawn with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Compositing {
    /// `src + dst * (1 - src.a)`: alpha, premultiplied and additive draws.
    #[default]
    Over,
    /// `dst * src + dst * (1 - src.a)`.
    Multiply,
    /// `src + dst * (1 - src)`.
    Screen,
}

/// One primitive, as the shader reads it. See `canvas.vert` for what each
/// field means per kind.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Instance {
    pub rect: [f32; 4],
    pub xform: [f32; 6],
    pub pad: f32,
    pub stroke: f32,
    pub shape0: [f32; 4],
    pub shape1: [f32; 4],
    pub color: [f32; 4],
    pub color2: [f32; 4],
    pub uv: [f32; 4],
    pub extra: [f32; 4],
    pub paint: [f32; 4],
    pub clip: [f32; 4],
    pub flags: [u32; 2],
}

impl Instance {
    /// A record with every field zero and an identity transform.
    pub(crate) const EMPTY: Self = Self {
        rect: [0.0; 4],
        xform: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
        pad: 0.0,
        stroke: 0.0,
        shape0: [0.0; 4],
        shape1: [0.0; 4],
        color: [0.0; 4],
        color2: [0.0; 4],
        uv: [0.0; 4],
        extra: [0.0; 4],
        paint: [0.0; 4],
        clip: [0.0; 4],
        flags: [0; 2],
    };

    /// Append the record's 184 bytes to `out`.
    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        let mut bytes = [0u8; INSTANCE_STRIDE];
        let mut at = 0usize;
        let mut put = |values: &[f32]| {
            for value in values {
                bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
                at += 4;
            }
        };
        put(&self.rect);
        put(&self.xform[..4]);
        put(&[self.xform[4], self.xform[5], self.pad, self.stroke]);
        put(&self.shape0);
        put(&self.shape1);
        put(&self.color);
        put(&self.color2);
        put(&self.uv);
        put(&self.extra);
        put(&self.paint);
        put(&self.clip);
        bytes[176..180].copy_from_slice(&self.flags[0].to_le_bytes());
        bytes[180..184].copy_from_slice(&self.flags[1].to_le_bytes());
        out.extend_from_slice(&bytes);
    }
}

fn put_f32(page: &mut [u8], at: usize, values: &[f32]) {
    for (index, value) in values.iter().enumerate() {
        let start = at + index * 4;
        if let Some(slot) = page.get_mut(start..start + 4) {
            slot.copy_from_slice(&value.to_le_bytes());
        }
    }
}

/// Write a page's header: `2/w, 2/h, w, h` in physical pixels, then where
/// the canvas's top-left corner sits inside the target.
pub(crate) fn write_viewport(page: &mut [u8], width: f32, height: f32, origin: [f32; 2]) {
    put_f32(
        page,
        0,
        &[
            2.0 / width.max(1.0),
            2.0 / height.max(1.0),
            width,
            height,
            origin[0],
            origin[1],
            0.0,
            0.0,
        ],
    );
}

/// Write ramp `slot` of a page: eight ascending offsets, eight
/// premultiplied colours.
pub(crate) fn write_ramp(page: &mut [u8], slot: usize, offsets: &[f32; 8], colors: &[[f32; 4]; 8]) {
    let base = RAMP_BASE + slot * RAMP_BYTES;
    put_f32(page, base, offsets);
    for (index, color) in colors.iter().enumerate() {
        put_f32(page, base + 32 + index * 16, color);
    }
}

/// One rounded clip mask in physical-pixel space.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MaskRecord {
    /// Physical px -> mask-local, `[a, b, c, d, tx, ty]`.
    pub inverse: [f32; 6],
    pub half: [f32; 2],
    pub radii: [f32; 4],
    /// Slot of the next mask in the chain plus one; zero ends it.
    pub next: u32,
    /// Mask-local units per physical pixel.
    pub unit: f32,
}

/// Write mask `slot` of a page.
pub(crate) fn write_mask(page: &mut [u8], slot: usize, mask: &MaskRecord) {
    let base = MASK_BASE + slot * MASK_BYTES;
    let m = mask.inverse;
    put_f32(
        page,
        base,
        &[
            m[0],
            m[2],
            m[4],
            mask.half[0],
            m[1],
            m[3],
            m[5],
            mask.half[1],
            mask.radii[0],
            mask.radii[1],
            mask.radii[2],
            mask.radii[3],
            // A slot index is below 256: exact as a float.
            mask.next as f32,
            mask.unit,
            0.0,
            0.0,
        ],
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_page_fits_the_guaranteed_uniform_block() {
        assert_eq!(PAGE_BYTES, 16_384);
        assert_eq!(PAGE_BYTES % 256, 0);
        assert_eq!(PAGE_BYTES % 16, 0);
        assert_eq!(RAMP_BASE % 16, 0);
    }

    #[test]
    fn a_record_is_exactly_one_stride_with_the_flags_last() {
        let mut out = Vec::new();
        let mut instance = Instance::EMPTY;
        instance.rect = [1.0, 2.0, 3.0, 4.0];
        instance.flags = [0xAABB_CCDD, 7];
        instance.write(&mut out);
        assert_eq!(out.len(), INSTANCE_STRIDE);
        assert_eq!(&out[0..4], &1.0f32.to_le_bytes());
        assert_eq!(&out[176..180], &0xAABB_CCDDu32.to_le_bytes());
        assert_eq!(&out[180..184], &7u32.to_le_bytes());
    }

    #[test]
    fn a_header_written_into_a_short_page_keeps_what_fits_and_drops_the_rest() {
        // Room for three of the header's eight floats, and half a fourth.
        let mut page = [0xEEu8; 14];
        write_viewport(&mut page, 4.0, 8.0, [1.0, 2.0]);
        assert_eq!(&page[0..4], &0.5f32.to_le_bytes());
        assert_eq!(&page[4..8], &0.25f32.to_le_bytes());
        assert_eq!(&page[8..12], &4.0f32.to_le_bytes());
        // A value that does not fit whole is not written in part.
        assert_eq!(&page[12..14], &[0xEE, 0xEE]);
    }
}
