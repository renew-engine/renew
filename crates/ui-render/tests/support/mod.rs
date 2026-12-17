//! Shared scenes and a tiny font assembled in memory, so the tests run
//! on any machine.
#![allow(
    dead_code,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    reason = "each test binary uses part of this module; its sizes are a few hundred"
)]

use renew_ui::Edges;
use renew_ui::kit::{
    Angle, Border, Color, Corners, DrawCmd, DrawList, Fill, Fixed, FontId, Image, ImageFill,
    ImageId, ImageMask, Rect, Shadow,
};

/// The id the 2 by 2 texture is registered under.
pub const TEXTURE: ImageId = ImageId(5);
/// Cell edge and pitch of the scene grid, pixels.
pub const CELL: i32 = 24;
pub const PITCH: i32 = 28;
pub const COLUMNS: i32 = 8;
pub const ROWS: i32 = 5;
pub const WIDTH: u32 = (PITCH * COLUMNS + 4) as u32;
pub const HEIGHT: u32 = (PITCH * ROWS + 4) as u32;

/// Red, green / blue, white: each texel a corner of sRGB space, so it
/// survives any colour conversion exactly.
pub const TEXELS: [u8; 16] = [
    255, 0, 0, 255, 0, 255, 0, 255, //
    0, 0, 255, 255, 255, 255, 255, 255,
];

