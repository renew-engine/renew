//! Pixel checks of fills, dashes, images and analytic shapes: each draws
//! a small scene offscreen and reads back what the GPU produced. Without
//! a Vulkan runtime the tests skip, loudly.

#![allow(
    clippy::expect_used,
    clippy::panic,
    reason = "the scene helpers are test harness: a failed device call is a failed test"
)]
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use core::f32::consts::{PI, TAU};

use renew_canvas::{
    Canvas, CanvasRenderer, CornerRadii, FillRule, ImageOptions, ImageSource, Path, Stroke,
};
use renew_math::{Color, Rect, Vec2};
use renew_rhi::{
    ColorTarget, Device, DeviceDesc, DeviceError, DrawList, Extent, Frame, FramePass,
    OffscreenTarget, Target, Validation,
};

fn device() -> Option<Device> {
    match Device::new(&DeviceDesc {
        app_name: "renew-canvas-pixels",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => Some(device),
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            None
        }
        Err(error) => panic!("device bring-up: {error}"),
    }
}

/// One offscreen target and the renderer that draws into it.
struct Scene<'d> {
    device: &'d Device,
    target: OffscreenTarget,
    renderer: CanvasRenderer,
    canvas: Canvas,
    list: DrawList,
    pixels: Vec<u8>,
    width: u32,
}

impl<'d> Scene<'d> {
    fn new(device: &'d Device, width: u32, height: u32) -> Self {
        let target = device
            .create_offscreen_target(Extent { width, height })
            .expect("target");
        let renderer = CanvasRenderer::new(device, target.surface_format()).expect("renderer");
        let pixels = vec![0u8; target.byte_len()];
        Self {
            device,
            target,
            renderer,
            canvas: Canvas::new(),
            list: DrawList::new(),
            pixels,
            width,
        }
    }

    /// Draw one frame over `background` and read it back.
    fn draw(&mut self, background: f32, draw: &mut dyn FnMut(&mut Canvas, &mut CanvasRenderer)) {
        let height = (self.pixels.len() / 4) as u32 / self.width;
        self.canvas
            .begin_frame(Vec2::new(self.width as f32, height as f32), 1.0);
        draw(&mut self.canvas, &mut self.renderer);
        self.renderer
            .prepare(self.device, &mut self.canvas)
            .expect("prepare");
        self.list.clear();
        self.renderer.draws(&self.canvas, &mut self.list);
        let writes = self.renderer.writes(&self.canvas);
        let clear = renew_rhi::Color::new(background, background, background, 1.0);
        self.target
            .render_frame(&Frame {
                writes: &writes,
                passes: &[
                    FramePass::new(&[ColorTarget::clear(Target::Surface, clear)]).draws(&self.list),
                ],
            })
            .expect("render");
        self.target.read_back_into(&mut self.pixels);
    }

    fn rgba(&self, x: u32, y: u32) -> [u8; 4] {
        let at = ((y * self.width + x) * 4) as usize;
        [
            self.pixels[at],
            self.pixels[at + 1],
            self.pixels[at + 2],
            self.pixels[at + 3],
        ]
    }

    /// Linear red at a pixel: the coverage of white drawn on black.
    fn coverage(&self, x: u32, y: u32) -> f32 {
        renew_math::srgb_to_linear(f32::from(self.rgba(x, y)[0]) / 255.0)
    }
}

fn v(x: f32, y: f32) -> Vec2 {
    Vec2::new(x, y)
}

