//! Mechanical enforcement of the allocation contract: after warm-up, a
//! frame that draws what the last one drew performs no heap allocation —
//! in the recorder, and in the renderer's per-frame half.
//!
//! One test in this file, deliberately: the `#[global_allocator]` is
//! process-wide, and a second test would race the counters.
//!
//! Text is inside the measured frame: set in `RENEW_CANVAS_FONT` when
//! that names a TrueType file, else a small font assembled in memory.

#![allow(
    clippy::disallowed_methods,
    reason = "a test reading the font it was pointed at is not the canvas touching files"
)]
#![allow(
    clippy::unreadable_literal,
    reason = "colours are written the way a designer writes them: 0xRRGGBB"
)]
#![allow(
    clippy::cast_precision_loss,
    clippy::similar_names,
    clippy::too_many_lines
)]

#[path = "support/font.rs"]
mod font;

use renew_canvas::{
    BlendMode, Canvas, CanvasRenderer, CornerRadii, FillRule, GradientStop, ImageOptions,
    ImageSource, Insets, LineCap, LineJoin, LinearGradient, MeshVertex, NineSlice, Path,
    RadialGradient, Shadow, Stroke, TextEffects, Wobble,
};
use renew_font::{FaceId, FontLibrary};
use renew_math::{Color, Rect, Vec2};
use renew_memory::{CountingAllocator, counters};
use renew_rhi::{
    ColorTarget, Device, DeviceDesc, DrawList, Extent, Frame, FramePass, Target, Validation,
};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

struct Scene {
    path: Path,
    points: [Vec2; 5],
    mesh: [MeshVertex; 3],
    stops: [GradientStop; 5],
    fonts: FontLibrary,
    face: Option<FaceId>,
    image: Option<renew_canvas::ImageId>,
}

/// A frame touching every recording path. `phase` moves things a little
/// so that the bytes differ from frame to frame.
fn draw(canvas: &mut Canvas, scene: &Scene, phase: f32) {
    canvas.begin_frame(Vec2::new(640.0, 360.0), 1.5);
    let panel = Rect::from_xywh(20.0 + phase, 20.0, 300.0, 200.0);
    canvas.drop_shadow(
        panel,
        12.0,
        &Shadow::new(Vec2::new(0.0, 6.0), 18.0, Color::BLACK),
    );
    canvas.fill_rounded_rect(
        panel,
        12.0,
        LinearGradient::with_stops(panel.min, panel.max, &scene.stops),
    );
    canvas.inner_shadow(panel, 12.0, &Shadow::new(Vec2::ZERO, 8.0, Color::BLACK));
    canvas.stroke_rounded_rect(panel, 12.0, Stroke::new(2.0).dashed(6.0, 4.0), Color::WHITE);
    canvas.save();
    canvas.clip_rounded_rect(panel, CornerRadii::all(12.0));
    canvas.rotate_about(0.1 + phase * 0.01, panel.center());
    canvas.clip_rect(Rect::from_xywh(40.0, 40.0, 200.0, 120.0));
    canvas.fill_circle(
        Vec2::new(120.0, 100.0),
        60.0,
        RadialGradient::new(Vec2::new(120.0, 100.0), 60.0, Color::WHITE, Color::BLUE),
    );
    canvas.fill_path(&scene.path, FillRule::EvenOdd, Color::from_hex(0xffd166));
    canvas.stroke_path(
        &scene.path,
        Stroke::new(3.0).join(LineJoin::Round).cap(LineCap::Round),
        Color::RED,
    );
    canvas.restore();
    canvas.polyline(&scene.points, false, Stroke::new(5.0).round(), Color::GREEN);
    // The same points taken two apart: a contour that crosses itself.
    let star = [
        scene.points[0],
        scene.points[2],
        scene.points[4],
        scene.points[1],
        scene.points[3],
    ];
    canvas.fill_convex_polygon(&star, Color::rgba(1.0, 0.8, 0.2, 0.5));
    canvas.fill_convex_polygon(&scene.points, Color::rgba(1.0, 1.0, 1.0, 0.3));
    canvas.stroke_arc(Vec2::new(400.0, 100.0), 40.0, 0.0, 4.0, 6.0, Color::WHITE);
    canvas.fill_ring(
        Vec2::new(400.0, 100.0),
        10.0,
        30.0,
        0.0,
        2.0 + phase * 0.1,
        Color::RED,
    );
    canvas.mesh(&scene.mesh, &[0, 1, 2], None);
    canvas.save();
    canvas.set_blend(BlendMode::Multiply);
    canvas.set_wobble(Some(Wobble::new(1.5, 20.0, phase)));
    canvas.fill_ellipse(Vec2::new(500.0, 250.0), Vec2::new(60.0, 30.0), Color::GRAY);
    canvas.restore();
    if let Some(image) = scene.image {
        canvas.image(
            image,
            Rect::from_xywh(340.0, 180.0, 64.0, 64.0),
            &ImageOptions::default().rotation(phase * 0.05),
        );
        canvas.nine_slice(
            image,
            Rect::from_xywh(420.0, 180.0, 120.0, 60.0),
            &NineSlice::new(Vec2::new(8.0, 8.0), Insets::all(2.0)),
            &ImageOptions::default(),
        );
    }
    if let Some(face) = scene.face {
        canvas.text(
            &scene.fonts,
            face,
            16.0,
            "Steady frame 0123",
            Vec2::new(30.0 + phase, 240.0),
            Color::WHITE,
        );
        let style = renew_font::TextStyle::new(face, 28.0);
        canvas.text_with(
            &scene.fonts,
            &style,
            "Glow",
            Vec2::new(30.0, 280.0),
            &TextEffects::default().glow(3.0, Color::BLUE),
        );
    }
}