fn be16(out: &mut Vec<u8>, v: u16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn bei16(out: &mut Vec<u8>, v: i16) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn be32(out: &mut Vec<u8>, v: u32) {
    out.extend_from_slice(&v.to_be_bytes());
}

fn square() -> Vec<u8> {
    let points: [(i16, i16); 4] = [(0, 0), (0, 700), (500, 700), (500, 0)];
    let mut g = Vec::new();
    bei16(&mut g, 1);
    for v in [0, 0, 500, 700] {
        bei16(&mut g, v);
    }
    be16(&mut g, 3);
    be16(&mut g, 0);
    g.extend([1u8; 4]);
    let mut prev = 0;
    for p in &points {
        bei16(&mut g, p.0 - prev);
        prev = p.0;
    }
    prev = 0;
    for p in &points {
        bei16(&mut g, p.1 - prev);
        prev = p.1;
    }
    g
}

/// A TrueType font of 1000 units per em with ascent 800 and descent
/// 200: glyph 'A' to 'C' a 500 by 700 square, the space empty, every
/// advance 600 (space 300).
pub fn test_font() -> Vec<u8> {
    font_with(None)
}

/// [`test_font`] with a kerning table that moves 'B' 100 units closer
/// after 'A', and no other pair.
pub fn kerned_test_font() -> Vec<u8> {
    let mut kern = Vec::new();
    // Version 0, one subtable: format 0, horizontal, one pair.
    for v in [0u16, 1, 0, 20, 1, 1, 0, 0, 0] {
        be16(&mut kern, v);
    }
    be16(&mut kern, 2);
    be16(&mut kern, 3);
    bei16(&mut kern, -100);
    font_with(Some(kern))
}

fn font_with(kern: Option<Vec<u8>>) -> Vec<u8> {
    // Glyph 3 claims a contour its data does not carry.
    let glyphs = [square(), Vec::new(), square(), vec![0, 5, 0, 0]];
    let count = 4u16;
    let mut head = vec![0u8; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    let mut hhea = vec![0u8; 36];
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&count.to_be_bytes());
    let mut maxp = vec![0u8; 32];
    maxp[4..6].copy_from_slice(&count.to_be_bytes());
    let mut hmtx = Vec::new();
    for g in 0..count {
        be16(&mut hmtx, if g == 1 { 300 } else { 600 });
        be16(&mut hmtx, 0);
    }
    let (mut loca, mut glyf) = (Vec::new(), Vec::new());
    for g in &glyphs {
        be16(&mut loca, (glyf.len() / 2) as u16);
        glyf.extend_from_slice(g);
    }
    be16(&mut loca, (glyf.len() / 2) as u16);

    let segments: [(u16, u16, u16); 4] = [
        (0x20, 0x20, 1u16.wrapping_sub(0x20)),
        (0x41, 0x41, 2u16.wrapping_sub(0x41)),
        (0x42, 0x42, 3u16.wrapping_sub(0x42)),
        (0xFFFF, 0xFFFF, 1),
    ];
    let mut sub = Vec::new();
    be16(&mut sub, 4);
    be16(&mut sub, 0);
    be16(&mut sub, 0);
    be16(&mut sub, segments.len() as u16 * 2);
    for _ in 0..3 {
        be16(&mut sub, 0);
    }
    for s in &segments {
        be16(&mut sub, s.1);
    }
    be16(&mut sub, 0);
    for s in &segments {
        be16(&mut sub, s.0);
    }
    for s in &segments {
        be16(&mut sub, s.2);
    }
    for _ in &segments {
        be16(&mut sub, 0);
    }
    let mut cmap = Vec::new();
    be16(&mut cmap, 0);
    be16(&mut cmap, 1);
    be16(&mut cmap, 3);
    be16(&mut cmap, 1);
    be32(&mut cmap, 12);
    cmap.extend_from_slice(&sub);

    let mut tables: Vec<(&[u8; 4], Vec<u8>)> = vec![
        (b"cmap", cmap),
        (b"glyf", glyf),
        (b"head", head),
        (b"hhea", hhea),
        (b"hmtx", hmtx),
        (b"loca", loca),
        (b"maxp", maxp),
    ];
    // The table directory is sorted by tag.
    tables.extend(kern.map(|kern| (b"kern", kern)));
    tables.sort_by_key(|(tag, _)| **tag);
    let mut file = Vec::new();
    be32(&mut file, 0x0001_0000);
    be16(&mut file, tables.len() as u16);
    for _ in 0..3 {
        be16(&mut file, 0);
    }
    let mut offset = 12 + tables.len() * 16;
    for (tag, data) in &tables {
        file.extend_from_slice(*tag);
        be32(&mut file, 0);
        be32(&mut file, offset as u32);
        be32(&mut file, data.len() as u32);
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        file.extend_from_slice(data);
        file.resize(file.len().next_multiple_of(4), 0);
    }
    file
}

/// The cell at grid position `(column, row)`.
pub fn cell(column: i32, row: i32) -> Rect {
    Rect::new(
        Fixed::from_int(2 + column * PITCH),
        Fixed::from_int(2 + row * PITCH),
        Fixed::from_int(CELL),
        Fixed::from_int(CELL),
    )
}

/// The top-left pixel of a cell.
pub fn origin(column: i32, row: i32) -> (u32, u32) {
    ((2 + column * PITCH) as u32, (2 + row * PITCH) as u32)
}

fn image_cmd(column: i32, row: i32, radius: i32, image: Image) -> DrawCmd {
    DrawCmd::Image {
        rect: cell(column, row),
        radius: Corners::all(Fixed::from_int(radius)),
        image,
        scale: Fixed::ONE,
    }
}

fn half() -> Fixed {
    Fixed::from_ratio(1, 2)
}

fn radial(amount: Fixed, clockwise: bool) -> ImageFill {
    ImageFill::Radial {
        amount,
        start: Angle::ZERO,
        clockwise,
    }
}

/// Every image mask and fill, flat and textured, then plates, clips and
/// text. Row 0 and 1 are flat tints, row 2 the texture, row 3 plates,
/// row 4 text.
pub fn scene(with_text: Option<FontId>) -> DrawList {
    let mut list = DrawList::default();
    let red = Color::rgb(255, 0, 0);
    let flat = Image::solid(red);
    let quarter = Fixed::from_ratio(1, 4);
    let row0 = [
        flat,
        flat.filled(ImageFill::Horizontal {
            amount: half(),
            from_right: false,
        }),
        flat.filled(ImageFill::Horizontal {
            amount: half(),
            from_right: true,
        }),
        flat.filled(ImageFill::Vertical {
            amount: half(),
            from_top: true,
        }),
        flat.filled(ImageFill::Vertical {
            amount: half(),
            from_top: false,
        }),
        flat.filled(radial(quarter, true)),
        flat.masked(ImageMask::Ellipse)
            .filled(radial(quarter, false)),
        flat.masked(ImageMask::Ellipse),
    ];
    for (column, image) in row0.into_iter().enumerate() {
        list.commands.push(image_cmd(
            column as i32,
            0,
            if column < 5 { 4 } else { 0 },
            image,
        ));
    }
    let ring = Fixed::from_int(4);
    let row1 = [
        flat.masked(ImageMask::Ring(ring)),
        flat.masked(ImageMask::Ring(ring))
            .filled(radial(half(), true)),
        flat.tinted(Color::rgba(255, 0, 0, 0)),
    ];
    for (column, image) in row1.into_iter().enumerate() {
        list.commands.push(image_cmd(column as i32, 1, 0, image));
    }
    let texture = Image::new(TEXTURE, 2, 2);
    let row2 = [
        texture,
        texture.filled(ImageFill::Horizontal {
            amount: half(),
            from_right: false,
        }),
        texture.filled(ImageFill::Vertical {
            amount: half(),
            from_top: true,
        }),
        texture.filled(radial(quarter, true)),
        texture.masked(ImageMask::Ellipse),
        texture.masked(ImageMask::Ring(ring)),
        texture.sliced(Edges::all(Fixed::ONE)),
        Image {
            source: [Fixed::ONE, Fixed::ZERO, Fixed::ONE, Fixed::from_int(2)],
            ..texture
        },
    ];
    for (column, image) in row2.into_iter().enumerate() {
        list.commands.push(image_cmd(
            column as i32,
            2,
            if column == 0 { 4 } else { 0 },
            image,
        ));
    }
    // Plates: an outline only, nothing at all, a hard shadow, a soft
    // one, a gradient, and a fill cut by a clip smaller than itself.
    let white = Color::rgb(255, 255, 255);
    let plate = |column: i32, fill: Fill, border: Border, shadow: Shadow| DrawCmd::Plate {
        rect: Rect::new(
            cell(column, 3).x + Fixed::from_int(4),
            cell(column, 3).y + Fixed::from_int(4),
            Fixed::from_int(CELL - 8),
            Fixed::from_int(CELL - 8),
        ),
        radius: Corners::all(Fixed::from_int(3)),
        fill,
        border,
        shadow,
    };
    let outline = Border {
        width: Fixed::from_int(2),
        color: white,
    };
    let dark = Color::rgb(0, 0, 0);
    list.commands
        .push(plate(0, Fill::None, outline, Shadow::default()));
    list.commands
        .push(plate(1, Fill::None, Border::default(), Shadow::default()));
    list.commands.push(plate(
        2,
        Fill::Solid(red),
        Border::default(),
        Shadow::drop(3, 0, white),
    ));
    list.commands.push(plate(
        3,
        Fill::Solid(red),
        outline,
        Shadow::drop(2, 6, white),
    ));
    list.commands.push(plate(
        4,
        Fill::Linear {
            from: white,
            to: dark,
            angle: Angle::ZERO,
        },
        Border::default(),
        Shadow::default(),
    ));
    list.commands.push(DrawCmd::PushClip {
        rect: Rect::new(
            cell(5, 3).x,
            cell(5, 3).y,
            Fixed::from_int(CELL / 2),
            Fixed::from_int(CELL / 2),
        ),
        radius: Corners::all(Fixed::ZERO),
    });
    list.commands.push(DrawCmd::Plate {
        rect: cell(5, 3),
        radius: Corners::all(Fixed::ZERO),
        fill: Fill::Solid(white),
        border: Border::default(),
        shadow: Shadow::default(),
    });
    list.commands.push(DrawCmd::PopClip);
    if let Some(font) = with_text {
        list.text.push_str("A A");
        let size = Fixed::from_int(20);
        // Plain, bold, haloed: three runs of the same word.
        for (column, bold, halo) in [
            (0, false, Color::TRANSPARENT),
            (2, true, Color::TRANSPARENT),
        ] {
            let at = cell(column, 4);
            list.commands.push(DrawCmd::Text {
                x: at.x,
                y: at.y,
                text: 0..3,
                font,
                size,
                color: white,
                bold,
                halo,
            });
        }
        let at = cell(4, 4);
        list.commands.push(DrawCmd::Text {
            x: at.x,
            y: at.y,
            text: 0..3,
            font,
            size,
            color: white,
            bold: false,
            halo: Color::rgb(0, 0, 255),
        });
    }
    // A clip and a transform nobody pops.
    list.commands.push(DrawCmd::PushTransform {
        matrix: [
            Fixed::ONE,
            Fixed::ZERO,
            Fixed::ZERO,
            Fixed::ONE,
            Fixed::ZERO,
            Fixed::ZERO,
        ],
    });
    list.commands.push(DrawCmd::PushClip {
        rect: Rect::new(
            Fixed::ZERO,
            Fixed::ZERO,
            Fixed::from_int(WIDTH as i32),
            Fixed::from_int(HEIGHT as i32),
        ),
        radius: Corners::all(Fixed::ZERO),
    });
    list
}
