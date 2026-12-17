//! The sprite fallback: an interface draw list as plain tinted quads.
//!
//! For targets that draw through the sprite renderer alone. It keeps
//! what quads can say and drops what they cannot:
//!
//! - plates are square-cornered; solid fills are exact, axis-aligned
//!   gradients are drawn as eight flat bands, other gradients as their
//!   middle colour; borders are four edge quads;
//! - shadows are drawn only when they have no blur (a hard offset
//!   copy);
//! - untextured images are flat quads, with horizontal and vertical
//!   fill amounts honoured; a radial fill becomes a vertical wipe of
//!   the same amount, an ellipse mask is ignored, and a ring becomes a
//!   square outline of the ring's thickness; textured images are not
//!   drawn (the atlas holds only the baked face);
//! - text is the baked face scaled to size, whatever the font id;
//! - clips are rectangle intersections (corner radii ignored), applied
//!   on the CPU with the source cut to match;
//! - transforms apply their translation and scale; one that rotates or
//!   shears (slanted text) is ignored whole, so its content is drawn
//!   upright where layout put it.
//!
//! The sprite renderer's atlas must be [`crate::atlas::pixels`], and its
//! canvas the physical size the list was made for.

// One long match over the draw commands, and helpers that take a
// command's fields one by one: the shape of a replay, not a fault.
#![allow(clippy::too_many_lines, clippy::too_many_arguments)]

use renew_render2d::{Sprite, SpriteRenderer, SubRegion};
use renew_ui::kit::{Color, DrawCmd, DrawList, Fill, Fixed, ImageFill, ImageId};

use crate::atlas;
use crate::glyphs;

/// Pixels per em the built-in face was baked at.
const BAKED_EM: f32 = 13.0;
/// Bands an axis-aligned gradient is drawn as.
const BANDS: u8 = 8;

#[allow(
    clippy::cast_precision_loss,
    reason = "screen coordinates are far inside an f32's exact range"
)]
fn fx(value: Fixed) -> f32 {
    value.to_bits() as f32 / 65536.0
}

/// Linear premultiplied RGBA from an authored colour.
fn tint(color: Color) -> [f32; 4] {
    let alpha = f32::from(color.a) / 255.0;
    [
        renew_rhi::srgb::decode(color.r) * alpha,
        renew_rhi::srgb::decode(color.g) * alpha,
        renew_rhi::srgb::decode(color.b) * alpha,
        alpha,
    ]
}

/// The most sprites [`emit_draw_list`] can push for `list`: size the
/// sprite renderer's capacity by this.
#[must_use]
pub fn sprite_budget(list: &DrawList) -> u32 {
    let mut total = 0u32;
    for command in &list.commands {
        total = total.saturating_add(match command {
            DrawCmd::Plate { .. } => u32::from(BANDS) + 5,
            DrawCmd::Image { .. } => 4,
            DrawCmd::Text {
                text, bold, halo, ..
            } => {
                let characters = text.end.saturating_sub(text.start);
                characters.saturating_mul(1 + u32::from(*bold) + if halo.a == 0 { 0 } else { 4 })
            }
            _ => 0,
        });
    }
    total
}

/// The emitter's running state: a scale-and-translate transform and a
/// clip rectangle, each with its stack.
struct Emitter<'a> {
    sink: &'a mut dyn FnMut([f32; 4], SubRegion, [f32; 4]),
    /// Scale x, scale y, translate x, translate y.
    transform: [f32; 4],
    transforms: Vec<[f32; 4]>,
    /// Left, top, right, bottom, in device pixels.
    clip: [f32; 4],
    clips: Vec<[f32; 4]>,
}

