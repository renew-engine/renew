//! The canvas path held to the reference rasteriser: one small
//! interface, drawn by both, compared pixel by pixel within a tolerance
//! that allows for the two anti-aliasers disagreeing on edge pixels.
//!
//! Skips, with a note, where there is no Vulkan runtime.

#![allow(
    clippy::cast_precision_loss,
    clippy::similar_names,
    clippy::too_many_lines,
    reason = "a test's sizes are a few hundred pixels, and its one scenario reads top to bottom"
)]

mod support;

use renew_canvas::{Canvas, CanvasRenderer};
use renew_math::Vec2;
use renew_rhi::{
    ColorTarget, Device, DeviceDesc, DeviceError, Extent, Frame, FramePass, Target, Validation,
};
use renew_ui::Edges;
use renew_ui::kit::{
    AlignItems, Angle, BakedMetrics, Border, Color, Corners, DrawCmd, DrawList, Fill, Fixed,
    FontId, Image, ImageFill, ImageId, ImageMask, Interface, Layout, Prop, Rect, Shadow,
    TextMetrics, px,
};
use renew_ui_render::{CanvasPainter, Fonts, SoftwareSurface};

const WIDTH: u32 = 320;
const HEIGHT: u32 = 200;

fn scene() -> DrawList {
    let mut ui = Interface::new();
    ui.set_viewport(WIDTH, HEIGHT);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(10).padded(20)
        },
    );
    let panel = ui.panel(root);
    ui.set_props(
        panel,
        &[
            Prop::Padding(Edges::all(Fixed::from_int(12))),
            Prop::Gap(Fixed::from_int(8)),
        ],
    );
    ui.button(panel, "Play");
    ui.progress(panel, Fixed::from_ratio(1, 2));
    let bar = ui.image(
        panel,
        Image::solid(Color::rgb(230, 80, 60)).filled(ImageFill::Horizontal {
            amount: Fixed::from_ratio(3, 4),
            from_right: false,
        }),
    );
    ui.set_layout(bar, Layout::default().sized(160, 16));
    let swatch = ui.add_layout(root, Layout::default().sized(120, 40));
    ui.set_props(
        swatch,
        &[
            Prop::Background(Fill::vertical(
                Color::rgb(40, 90, 200),
                Color::rgb(20, 30, 80),
            )),
            Prop::Radius(Fixed::from_int(10)),
            Prop::Width(px(120)),
        ],
    );
    ui.update(Fixed::ZERO, &BakedMetrics);
    let mut list = DrawList::default();
    ui.draw(&BakedMetrics, &mut list);
    list
}

