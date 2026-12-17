//! Renders one page that exercises every kind of drawing, offscreen, at
//! two display scales, and checks a handful of pixels.
//!
//! Set `RENEW_CANVAS_SHOWCASE` to a directory to have the pages written
//! there as PNG files for looking at, and `RENEW_CANVAS_FONT` to a
//! TrueType file to include the text rows. Without a Vulkan runtime the
//! test skips, loudly.

#![allow(
    clippy::disallowed_methods,
    reason = "a test writing the picture it rendered, and reading the font it was pointed at, is not the canvas touching files"
)]
#![allow(
    clippy::unreadable_literal,
    reason = "colours are written the way a designer writes them: 0xRRGGBB"
)]
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::many_single_char_names
)]

use core::f32::consts::{FRAC_PI_2, PI, TAU};

use renew_canvas::{
    BlendMode, Canvas, CanvasRenderer, CornerRadii, Dash, FillMethod, FillRule, GradientStop,
    ImageId, ImageOptions, ImageSource, Insets, LineCap, LineJoin, LinearGradient, MeshVertex,
    NineSlice, Path, RadialGradient, Shadow, Stroke, StrokeAlign, SweepGradient, TextEffects,
    Wobble,
};
use renew_font::{Align, FaceId, FontLibrary, LayoutOptions, TextLayout, TextStyle};
use renew_math::{Color, Rect, Vec2};
use renew_rhi::{
    ColorTarget, Device, DeviceDesc, DeviceError, DrawList, Extent, Filter, Frame, FramePass,
    Target, Validation, Wrap,
};

const WIDTH: f32 = 1200.0;
const HEIGHT: f32 = 800.0;