impl Emitter<'_> {
    fn quad(&mut self, rect: [f32; 4], source: SubRegion, tint: [f32; 4]) {
        if tint[3] <= 0.0 {
            return;
        }
        let [sx, sy, tx, ty] = self.transform;
        let device = [
            rect[0] * sx + tx,
            rect[1] * sy + ty,
            rect[2] * sx,
            rect[3] * sy,
        ];
        // Numbers too large to be a place on any screen multiply into
        // infinities and NaNs; such a quad is dropped, never emitted.
        if !device.iter().all(|value| value.is_finite()) {
            return;
        }
        if let Some((cut, source)) = renew_render2d::cut_to(device, source, self.clip)
            && cut.iter().all(|value| value.is_finite())
        {
            (self.sink)(cut, source, tint);
        }
    }

    fn solid(&mut self, rect: [f32; 4], color: Color) {
        self.quad(rect, atlas::white().into(), tint(color));
    }

    fn text(&mut self, x: f32, y: f32, text: &str, size: f32, color: Color) {
        #[allow(
            clippy::cast_precision_loss,
            reason = "glyph metrics are tens of texels"
        )]
        let wide = |value: u32| value as f32;
        let zoom = size / BAKED_EM;
        let ink = tint(color);
        let mut pen = x;
        for character in text.chars() {
            let (glyph, region) = atlas::glyph_of(character);
            self.quad(
                [
                    pen - wide(glyphs::BEARING) * zoom,
                    y,
                    wide(region.width) * zoom,
                    wide(region.height) * zoom,
                ],
                region.into(),
                ink,
            );
            pen += wide(glyph.advance) * zoom;
        }
    }
}

/// Push `list` as sprites, in paint order. The caller owns `begin` and
/// `item`, and sizes the renderer by [`sprite_budget`].
pub fn emit_draw_list(list: &DrawList, sprites: &mut SpriteRenderer) {
    replay(list, &mut |quad, source, tint| {
        sprites.push(
            &Sprite::new(source, quad[0], quad[1])
                .size(quad[2], quad[3])
                .tint(tint),
        );
    });
}