#[test]
fn the_canvas_and_the_reference_rasteriser_draw_the_same_picture() {
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-ui-render-canvas-test",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => device,
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            return;
        }
        Err(error) => panic!("device creation failed: {error}"),
    };
    let list = scene();
    assert!(
        list.commands.len() >= 8,
        "the scene must really draw: {}",
        list.commands.len()
    );
    let ground = Color::rgb(15, 18, 24);

    let mut surface = SoftwareSurface::new(WIDTH, HEIGHT);
    surface.clear(ground);
    surface.render(&list);
    let reference = surface.to_rgba8();

    let mut target = device
        .create_offscreen_target(Extent {
            width: WIDTH,
            height: HEIGHT,
        })
        .expect("offscreen target");
    let mut renderer =
        CanvasRenderer::new(&device, target.surface_format()).expect("canvas renderer");
    let painter = CanvasPainter::new(&device, &mut renderer).expect("painter");
    let mut canvas = Canvas::new();
    // At twice the canvas scale: the painter must still land the list's
    // physical pixels on the target's physical pixels.
    canvas.begin_frame(Vec2::new(WIDTH as f32 / 2.0, HEIGHT as f32 / 2.0), 2.0);
    canvas.fill_rect(
        renew_math::Rect::from_xywh(0.0, 0.0, WIDTH as f32 / 2.0, HEIGHT as f32 / 2.0),
        renew_math::Color::from_srgba8([ground.r, ground.g, ground.b, 255]),
    );
    painter.paint(&list, &mut canvas, &Fonts::new(), &mut |_, _, _| {});
    renderer.prepare(&device, &mut canvas).expect("prepare");
    let mut draws = renew_rhi::DrawList::new();
    renderer.draws(&canvas, &mut draws);
    let writes = renderer.writes(&canvas);
    target
        .render_frame(&Frame {
            writes: &writes,
            passes: &[FramePass::new(&[ColorTarget::clear(
                Target::Surface,
                renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0),
            )])
            .draws(&draws)],
        })
        .expect("render");
    let mut pixels = vec![0u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    assert!(
        renderer.draw_calls() <= 4,
        "the frame batches: {} draws",
        renderer.draw_calls()
    );

    // Most pixels agree closely; edges and glyphs may differ, since the
    // two paths anti-alias and sample text differently.
    let mut far = 0usize;
    for (a, b) in reference
        .as_chunks::<4>()
        .0
        .iter()
        .zip(pixels.as_chunks::<4>().0)
    {
        let distance = a
            .iter()
            .zip(b)
            .take(3)
            .map(|(x, y)| i32::from(*x).abs_diff(i32::from(*y)))
            .max()
            .unwrap_or(0);
        if distance > 24 {
            far += 1;
        }
    }
    let total = (WIDTH * HEIGHT) as usize;
    assert!(
        far * 100 < total * 3,
        "{far} of {total} pixels differ by more than a tenth"
    );
    // And both drew the scene rather than agreeing on an empty frame.
    let painted = reference
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|pixel| pixel[..3] != [ground.r, ground.g, ground.b])
        .count();
    assert!(painted * 10 > total, "only {painted} pixels painted");
    let report = device.validation_report();
    assert_eq!(report.errors, 0, "validation errors: {report:?}");
}

/// A draw list made of the most extreme numbers there are: reversed and
/// enormous rectangles, radii and scales, text ranges past the end,
/// sizes of every sign, more pops than pushes.
fn hostile_list(fonts: &[FontId]) -> DrawList {
    let extremes = [
        Fixed::MIN,
        Fixed::MAX,
        Fixed::ZERO,
        -Fixed::ONE,
        Fixed::from_int(9),
    ];
    let mut list = DrawList::default();
    list.text.push_str("Ag \u{1f600}\u{301} text");
    let end = u32::try_from(list.text.len()).unwrap_or(0);
    for &a in &extremes {
        for &b in &extremes {
            let rect = Rect::new(a, b, b, a);
            list.commands.push(DrawCmd::PushTransform {
                matrix: [a, b, b, a, a, b],
            });
            list.commands.push(DrawCmd::PushClip {
                rect,
                radius: Corners::all(a),
            });
            list.commands.push(DrawCmd::Plate {
                rect,
                radius: Corners::all(b),
                fill: Fill::Linear {
                    from: Color::WHITE,
                    to: Color::BLACK,
                    angle: Angle::from_bits(12_345),
                },
                border: Border {
                    width: a,
                    color: Color::WHITE,
                },
                shadow: Shadow {
                    dx: a,
                    dy: b,
                    blur: a,
                    spread: b,
                    color: Color::WHITE,
                },
            });
            for id in [ImageId::WHITE, ImageId(5), ImageId(77)] {
                list.commands.push(DrawCmd::Image {
                    rect,
                    radius: Corners::all(a),
                    image: Image {
                        source: [a, b, b, a],
                        slice: Some(Edges::all(a)),
                        ..Image::new(id, 2, 2).masked(ImageMask::Ring(a)).filled(
                            ImageFill::Radial {
                                amount: b,
                                start: Angle::ZERO,
                                clockwise: false,
                            },
                        )
                    },
                    scale: b,
                });
            }
            list.commands.push(DrawCmd::Custom {
                tag: 7,
                rect,
                element: renew_ui::kit::ElementId::NONE,
            });
            for &font in fonts {
                // A range whose end is before its start, as a list built by
                // hand might carry.
                let reversed = core::ops::Range { start: 3, end: 2 };
                for (text, size) in [
                    (0..u32::MAX, a),
                    (0..end, b),
                    (reversed, Fixed::from_int(14)),
                ] {
                    list.commands.push(DrawCmd::Text {
                        x: a,
                        y: b,
                        text,
                        font,
                        size,
                        color: Color::WHITE,
                        bold: true,
                        halo: Color::BLACK,
                    });
                }
            }
        }
    }
    for _ in 0..80 {
        list.commands.push(DrawCmd::PopClip);
        list.commands.push(DrawCmd::PopTransform);
    }
    list
}