#[test]
fn path_fills_keep_their_holes_under_half_turns_and_aligned_panes() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 128, 128);
    let mut frame = Path::new();
    frame.rect(Rect::from_xywh(10.0, 20.0, 100.0, 80.0));
    frame.polygon(&[v(40.0, 40.0), v(40.0, 80.0), v(80.0, 80.0), v(80.0, 40.0)]);
    for rule in [FillRule::NonZero, FillRule::EvenOdd] {
        scene.draw(0.0, &mut |canvas, _| {
            canvas.rotate_about(PI, v(64.0, 64.0));
            canvas.fill_path(&frame, rule, Color::WHITE);
        });
        // Turned half round (64, 64): the hole is at 48..88 x 48..88.
        assert!(scene.coverage(68, 68) < 0.02, "{rule:?}: hole");
        for (x, y) in [(30, 60), (100, 60), (64, 36), (64, 100)] {
            assert!(scene.coverage(x, y) > 0.98, "{rule:?}: bar at {x},{y}");
        }
    }
    let mut window = Path::new();
    window.rounded_rect(
        Rect::from_xywh(8.0, 8.0, 112.0, 112.0),
        CornerRadii::all(8.0),
    );
    for (x, y) in [(16.0, 16.0), (66.0, 16.0), (16.0, 66.0), (66.0, 66.0)] {
        window.rounded_rect(Rect::from_xywh(x, y, 46.0, 46.0), CornerRadii::all(6.0));
    }
    scene.draw(0.0, &mut |canvas, _| {
        canvas.fill_path(&window, FillRule::EvenOdd, Color::WHITE);
    });
    for (x, y) in [(39, 39), (89, 39), (39, 89), (89, 89)] {
        assert!(scene.coverage(x, y) < 0.02, "pane at {x},{y}");
    }
    assert!(scene.coverage(64, 39) > 0.98 && scene.coverage(39, 64) > 0.98);
}

#[test]
fn a_dashed_rule_is_one_instance_with_exact_dashes() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 256, 64);
    let mut primitives = 0;
    scene.draw(0.0, &mut |canvas, _| {
        // 40 000 px long; 4 on, 4 off, from x = 8 on whole pixels.
        canvas.line(
            v(8.0, 20.0),
            v(40_008.0, 20.0),
            Stroke::new(4.0).dashed(4.0, 4.0),
            Color::WHITE,
        );
        // Diagonal, starting half a dash into the pattern.
        let stroke = Stroke::new(3.0).dash(renew_canvas::Dash::new(&[6.0, 2.0], 3.0));
        canvas.line(v(10.0, 40.0), v(250.0, 50.0), stroke, Color::WHITE);
        primitives = canvas.stats().primitives;
    });
    assert_eq!(primitives, 2);
    for dash in 0..20u32 {
        let x = 8 + dash * 8;
        for (dx, want) in [(0u32, 1.0f32), (3, 1.0), (4, 0.0), (7, 0.0)] {
            let got = scene.coverage(x + dx, 20);
            assert!((got - want).abs() < 0.02, "x = {}: {got}", x + dx);
        }
    }
    // Half the diagonal's length is dashes (6 of every 8): its total ink
    // is three quarters of length times width.
    let mut ink = 0.0f32;
    for y in 30..64 {
        for x in 0..256 {
            ink += scene.coverage(x, y);
        }
    }
    let length = (240.0f32).hypot(10.0);
    let want = 0.75 * length * 3.0;
    assert!((ink - want).abs() < 0.03 * want, "ink {ink}, want {want}");
}

#[test]
fn scaled_images_have_no_dark_fringe_and_shrink_without_shimmer() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 160, 160);
    // 8 x 8: an opaque red 4 x 4 centre on transparent black.
    let mut icon = vec![0u8; 8 * 8 * 4];
    for y in 2..6 {
        for x in 2..6 {
            icon[(y * 8 + x) * 4..][..4].copy_from_slice(&[255, 0, 0, 255]);
        }
    }
    // 256 x 256 one-texel checker.
    let checker: Vec<u8> = (0..256 * 256)
        .flat_map(|i| {
            let c = if (i % 256 + i / 256) % 2 == 0 { 255 } else { 0 };
            [c, c, c, 255]
        })
        .collect();
    let mut ids = None;
    scene.draw(1.0, &mut |canvas, renderer| {
        let (icon_id, checker_id) = *ids.get_or_insert_with(|| {
            (
                renderer
                    .create_image(&device, &ImageSource::new(8, 8, &icon))
                    .expect("icon"),
                renderer
                    .create_image(&device, &ImageSource::new(256, 256, &checker))
                    .expect("checker"),
            )
        });
        canvas.image(
            icon_id,
            Rect::from_xywh(0.0, 0.0, 128.0, 128.0),
            &ImageOptions::default(),
        );
        canvas.image(
            checker_id,
            Rect::from_xywh(120.0, 120.0, 37.0, 37.0),
            &ImageOptions::default(),
        );
    });
    // Across the icon's edge red only fades towards white: no channel
    // ever dips below the white background's mix.
    for x in 0..64 {
        let [r, g, b, _] = scene.rgba(x, 64);
        assert!(r >= 250 && g == b, "x = {x}: {r} {g} {b}");
    }
    // The minified checker reads as an even grey.
    for y in 124..154 {
        for x in 124..154 {
            let c = scene.coverage(x, y);
            assert!((c - 0.5).abs() < 0.08, "{x},{y}: {c}");
        }
    }
}