/// Turn `list` into quads — box, atlas region, premultiplied tint — in
/// paint order, handing each to `sink`. Total: whatever numbers the
/// list carries, every quad handed on is finite and the work is bounded
/// by the list's length.
fn replay(list: &DrawList, sink: &mut dyn FnMut([f32; 4], SubRegion, [f32; 4])) {
    let mut emitter = Emitter {
        sink,
        transform: [1.0, 1.0, 0.0, 0.0],
        transforms: Vec::new(),
        clip: [f32::MIN, f32::MIN, f32::MAX, f32::MAX],
        clips: Vec::new(),
    };
    for command in &list.commands {
        match command {
            DrawCmd::Plate {
                rect,
                fill,
                border,
                shadow,
                ..
            } => {
                let area = [fx(rect.x), fx(rect.y), fx(rect.width), fx(rect.height)];
                if shadow.color.a != 0 && shadow.blur <= Fixed::ZERO {
                    let spread = fx(shadow.spread);
                    emitter.solid(
                        [
                            area[0] + fx(shadow.dx) - spread,
                            area[1] + fx(shadow.dy) - spread,
                            area[2] + spread * 2.0,
                            area[3] + spread * 2.0,
                        ],
                        shadow.color,
                    );
                }
                match *fill {
                    Fill::None => {}
                    Fill::Solid(color) => emitter.solid(area, color),
                    Fill::Linear { from, to, angle } => {
                        let vertical = angle == renew_ui::kit::Angle::ZERO;
                        let horizontal = angle == renew_ui::kit::Angle::QUARTER;
                        if vertical || horizontal {
                            for band in 0..BANDS {
                                let t0 = f32::from(band) / f32::from(BANDS);
                                let t1 = f32::from(band + 1) / f32::from(BANDS);
                                let color = from.lerp(
                                    to,
                                    Fixed::from_ratio(
                                        i32::from(band) * 2 + 1,
                                        i32::from(BANDS) * 2,
                                    ),
                                );
                                let strip = if vertical {
                                    [
                                        area[0],
                                        area[1] + area[3] * t0,
                                        area[2],
                                        area[3] * (t1 - t0),
                                    ]
                                } else {
                                    [
                                        area[0] + area[2] * t0,
                                        area[1],
                                        area[2] * (t1 - t0),
                                        area[3],
                                    ]
                                };
                                emitter.solid(strip, color);
                            }
                        } else {
                            emitter.solid(area, from.lerp(to, Fixed::from_ratio(1, 2)));
                        }
                    }
                }
                let width = fx(border.width).min(area[2] * 0.5).min(area[3] * 0.5);
                if width > 0.0 && border.color.a != 0 {
                    let color = border.color;
                    emitter.solid([area[0], area[1], area[2], width], color);
                    emitter.solid([area[0], area[1] + area[3] - width, area[2], width], color);
                    emitter.solid(
                        [area[0], area[1] + width, width, area[3] - width * 2.0],
                        color,
                    );
                    emitter.solid(
                        [
                            area[0] + area[2] - width,
                            area[1] + width,
                            width,
                            area[3] - width * 2.0,
                        ],
                        color,
                    );
                }
            }
            DrawCmd::Image {
                rect, image, scale, ..
            } => {
                if image.id != ImageId::WHITE {
                    continue;
                }
                let mut area = [fx(rect.x), fx(rect.y), fx(rect.width), fx(rect.height)];
                if let renew_ui::kit::ImageMask::Ring(thickness) = image.mask {
                    let width = (fx(thickness) * fx(*scale))
                        .min(area[2] * 0.5)
                        .min(area[3] * 0.5);
                    let color = image.tint;
                    emitter.solid([area[0], area[1], area[2], width], color);
                    emitter.solid([area[0], area[1] + area[3] - width, area[2], width], color);
                    emitter.solid(
                        [area[0], area[1] + width, width, area[3] - width * 2.0],
                        color,
                    );
                    emitter.solid(
                        [
                            area[0] + area[2] - width,
                            area[1] + width,
                            width,
                            area[3] - width * 2.0,
                        ],
                        color,
                    );
                    continue;
                }
                match image.fill {
                    ImageFill::Horizontal { amount, from_right } => {
                        let shown = area[2] * fx(amount).clamp(0.0, 1.0);
                        if from_right {
                            area[0] += area[2] - shown;
                        }
                        area[2] = shown;
                    }
                    ImageFill::Vertical { amount, from_top } => {
                        let shown = area[3] * fx(amount).clamp(0.0, 1.0);
                        if !from_top {
                            area[1] += area[3] - shown;
                        }
                        area[3] = shown;
                    }
                    ImageFill::Radial { amount, .. } => {
                        let shown = area[3] * fx(amount).clamp(0.0, 1.0);
                        area[1] += area[3] - shown;
                        area[3] = shown;
                    }
                    ImageFill::Full => {}
                }
                emitter.solid(area, image.tint);
            }
            DrawCmd::Text {
                x,
                y,
                text,
                size,
                color,
                bold,
                halo,
                ..
            } => {
                let run = list.text_of(text);
                let (x, y, size) = (fx(*x), fx(*y), fx(*size));
                if halo.a != 0 {
                    for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0)] {
                        emitter.text(x + dx, y + dy, run, size, *halo);
                    }
                }
                emitter.text(x, y, run, size, *color);
                if *bold {
                    emitter.text(x + (size / 22.0).max(0.5), y, run, size, *color);
                }
            }
            DrawCmd::PushClip { rect, .. } => {
                let [sx, sy, tx, ty] = emitter.transform;
                let left = fx(rect.x) * sx + tx;
                let top = fx(rect.y) * sy + ty;
                let next = [
                    emitter.clip[0].max(left),
                    emitter.clip[1].max(top),
                    emitter.clip[2].min(left + fx(rect.width) * sx),
                    emitter.clip[3].min(top + fx(rect.height) * sy),
                ];
                emitter.clips.push(emitter.clip);
                emitter.clip = next;
            }
            DrawCmd::PopClip => {
                if let Some(previous) = emitter.clips.pop() {
                    emitter.clip = previous;
                }
            }
            DrawCmd::PushTransform { matrix } => {
                let m = matrix.map(fx);
                let [sx, sy, tx, ty] = emitter.transform;
                // Quads cannot lean or turn. A matrix that shears or
                // rotates carries a translation that only makes sense
                // together with those terms — it puts the pivot back —
                // so the whole matrix is ignored rather than half of it:
                // the content stays where layout put it, upright.
                let turns = m[1].abs() > 1e-6 || m[2].abs() > 1e-6;
                let next = if turns {
                    emitter.transform
                } else {
                    [sx * m[0], sy * m[3], sx * m[4] + tx, sy * m[5] + ty]
                };
                emitter.transforms.push(emitter.transform);
                emitter.transform = next;
            }
            DrawCmd::PopTransform => {
                if let Some(previous) = emitter.transforms.pop() {
                    emitter.transform = previous;
                }
            }
            DrawCmd::Custom { .. } => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use renew_ui::kit::{BakedMetrics, Interface};

    fn quads(list: &DrawList) -> Vec<[f32; 4]> {
        let mut out = Vec::new();
        replay(list, &mut |quad, _, _| out.push(quad));
        out
    }

    /// A slanted run stays in its sentence: the shear is dropped whole,
    /// not just its off-diagonal half.
    #[test]
    fn slanted_text_is_drawn_upright_where_layout_put_it() {
        let build = |text: &str| {
            let mut ui = Interface::new();
            ui.set_viewport(640, 480);
            let root = ui.root();
            let layout = ui.layout_mut(root).expect("the root has a layout");
            layout.padding = renew_ui::Edges::all(Fixed::from_int(200));
            ui.label(root, text);
            ui.update(Fixed::ZERO, &BakedMetrics);
            let mut list = DrawList::default();
            ui.draw(&BakedMetrics, &mut list);
            quads(&list)
        };
        let upright = build("storm in four");
        let slanted = build("[i]storm in four[/i]");
        assert!(upright.len() >= 10, "the label must really draw glyphs");
        assert_eq!(
            upright, slanted,
            "a slanted run must sit exactly where the upright one does"
        );
    }

    /// Whatever numbers a list carries, the replay answers finite quads
    /// in bounded work.
    #[test]
    fn hostile_draw_lists_replay_to_finite_quads() {
        use renew_ui::kit::{Border, Corners, DrawCmd, Image, ImageMask, Rect, Shadow};
        let extremes = [
            Fixed::MIN,
            Fixed::MAX,
            Fixed::ZERO,
            -Fixed::ONE,
            Fixed::from_int(7),
        ];
        let mut list = DrawList::default();
        list.text.push_str("text \u{1f600} é");
        for &a in &extremes {
            for &b in &extremes {
                let rect = Rect::new(a, b, b, a);
                list.commands.push(DrawCmd::PushTransform {
                    matrix: [a, Fixed::ZERO, Fixed::ZERO, b, a, b],
                });
                list.commands.push(DrawCmd::PushClip {
                    rect,
                    radius: Corners::all(a),
                });
                list.commands.push(DrawCmd::Plate {
                    rect,
                    radius: Corners::all(b),
                    fill: Fill::vertical(Color::WHITE, Color::BLACK),
                    border: Border {
                        width: a,
                        color: Color::WHITE,
                    },
                    shadow: Shadow {
                        dx: a,
                        dy: b,
                        blur: Fixed::ZERO,
                        spread: a,
                        color: Color::WHITE,
                    },
                });
                list.commands.push(DrawCmd::Image {
                    rect,
                    radius: Corners::all(a),
                    image: Image::solid(Color::WHITE)
                        .masked(ImageMask::Ring(a))
                        .filled(ImageFill::Radial {
                            amount: b,
                            start: renew_ui::kit::Angle::ZERO,
                            clockwise: true,
                        }),
                    scale: b,
                });
                for (text, size) in [(0..u32::MAX, a), (0..5, Fixed::from_int(13))] {
                    list.commands.push(DrawCmd::Text {
                        x: a,
                        y: b,
                        text,
                        font: renew_ui::kit::FontId(9),
                        size,
                        color: Color::WHITE,
                        bold: true,
                        halo: Color::WHITE,
                    });
                }
            }
        }
        // More pops than pushes at the end.
        for _ in 0..80 {
            list.commands.push(DrawCmd::PopClip);
            list.commands.push(DrawCmd::PopTransform);
        }
        assert!(sprite_budget(&list) > 0);
        for quad in quads(&list) {
            assert!(quad.iter().all(|value| value.is_finite()), "{quad:?}");
        }
    }

    fn plate(fill: Fill, border: renew_ui::kit::Border, shadow: renew_ui::kit::Shadow) -> DrawList {
        use renew_ui::kit::{Corners, DrawCmd, Rect};
        let mut list = DrawList::default();
        list.commands.push(DrawCmd::Plate {
            rect: Rect::new(
                Fixed::from_int(10),
                Fixed::from_int(20),
                Fixed::from_int(40),
                Fixed::from_int(30),
            ),
            radius: Corners::all(Fixed::ZERO),
            fill,
            border,
            shadow,
        });
        list
    }

    /// A gradient is banded along its own axis; one at any other angle
    /// is a single quad of the middle colour.
    #[test]
    #[allow(
        clippy::float_cmp,
        reason = "the quads are exact products of whole numbers"
    )]
    fn gradients_band_along_their_axis_or_flatten() {
        use renew_ui::kit::{Angle, Border, Shadow};
        let make = |angle| Fill::Linear {
            from: Color::WHITE,
            to: Color::BLACK,
            angle,
        };
        let vertical = quads(&plate(
            make(Angle::ZERO),
            Border::default(),
            Shadow::default(),
        ));
        let horizontal = quads(&plate(
            make(Angle::QUARTER),
            Border::default(),
            Shadow::default(),
        ));
        assert_eq!(vertical.len(), usize::from(BANDS));
        assert_eq!(horizontal.len(), usize::from(BANDS));
        // Vertical bands share the plate's width and stack down it.
        assert!(vertical.iter().all(|q| q[0] == 10.0 && q[2] == 40.0));
        assert!(vertical.windows(2).all(|w| w[0][1] < w[1][1]));
        // Horizontal bands share its height and run across it.
        assert!(horizontal.iter().all(|q| q[1] == 20.0 && q[3] == 30.0));
        assert!(horizontal.windows(2).all(|w| w[0][0] < w[1][0]));
        let slanted = quads(&plate(
            make(Angle::from_bits(12_345)),
            Border::default(),
            Shadow::default(),
        ));
        assert_eq!(slanted, vec![[10.0, 20.0, 40.0, 30.0]]);
    }

    /// A border is four strips inside the box; a hard shadow is one quad
    /// moved by its offset and grown by its spread; a clear colour
    /// draws nothing at all.
    #[test]
    fn borders_shadows_and_clear_colours() {
        use renew_ui::kit::{Border, Shadow};
        let border = Border {
            width: Fixed::from_int(2),
            color: Color::WHITE,
        };
        let strips = quads(&plate(Fill::None, border, Shadow::default()));
        assert_eq!(
            strips,
            vec![
                [10.0, 20.0, 40.0, 2.0],
                [10.0, 48.0, 40.0, 2.0],
                [10.0, 22.0, 2.0, 26.0],
                [48.0, 22.0, 2.0, 26.0],
            ]
        );
        let shadow = Shadow {
            dx: Fixed::from_int(3),
            dy: Fixed::from_int(4),
            blur: Fixed::ZERO,
            spread: Fixed::from_int(1),
            color: Color::BLACK,
        };
        assert_eq!(
            quads(&plate(Fill::None, Border::default(), shadow)),
            vec![[12.0, 23.0, 42.0, 32.0]]
        );
        let clear = Fill::Solid(Color::TRANSPARENT);
        assert_eq!(
            quads(&plate(clear, Border::default(), Shadow::default())),
            Vec::<[f32; 4]>::new()
        );
    }

    fn image(image: renew_ui::kit::Image) -> DrawList {
        use renew_ui::kit::{Corners, DrawCmd, Rect};
        let mut list = DrawList::default();
        list.commands.push(DrawCmd::Image {
            rect: Rect::new(
                Fixed::from_int(10),
                Fixed::from_int(20),
                Fixed::from_int(40),
                Fixed::from_int(30),
            ),
            radius: Corners::all(Fixed::ZERO),
            image,
            scale: Fixed::from_int(2),
        });
        list
    }

    /// A flat image keeps the part its fill shows; a ring is four
    /// strips whose thickness is scaled; a textured one is left to the
    /// textured renderers.
    #[test]
    fn flat_images_keep_what_their_fill_shows() {
        use renew_ui::kit::{Angle, Image, ImageId, ImageMask};
        let flat = Image::solid(Color::WHITE);
        let half = Fixed::from_ratio(1, 2);
        let of = |fill| quads(&image(flat.filled(fill)));
        assert_eq!(
            of(ImageFill::Horizontal {
                amount: half,
                from_right: true
            }),
            vec![[30.0, 20.0, 20.0, 30.0]]
        );
        assert_eq!(
            of(ImageFill::Horizontal {
                amount: half,
                from_right: false
            }),
            vec![[10.0, 20.0, 20.0, 30.0]]
        );
        assert_eq!(
            of(ImageFill::Vertical {
                amount: half,
                from_top: true
            }),
            vec![[10.0, 20.0, 40.0, 15.0]]
        );
        assert_eq!(
            of(ImageFill::Vertical {
                amount: half,
                from_top: false
            }),
            vec![[10.0, 35.0, 40.0, 15.0]]
        );
        assert_eq!(
            of(ImageFill::Radial {
                amount: half,
                start: Angle::ZERO,
                clockwise: true
            }),
            vec![[10.0, 35.0, 40.0, 15.0]],
            "a sweep is approximated by the bottom share of the box"
        );
        let ring = quads(&image(flat.masked(ImageMask::Ring(Fixed::from_int(3)))));
        assert_eq!(
            ring,
            vec![
                [10.0, 20.0, 40.0, 6.0],
                [10.0, 44.0, 40.0, 6.0],
                [10.0, 26.0, 6.0, 18.0],
                [44.0, 26.0, 6.0, 18.0],
            ]
        );
        assert_eq!(
            quads(&image(Image::new(ImageId(5), 2, 2))),
            Vec::<[f32; 4]>::new()
        );
        assert_eq!(of(ImageFill::Full), vec![[10.0, 20.0, 40.0, 30.0]]);
    }

    /// A halo adds four copies of the run behind it and bold one beside
    /// it; a clear ink draws nothing.
    #[test]
    fn halo_and_bold_multiply_the_glyph_quads() {
        use renew_ui::kit::{DrawCmd, FontId};
        let run = |bold, halo, color| {
            let mut list = DrawList::default();
            list.text.push_str("ab");
            list.commands.push(DrawCmd::Text {
                x: Fixed::from_int(5),
                y: Fixed::from_int(5),
                text: 0..2,
                font: FontId(0),
                size: Fixed::from_int(16),
                color,
                bold,
                halo,
            });
            quads(&list).len()
        };
        let plain = run(false, Color::TRANSPARENT, Color::WHITE);
        assert_eq!(plain, 2);
        assert_eq!(run(true, Color::TRANSPARENT, Color::WHITE), plain * 2);
        assert_eq!(run(false, Color::BLACK, Color::WHITE), plain * 5);
        assert_eq!(run(false, Color::TRANSPARENT, Color::TRANSPARENT), 0);
    }

    /// A push of a clip cuts what follows to it, and a pop gives the
    /// whole screen back.
    #[test]
    fn clips_cut_quads_until_popped() {
        use renew_ui::kit::{Corners, DrawCmd, Rect};
        let mut list = plate(
            Fill::Solid(Color::WHITE),
            renew_ui::kit::Border::default(),
            renew_ui::kit::Shadow::default(),
        );
        let wide = list.commands[0].clone();
        list.commands.insert(
            0,
            DrawCmd::PushClip {
                rect: Rect::new(
                    Fixed::from_int(20),
                    Fixed::from_int(0),
                    Fixed::from_int(10),
                    Fixed::from_int(100),
                ),
                radius: Corners::all(Fixed::ZERO),
            },
        );
        list.commands.push(DrawCmd::PopClip);
        list.commands.push(wide);
        let out = quads(&list);
        assert_eq!(out[0], [20.0, 20.0, 10.0, 30.0], "cut to the clip");
        assert_eq!(out[1], [10.0, 20.0, 40.0, 30.0], "whole after the pop");
        // A custom slot draws nothing here: the caller owns it.
        let mut custom = DrawList::default();
        custom.commands.push(DrawCmd::Custom {
            tag: 1,
            rect: Rect::default(),
            element: renew_ui::kit::ElementId::NONE,
        });
        assert_eq!(quads(&custom), Vec::<[f32; 4]>::new());
    }
}