/// A face from the machine's fonts, when it has one.
#[allow(
    clippy::disallowed_methods,
    reason = "a test reads the machine's font; the crate itself reads no file"
)]
fn system_face() -> Option<Vec<u8>> {
    let dir =
        std::env::var("RENEW_TEST_FONT_DIR").unwrap_or_else(|_| "C:/Windows/Fonts".to_owned());
    ["segoeui.ttf", "arial.ttf", "DejaVuSans.ttf"]
        .iter()
        .find_map(|name| std::fs::read(std::path::Path::new(&dir).join(name)).ok())
}

/// The reference rasteriser and the font set answer a hostile list in
/// bounded memory with a real face loaded too: sizes of every sign
/// measure to a number and draw nothing or a glyph, never a panic.
#[test]
fn hostile_text_sizes_are_answered_with_a_real_face() {
    let mut fonts = Fonts::new();
    match system_face() {
        Some(bytes) => {
            fonts.load(bytes).expect("a system font parses");
        }
        None => eprintln!("NOTE: no system font found; only the baked face is exercised"),
    }
    for size in [
        Fixed::MIN,
        -Fixed::ONE,
        Fixed::ZERO,
        Fixed::EPSILON,
        Fixed::from_int(100_000),
        Fixed::MAX,
    ] {
        for ch in ['A', ' ', '\u{0}', '\u{1f600}', char::MAX] {
            let _ = fonts.advance(FontId(0), size, ch);
            let _ = fonts.kerning(FontId(0), size, ch, 'V');
        }
        let _ = fonts.ascent(FontId(0), size);
        let _ = fonts.descent(FontId(0), size);
        let _ = fonts.line_height(FontId(0), size);
    }
    let mut surface = SoftwareSurface::new(96, 64);
    surface.set_fonts(fonts);
    surface.render(&hostile_list(&[FontId(0), FontId(9)]));
    assert_eq!(surface.to_rgba8().len(), 96 * 64 * 4);
}

/// The canvas painter replays a hostile list and leaves the canvas
/// state as it found it; the frame still prepares and renders.
#[test]
fn the_canvas_painter_survives_a_hostile_list() {
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-ui-render-hostile-test",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => device,
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            return;
        }
        Err(error) => panic!("device creation failed: {error}"),
    };
    let mut fonts = Fonts::new();
    if let Some(bytes) = system_face() {
        fonts.load(bytes).expect("a system font parses");
    }
    let mut target = device
        .create_offscreen_target(Extent {
            width: WIDTH,
            height: HEIGHT,
        })
        .expect("offscreen target");
    let mut renderer =
        CanvasRenderer::new(&device, target.surface_format()).expect("canvas renderer");
    let mut painter = CanvasPainter::new(&device, &mut renderer).expect("painter");
    // Images whose stated sizes are zero and enormous: sub-rectangles
    // and nine-slices divide by them.
    let texels = renderer
        .create_image(&device, &renew_canvas::ImageSource::new(2, 2, &[255; 16]))
        .expect("a 2 by 2 image");
    painter.set_image(ImageId(5), texels, (0, 0));
    painter.set_image(ImageId(77), texels, (u32::MAX, u32::MAX));
    painter.remove_image(ImageId(999));
    let list = hostile_list(&[FontId(0), FontId(9)]);
    let mut canvas = Canvas::new();
    for scale in [1.0, 0.0, -3.0, f32::NAN, f32::INFINITY] {
        canvas.begin_frame(Vec2::new(WIDTH as f32, HEIGHT as f32), scale);
        let mut customs = 0u32;
        painter.paint(&list, &mut canvas, &fonts, &mut |_, _, _| customs += 1);
        assert!(customs <= 25, "one custom slot per command at most");
        renderer.prepare(&device, &mut canvas).expect("prepare");
    }
    canvas.begin_frame(Vec2::new(WIDTH as f32, HEIGHT as f32), 1.0);
    painter.paint(&list, &mut canvas, &fonts, &mut |_, _, _| {});
    renderer.prepare(&device, &mut canvas).expect("prepare");
    let mut draws = renew_rhi::DrawList::new();
    renderer.draws(&canvas, &mut draws);
    let writes = renderer.writes(&canvas);
    target
        .render_frame(&Frame {
            writes: &writes,
            passes: &[FramePass::new(&[ColorTarget::clear(
                Target::Surface,
                renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0),
            )])
            .draws(&draws)],
        })
        .expect("render");
    let report = device.validation_report();
    assert_eq!(report.errors, 0, "validation errors: {report:?}");
}