#[test]
fn a_full_pie_and_a_ring_without_a_hole_are_solid_at_the_centre() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 128, 128);
    scene.draw(0.0, &mut |canvas, _| {
        canvas.fill_pie(v(40.5, 40.5), 30.0, 0.0, TAU, Color::WHITE);
        canvas.fill_ring(v(100.5, 40.5), 0.0, 20.0, 0.0, TAU, Color::WHITE);
        canvas.stroke_arc(v(40.5, 100.5), 4.0, 0.0, TAU, 8.0, Color::WHITE);
    });
    for (x, y) in [(40, 40), (100, 40), (40, 100)] {
        assert!(
            scene.coverage(x, y) > 0.98,
            "{x},{y}: {}",
            scene.coverage(x, y)
        );
    }
}

#[test]
fn a_translucent_stroke_that_overlaps_itself_blends_once() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 128, 128);
    // A U-turn of radius 8 under a 40 px stroke, and a tight zigzag.
    let mut hook = vec![v(56.0, 120.0)];
    hook.extend((0..=40).map(|i| {
        let a = PI * (1.0 + i as f32 / 40.0);
        v(64.0 + a.cos() * 8.0, 50.0 + a.sin() * 8.0)
    }));
    hook.push(v(72.0, 120.0));
    let zigzag: Vec<Vec2> = (0..30)
        .map(|i| {
            v(
                10.0 + i as f32 * 3.0,
                if i % 2 == 0 { 100.0 } else { 110.0 },
            )
        })
        .collect();
    let half = Color::rgba(1.0, 1.0, 1.0, 0.5);
    for (name, points, stroke) in [
        ("hook", &hook, Stroke::new(40.0).round()),
        ("zigzag", &zigzag, Stroke::new(20.0)),
    ] {
        scene.draw(0.0, &mut |canvas, _| {
            canvas.polyline(points, false, stroke, half);
        });
        let mut most = 0.0f32;
        for y in 0..128 {
            for x in 0..128 {
                most = most.max(scene.coverage(x, y));
            }
        }
        // One coat of half-transparent white over black, and never two.
        assert!((most - 0.5).abs() < 0.03, "{name}: {most}");
    }
}

#[test]
fn a_dashed_rectangle_treats_its_start_corner_like_a_tessellated_join() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 160, 96);
    let rect = Rect::from_xywh(20.5, 20.5, 101.0, 49.0);
    // Perimeter 300: 50/12 ends and starts on a dash (the corner is
    // filled), 4/4 ends on a gap and starts on a dash, 10/5 from 3 ends
    // on a gap (the corner is empty in both).
    for dash in [
        renew_canvas::Dash::simple(50.0, 12.0),
        renew_canvas::Dash::simple(4.0, 4.0),
        renew_canvas::Dash::new(&[10.0, 5.0], 3.0),
    ] {
        let stroke = Stroke::new(6.0).dash(dash);
        let mut corner = [0.0f32; 2];
        for (index, analytic) in [true, false].into_iter().enumerate() {
            scene.draw(0.0, &mut |canvas, _| {
                if analytic {
                    canvas.stroke_rect(rect, stroke, Color::WHITE);
                } else {
                    let mut path = Path::new();
                    path.rect(rect);
                    canvas.stroke_path(&path, stroke, Color::WHITE);
                }
            });
            // The 3 x 3 square beyond the start corner's centre line.
            let mut sum = 0.0;
            for y in 18..21 {
                for x in 18..21 {
                    sum += scene.coverage(x, y);
                }
            }
            corner[index] = sum / 9.0;
        }
        assert!(
            (corner[0] - corner[1]).abs() < 0.2,
            "{:?}: analytic {} vs tessellated {}",
            dash.pattern(),
            corner[0],
            corner[1]
        );
    }
}