/// A device, `None` (with a note) where there is no Vulkan runtime, or the
/// error that stopped bring-up.
fn device() -> Result<Option<Device>, DeviceError> {
    match Device::new(&DeviceDesc {
        app_name: "renew-canvas-showcase",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => Ok(Some(device)),
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn hex(rgb: u32) -> Color {
    Color::from_hex(rgb)
}

fn v(x: f32, y: f32) -> Vec2 {
    Vec2::new(x, y)
}

fn r(x: f32, y: f32, w: f32, h: f32) -> Rect {
    Rect::from_xywh(x, y, w, h)
}

/// A 48x48 frame: a 12-pixel gold border with rounded outer corners
/// around a translucent blue centre.
fn frame_pixels() -> Vec<u8> {
    let size = 48i32;
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let edge = x.min(y).min(size - 1 - x).min(size - 1 - y);
            let cx = (x.min(size - 1 - x) - 10).min(0) as f32;
            let cy = (y.min(size - 1 - y) - 10).min(0) as f32;
            let outside = (cx * cx + cy * cy).sqrt() > 10.5;
            let pixel = if outside {
                [0, 0, 0, 0]
            } else if edge < 3 {
                [80, 52, 20, 255]
            } else if edge < 9 {
                [230, 180, 70, 255]
            } else if edge < 12 {
                [120, 80, 30, 255]
            } else if (x / 6 + y / 6) % 2 == 0 {
                [30, 50, 90, 200]
            } else {
                [40, 66, 120, 200]
            };
            out.extend_from_slice(&pixel);
        }
    }
    out
}

/// A 32x32 picture with a different colour in each quadrant and a white
/// diagonal, so that region, flip and rotation mistakes are visible.
fn quadrant_pixels() -> Vec<u8> {
    let mut out = Vec::with_capacity(32 * 32 * 4);
    for y in 0..32 {
        for x in 0..32 {
            let pixel = if x == y {
                [255, 255, 255, 255]
            } else {
                match (x < 16, y < 16) {
                    (true, true) => [220, 60, 60, 255],
                    (false, true) => [60, 200, 90, 255],
                    (true, false) => [70, 110, 230, 255],
                    (false, false) => [235, 200, 60, 255],
                }
            };
            out.extend_from_slice(&pixel);
        }
    }
    out
}

struct Assets {
    frame: ImageId,
    quadrants: ImageId,
    fonts: FontLibrary,
    face: Option<FaceId>,
}

fn label(canvas: &mut Canvas, assets: &Assets, text: &str, at: Vec2) {
    if let Some(face) = assets.face {
        canvas.text(&assets.fonts, face, 11.0, text, at, hex(0x93a1b8));
    }
}

fn page(canvas: &mut Canvas, assets: &Assets) {
    let white = Color::WHITE;
    canvas.fill_rect(
        r(0.0, 0.0, WIDTH, HEIGHT),
        LinearGradient::new(v(0.0, 0.0), v(0.0, HEIGHT), hex(0x1b2130), hex(0x0d1018)),
    );

    // ---- panels: rounded corners, shadows, borders, gradients ----------
    let panel = r(24.0, 24.0, 300.0, 180.0);
    canvas.drop_shadow(
        panel,
        14.0,
        &Shadow::new(v(0.0, 10.0), 28.0, Color::rgba(0.0, 0.0, 0.0, 0.6)),
    );
    canvas.fill_rounded_rect(
        panel,
        14.0,
        LinearGradient::vertical(panel, hex(0x34405a), hex(0x202840)),
    );
    canvas.stroke_rounded_rect(
        panel,
        14.0,
        Stroke::new(1.0).align(StrokeAlign::Inside),
        Color::rgba(1.0, 1.0, 1.0, 0.18),
    );
    canvas.inner_shadow(
        r(40.0, 120.0, 268.0, 68.0),
        8.0,
        &Shadow::new(v(0.0, 3.0), 10.0, Color::rgba(0.0, 0.0, 0.0, 0.7)),
    );
    canvas.fill_rounded_rect(
        r(40.0, 60.0, 120.0, 44.0),
        CornerRadii::new(22.0, 4.0, 22.0, 4.0),
        hex(0x3a86ff),
    );
    canvas.bordered_rect(
        r(176.0, 60.0, 132.0, 44.0),
        6.0,
        hex(0x1b2130),
        2.0,
        hex(0xffbe0b),
    );
    label(
        canvas,
        assets,
        "panel, shadow, per-corner radii, border, inner shadow",
        v(28.0, 208.0),
    );

    // Shadows of growing blur, one hard, one with spread, one knocked out.
    for (i, blur) in [0.0f32, 6.0, 16.0, 40.0].into_iter().enumerate() {
        let x = 350.0 + i as f32 * 86.0;
        let rect = r(x, 36.0, 60.0, 60.0);
        canvas.drop_shadow(
            rect,
            10.0,
            &Shadow::new(v(6.0, 6.0), blur, Color::rgba(0.0, 0.0, 0.0, 0.8)),
        );
        canvas.fill_rounded_rect(rect, 10.0, hex(0xe8ecf4));
    }
    let glow = r(350.0, 128.0, 60.0, 60.0);
    canvas.drop_shadow(
        glow,
        30.0,
        &Shadow::new(v(0.0, 0.0), 18.0, hex(0x3a86ff)).spread(4.0),
    );
    canvas.fill_circle(v(380.0, 158.0), 30.0, hex(0x10141c));
    let ghost = r(436.0, 128.0, 146.0, 60.0);
    canvas.drop_shadow(
        ghost,
        CornerRadii::new(30.0, 6.0, 30.0, 6.0),
        &Shadow::new(v(0.0, 8.0), 14.0, Color::rgba(0.0, 0.0, 0.0, 0.9)).knockout(true),
    );
    canvas.fill_rounded_rect(
        ghost,
        CornerRadii::new(30.0, 6.0, 30.0, 6.0),
        Color::rgba(1.0, 1.0, 1.0, 0.12),
    );
    canvas.inner_shadow(
        r(608.0, 128.0, 60.0, 60.0),
        30.0,
        &Shadow::new(v(4.0, 4.0), 12.0, Color::rgba(0.0, 0.0, 0.0, 0.9)),
    );
    canvas.stroke_circle(v(638.0, 158.0), 30.0, 1.0, hex(0x56627a));
    label(
        canvas,
        assets,
        "drop shadows: blur 0 / 6 / 16 / 40, glow with spread, knockout, inset",
        v(350.0, 208.0),
    );

    // ---- shapes, filled and stroked -------------------------------------
    let y = 240.0;
    canvas.fill_rect(r(24.0, y, 56.0, 56.0), hex(0xef476f));
    canvas.stroke_rect(r(92.0, y, 56.0, 56.0), 4.0, hex(0xef476f));
    canvas.fill_rounded_rect(
        r(160.0, y, 56.0, 56.0),
        CornerRadii::new(0.0, 28.0, 0.0, 28.0),
        hex(0xffd166),
    );
    canvas.stroke_rounded_rect(
        r(228.0, y, 56.0, 56.0),
        14.0,
        Stroke::new(6.0).align(StrokeAlign::Inside),
        hex(0xffd166),
    );
    canvas.fill_circle(v(324.0, y + 28.0), 28.0, hex(0x06d6a0));
    canvas.stroke_circle(v(392.0, y + 28.0), 26.0, 3.0, hex(0x06d6a0));
    canvas.fill_ellipse(v(470.0, y + 28.0), v(38.0, 20.0), hex(0x118ab2));
    canvas.stroke_ellipse(v(560.0, y + 28.0), v(38.0, 20.0), 5.0, hex(0x118ab2));
    canvas.fill_capsule(v(620.0, y + 44.0), v(680.0, y + 12.0), 10.0, hex(0xb388ff));
    canvas.stroke_capsule(
        v(700.0, y + 44.0),
        v(760.0, y + 12.0),
        10.0,
        2.0,
        hex(0xb388ff),
    );
    // Hairlines and a sub-pixel line.
    canvas.line(
        v(24.0, y + 68.0),
        v(780.0, y + 68.0),
        1.0,
        Color::rgba(1.0, 1.0, 1.0, 0.5),
    );
    canvas.line(v(24.0, y + 73.0), v(780.0, y + 76.0), 0.5, white);
    label(
        canvas,
        assets,
        "rect, rounded, circle, ellipse, capsule: fill and stroke; 1 px and 0.5 px lines",
        v(24.0, y + 82.0),
    );

    // ---- lines, caps, joins, dashes --------------------------------------
    let y = 350.0;
    for (i, cap) in [LineCap::Butt, LineCap::Round, LineCap::Square]
        .into_iter()
        .enumerate()
    {
        let yy = y + i as f32 * 22.0;
        canvas.line(
            v(40.0, yy),
            v(150.0, yy + 8.0),
            Stroke::new(12.0).cap(cap),
            hex(0x8ecae6),
        );
        canvas.line(v(40.0, yy), v(150.0, yy + 8.0), 1.0, hex(0x10141c));
    }
    for (i, join) in [LineJoin::Miter, LineJoin::Round, LineJoin::Bevel]
        .into_iter()
        .enumerate()
    {
        let x = 180.0 + i as f32 * 100.0;
        let points = [
            v(x, y + 50.0),
            v(x + 30.0, y - 4.0),
            v(x + 60.0, y + 50.0),
            v(x + 84.0, y + 10.0),
        ];
        canvas.polyline(
            &points,
            false,
            Stroke::new(10.0).join(join).cap(LineCap::Round),
            Color::rgba(1.0, 0.72, 0.2, 0.7),
        );
    }
    canvas.line(
        v(490.0, y),
        v(780.0, y),
        Stroke::new(4.0).dashed(14.0, 8.0),
        hex(0xe8ecf4),
    );
    canvas.line(
        v(490.0, y + 18.0),
        v(780.0, y + 18.0),
        Stroke::new(6.0)
            .cap(LineCap::Round)
            .dash(Dash::new(&[0.0, 12.0], 0.0)),
        hex(0xff7b54),
    );
    canvas.stroke_rounded_rect(
        r(490.0, y + 34.0, 130.0, 30.0),
        10.0,
        Stroke::new(2.0).dashed(8.0, 5.0),
        hex(0x06d6a0),
    );
    canvas.stroke_circle(
        v(672.0, y + 49.0),
        17.0,
        Stroke::new(3.0).dashed(6.0, 4.0),
        hex(0xffd166),
    );
    canvas.stroke_arc(
        v(740.0, y + 52.0),
        28.0,
        PI,
        PI,
        Stroke::new(4.0).dashed(3.0, 5.0).cap(LineCap::Round),
        hex(0xb388ff),
    );
    label(
        canvas,
        assets,
        "caps: butt, round, square. joins: miter, round, bevel (translucent). dashes",
        v(24.0, y + 74.0),
    );

    // ---- arcs, pies, progress, gauge -------------------------------------
    let y = 500.0;
    canvas.stroke_arc(
        v(64.0, y),
        34.0,
        -FRAC_PI_2,
        TAU * 0.7,
        Stroke::new(8.0).cap(LineCap::Round),
        hex(0x3a86ff),
    );
    canvas.stroke_circle(v(64.0, y), 34.0, 1.0, Color::rgba(1.0, 1.0, 1.0, 0.15));
    canvas.fill_pie(v(160.0, y), 38.0, -FRAC_PI_2, TAU * 0.35, hex(0xef476f));
    canvas.fill_pie(
        v(160.0, y),
        38.0,
        -FRAC_PI_2 + TAU * 0.35,
        TAU * 0.65,
        Color::rgba(1.0, 1.0, 1.0, 0.1),
    );
    canvas.fill_ring(
        v(256.0, y),
        24.0,
        38.0,
        -FRAC_PI_2,
        -TAU * 0.6,
        hex(0x06d6a0),
    );
    canvas.stroke_arc(v(352.0, y), 30.0, 0.0, TAU, 6.0, hex(0xffd166));
    // A gauge: sweep-gradient arc, ticks, needle.
    let c = v(470.0, y + 14.0);
    let start = PI * 0.75;
    let sweep = PI * 1.5;
    canvas.stroke_arc(
        c,
        46.0,
        start,
        sweep,
        Stroke::new(10.0).cap(LineCap::Butt),
        Color::rgba(1.0, 1.0, 1.0, 0.08),
    );
    canvas.stroke_arc(
        c,
        46.0,
        start,
        sweep * 0.72,
        Stroke::new(10.0).cap(LineCap::Round),
        SweepGradient::new(
            c,
            start - 0.2,
            &[
                GradientStop::new(0.0, hex(0x06d6a0)),
                GradientStop::new(0.45, hex(0xffd166)),
                GradientStop::new(0.75, hex(0xef476f)),
                GradientStop::new(1.0, hex(0xef476f)),
            ],
        ),
    );
    for i in 0..=12 {
        let a = start + sweep * i as f32 / 12.0;
        let (s, co) = a.sin_cos();
        let long = i % 3 == 0;
        canvas.line(
            v(c.x + co * 56.0, c.y + s * 56.0),
            v(
                c.x + co * if long { 66.0 } else { 61.0 },
                c.y + s * if long { 66.0 } else { 61.0 },
            ),
            if long { 2.0 } else { 1.0 },
            hex(0xe8ecf4),
        );
    }
    let a = start + sweep * 0.72;
    canvas.line(
        c,
        v(c.x + a.cos() * 38.0, c.y + a.sin() * 38.0),
        Stroke::new(3.0).cap(LineCap::Round),
        white,
    );
    canvas.fill_circle(c, 5.0, white);
    label(
        canvas,
        assets,
        "arc, pie, ring progress, full ring, gauge with sweep gradient",
        v(24.0, y + 52.0),
    );

    // ---- gradients --------------------------------------------------------
    let bar = r(560.0, 460.0, 230.0, 26.0);
    let rainbow: Vec<GradientStop> = (0..8)
        .map(|i| GradientStop::new(i as f32 / 7.0, Color::from_hsv(i as f32 * 45.0, 0.8, 1.0)))
        .collect();
    canvas.fill_rounded_rect(
        bar,
        13.0,
        LinearGradient::with_stops(v(bar.min.x, 0.0), v(bar.max.x, 0.0), &rainbow),
    );
    canvas.fill_circle(
        v(592.0, 528.0),
        32.0,
        RadialGradient::new(v(582.0, 518.0), 44.0, white, hex(0x3a0ca3)),
    );
    canvas.fill_circle(
        v(672.0, 528.0),
        32.0,
        SweepGradient::new(v(672.0, 528.0), 0.0, &rainbow),
    );
    canvas.fill_rect(
        r(716.0, 496.0, 74.0, 64.0),
        LinearGradient::new(
            v(716.0, 496.0),
            v(736.0, 516.0),
            hex(0x06d6a0),
            hex(0x118ab2),
        )
        .spread(renew_canvas::GradientSpread::Reflect),
    );
    label(
        canvas,
        assets,
        "8-stop linear, radial, sweep, reflected",
        v(560.0, 566.0),
    );

    // ---- paths, polygons, meshes -------------------------------------------
    let mut star = Path::new();
    for i in 0..10 {
        let a = -FRAC_PI_2 + i as f32 * TAU / 10.0;
        let radius = if i % 2 == 0 { 40.0 } else { 17.0 };
        let p = v(70.0 + a.cos() * radius, 650.0 + a.sin() * radius);
        if i == 0 {
            star.move_to(p);
        } else {
            star.line_to(p);
        }
    }
    star.close();
    canvas.fill_path(
        &star,
        FillRule::NonZero,
        LinearGradient::new(
            v(30.0, 610.0),
            v(110.0, 690.0),
            hex(0xffd166),
            hex(0xef476f),
        ),
    );
    canvas.stroke_path(&star, Stroke::new(2.0).join(LineJoin::Round), white);

    let mut donut = Path::new();
    donut.rounded_rect(r(130.0, 610.0, 90.0, 80.0), CornerRadii::all(18.0));
    donut.circle(v(160.0, 650.0), 16.0);
    donut.rect(r(186.0, 634.0, 22.0, 32.0));
    canvas.fill_path(&donut, FillRule::EvenOdd, hex(0x8ecae6));

    let mut blob = Path::new();
    blob.move_to(v(250.0, 650.0))
        .cubic_to(v(250.0, 590.0), v(330.0, 600.0), v(320.0, 640.0))
        .quad_to(v(350.0, 700.0), v(290.0, 690.0))
        .cubic_to(v(270.0, 720.0), v(240.0, 690.0), v(250.0, 650.0))
        .close();
    canvas.fill_path(&blob, FillRule::NonZero, Color::rgba(0.7, 0.53, 1.0, 0.6));
    canvas.stroke_path(&blob, Stroke::new(3.0).dashed(10.0, 4.0), hex(0xb388ff));

    canvas.fill_triangle(
        v(370.0, 690.0),
        v(410.0, 612.0),
        v(450.0, 690.0),
        hex(0x06d6a0),
    );
    canvas.stroke_triangle(
        v(370.0, 690.0),
        v(410.0, 612.0),
        v(450.0, 690.0),
        3.0,
        hex(0x10141c),
    );
    let hexagon: Vec<Vec2> = (0..6)
        .map(|i| {
            let a = i as f32 * TAU / 6.0;
            v(506.0 + a.cos() * 40.0, 650.0 + a.sin() * 40.0)
        })
        .collect();
    canvas.fill_convex_polygon(&hexagon, hex(0x118ab2));
    canvas.stroke_polygon(
        &hexagon,
        Stroke::new(4.0).join(LineJoin::Round),
        hex(0x8ecae6),
    );
    let mesh = [
        MeshVertex::new(v(570.0, 690.0), Color::RED),
        MeshVertex::new(v(620.0, 612.0), Color::GREEN),
        MeshVertex::new(v(670.0, 690.0), Color::BLUE),
        MeshVertex::new(v(700.0, 612.0), Color::rgba(1.0, 1.0, 1.0, 0.0)),
    ];
    canvas.mesh(&mesh, &[0, 1, 2, 1, 3, 2], None);
    label(
        canvas,
        assets,
        "paths: star, even-odd holes, Bezier blob; triangle, polygon, vertex-coloured mesh",
        v(24.0, 704.0),
    );

    // ---- images --------------------------------------------------------------
    let x = 830.0;
    canvas.image(
        assets.quadrants,
        r(x, 24.0, 64.0, 64.0),
        &ImageOptions::default(),
    );
    canvas.image(
        assets.quadrants,
        r(x + 76.0, 24.0, 64.0, 64.0),
        &ImageOptions::tinted(hex(0xffd166))
            .rotation(0.4)
            .radii(14.0),
    );
    canvas.image(
        assets.quadrants,
        r(x + 152.0, 24.0, 64.0, 64.0),
        &ImageOptions::region(Rect::from_min_max(v(0.5, 0.0), v(1.0, 0.5))).flip_x(true),
    );
    canvas.image_filled(
        assets.quadrants,
        r(x + 228.0, 24.0, 64.0, 64.0),
        FillMethod::Radial {
            start: -FRAC_PI_2,
            clockwise: true,
        },
        0.7,
        &ImageOptions::default().radii(32.0),
    );
    canvas.image_filled(
        assets.quadrants,
        r(x, 100.0, 140.0, 20.0),
        FillMethod::Horizontal { from_right: false },
        0.6,
        &ImageOptions::default(),
    );
    canvas.tiled_image(
        assets.quadrants,
        r(x + 152.0, 100.0, 140.0, 44.0),
        v(22.0, 22.0),
        v(6.0, 0.0),
        &ImageOptions::default().radii(8.0),
    );
    canvas.image(
        assets.quadrants,
        r(x, 126.0, 64.0, 20.0),
        &ImageOptions::tinted(hex(0x06d6a0)).alpha_mask(true),
    );
    label(
        canvas,
        assets,
        "image, tint+rotation+radius, region+flip, radial fill, bar fill, tiled, mask",
        v(x, 150.0),
    );
    let slice = NineSlice::new(v(48.0, 48.0), Insets::all(12.0));
    canvas.nine_slice(
        assets.frame,
        r(x, 172.0, 180.0, 96.0),
        &slice,
        &ImageOptions::default(),
    );
    canvas.nine_slice(
        assets.frame,
        r(x + 196.0, 172.0, 96.0, 40.0),
        &slice,
        &ImageOptions::default(),
    );
    canvas.nine_slice(
        assets.frame,
        r(x + 196.0, 220.0, 96.0, 48.0),
        &slice.tile(true).border_scale(0.5),
        &ImageOptions::default(),
    );
    label(
        canvas,
        assets,
        "nine-slice: stretched, small, tiled at half border scale",
        v(x, 274.0),
    );

    // ---- clipping ----------------------------------------------------------------
    let y = 300.0;
    let clip = r(x, y, 130.0, 80.0);
    canvas.stroke_rect(
        clip,
        Stroke::new(1.0).align(StrokeAlign::Outside),
        Color::rgba(1.0, 1.0, 1.0, 0.3),
    );
    canvas.save();
    canvas.clip_rect(clip);
    for i in 0..6 {
        canvas.fill_circle(
            v(x + i as f32 * 30.0, y + 20.0 + i as f32 * 12.0),
            28.0,
            Color::from_hsv(i as f32 * 60.0, 0.7, 1.0).with_alpha(0.8),
        );
    }
    canvas.restore();
    let round = r(x + 150.0, y, 142.0, 80.0);
    canvas.save();
    canvas.clip_rounded_rect(round, CornerRadii::new(40.0, 8.0, 40.0, 8.0));
    canvas.fill_rect(
        round,
        LinearGradient::horizontal(round, hex(0x3a0ca3), hex(0xf72585)),
    );
    canvas.image(
        assets.quadrants,
        r(x + 190.0, y - 20.0, 120.0, 120.0),
        &ImageOptions::default().rotation(0.3),
    );
    canvas.save();
    canvas.clip_rounded_rect(r(x + 160.0, y + 30.0, 80.0, 80.0), 40.0);
    canvas.fill_rect(round, Color::rgba(1.0, 1.0, 1.0, 0.85));
    canvas.restore();
    canvas.restore();
    canvas.save();
    canvas.rotate_about(-0.25, v(x + 70.0, y + 140.0));
    let tilted = r(x + 10.0, y + 110.0, 120.0, 56.0);
    canvas.clip_rect(tilted);
    canvas.fill_rect(r(x - 40.0, y + 60.0, 260.0, 200.0), hex(0x1f6f50));
    for i in 0..12 {
        canvas.line(
            v(x - 20.0 + i as f32 * 16.0, y + 90.0),
            v(x + 20.0 + i as f32 * 16.0, y + 190.0),
            5.0,
            hex(0x95d5b2),
        );
    }
    canvas.restore();
    label(
        canvas,
        assets,
        "clip: rectangle, nested rounded masks, rotated",
        v(x, y + 186.0),
    );

    // ---- transforms, opacity, blending, wobble --------------------------------------
    canvas.save();
    canvas.translate(v(x + 220.0, y + 140.0));
    for i in 0..5 {
        canvas.save();
        canvas.rotate(i as f32 * 0.31);
        canvas.push_opacity(1.0 - i as f32 * 0.17);
        canvas.stroke_rounded_rect(r(-50.0, -22.0, 100.0, 44.0), 8.0, 2.0, hex(0xffbe0b));
        canvas.restore();
    }
    canvas.restore();

    let y = 520.0;
    canvas.save();
    canvas.set_blend(BlendMode::Additive);
    canvas.fill_circle(v(x + 36.0, y + 30.0), 30.0, Color::rgb(0.9, 0.1, 0.1));
    canvas.fill_circle(v(x + 66.0, y + 30.0), 30.0, Color::rgb(0.1, 0.9, 0.1));
    canvas.fill_circle(v(x + 51.0, y + 56.0), 30.0, Color::rgb(0.1, 0.1, 0.9));
    canvas.restore();
    canvas.fill_rect(r(x + 120.0, y, 90.0, 86.0), hex(0xf1e9d2));
    canvas.fill_circle(v(x + 150.0, y + 30.0), 26.0, hex(0xffd166));
    canvas.save();
    canvas.set_blend(BlendMode::Multiply);
    canvas.fill_circle(v(x + 180.0, y + 46.0), 30.0, hex(0x3a86ff));
    canvas.fill_rect(
        r(x + 100.0, y + 60.0, 130.0, 14.0),
        Color::rgba(0.0, 0.0, 0.0, 0.5),
    );
    canvas.restore();
    canvas.save();
    canvas.set_blend(BlendMode::Screen);
    canvas.fill_circle(v(x + 196.0, y + 16.0), 16.0, hex(0xef476f));
    canvas.restore();
    label(canvas, assets, "additive, multiply, screen", v(x, y + 92.0));
    canvas.arrow(
        v(x + 20.0, y - 26.0),
        v(x + 110.0, y - 44.0),
        Stroke::new(3.0).cap(LineCap::Round),
        14.0,
        hex(0xffd166),
    );
    canvas.stroke_bezier(
        v(x + 130.0, y - 30.0),
        v(x + 180.0, y - 30.0),
        v(x + 180.0, y - 60.0),
        v(x + 230.0, y - 60.0),
        Stroke::new(2.5).cap(LineCap::Round),
        hex(0x8ecae6),
    );
    canvas.fill_circle(v(x + 130.0, y - 30.0), 4.0, hex(0x8ecae6));
    canvas.fill_circle(v(x + 230.0, y - 60.0), 4.0, hex(0x8ecae6));

    canvas.save();
    canvas.set_wobble(Some(Wobble::new(2.2, 26.0, 3.0)));
    let plate = r(x + 236.0, y, 110.0, 86.0);
    canvas.fill_rounded_rect(
        r(plate.min.x + 4.0, plate.min.y + 5.0, 110.0, 86.0),
        18.0,
        hex(0x241a22),
    );
    canvas.fill_rounded_rect(plate, 18.0, hex(0xf4e3c1));
    canvas.stroke_rounded_rect(
        plate,
        18.0,
        Stroke::new(3.0).align(StrokeAlign::Inside),
        hex(0x30202a),
    );
    canvas.stroke_circle(
        v(plate.min.x + 55.0, plate.min.y + 43.0),
        22.0,
        3.0,
        hex(0xc8553d),
    );
    canvas.restore();
    label(canvas, assets, "inked wobble", v(x + 236.0, y + 92.0));

    // ---- text ------------------------------------------------------------------------
    if let Some(face) = assets.face {
        let fonts = &assets.fonts;
        let mut yy = 624.0;
        for size in [12.0f32, 16.0, 24.0, 48.0] {
            canvas.text(
                fonts,
                face,
                size,
                &format!("Hamburgefon {size} px"),
                v(x - 40.0, yy),
                hex(0xe8ecf4),
            );
            yy += size * 1.3;
        }
        let style = TextStyle::new(face, 30.0);
        canvas.text_with(
            fonts,
            &style,
            "Outline",
            v(24.0, 734.0),
            &TextEffects::default().outline(2.0, hex(0xc1121f)),
        );
        let mut gold = TextStyle::new(face, 30.0);
        gold.color = hex(0xffd166).to_array();
        canvas.text_with(
            fonts,
            &gold,
            "Shadow",
            v(160.0, 734.0),
            &TextEffects::default().shadow(v(3.0, 3.0), 4.0, Color::rgba(0.0, 0.0, 0.0, 0.9)),
        );
        canvas.text_with(
            fonts,
            &style,
            "Glow",
            v(300.0, 734.0),
            &TextEffects::default().glow(4.0, hex(0x3a86ff)),
        );
        let title = TextStyle::new(face, 30.0);
        canvas.text_with(
            fonts,
            &title,
            "Gradient",
            v(520.0, 734.0),
            &TextEffects::default().fill(LinearGradient::new(
                v(0.0, 738.0),
                v(0.0, 772.0),
                hex(0xffd166),
                hex(0xef476f),
            )),
        );
        canvas.text_with(
            fonts,
            &title,
            "Both",
            v(650.0, 734.0),
            &TextEffects::default()
                .fill(LinearGradient::new(
                    v(650.0, 0.0),
                    v(710.0, 0.0),
                    hex(0x06d6a0),
                    hex(0x3a86ff),
                ))
                .outline(1.5, hex(0x10141c))
                .shadow(v(2.0, 3.0), 3.0, Color::BLACK),
        );
        canvas.save();
        canvas.rotate_about(-0.2, v(470.0, 760.0));
        canvas.text(
            fonts,
            face,
            20.0,
            "rotated text",
            v(410.0, 748.0),
            hex(0x95d5b2),
        );
        canvas.restore();

        let mut layout = TextLayout::new();
        let options = LayoutOptions {
            max_width: 260.0,
            align: Align::Center,
            ..LayoutOptions::default()
        };
        let mut body = TextStyle::new(face, 13.0);
        body.color = hex(0xc5cee0).to_array();
        body.underline = true;
        layout.layout(
            fonts,
            "Wrapped and centred through a layout: the quick brown fox jumps over the lazy dog.",
            &body,
            &options,
        );
        canvas.text_layout(fonts, &layout, v(44.0, 128.0));
        canvas.text(fonts, face, 15.0, "Inventory", v(48.0, 36.0), white);
        let centred = LayoutOptions {
            align: Align::Center,
            vertical_align: renew_font::VerticalAlign::Middle,
            ..LayoutOptions::default()
        };
        canvas.text_box(
            fonts,
            &TextStyle::new(face, 14.0),
            "Button",
            r(40.0, 60.0, 120.0, 44.0),
            &centred,
            &TextEffects::default(),
        );
    }
}

/// A second page for the paths a tidy page never takes: more gradients
/// and clip masks than one uniform page holds, squashed, rotated and
/// mirrored transforms, fractional positions, faded and clipped text.
fn stress_page(canvas: &mut Canvas, assets: &Assets) {
    canvas.fill_rect(r(0.0, 0.0, WIDTH, HEIGHT), hex(0x12161f));

    // 160 distinct gradients: three uniform pages.
    for i in 0..160 {
        let x = 20.0 + (i % 40) as f32 * 14.0;
        let y = 20.0 + (i / 40) as f32 * 22.0;
        let a = Color::from_hsv(i as f32 * 2.25, 0.8, 1.0);
        let b = Color::from_hsv(i as f32 * 2.25 + 90.0, 0.8, 0.4);
        canvas.fill_rounded_rect(
            r(x, y, 12.0, 18.0),
            3.0,
            LinearGradient::new(v(x, y), v(x, y + 18.0), a, b),
        );
    }
    label(
        canvas,
        assets,
        "160 distinct gradients (three uniform pages)",
        v(20.0, 112.0),
    );

    // 130 distinct rounded clips: two pages of masks.
    for i in 0..130 {
        let x = 600.0 + (i % 26) as f32 * 22.0;
        let y = 20.0 + (i / 26) as f32 * 22.0;
        canvas.save();
        canvas.clip_rounded_rect(r(x, y, 18.0, 18.0), 2.0 + (i % 8) as f32);
        canvas.fill_rect(
            r(x - 4.0, y - 4.0, 26.0, 26.0),
            Color::from_hsv(i as f32 * 2.7, 0.6, 0.9),
        );
        canvas.fill_circle(v(x + 14.0, y + 14.0), 8.0, hex(0x12161f));
        canvas.restore();
    }
    label(
        canvas,
        assets,
        "130 distinct rounded clip masks (two pages)",
        v(600.0, 134.0),
    );

    // The same group under four transforms.
    let group = |canvas: &mut Canvas| {
        let panel = r(-70.0, -40.0, 140.0, 80.0);
        canvas.drop_shadow(
            panel,
            12.0,
            &Shadow::new(v(0.0, 6.0), 14.0, Color::rgba(0.0, 0.0, 0.0, 0.8)),
        );
        canvas.fill_rounded_rect(
            panel,
            12.0,
            LinearGradient::vertical(panel, hex(0x3a86ff), hex(0x3a0ca3)),
        );
        canvas.stroke_rounded_rect(panel, 12.0, 3.0, hex(0xffd166));
        canvas.fill_circle(v(-40.0, 0.0), 18.0, hex(0xef476f));
        canvas.stroke_circle(v(-40.0, 0.0), 24.0, 2.0, Color::WHITE);
        canvas.polyline(
            &[
                v(-10.0, 20.0),
                v(10.0, -20.0),
                v(30.0, 20.0),
                v(50.0, -20.0),
            ],
            false,
            Stroke::new(4.0).round().dashed(8.0, 5.0),
            hex(0x06d6a0),
        );
        canvas.image(
            assets.quadrants,
            r(30.0, -34.0, 24.0, 24.0),
            &ImageOptions::default().radii(6.0),
        );
        canvas.nine_slice(
            assets.frame,
            r(-66.0, 22.0, 60.0, 30.0),
            &NineSlice::new(v(48.0, 48.0), Insets::all(12.0)).border_scale(0.5),
            &ImageOptions::default(),
        );
        if let Some(face) = assets.face {
            canvas.text(
                &assets.fonts,
                face,
                14.0,
                "Group",
                v(-20.0, -36.0),
                Color::WHITE,
            );
        }
    };
    for (i, name) in ["plain", "squashed + rotated", "mirrored", "tiny"]
        .into_iter()
        .enumerate()
    {
        let c = v(110.0 + i as f32 * 220.0, 240.0);
        canvas.save();
        canvas.translate(c);
        match i {
            1 => {
                canvas.rotate(0.35);
                canvas.scale_by(v(1.4, 0.55));
            }
            2 => canvas.scale_by(v(-1.0, 1.0)),
            3 => canvas.scale_by(v(0.33, 0.33)),
            _ => {}
        }
        group(canvas);
        canvas.restore();
        label(canvas, assets, name, v(c.x - 70.0, 320.0));
    }

    // A large zoom: analytic shapes stay sharp, text switches to the field.
    canvas.save();
    canvas.translate(v(1040.0, 250.0));
    canvas.scale_by(v(4.0, 4.0));
    canvas.fill_rounded_rect(r(-34.0, -20.0, 68.0, 40.0), 8.0, hex(0x1f6f50));
    canvas.stroke_rounded_rect(r(-34.0, -20.0, 68.0, 40.0), 8.0, 0.5, hex(0x95d5b2));
    if let Some(face) = assets.face {
        canvas.text(
            &assets.fonts,
            face,
            14.0,
            "Zoom x4",
            v(-26.0, -10.0),
            Color::WHITE,
        );
    }
    canvas.restore();

    if let Some(face) = assets.face {
        let fonts = &assets.fonts;
        // Sub-pixel pen positions: the same word a quarter pixel apart.
        for i in 0..8 {
            canvas.text(
                fonts,
                face,
                13.0,
                "minimum illumination",
                v(20.0 + i as f32 * 0.25, 350.0 + i as f32 * 17.0),
                hex(0xe8ecf4),
            );
        }
        label(
            canvas,
            assets,
            "pen x offset by 0.25 px per row",
            v(20.0, 490.0),
        );
        // Faded, clipped, on a light ground.
        canvas.fill_rounded_rect(r(200.0, 350.0, 240.0, 130.0), 10.0, hex(0xf1e9d2));
        canvas.save();
        canvas.clip_rounded_rect(r(206.0, 356.0, 228.0, 118.0), 8.0);
        for i in 0..9 {
            canvas.save();
            canvas.push_opacity(1.0 - i as f32 * 0.1);
            canvas.text(
                fonts,
                face,
                18.0,
                "Dark text on light, fading out",
                v(196.0, 344.0 + i as f32 * 20.0),
                hex(0x1b2130),
            );
            canvas.restore();
        }
        canvas.restore();
        label(
            canvas,
            assets,
            "clipped by a rounded mask, opacity 1.0 to 0.2",
            v(200.0, 490.0),
        );
        // Sizes across the coverage / field switch, and decorated text.
        let mut y = 350.0;
        for size in [8.0f32, 10.0, 14.0, 20.0, 32.0, 64.0] {
            canvas.text(
                fonts,
                face,
                size,
                "Rasterised 8-64",
                v(470.0, y),
                Color::WHITE,
            );
            y += size * 1.25;
        }
        let big = TextStyle::new(face, 120.0);
        canvas.text_with(
            fonts,
            &big,
            "Field",
            v(760.0, 330.0),
            &TextEffects::default(),
        );
        let mut style = TextStyle::new(face, 44.0);
        style.color = hex(0xffd166).to_array();
        canvas.text_with(
            fonts,
            &style,
            "Outlined",
            v(760.0, 470.0),
            &TextEffects::default().outline(2.5, hex(0xc1121f)),
        );
        canvas.text_with(
            fonts,
            &style,
            "Glow+Shadow",
            v(760.0, 530.0),
            &TextEffects::default()
                .glow(5.0, hex(0x3a86ff))
                .shadow(v(4.0, 5.0), 3.0, Color::BLACK),
        );
    }

    // Hairlines at fractional offsets and thin strokes.
    for i in 0..10 {
        let w = 0.25 + i as f32 * 0.25;
        canvas.line(
            v(20.0, 530.0 + i as f32 * 9.0),
            v(180.0, 534.0 + i as f32 * 9.0),
            w,
            Color::WHITE,
        );
        canvas.stroke_circle(v(210.0 + i as f32 * 24.0, 570.0), 9.0, w, Color::WHITE);
    }
    label(canvas, assets, "stroke widths 0.25 to 2.5", v(20.0, 624.0));

    // Shadows with per-corner radii and large blur; inner shadows.
    let odd = CornerRadii::new(40.0, 0.0, 40.0, 0.0);
    let plate = r(40.0, 660.0, 180.0, 100.0);
    canvas.drop_shadow(plate, odd, &Shadow::new(v(10.0, 10.0), 30.0, hex(0x3a86ff)));
    canvas.fill_rounded_rect(plate, odd, hex(0xe8ecf4));
    canvas.inner_shadow(
        plate,
        odd,
        &Shadow::new(v(0.0, 0.0), 24.0, Color::rgba(0.0, 0.0, 0.0, 0.6)).spread(4.0),
    );
    let well = r(270.0, 660.0, 180.0, 100.0);
    canvas.fill_rounded_rect(well, 50.0, hex(0x2a3142));
    canvas.inner_shadow(
        well,
        50.0,
        &Shadow::new(v(0.0, 8.0), 16.0, Color::rgba(0.0, 0.0, 0.0, 0.9)),
    );
    // A self-overlapping polyline with round joins, translucent.
    let spiral: Vec<Vec2> = (0..60)
        .map(|i| {
            let a = i as f32 * 0.45;
            let rad = 6.0 + i as f32 * 0.8;
            v(560.0 + a.cos() * rad, 706.0 + a.sin() * rad)
        })
        .collect();
    canvas.polyline(
        &spiral,
        false,
        Stroke::new(5.0).round(),
        Color::rgba(1.0, 0.75, 0.2, 0.6),
    );
    // Paths: nested rings under both fill rules, a star drawn as one
    // crossing contour (outside the supported set: shown for the record).
    let mut rings = Path::new();
    rings.circle(v(700.0, 706.0), 46.0);
    rings.circle(v(700.0, 706.0), 32.0);
    rings.circle(v(700.0, 706.0), 18.0);
    canvas.fill_path(&rings, FillRule::EvenOdd, hex(0x06d6a0));
    let mut same = Path::new();
    same.circle(v(810.0, 706.0), 46.0);
    same.circle(v(810.0, 706.0), 24.0);
    canvas.fill_path(&same, FillRule::NonZero, hex(0x118ab2));
    let mut glyph = Path::new();
    glyph
        .move_to(v(880.0, 752.0))
        .line_to(v(880.0, 660.0))
        .line_to(v(940.0, 660.0))
        .quad_to(v(990.0, 664.0), v(986.0, 700.0))
        .quad_to(v(984.0, 734.0), v(940.0, 730.0))
        .line_to(v(906.0, 730.0))
        .line_to(v(906.0, 752.0))
        .close();
    glyph
        .move_to(v(906.0, 684.0))
        .line_to(v(906.0, 708.0))
        .line_to(v(938.0, 708.0))
        .quad_to(v(960.0, 708.0), v(960.0, 696.0))
        .quad_to(v(960.0, 684.0), v(938.0, 684.0))
        .close();
    canvas.fill_path(&glyph, FillRule::NonZero, hex(0xffd166));
    canvas.stroke_path(&glyph, 1.0, hex(0x10141c));
    label(
        canvas,
        assets,
        "corner radii in shadows, inner shadows, spiral, even-odd rings, non-zero, letter with counter",
        v(40.0, 776.0),
    );

    // The same chrome at awkward positions, unsnapped and snapped.
    for (row, snap) in [false, true].into_iter().enumerate() {
        let y = 650.3 + row as f32 * 62.0;
        canvas.save();
        canvas.set_pixel_snap(snap);
        canvas.bordered_rect(
            r(1010.3, y, 60.4, 40.3),
            0.0,
            hex(0x2a3142),
            1.0,
            hex(0xe8ecf4),
        );
        canvas.stroke_rounded_rect(r(1080.6, y, 40.2, 40.3), 6.0, 1.0, hex(0xffd166));
        for i in 0..6 {
            canvas.line(
                v(1130.0, y + i as f32 * 7.3),
                v(1180.0, y + i as f32 * 7.3),
                1.0,
                Color::WHITE,
            );
            canvas.fill_rect(
                r(1010.0 + i as f32 * 10.3, y + 46.0, 5.3, 5.3),
                hex(0x06d6a0),
            );
        }
        canvas.restore();
    }
    label(canvas, assets, "pixel snap off / on", v(1010.0, 776.0));
}

/// A third page: the variants the first two do not reach.
fn variants_page(canvas: &mut Canvas, assets: &Assets) {
    canvas.fill_rect(r(0.0, 0.0, WIDTH, HEIGHT), hex(0x161a24));
    let white = Color::WHITE;

    // Stroke alignment and joins on rectangles; the grey line is the outline.
    for (i, (align, join)) in [
        (StrokeAlign::Inside, LineJoin::Miter),
        (StrokeAlign::Center, LineJoin::Miter),
        (StrokeAlign::Outside, LineJoin::Miter),
        (StrokeAlign::Center, LineJoin::Round),
        (StrokeAlign::Center, LineJoin::Bevel),
    ]
    .into_iter()
    .enumerate()
    {
        let rect = r(30.0 + i as f32 * 90.0, 30.0, 60.0, 50.0);
        canvas.stroke_rect(
            rect,
            Stroke::new(10.0).align(align).join(join),
            Color::rgba(0.2, 0.6, 1.0, 0.7),
        );
        canvas.stroke_rect(rect, 1.0, hex(0xe8ecf4));
    }
    label(
        canvas,
        assets,
        "stroke inside / centre / outside; round and bevel joins",
        v(30.0, 96.0),
    );

    // Fill amounts and flips.
    let x = 520.0;
    canvas.image_filled(
        assets.quadrants,
        r(x, 24.0, 64.0, 64.0),
        FillMethod::Vertical { from_bottom: true },
        0.35,
        &ImageOptions::default(),
    );
    canvas.image_filled(
        assets.quadrants,
        r(x + 76.0, 24.0, 64.0, 64.0),
        FillMethod::Horizontal { from_right: true },
        0.35,
        &ImageOptions::default(),
    );
    canvas.image_filled(
        assets.quadrants,
        r(x + 152.0, 24.0, 64.0, 64.0),
        FillMethod::Radial {
            start: 0.0,
            clockwise: false,
        },
        0.25,
        &ImageOptions::default(),
    );
    canvas.image(
        assets.quadrants,
        r(x + 228.0, 24.0, 64.0, 64.0),
        &ImageOptions::default().flip_y(true),
    );
    canvas.image(
        assets.quadrants,
        r(x + 304.0, 24.0, 64.0, 64.0),
        &ImageOptions::default().flip_x(true).flip_y(true),
    );
    label(
        canvas,
        assets,
        "fill from bottom 35%, from right 35%, radial ccw 25% from +X, flip y, flip both",
        v(x, 96.0),
    );

    // Arcs: signs and caps. Dots mark the start angle.
    for (i, (start, sweep, cap)) in [
        (0.0f32, 1.5f32, LineCap::Butt),
        (0.0, -1.5, LineCap::Butt),
        (PI, 4.0, LineCap::Round),
        (FRAC_PI_2, -5.0, LineCap::Square),
    ]
    .into_iter()
    .enumerate()
    {
        let c = v(70.0 + i as f32 * 110.0, 170.0);
        canvas.stroke_circle(c, 36.0, 1.0, Color::rgba(1.0, 1.0, 1.0, 0.15));
        canvas.stroke_arc(
            c,
            36.0,
            start,
            sweep,
            Stroke::new(10.0).cap(cap),
            hex(0xffd166),
        );
        canvas.fill_circle(
            v(c.x + start.cos() * 36.0, c.y + start.sin() * 36.0),
            3.0,
            hex(0xef476f),
        );
    }
    canvas.fill_pie(v(510.0, 170.0), 40.0, 0.0, -2.0, hex(0x06d6a0));
    canvas.fill_ring(v(620.0, 170.0), 20.0, 40.0, PI, 5.5, hex(0x8ecae6));
    canvas.fill_ring(v(730.0, 170.0), 0.0, 40.0, 0.3, 0.6, hex(0xb388ff));
    label(
        canvas,
        assets,
        "arc +1.5 (clockwise), -1.5, round 4.0, square -5.0; pie -2.0; ring 5.5; thin wedge",
        v(30.0, 224.0),
    );

    // Dash offsets and patterns.
    for i in 0..5 {
        let y = 250.0 + i as f32 * 12.0;
        canvas.line(
            v(30.0, y),
            v(400.0, y),
            Stroke::new(4.0).dash(Dash::new(&[20.0, 6.0, 4.0, 6.0], i as f32 * 9.0)),
            white,
        );
    }
    label(
        canvas,
        assets,
        "dash-dot pattern, offset growing by 9",
        v(30.0, 314.0),
    );

    // Premultiplied colours, zero-alpha colours, opacity on images and frames.
    canvas.fill_rect(r(450.0, 250.0, 300.0, 56.0), hex(0xf1e9d2));
    canvas.save();
    canvas.set_blend(BlendMode::Premultiplied);
    canvas.fill_circle(v(480.0, 278.0), 22.0, Color::rgba(0.5, 0.0, 0.0, 0.5));
    canvas.fill_circle(v(530.0, 278.0), 22.0, Color::rgba(0.4, 0.4, 0.0, 0.0));
    canvas.restore();
    canvas.fill_circle(v(580.0, 278.0), 22.0, Color::rgba(1.0, 0.0, 0.0, 0.5));
    canvas.fill_circle(v(630.0, 278.0), 22.0, Color::TRANSPARENT);
    canvas.save();
    canvas.set_opacity(0.4);
    canvas.rotate_about(0.15, v(700.0, 278.0));
    canvas.nine_slice(
        assets.frame,
        r(660.0, 256.0, 84.0, 44.0),
        &NineSlice::new(v(48.0, 48.0), Insets::all(12.0)).fill_center(false),
        &ImageOptions::tinted(hex(0x3a86ff)),
    );
    canvas.restore();
    label(
        canvas,
        assets,
        "premultiplied half red, premultiplied light (alpha 0), straight half red, transparent, faded tinted frame",
        v(450.0, 314.0),
    );

    // A textured mesh: the picture mapped onto a skewed fan.
    let quad = [
        MeshVertex {
            position: v(820.0, 30.0),
            uv: v(0.0, 0.0),
            color: white,
        },
        MeshVertex {
            position: v(960.0, 50.0),
            uv: v(1.0, 0.0),
            color: white,
        },
        MeshVertex {
            position: v(1000.0, 150.0),
            uv: v(1.0, 1.0),
            color: hex(0x8888ff),
        },
        MeshVertex {
            position: v(800.0, 120.0),
            uv: v(0.0, 1.0),
            color: white,
        },
    ];
    canvas.mesh(&quad, &[0, 1, 2, 0, 2, 3], Some(assets.quadrants));
    label(
        canvas,
        assets,
        "textured, vertex-tinted mesh",
        v(820.0, 160.0),
    );

    // Wobble on every analytic kind, two seeds.
    for (row, seed) in [1.0f32, 2.0].into_iter().enumerate() {
        let y = 350.0 + row as f32 * 80.0;
        canvas.save();
        canvas.set_wobble(Some(Wobble::new(2.0, 22.0, seed)));
        canvas.fill_rect(r(30.0, y, 70.0, 56.0), hex(0xffd166));
        canvas.stroke_rounded_rect(r(120.0, y, 70.0, 56.0), 16.0, 3.0, white);
        canvas.fill_circle(v(245.0, y + 28.0), 28.0, hex(0xef476f));
        canvas.stroke_ellipse(v(340.0, y + 28.0), v(40.0, 24.0), 3.0, white);
        canvas.fill_capsule(v(410.0, y + 40.0), v(480.0, y + 16.0), 10.0, hex(0x06d6a0));
        canvas.stroke_arc(
            v(550.0, y + 28.0),
            26.0,
            0.5,
            4.5,
            Stroke::new(5.0).cap(LineCap::Round),
            hex(0x8ecae6),
        );
        canvas.line(
            v(600.0, y + 6.0),
            v(700.0, y + 50.0),
            Stroke::new(4.0).cap(LineCap::Round),
            white,
        );
        canvas.restore();
    }
    label(
        canvas,
        assets,
        "wobble on rect, rounded stroke, circle, ellipse, capsule, arc, line: seed 1 and 2",
        v(30.0, 500.0),
    );

    // Radial gradient repeating; linear along a stroke; gradient on text-less shapes under rotation.
    canvas.fill_rect(
        r(760.0, 350.0, 140.0, 140.0),
        RadialGradient::new(v(830.0, 420.0), 24.0, hex(0xffd166), hex(0x3a0ca3))
            .spread(renew_canvas::GradientSpread::Repeat),
    );
    canvas.polyline(
        &[
            v(930.0, 480.0),
            v(960.0, 360.0),
            v(1000.0, 470.0),
            v(1040.0, 360.0),
            v(1070.0, 480.0),
        ],
        false,
        Stroke::new(12.0).round(),
        LinearGradient::new(v(930.0, 0.0), v(1070.0, 0.0), hex(0x06d6a0), hex(0xef476f)),
    );
    canvas.save();
    canvas.rotate_about(0.5, v(1130.0, 420.0));
    let tilted = r(1095.0, 380.0, 70.0, 80.0);
    canvas.fill_rounded_rect(
        tilted,
        12.0,
        LinearGradient::vertical(tilted, white, hex(0x3a86ff)),
    );
    canvas.restore();
    label(
        canvas,
        assets,
        "repeating radial, gradient along a stroke, gradient under rotation",
        v(760.0, 500.0),
    );

    // Contours that cross themselves and each other, under both rules.
    for (i, rule) in [FillRule::NonZero, FillRule::EvenOdd]
        .into_iter()
        .enumerate()
    {
        let x = 60.0 + i as f32 * 560.0;
        let mut circles = Path::new();
        circles.circle(v(x, 730.0), 36.0);
        circles.circle(v(x + 40.0, 730.0), 36.0);
        circles.circle(v(x + 20.0, 700.0), 36.0);
        canvas.fill_path(&circles, rule, hex(0x06d6a0));
        let mut star = Path::new();
        for k in 0..5 {
            let a = -FRAC_PI_2 + k as f32 * 2.0 * TAU / 5.0;
            let p = v(x + 150.0 + a.cos() * 50.0, 720.0 + a.sin() * 50.0);
            if k == 0 {
                star.move_to(p);
            } else {
                star.line_to(p);
            }
        }
        star.close();
        canvas.fill_path(&star, rule, hex(0xffd166));
        let mut knot = Path::new();
        knot.move_to(v(x + 230.0, 690.0))
            .cubic_to(
                v(x + 420.0, 690.0),
                v(x + 220.0, 800.0),
                v(x + 320.0, 680.0),
            )
            .cubic_to(
                v(x + 380.0, 620.0),
                v(x + 400.0, 800.0),
                v(x + 250.0, 760.0),
            )
            .close();
        canvas.fill_path(
            &knot,
            rule,
            LinearGradient::new(
                v(x + 230.0, 0.0),
                v(x + 400.0, 0.0),
                hex(0xef476f),
                hex(0x3a86ff),
            ),
        );
        canvas.stroke_path(&knot, 1.0, Color::rgba(1.0, 1.0, 1.0, 0.5));
        let mut bars = Path::new();
        bars.rect(r(x + 420.0, 680.0, 90.0, 30.0));
        bars.rect(r(x + 450.0, 660.0, 30.0, 110.0));
        bars.rect(r(x + 430.0, 740.0, 70.0, 20.0));
        canvas.fill_path(&bars, rule, Color::rgba(0.7, 0.53, 1.0, 0.6));
    }
    label(
        canvas,
        assets,
        "crossing contours: non-zero (left) and even-odd (right): circles, pentagram, looped curve, overlapping bars",
        v(30.0, 782.0),
    );

    if let Some(face) = assets.face {
        let fonts = &assets.fonts;
        // Two styles in one layout, justified, with an ellipsis.
        let mut plain = TextStyle::new(face, 15.0);
        plain.color = hex(0xc5cee0).to_array();
        let mut loud = TextStyle::new(face, 22.0);
        loud.color = hex(0xffd166).to_array();
        loud.strikethrough = true;
        let mut layout = TextLayout::new();
        layout.layout_runs(
            fonts,
            &[
                renew_font::TextRun { text: "Mixed runs: ", style: plain },
                renew_font::TextRun { text: "big gold ", style: loud },
                renew_font::TextRun {
                    text: "and small again, long enough to wrap onto more lines than the box allows, so that it is cut.",
                    style: plain,
                },
            ],
            &LayoutOptions {
                max_width: 300.0,
                max_lines: 3,
                align: Align::Justify,
                overflow: renew_font::Overflow::Ellipsis,
                ..LayoutOptions::default()
            },
        );
        canvas.stroke_rect(
            r(30.0, 540.0, 300.0, layout.height()),
            1.0,
            Color::rgba(1.0, 1.0, 1.0, 0.2),
        );
        canvas.text_layout(fonts, &layout, v(30.0, 540.0));
        // Every run through the distance field.
        canvas.save();
        canvas.set_sdf_text(true);
        canvas.text(
            fonts,
            face,
            16.0,
            "Field text at 16 px, forced",
            v(380.0, 540.0),
            white,
        );
        canvas.text(
            fonts,
            face,
            11.0,
            "Field text at 11 px, forced",
            v(380.0, 566.0),
            white,
        );
        canvas.set_sdf_text(false);
        canvas.restore();
        canvas.text(
            fonts,
            face,
            16.0,
            "Coverage text at 16 px",
            v(380.0, 590.0),
            white,
        );
        canvas.text(
            fonts,
            face,
            11.0,
            "Coverage text at 11 px",
            v(380.0, 616.0),
            white,
        );
        // Text boxes: right-aligned, bottom-aligned, wrapped.
        let boxed = r(640.0, 540.0, 200.0, 90.0);
        canvas.fill_rounded_rect(boxed, 8.0, hex(0x2a3142));
        canvas.text_box(
            fonts,
            &plain,
            "Right and bottom aligned in its box, wrapping as it must.",
            boxed.inset(8.0),
            &LayoutOptions {
                align: Align::Right,
                vertical_align: renew_font::VerticalAlign::Bottom,
                ..LayoutOptions::default()
            },
            &TextEffects::default(),
        );
        // A label at a projected world point, scaled by distance.
        for (i, depth) in [4.0f32, 8.0, 16.0].into_iter().enumerate() {
            let anchor = renew_canvas::Anchor {
                position: v(900.0 + i as f32 * 110.0, 590.0),
                depth,
                scale: (8.0 / depth).clamp(0.5, 1.5),
            };
            canvas.push_anchor(&anchor);
            canvas.fill_rounded_rect(r(-40.0, -30.0, 80.0, 10.0), 5.0, hex(0x10141c));
            canvas.fill_rounded_rect(r(-38.0, -28.0, 52.0, 6.0), 3.0, hex(0xef476f));
            canvas.text(fonts, face, 14.0, "Guard", v(-18.0, -18.0), white);
            canvas.restore();
        }
        label(
            canvas,
            assets,
            "runs, justify, ellipsis; forced field text; text box; anchored labels at depth 4 / 8 / 16",
            v(30.0, 650.0),
        );
    }
}

fn crc32(bytes: &[u8], mut crc: u32) -> u32 {
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// An uncompressed PNG: enough to look at a picture without a dependency.
fn png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(&kind);
        out.extend_from_slice(data);
        let crc = crc32(data, crc32(&kind, 0xffff_ffff)) ^ 0xffff_ffff;
        out.extend_from_slice(&crc.to_be_bytes());
    }
    let mut raw = Vec::with_capacity(rgba.len() + height as usize);
    for row in rgba.chunks_exact(width as usize * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut data = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65_535).peekable();
    while let Some(block) = blocks.next() {
        data.push(u8::from(blocks.peek().is_none()));
        data.extend_from_slice(&(block.len() as u16).to_le_bytes());
        data.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        data.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for byte in &raw {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    data.extend_from_slice(&((b << 16) | a).to_be_bytes());
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut header = Vec::new();
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, *b"IHDR", &header);
    chunk(&mut out, *b"IDAT", &data);
    chunk(&mut out, *b"IEND", &[]);
    out
}

fn crop(pixels: &[u8], width: u32, x: u32, y: u32, w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for row in y..y + h {
        let start = ((row * width + x) * 4) as usize;
        out.extend_from_slice(&pixels[start..start + (w * 4) as usize]);
    }
    out
}

/// A region blown up `k` times without filtering, to look at single pixels.
fn zoom(pixels: &[u8], width: u32, x: u32, y: u32, w: u32, h: u32, k: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * k * k * 4) as usize);
    for row in 0..h * k {
        for col in 0..w * k {
            let at = (((y + row / k) * width + x + col / k) * 4) as usize;
            out.extend_from_slice(&pixels[at..at + 4]);
        }
    }
    out
}

