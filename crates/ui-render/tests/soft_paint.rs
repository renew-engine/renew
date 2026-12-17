//! The reference rasteriser, checked pixel by pixel on a grid of image
//! masks and fills, plates, clips and text.

#![allow(clippy::expect_used, reason = "a helper of tests")]

mod support;

use renew_ui::kit::{Color, DrawCmd, DrawList, Fixed, FontId};
use renew_ui_render::{Fonts, SoftwareSurface};
use support::{HEIGHT, TEXELS, TEXTURE, WIDTH, cell, origin, scene, test_font};

const BLACK: [u8; 4] = [0, 0, 0, 255];
const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLUE: [u8; 4] = [0, 0, 255, 255];
const WHITE: [u8; 4] = [255, 255, 255, 255];

struct Picture {
    bytes: Vec<u8>,
}

impl Picture {
    /// The pixel `(dx, dy)` into the cell at `(column, row)`.
    fn at(&self, column: i32, row: i32, dx: u32, dy: u32) -> [u8; 4] {
        let (x, y) = origin(column, row);
        let at = (((y + dy) * WIDTH + x + dx) * 4) as usize;
        [
            self.bytes[at],
            self.bytes[at + 1],
            self.bytes[at + 2],
            self.bytes[at + 3],
        ]
    }
}

fn fonts() -> Fonts {
    let mut fonts = Fonts::new();
    fonts.load(test_font()).expect("the test font parses");
    fonts
}

fn draw(list: &DrawList) -> Picture {
    let mut surface = SoftwareSurface::new(WIDTH, HEIGHT);
    surface.set_fonts(fonts());
    assert_eq!(surface.fonts().len(), 1);
    surface.set_image(TEXTURE, 2, 2, TEXELS.to_vec());
    surface.clear(Color::BLACK);
    surface.render(list);
    Picture {
        bytes: surface.to_rgba8(),
    }
}

#[test]
fn flat_images_are_cut_by_their_masks_and_fills() {
    let p = draw(&scene(Some(FontId(0))));
    assert_eq!(p.at(0, 0, 12, 12), RED);
    assert_eq!(p.at(0, 0, 0, 0), BLACK, "the rounded corner is cut");
    // Horizontal fills grow from the chosen side.
    assert_eq!((p.at(1, 0, 6, 12), p.at(1, 0, 18, 12)), (RED, BLACK));
    assert_eq!((p.at(2, 0, 18, 12), p.at(2, 0, 6, 12)), (RED, BLACK));
    // Vertical fills likewise.
    assert_eq!((p.at(3, 0, 12, 6), p.at(3, 0, 12, 18)), (RED, BLACK));
    assert_eq!((p.at(4, 0, 12, 18), p.at(4, 0, 12, 6)), (RED, BLACK));
    // A quarter sweep clockwise from up lights the top right only.
    assert_eq!(p.at(5, 0, 18, 6), RED);
    for (dx, dy) in [(6, 6), (6, 18), (18, 18)] {
        assert_eq!(p.at(5, 0, dx, dy), BLACK, "{dx},{dy}");
    }
    // Counter-clockwise, in an ellipse: the top left.
    assert_eq!((p.at(6, 0, 6, 6), p.at(6, 0, 18, 6)), (RED, BLACK));
    assert_eq!((p.at(7, 0, 12, 12), p.at(7, 0, 1, 1)), (RED, BLACK));
    // A ring leaves the middle empty; swept half-way it keeps one side.
    assert_eq!((p.at(0, 1, 12, 12), p.at(0, 1, 12, 2)), (BLACK, RED));
    assert_eq!((p.at(1, 1, 22, 12), p.at(1, 1, 2, 12)), (RED, BLACK));
    assert_eq!(p.at(2, 1, 12, 12), BLACK, "a clear tint draws nothing");
}

#[test]
fn textured_images_sample_their_texels() {
    let p = draw(&scene(None));
    let quadrants = [(3, 3, RED), (20, 3, GREEN), (3, 20, BLUE), (20, 20, WHITE)];
    for (dx, dy, expected) in quadrants {
        assert_eq!(p.at(0, 2, dx, dy), expected, "{dx},{dy}");
    }
    assert_eq!((p.at(1, 2, 3, 3), p.at(1, 2, 20, 3)), (RED, BLACK));
    assert_eq!((p.at(2, 2, 20, 3), p.at(2, 2, 3, 20)), (GREEN, BLACK));
    assert_eq!((p.at(3, 2, 20, 3), p.at(3, 2, 3, 3)), (GREEN, BLACK));
    assert_eq!((p.at(4, 2, 5, 5), p.at(4, 2, 0, 0)), (RED, BLACK));
    assert_eq!((p.at(5, 2, 5, 5), p.at(5, 2, 12, 12)), (RED, BLACK));
    // A nine-slice keeps one texel in each corner, one pixel across.
    assert_eq!(p.at(6, 2, 0, 0), RED);
    assert_eq!(p.at(6, 2, 23, 0), GREEN);
    assert_eq!(p.at(6, 2, 0, 23), BLUE);
    assert_eq!(p.at(6, 2, 23, 23), WHITE);
    // A sub-rectangle: the right column of the texture.
    assert_eq!((p.at(7, 2, 16, 3), p.at(7, 2, 16, 20)), (GREEN, WHITE));
}