#[test]
fn triangles_are_covered_exactly_without_a_mask() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 128, 128);
    // A needle with a 6 degree tip, a fat one, and one a third of a
    // pixel thick, at fractional positions.
    let shapes = [
        [v(10.3, 20.7), v(118.6, 31.2), v(12.1, 32.9)],
        [v(20.5, 50.25), v(100.75, 60.5), v(40.2, 118.9)],
        [v(5.0, 122.1), v(120.0, 122.43), v(5.0, 122.0)],
    ];
    let mut masks = u32::MAX;
    scene.draw(0.0, &mut |canvas, _| {
        for [a, b, c] in shapes {
            canvas.fill_triangle(a, b, c, Color::WHITE);
        }
        masks = canvas.stats().masks;
    });
    assert_eq!(masks, 0);
    let inside = |p: Vec2, [a, b, c]: [Vec2; 3]| {
        let side = |u: Vec2, w: Vec2| (w.x - u.x) * (p.y - u.y) - (w.y - u.y) * (p.x - u.x);
        let (d0, d1, d2) = (side(a, b), side(b, c), side(c, a));
        (d0 >= 0.0 && d1 >= 0.0 && d2 >= 0.0) || (d0 <= 0.0 && d1 <= 0.0 && d2 <= 0.0)
    };
    let mut worst = 0.0f32;
    for y in 0..128 {
        for x in 0..128 {
            let mut hits = 0u32;
            for k in 0..64 {
                let p = v(
                    x as f32 + ((k % 8) as f32 + 0.5) / 8.0,
                    y as f32 + ((k / 8) as f32 + 0.5) / 8.0,
                );
                hits += u32::from(shapes.iter().any(|t| inside(p, *t)));
            }
            worst = worst.max((scene.coverage(x, y) - hits as f32 / 64.0).abs());
        }
    }
    assert!(worst < 0.1, "worst pixel off by {worst}");
}

#[test]
fn a_pie_apex_reads_the_share_of_the_turn_it_sweeps() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 128, 128);
    for (sweep, want) in [(5.0f32, 5.0 / TAU), (1.0, 1.0 / TAU), (PI, 0.5)] {
        scene.draw(0.0, &mut |canvas, _| {
            canvas.fill_pie(v(64.5, 64.5), 40.0, 0.3, sweep, Color::WHITE);
        });
        let got = scene.coverage(64, 64);
        assert!(
            (got - want).abs() < 0.06,
            "sweep {sweep}: {got}, want {want}"
        );
    }
}