fn pixel(pixels: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let at = ((y * width + x) * 4) as usize;
    [pixels[at], pixels[at + 1], pixels[at + 2], pixels[at + 3]]
}

#[test]
fn the_showcase_page_renders_at_one_and_two_times_scale() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let out_dir = std::env::var_os("RENEW_CANVAS_SHOWCASE").map(std::path::PathBuf::from);
    let mut fonts = FontLibrary::new();
    let face = std::env::var_os("RENEW_CANVAS_FONT")
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| fonts.load(bytes).ok());
    if face.is_none() {
        eprintln!("NOTE: RENEW_CANVAS_FONT not set or unreadable; the page is drawn without text");
    }

    let mut canvas = Canvas::new();
    let mut list = DrawList::new();
    for scale in [1.0f32, 2.0] {
        let extent = Extent {
            width: (WIDTH * scale) as u32,
            height: (HEIGHT * scale) as u32,
        };
        let mut target = device.create_offscreen_target(extent).expect("target");
        let mut renderer = CanvasRenderer::new(&device, target.surface_format()).expect("renderer");
        let assets = Assets {
            frame: renderer
                .create_image(&device, &ImageSource::new(48, 48, &frame_pixels()))
                .expect("frame image"),
            quadrants: renderer
                .create_image(
                    &device,
                    &ImageSource::new(32, 32, &quadrant_pixels())
                        .filter(Filter::Nearest)
                        .wrap(Wrap::Repeat),
                )
                .expect("quadrant image"),
            fonts: core::mem::take(&mut fonts),
            face,
        };
        let mut pixels = vec![0u8; target.byte_len()];
        // Two frames: the second proves a steady frame reuses everything.
        for _ in 0..2 {
            canvas.begin_frame(Vec2::new(WIDTH, HEIGHT), scale);
            page(&mut canvas, &assets);
            renderer.prepare(&device, &mut canvas).expect("prepare");
            list.clear();
            renderer.draws(&canvas, &mut list);
            let writes = renderer.writes(&canvas);
            target
                .render_frame(&Frame {
                    writes: &writes,
                    passes: &[FramePass::new(&[ColorTarget::clear(
                        Target::Surface,
                        renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0),
                    )])
                    .draws(&list)],
                })
                .expect("render");
        }
        target.read_back_into(&mut pixels);
        let stats = canvas.stats();
        eprintln!("scale {scale}: {stats:?}, {} draws", renderer.draw_calls());

        // The red square's middle is red, its neighbourhood is not.
        let s = scale as u32;
        let red = pixel(&pixels, extent.width, 52 * s, 268 * s);
        assert!(red[0] > 200 && red[1] < 120 && red[3] == 255, "{red:?}");
        let gap = pixel(&pixels, extent.width, 86 * s, 268 * s);
        assert!(gap[0] < 60, "{gap:?}");
        // The stroked square is hollow.
        let hollow = pixel(&pixels, extent.width, 120 * s, 268 * s);
        assert!(hollow[0] < 60, "{hollow:?}");
        assert!(stats.draw_calls >= 1 && stats.draw_calls < 40, "{stats:?}");
        assert_eq!(stats.draw_calls, renderer.draw_calls());

        if let Some(dir) = &out_dir {
            std::fs::create_dir_all(dir).expect("output directory");
            let name = format!("showcase_{scale}x.png");
            std::fs::write(dir.join(name), png(extent.width, extent.height, &pixels)).expect("png");
            if scale < 1.5 {
                for (name, x, y, w, h) in [
                    ("corners", 150, 232, 150, 72),
                    ("lines", 24, 300, 150, 100),
                    ("joins", 170, 336, 150, 72),
                    ("holes", 124, 604, 110, 92),
                    ("text", 786, 620, 150, 60),
                    ("arcs", 20, 456, 150, 90),
                    ("slice", 824, 166, 150, 110),
                ] {
                    let part = zoom(&pixels, extent.width, x, y, w, h, 8);
                    std::fs::write(
                        dir.join(format!("zoom_{name}.png")),
                        png(w * 8, h * 8, &part),
                    )
                    .expect("png");
                }
            }
            if scale > 1.5 {
                for (index, (x, y)) in [(0, 0), (1200, 0), (0, 800), (1200, 800)]
                    .into_iter()
                    .enumerate()
                {
                    let part = crop(&pixels, extent.width, x, y, 1200, 800);
                    std::fs::write(
                        dir.join(format!("showcase_2x_part{index}.png")),
                        png(1200, 800, &part),
                    )
                    .expect("png");
                }
            }
        }
        if scale < 1.5 {
            // The stress page, at a fractional display scale.
            let scale = 1.5f32;
            let extent = Extent {
                width: (WIDTH * scale) as u32,
                height: (HEIGHT * scale) as u32,
            };
            let mut target = device.create_offscreen_target(extent).expect("target");
            // A new target: the renderer's per-frame buffers move with it.
            renderer.retarget(&device).expect("retarget");
            let mut stress = vec![0u8; target.byte_len()];
            for _ in 0..2 {
                canvas.begin_frame(Vec2::new(WIDTH, HEIGHT), scale);
                stress_page(&mut canvas, &assets);
                renderer.prepare(&device, &mut canvas).expect("prepare");
                list.clear();
                renderer.draws(&canvas, &mut list);
                let writes = renderer.writes(&canvas);
                target
                    .render_frame(&Frame {
                        writes: &writes,
                        passes: &[FramePass::new(&[ColorTarget::clear(
                            Target::Surface,
                            renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0),
                        )])
                        .draws(&list)],
                    })
                    .expect("render");
            }
            target.read_back_into(&mut stress);
            {
                // The variants page, through the same target.
                let mut variants = vec![0u8; target.byte_len()];
                canvas.begin_frame(Vec2::new(WIDTH, HEIGHT), scale);
                variants_page(&mut canvas, &assets);
                renderer.prepare(&device, &mut canvas).expect("prepare");
                list.clear();
                renderer.draws(&canvas, &mut list);
                let writes = renderer.writes(&canvas);
                target
                    .render_frame(&Frame {
                        writes: &writes,
                        passes: &[FramePass::new(&[ColorTarget::clear(
                            Target::Surface,
                            renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0),
                        )])
                        .draws(&list)],
                    })
                    .expect("render");
                target.read_back_into(&mut variants);
                eprintln!("variants page: {:?}", canvas.stats());
                if let Some(dir) = &out_dir {
                    let knot = zoom(&variants, extent.width, 420, 990, 250, 180, 4);
                    std::fs::write(dir.join("zoom_crossing.png"), png(1000, 720, &knot))
                        .expect("png");
                    std::fs::write(
                        dir.join("variants_1.5x.png"),
                        png(extent.width, extent.height, &variants),
                    )
                    .expect("png");
                    for (index, (x, y)) in [(0, 0), (900, 0), (0, 450), (900, 450)]
                        .into_iter()
                        .enumerate()
                    {
                        let part = crop(&variants, extent.width, x, y, 900, 600);
                        std::fs::write(
                            dir.join(format!("variants_part{index}.png")),
                            png(900, 600, &part),
                        )
                        .expect("png");
                    }
                }
                // Re-record the stress page so its statistics are the ones checked below.
                canvas.begin_frame(Vec2::new(WIDTH, HEIGHT), scale);
                stress_page(&mut canvas, &assets);
            }
            let stats = canvas.stats();
            eprintln!("stress page: {stats:?}");
            assert!(stats.gradients >= 160, "{stats:?}");
            assert!(stats.clip_masks >= 130, "{stats:?}");
            // The last gradient swatch and the last clipped cell are drawn:
            // both live on a later uniform page.
            let swatch = pixel(
                &stress,
                extent.width,
                (566.0 * scale) as u32,
                (95.0 * scale) as u32,
            );
            assert!(swatch[0].max(swatch[1]).max(swatch[2]) > 90, "{swatch:?}");
            let cell = pixel(
                &stress,
                extent.width,
                (1154.0 * scale) as u32,
                (112.0 * scale) as u32,
            );
            assert!(cell[0].max(cell[1]).max(cell[2]) > 90, "{cell:?}");
            if let Some(dir) = &out_dir {
                std::fs::write(
                    dir.join("stress_1.5x.png"),
                    png(extent.width, extent.height, &stress),
                )
                .expect("png");
                let snap = zoom(&stress, extent.width, 1500, 960, 290, 200, 4);
                std::fs::write(dir.join("zoom_snap.png"), png(290 * 4, 200 * 4, &snap))
                    .expect("png");
                for (index, (x, y)) in [(0, 0), (900, 0), (0, 600), (900, 600)]
                    .into_iter()
                    .enumerate()
                {
                    let part = crop(&stress, extent.width, x, y, 900, 600);
                    std::fs::write(
                        dir.join(format!("stress_part{index}.png")),
                        png(900, 600, &part),
                    )
                    .expect("png");
                }
            }
        }
        fonts = assets.fonts;
    }
    let report = device.validation_report();
    eprintln!(
        "validation: {} errors, {} warnings",
        report.errors, report.warnings
    );
    assert_eq!(report.errors, 0, "validation errors: {report:?}");
}