#[test]
fn plates_draw_outlines_shadows_gradients_and_clips() {
    let p = draw(&scene(None));
    assert_eq!(p.at(0, 3, 5, 12), WHITE, "the outline sits inside the box");
    assert_eq!(p.at(0, 3, 12, 12), BLACK, "an outline has no fill");
    assert_eq!(
        p.at(1, 3, 12, 12),
        BLACK,
        "no fill and no border is nothing"
    );
    assert_eq!(p.at(2, 3, 12, 12), RED);
    assert_eq!(p.at(2, 3, 12, 22), WHITE, "a hard shadow below the plate");
    assert_ne!(p.at(3, 3, 12, 22), BLACK, "a soft shadow reaches below it");
    assert!(
        p.at(4, 3, 12, 6)[0] > p.at(4, 3, 12, 18)[0],
        "the gradient runs from white at the top to black"
    );
    assert_eq!(p.at(5, 3, 6, 6), WHITE);
    for (dx, dy) in [(18, 18), (6, 18), (18, 6)] {
        assert_eq!(p.at(5, 3, dx, dy), BLACK, "outside the clip: {dx},{dy}");
    }
}

#[test]
fn text_in_a_loaded_face_draws_its_glyphs() {
    let p = draw(&scene(Some(FontId(0))));
    // The square 'A' is half an em wide and 0.7 em tall at a size of 20,
    // standing on a baseline 16 below the top of the line.
    for column in [0, 2, 4] {
        assert_eq!(p.at(column, 4, 5, 9), WHITE, "column {column}");
    }
    assert_eq!(p.at(0, 4, 5, 1), BLACK, "above the glyph");
    assert_ne!(p.at(4, 4, 5, 1), BLACK, "the halo reaches past the glyph");
    assert_eq!(p.at(0, 4, 14, 9), BLACK, "the space between two glyphs");
    assert_eq!(p.at(0, 4, 22, 9), WHITE, "the second 'A' after the space");
}

#[test]
fn the_glyph_cache_is_emptied_when_it_grows_past_its_bound() {
    let mut list = DrawList::default();
    list.text.push('A');
    for i in 0..8300_i64 {
        list.commands.push(DrawCmd::Text {
            x: Fixed::from_int(4),
            y: Fixed::from_int(4),
            text: 0..1,
            font: FontId(0),
            size: Fixed::from_bits(8 * 65536 + i),
            color: Color::WHITE,
            bold: false,
            halo: Color::TRANSPARENT,
        });
    }
    let p = draw(&list);
    let (x, y) = (7u32, 7u32);
    let at = ((y * WIDTH + x) * 4) as usize;
    assert_eq!(&p.bytes[at..at + 4], &WHITE, "the glyph still draws");
}

#[test]
fn unreadable_glyphs_and_clear_ink_draw_nothing() {
    let mut list = DrawList::default();
    list.text.push_str("B A");
    let run = |font, color| DrawCmd::Text {
        x: Fixed::from_int(4),
        y: Fixed::from_int(4),
        text: 0..3,
        font: FontId(font),
        size: Fixed::from_int(20),
        color,
        bold: false,
        halo: Color::TRANSPARENT,
    };
    // A glyph whose outline cannot be read is a blank, and the run goes
    // on past it. Clear ink in the baked face draws nothing.
    list.commands.push(run(0, Color::WHITE));
    list.commands.push(run(9, Color::TRANSPARENT));
    let p = draw(&list);
    let at = |x: u32, y: u32| {
        let i = ((y * WIDTH + x) * 4) as usize;
        [p.bytes[i], p.bytes[i + 1], p.bytes[i + 2], p.bytes[i + 3]]
    };
    assert_eq!(
        at(4 + 12 + 6 + 5, 4 + 9),
        WHITE,
        "the 'A' after the blank and the space"
    );
    assert_eq!(at(4 + 5, 4 + 9), BLACK, "nothing where the blank stands");
}

#[test]
fn clips_cut_to_their_rounded_corners_and_full_sweeps_fill() {
    let mut list = scene(None);
    list.commands.clear();
    list.commands.push(DrawCmd::PushClip {
        rect: cell(6, 3),
        radius: renew_ui::kit::Corners::all(Fixed::from_int(12)),
    });
    list.commands.push(DrawCmd::Plate {
        rect: cell(6, 3),
        radius: renew_ui::kit::Corners::all(Fixed::ZERO),
        fill: renew_ui::kit::Fill::Solid(Color::WHITE),
        border: renew_ui::kit::Border::default(),
        shadow: renew_ui::kit::Shadow::default(),
    });
    list.commands.push(DrawCmd::PopClip);
    list.commands.push(DrawCmd::Image {
        rect: cell(7, 3),
        radius: renew_ui::kit::Corners::all(Fixed::ZERO),
        image: renew_ui::kit::Image::solid(Color::rgb(255, 0, 0)).filled(
            renew_ui::kit::ImageFill::Radial {
                amount: Fixed::ONE,
                start: renew_ui::kit::Angle::ZERO,
                clockwise: true,
            },
        ),
        scale: Fixed::ONE,
    });
    let p = draw(&list);
    assert_eq!(p.at(6, 3, 12, 12), WHITE);
    assert_eq!(p.at(6, 3, 1, 1), BLACK, "the circle's corner is cut");
    assert_eq!(p.at(7, 3, 2, 2), RED, "a whole sweep leaves nothing out");
    assert_eq!(p.at(7, 3, 21, 21), RED);
}