#[test]
fn a_steady_frame_allocates_nothing() {
    let mut fonts = FontLibrary::new();
    let bytes = std::env::var_os("RENEW_CANVAS_FONT")
        .and_then(|path| std::fs::read(path).ok())
        .unwrap_or_else(font::bytes);
    let face = fonts.load(bytes).ok();
    assert!(face.is_some(), "the font parses");
    let mut path = Path::new();
    path.rounded_rect(
        Rect::from_xywh(60.0, 60.0, 120.0, 80.0),
        CornerRadii::all(20.0),
    );
    path.circle(Vec2::new(120.0, 100.0), 24.0);
    let mut scene = Scene {
        path,
        points: [
            Vec2::new(340.0, 40.0),
            Vec2::new(380.0, 20.0),
            Vec2::new(420.0, 44.0),
            Vec2::new(410.0, 90.0),
            Vec2::new(350.0, 84.0),
        ],
        mesh: [
            MeshVertex::new(Vec2::new(560.0, 40.0), Color::RED),
            MeshVertex::new(Vec2::new(620.0, 40.0), Color::GREEN),
            MeshVertex::new(Vec2::new(590.0, 100.0), Color::BLUE),
        ],
        stops: [
            GradientStop::new(0.0, Color::from_hex(0x34405a)),
            GradientStop::new(0.25, Color::from_hex(0x3a86ff)),
            GradientStop::new(0.5, Color::from_hex(0x06d6a0)),
            GradientStop::new(0.75, Color::from_hex(0xffd166)),
            GradientStop::new(1.0, Color::from_hex(0x202840)),
        ],
        fonts,
        face,
        image: None,
    };

    // The recorder alone: no device needed.
    let mut canvas = Canvas::new();
    for frame in 0..4 {
        draw(&mut canvas, &scene, frame as f32);
    }
    let mut frame = 4;
    let recorded = counters::quiet_window(5, || {
        draw(&mut canvas, &scene, (frame % 4) as f32);
        frame += 1;
    });
    assert!(
        recorded.is_ok(),
        "recording a steady frame allocated: {recorded:?}"
    );
    assert!(canvas.stats().primitives > 100, "the measured frame drew");

    // The renderer's per-frame half, where a device exists.
    let Ok(device) = Device::new(&DeviceDesc {
        app_name: "renew-canvas-steady-state",
        validation: Validation::Off,
    }) else {
        eprintln!("SKIP: no device; only the recorder was measured");
        return;
    };
    let extent = Extent {
        width: 960,
        height: 540,
    };
    let mut target = device.create_offscreen_target(extent).expect("target");
    let mut renderer = CanvasRenderer::new(&device, target.surface_format()).expect("renderer");
    scene.image = Some(
        renderer
            .create_image(&device, &ImageSource::new(8, 8, &[200u8; 8 * 8 * 4]))
            .expect("image"),
    );
    let mut list = DrawList::new();
    let mut pixels = vec![0u8; target.byte_len()];
    let mut render = |canvas: &mut Canvas, phase: f32| {
        draw(canvas, &scene, phase);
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
        renderer.draw_calls()
    };
    for frame in 0..4 {
        render(&mut canvas, frame as f32);
    }
    let mut draws = 0;
    let rendered = counters::quiet_window(5, || {
        draws = render(&mut canvas, (frame % 4) as f32);
        frame += 1;
    });
    assert!(draws >= 2, "the measured frame drew: {draws} draws");
    assert!(
        rendered.is_ok(),
        "recording, preparing and rendering a steady frame allocated: {rendered:?}"
    );
    target.read_back_into(&mut pixels);
    assert!(
        pixels.iter().any(|byte| *byte > 40),
        "the frame is not blank"
    );
}