/// A canvas drawn through a viewport in the middle of a larger target:
/// geometry, the clip rectangle and a rounded clip mask all follow it.
#[test]
fn a_canvas_in_a_viewport_keeps_its_clips_in_place() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let extent = Extent {
        width: 400,
        height: 300,
    };
    let mut target = device.create_offscreen_target(extent).expect("target");
    let mut renderer = CanvasRenderer::new(&device, target.surface_format()).expect("renderer");
    renderer.set_viewport(Some([200, 100, 160, 120]));
    let mut canvas = Canvas::new();
    let mut list = DrawList::new();
    // An 80x60 canvas at twice scale, its corner at (200, 100) in the target.
    canvas.begin_frame_at(Vec2::new(80.0, 60.0), 2.0, Vec2::new(200.0, 100.0));
    canvas.fill_rect(r(-50.0, -50.0, 500.0, 500.0), Color::RED);
    canvas.save();
    canvas.clip_rect(r(10.0, 10.0, 20.0, 20.0));
    canvas.fill_rect(r(0.0, 0.0, 80.0, 60.0), Color::GREEN);
    canvas.restore();
    canvas.save();
    canvas.clip_rounded_rect(r(40.0, 10.0, 30.0, 30.0), 15.0);
    canvas.fill_rect(r(0.0, 0.0, 80.0, 60.0), Color::BLUE);
    canvas.restore();
    renderer.prepare(&device, &mut canvas).expect("prepare");
    renderer.draws(&canvas, &mut list);
    let writes = renderer.writes(&canvas);
    target
        .render_frame(&Frame {
            writes: &writes,
            passes: &[FramePass::new(&[ColorTarget::clear(
                Target::Surface,
                renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0),
            )])
            .draws(&list)],
        })
        .expect("render");
    let mut pixels = vec![0u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    let at = |x: u32, y: u32| pixel(&pixels, extent.width, x, y);
    // Outside the viewport nothing is drawn, though the red rectangle is huge.
    assert_eq!(at(190, 150), [0, 0, 0, 255]);
    assert_eq!(at(370, 150), [0, 0, 0, 255]);
    assert_eq!(at(300, 90), [0, 0, 0, 255]);
    // Inside: red ground, the green clip at canvas (10..30, 10..30), the
    // blue disc centred on canvas (55, 25).
    assert_eq!(at(204, 104), [255, 0, 0, 255]);
    assert_eq!(at(200 + 40, 100 + 40), [0, 255, 0, 255]);
    assert_eq!(at(200 + 64, 100 + 40), [255, 0, 0, 255]);
    assert_eq!(at(200 + 110, 100 + 50), [0, 0, 255, 255]);
    // The mask's corner is cut away: canvas (41, 11) is outside the disc.
    assert_eq!(at(200 + 82, 100 + 22), [255, 0, 0, 255]);
    assert_eq!(device.validation_report().errors, 0);
}