/// Every mask, fill, plate and text variant, drawn through the canvas
/// and through the reference rasteriser: they agree on nearly every
/// pixel, and a texture and a real face are both in play.
#[test]
fn the_canvas_draws_every_variant_the_reference_does() {
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-ui-render-variants-test",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => device,
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            return;
        }
        Err(error) => panic!("device creation failed: {error}"),
    };
    let (width, height) = (support::WIDTH, support::HEIGHT);
    let list = support::scene(Some(FontId(0)));
    let mut fonts = Fonts::new();
    fonts.load(support::test_font()).expect("test font");

    let mut surface = SoftwareSurface::new(width, height);
    let mut soft_fonts = Fonts::new();
    soft_fonts.load(support::test_font()).expect("test font");
    surface.set_fonts(soft_fonts);
    surface.set_image(support::TEXTURE, 2, 2, support::TEXELS.to_vec());
    surface.clear(Color::BLACK);
    surface.render(&list);
    let reference = surface.to_rgba8();

    let mut target = device
        .create_offscreen_target(Extent { width, height })
        .expect("offscreen target");
    let mut renderer =
        CanvasRenderer::new(&device, target.surface_format()).expect("canvas renderer");
    let mut painter = CanvasPainter::new(&device, &mut renderer).expect("painter");
    let texels = renderer
        .create_image(
            &device,
            &renew_canvas::ImageSource::new(2, 2, &support::TEXELS),
        )
        .expect("texture");
    painter.set_image(support::TEXTURE, texels, (2, 2));
    let mut canvas = Canvas::new();
    canvas.begin_frame(Vec2::new(width as f32, height as f32), 1.0);
    canvas.fill_rect(
        renew_math::Rect::from_xywh(0.0, 0.0, width as f32, height as f32),
        renew_math::Color::from_srgba8([0, 0, 0, 255]),
    );
    painter.paint(&list, &mut canvas, &fonts, &mut |_, _, _| {});
    renderer.prepare(&device, &mut canvas).expect("prepare");
    let mut draws = renew_rhi::DrawList::new();
    renderer.draws(&canvas, &mut draws);
    let writes = renderer.writes(&canvas);
    target
        .render_frame(&Frame {
            writes: &writes,
            passes: &[FramePass::new(&[ColorTarget::clear(
                Target::Surface,
                renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0),
            )])
            .draws(&draws)],
        })
        .expect("render");
    let mut pixels = vec![0u8; target.byte_len()];
    target.read_back_into(&mut pixels);

    let mut far = Vec::new();
    for (i, (a, b)) in reference
        .as_chunks::<4>()
        .0
        .iter()
        .zip(pixels.as_chunks::<4>().0)
        .enumerate()
    {
        let distance = a
            .iter()
            .zip(b)
            .take(3)
            .map(|(x, y)| i32::from(*x).abs_diff(i32::from(*y)))
            .max()
            .unwrap_or(0);
        if distance > 40 {
            far.push(((i % width as usize) / 28, (i / width as usize) / 28));
        }
    }
    let total = (width * height) as usize;
    assert!(
        far.len() * 100 < total * 4,
        "{} of {total} pixels differ; cells {far:?}",
        far.len()
    );
    let report = device.validation_report();
    assert_eq!(report.errors, 0, "validation errors: {report:?}");
}