#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "the test times the recorder; the canvas itself reads no clock"
)]
fn a_long_translucent_polyline_is_composited_on_the_gpu_in_bounded_time() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 256, 128);
    // A line chart of 10 000 points, some forty per pixel column, so that
    // every segment overlaps its neighbours, drawn under a fade: once
    // rasterised on the CPU at a cost that grew with the square of its
    // length.
    let wave: Vec<Vec2> = (0..10_000)
        .map(|i| {
            let t = i as f32 / 10_000.0;
            v(8.0 + t * 240.0, 64.0 + (t * 120.0).sin() * 40.0)
        })
        .collect();
    let mut elapsed = core::time::Duration::ZERO;
    let mut stats = None;
    scene.draw(0.0, &mut |canvas, _| {
        canvas.push_opacity(0.5);
        let start = std::time::Instant::now();
        canvas.polyline(&wave, false, Stroke::new(2.0), Color::WHITE);
        elapsed = start.elapsed();
        stats = Some(canvas.stats());
    });
    let stats = stats.expect("drawn");
    assert_eq!(stats.masks, 0, "nothing is rasterised on the CPU");
    assert_eq!(stats.dense_strokes, 0);
    // Release records it in about a millisecond; the bound leaves room
    // for an unoptimised build.
    assert!(
        elapsed.as_secs_f32() < if cfg!(debug_assertions) { 1.5 } else { 0.15 },
        "{elapsed:?}"
    );
    let mut most = 0.0f32;
    for y in 0..128 {
        for x in 0..256 {
            most = most.max(scene.coverage(x, y));
        }
    }
    assert!((most - 0.5).abs() < 0.03, "one coat, never two: {most}");
}

#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "the test reads the font it was pointed at; the canvas itself touches no file"
)]
fn glyphs_the_coverage_atlas_cannot_hold_fall_back_to_the_distance_field() {
    let Some(bytes) =
        std::env::var_os("RENEW_CANVAS_FONT").and_then(|path| std::fs::read(path).ok())
    else {
        eprintln!("SKIP: RENEW_CANVAS_FONT not set or unreadable");
        return;
    };
    let mut fonts = renew_font::FontLibrary::new();
    let face = fonts.load(bytes).expect("font");
    let mut canvas = Canvas::new();
    canvas.begin_frame(Vec2::new(256.0, 256.0), 1.0);
    let text = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    // 400 distinct large sizes in one frame: far more coverage glyphs
    // than the atlas holds. Every visible 'A' is still recorded.
    for i in 0..400 {
        let size = 60.0 + i as f32 * 0.09;
        canvas.text(&fonts, face, size, text, v(-4000.0, 0.0), Color::WHITE);
        let before = canvas.stats().primitives;
        canvas.text(&fonts, face, size, "A", v(10.0, 10.0), Color::WHITE);
        assert_eq!(canvas.stats().primitives, before + 1, "size {size}");
    }
    assert_eq!(canvas.stats().dropped_glyphs, 0);
}

#[test]
fn a_dashed_rectangle_outline_is_one_instance_dashed_round_its_corners() {
    let Some(device) = device() else { return };
    let mut scene = Scene::new(&device, 128, 64);
    let mut primitives = 0;
    scene.draw(0.0, &mut |canvas, _| {
        // Centre line 8..104 x 8..48: 96 + 40 + 96 + 40 = 272, 34 periods of 8.
        canvas.stroke_rect(
            Rect::from_xywh(8.0, 8.0, 96.0, 40.0),
            Stroke::new(2.0).dashed(4.0, 4.0),
            Color::WHITE,
        );
        primitives = canvas.stats().primitives;
    });
    assert_eq!(primitives, 1);
    // Top side, left to right from the start corner: on 0..4, off 4..8.
    for (x, want) in [(9u32, 1.0f32), (11, 1.0), (13, 0.0), (15, 0.0), (17, 1.0)] {
        let got = scene.coverage(x, 8);
        assert!((got - want).abs() < 0.03, "top x = {x}: {got}");
    }
    // Right side runs on from the top: 96 is a whole number of periods,
    // so it starts with a dash at the top-right corner.
    for (y, want) in [(9u32, 1.0f32), (11, 1.0), (13, 0.0), (15, 0.0)] {
        let got = scene.coverage(104, y);
        assert!((got - want).abs() < 0.03, "right y = {y}: {got}");
    }
    // Half the outline is ink.
    let mut ink = 0.0f32;
    for y in 0..64 {
        for x in 0..128 {
            ink += scene.coverage(x, y);
        }
    }
    let want = 0.5 * 272.0 * 2.0;
    assert!((ink - want).abs() < 0.04 * want, "ink {ink}, want {want}");
}