/// A canvas rendered into a target of its own, then drawn by a second
/// canvas as an image: a layer, faded as one piece.
#[test]
fn a_canvas_renders_into_its_own_target_and_is_drawn_back_as_a_layer() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let extent = Extent {
        width: 200,
        height: 100,
    };
    let mut target = device.create_offscreen_target(extent).expect("target");
    let format = target.surface_format();
    let layer_extent = Extent {
        width: 100,
        height: 100,
    };
    let layer_image = device
        .create_image(&renew_rhi::ImageDesc::render_target(format, layer_extent))
        .expect("layer image");
    let mut layer_renderer = CanvasRenderer::new(&device, format).expect("layer renderer");
    let mut renderer = CanvasRenderer::new(&device, format).expect("renderer");
    let layer_id = renderer
        .register_image(&device, &layer_image, None, true)
        .expect("register");
    assert_eq!(renderer.image_size(layer_id), Some(Vec2::new(100.0, 100.0)));

    // The layer: two overlapping opaque discs on a transparent ground.
    let mut layer = Canvas::new();
    layer.begin_frame(Vec2::new(100.0, 100.0), 1.0);
    layer.fill_circle(v(40.0, 50.0), 30.0, Color::RED);
    layer.fill_circle(v(60.0, 50.0), 30.0, Color::BLUE);
    // The frame: white ground, the layer at half opacity on the right.
    let mut canvas = Canvas::new();
    canvas.begin_frame(Vec2::new(200.0, 100.0), 1.0);
    canvas.fill_rect(r(0.0, 0.0, 200.0, 100.0), Color::WHITE);
    canvas.save();
    canvas.set_opacity(0.5);
    canvas.image(
        layer_id,
        r(100.0, 0.0, 100.0, 100.0),
        &ImageOptions::default(),
    );
    canvas.restore();

    layer_renderer
        .prepare(&device, &mut layer)
        .expect("prepare layer");
    renderer.prepare(&device, &mut canvas).expect("prepare");
    let mut layer_draws = DrawList::new();
    let mut draws = DrawList::new();
    layer_renderer.draws(&layer, &mut layer_draws);
    renderer.draws(&canvas, &mut draws);
    let [a, b, e] = layer_renderer.writes(&layer);
    let [c, d, f] = renderer.writes(&canvas);
    let clear = renew_rhi::Color::new(0.0, 0.0, 0.0, 0.0);
    target
        .render_frame(&Frame {
            writes: &[a, b, e, c, d, f],
            passes: &[
                FramePass::new(&[ColorTarget::clear(Target::image(&layer_image), clear)])
                    .draws(&layer_draws),
                FramePass::new(&[ColorTarget::clear(Target::Surface, clear)]).draws(&draws),
            ],
        })
        .expect("render");
    let mut pixels = vec![0u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    let at = |x: u32, y: u32| pixel(&pixels, extent.width, x, y);
    assert_eq!(at(50, 50), [255, 255, 255, 255]);
    // Where the layer is empty the ground shows untouched.
    assert_eq!(at(102, 4), [255, 255, 255, 255]);
    // Half of red over white, and - where the discs overlap - half of blue
    // only: the red under it was already covered inside the layer.
    let red = at(115, 50);
    let blue = at(150, 50);
    assert!(
        red[0] == 255 && (180..196).contains(&red[1]) && red[1] == red[2],
        "{red:?}"
    );
    assert!(
        blue[2] == 255 && (180..196).contains(&blue[0]) && blue[0] == blue[1],
        "{blue:?}"
    );
    assert_eq!(device.validation_report().errors, 0);
}

/// Two canvases taking turns on one renderer each keep their own glyphs:
/// the renderer re-uploads an atlas it did not prepare last.
#[test]
fn canvases_taking_turns_on_one_renderer_keep_their_own_glyphs() {
    let Some(device) = device().expect("device bring-up") else {
        return;
    };
    let mut fonts = FontLibrary::new();
    let Some(face) = std::env::var_os("RENEW_CANVAS_FONT")
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| fonts.load(bytes).ok())
    else {
        eprintln!("SKIP: RENEW_CANVAS_FONT not set; nothing to compare");
        return;
    };
    let extent = Extent {
        width: 160,
        height: 60,
    };
    let mut target = device.create_offscreen_target(extent).expect("target");
    let format = target.surface_format();
    let mut list = DrawList::new();
    let mut render = |renderer: &mut CanvasRenderer, canvas: &mut Canvas, word: &str| {
        canvas.begin_frame(Vec2::new(160.0, 60.0), 1.0);
        canvas.text(&fonts, face, 40.0, word, v(4.0, 4.0), Color::WHITE);
        renderer.prepare(&device, canvas).expect("prepare");
        list.clear();
        renderer.draws(canvas, &mut list);
        let writes = renderer.writes(canvas);
        target
            .render_frame(&Frame {
                writes: &writes,
                passes: &[FramePass::new(&[ColorTarget::clear(
                    Target::Surface,
                    renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0),
                )])
                .draws(&list)],
            })
            .expect("render");
        let mut pixels = vec![0u8; target.byte_len()];
        target.read_back_into(&mut pixels);
        pixels
    };
    // What each word looks like through a renderer of its own.
    let mut alone = CanvasRenderer::new(&device, format).expect("renderer");
    let want_first = render(&mut alone, &mut Canvas::new(), "WWW");
    let mut alone = CanvasRenderer::new(&device, format).expect("renderer");
    let want_second = render(&mut alone, &mut Canvas::new(), "iii");
    assert_ne!(want_first, want_second);

    let mut shared = CanvasRenderer::new(&device, format).expect("renderer");
    let mut first = Canvas::new();
    let mut second = Canvas::new();
    for _ in 0..2 {
        assert!(
            render(&mut shared, &mut first, "WWW") == want_first,
            "first canvas"
        );
        assert!(
            render(&mut shared, &mut second, "iii") == want_second,
            "second canvas"
        );
    }
    assert_eq!(device.validation_report().errors, 0);
}
