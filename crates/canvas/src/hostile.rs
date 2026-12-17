//! Every public command, called with numbers nobody should pass: each
//! must return, having recorded a bounded amount, whatever it is given.
//! One test per public module.

use renew_font::{FaceId, FontLibrary, LayoutOptions, TextLayout, TextStyle};
use renew_math::{Affine2, Color, Rect, Vec2};

use crate::canvas::ImageId;
use crate::{
    BlendMode, Canvas, CornerRadii, Dash, FillMethod, FillRule, GradientSpread, GradientStop,
    GradientStops, ImageOptions, Insets, LineCap, LineJoin, LinearGradient, MeshVertex, NineSlice,
    Paint, Path, RadialGradient, Shadow, Stroke, StrokeAlign, SweepGradient, TextEffects, Wobble,
};

const NAN: f32 = f32::NAN;
const INF: f32 = f32::INFINITY;

/// Numbers that break careless arithmetic.
const BAD: [f32; 12] = [
    NAN,
    INF,
    -INF,
    0.0,
    -0.0,
    -1.0,
    1.0e-30,
    1.0e30,
    f32::MAX,
    f32::MIN,
    1.0e9,
    -1.0e9,
];

/// The most instance bytes one command may leave behind: far more than
/// any of them needs for what fits a canvas, far less than a runaway.
const MOST_BYTES: usize = 48 << 20;

fn canvas() -> Canvas {
    // Small, so that the masks hostile fills are rasterised into stay
    // cheap: the numbers are what is under test, not the area.
    let mut canvas = Canvas::new();
    canvas.begin_frame(Vec2::new(160.0, 120.0), 1.0);
    canvas
}

/// Run `draw` on a fresh frame and check what it left.
fn survives(label: &str, value: f32, draw: &mut dyn FnMut(&mut Canvas)) {
    let mut canvas = canvas();
    draw(&mut canvas);
    let bytes = canvas.instance_bytes().len() + canvas.cell_bytes().len();
    assert!(bytes <= MOST_BYTES, "{label} with {value}: {bytes} bytes");
    // The state stack and the frame are still usable.
    canvas.restore();
    canvas.begin_frame(Vec2::new(64.0, 64.0), 1.0);
    canvas.fill_rect(Rect::from_xywh(8.0, 8.0, 16.0, 16.0), Color::WHITE);
    assert_eq!(canvas.stats().primitives, 1, "{label} with {value}");
}

/// `draw(canvas, a, b)` with every bad number in the first place, in the
/// second, and in both.
fn sweep(label: &str, draw: &mut dyn FnMut(&mut Canvas, f32, f32)) {
    for bad in BAD {
        survives(label, bad, &mut |c| draw(c, bad, 20.0));
        survives(label, bad, &mut |c| draw(c, 20.0, bad));
        survives(label, bad, &mut |c| draw(c, bad, bad));
    }
    survives(label, NAN, &mut |c| draw(c, INF, NAN));
    survives(label, NAN, &mut |c| draw(c, -1.0e30, 1.0e30));
}

fn paints(a: f32, b: f32) -> [Paint; 5] {
    let stops = [
        GradientStop::new(a, Color::RED),
        GradientStop::new(b, Color::BLUE),
        GradientStop::new(NAN, Color::rgba(a, b, NAN, INF)),
    ];
    [
        Paint::Solid(Color::rgba(a, b, 0.5, a)),
        LinearGradient::new(Vec2::new(a, b), Vec2::new(b, a), Color::RED, Color::BLUE).into(),
        RadialGradient::with_stops(Vec2::new(a, 10.0), b, &stops)
            .spread(GradientSpread::Reflect)
            .into(),
        SweepGradient::new(Vec2::new(a, b), a, &stops)
            .in_srgb()
            .into(),
        LinearGradient::with_stops(Vec2::new(0.0, a), Vec2::new(0.0, a), &stops)
            .spread(GradientSpread::Repeat)
            .in_srgb()
            .into(),
    ]
}

fn strokes(a: f32, b: f32) -> [Stroke; 6] {
    [
        Stroke::new(a),
        Stroke::new(3.0).dashed(a, b),
        Stroke::new(b).dashed(4.0, 4.0).round(),
        Stroke::new(2.0)
            .dash(Dash::new(&[a, b, 1.0, NAN, 0.0], b))
            .cap(LineCap::Square),
        Stroke::new(a)
            .join(LineJoin::Miter)
            .miter_limit(b)
            .align(StrokeAlign::Inside),
        Stroke::new(6.0)
            .join(LineJoin::Bevel)
            .align(StrokeAlign::Outside)
            .dash(Dash::simple(b, a)),
    ]
}

#[test]
fn shapes_state_and_clips_survive_hostile_numbers() {
    sweep("rects", &mut |c, a, b| {
        let rect = Rect::from_min_max(Vec2::new(a, 10.0), Vec2::new(200.0, b));
        let radii = CornerRadii::new(a, b, 4.0, a);
        for paint in paints(a, b) {
            c.fill_rect(rect, paint);
            c.fill_rounded_rect(rect, radii, paint);
            c.bordered_rect(rect, radii, paint, a, Color::WHITE);
            for stroke in strokes(a, b) {
                c.stroke_rect(rect, stroke, paint);
                c.stroke_rounded_rect(rect, radii.grown(b).fitted(a, b), stroke, paint);
            }
        }
    });
    sweep("round shapes", &mut |c, a, b| {
        let (p, q) = (Vec2::new(a, 100.0), Vec2::new(300.0, b));
        for stroke in strokes(b, a) {
            c.fill_circle(p, b, Color::WHITE);
            c.stroke_circle(q, a, stroke, Color::WHITE);
            c.fill_ellipse(p, Vec2::new(a, b), Color::WHITE);
            c.stroke_ellipse(q, Vec2::new(b, a), stroke, Color::WHITE);
            c.fill_capsule(p, q, a, Color::WHITE);
            c.stroke_capsule(p, q, b, stroke, Color::WHITE);
            c.line(p, q, stroke, Color::WHITE);
            c.stroke_arc(p, b, a, b, stroke, Color::WHITE);
            c.fill_pie(q, a, b, a, Color::WHITE);
            c.fill_ring(p, a, b, b, a, Color::WHITE);
        }
    });
    sweep("shadows", &mut |c, a, b| {
        let rect = Rect::from_xywh(a, 40.0, 120.0, b);
        let shadow = Shadow::new(Vec2::new(a, b), b, Color::BLACK)
            .spread(a)
            .knockout(true);
        c.drop_shadow(rect, a, &shadow);
        c.inner_shadow(rect, CornerRadii::all(b), &shadow);
        c.drop_shadow(
            rect,
            4.0,
            &Shadow::new(Vec2::ZERO, a, Color::rgba(a, b, a, b)),
        );
    });
    sweep("state", &mut |c, a, b| {
        c.save();
        c.set_opacity(a);
        c.push_opacity(b);
        c.set_wobble(Some(Wobble::new(a, b, a)));
        c.set_pixel_snap(true);
        c.set_blend(BlendMode::Multiply);
        c.fill_rect(Rect::from_xywh(10.0, 10.0, 50.0, 50.0), Color::WHITE);
        c.clip_rect(Rect::from_min_max(Vec2::new(a, b), Vec2::new(b, a)));
        c.clip_rounded_rect(Rect::from_xywh(a, 0.0, 300.0, b), CornerRadii::all(a));
        c.fill_circle(Vec2::new(100.0, 100.0), 40.0, Color::WHITE);
        let _ = (c.clip_bounds(), c.transform(), c.opacity(), c.stats());
        c.restore();
        c.save();
        c.translate(Vec2::new(a, b));
        c.fill_rect(Rect::from_xywh(10.0, 10.0, 50.0, 50.0), Color::WHITE);
        c.rotate(a);
        c.rotate_about(b, Vec2::new(a, a));
        c.scale_by(Vec2::new(b, a));
        c.stroke_circle(Vec2::new(100.0, 100.0), 40.0, 3.0, Color::WHITE);
        c.concat(Affine2::from_cols_array(&[a, b, b, a, a, b]));
        c.polyline(
            &[
                Vec2::new(0.0, 0.0),
                Vec2::new(50.0, 80.0),
                Vec2::new(90.0, 10.0),
            ],
            true,
            Stroke::new(4.0).dashed(3.0, 3.0),
            Color::WHITE,
        );
        c.set_transform(Affine2::from_cols_array(&[b, 0.0, 0.0, b, a, a]));
        c.fill_rounded_rect(Rect::from_xywh(0.0, 0.0, 80.0, 40.0), 6.0, Color::WHITE);
        c.restore();
    });
    for bad in BAD {
        // A frame of a hostile size or scale records nothing and the next
        // one works.
        let mut c = Canvas::new();
        c.begin_frame(Vec2::new(bad, 480.0), bad);
        c.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE);
        c.begin_frame_at(Vec2::new(640.0, bad), 1.0, Vec2::new(bad, bad));
        c.fill_circle(Vec2::new(5.0, 5.0), 5.0, Color::WHITE);
        let _ = (c.size(), c.scale(), c.origin(), c.physical_size());
        assert!(c.instance_bytes().len() <= MOST_BYTES);
        c.begin_frame(Vec2::new(64.0, 64.0), 1.0);
        c.fill_rect(Rect::from_xywh(8.0, 8.0, 16.0, 16.0), Color::WHITE);
        assert_eq!(c.stats().primitives, 1, "after a frame of {bad}");
    }
    // Clips nested far past what the shader walks: bounded, counted.
    let mut c = canvas();
    for i in 0..200 {
        c.save();
        c.rotate(0.01);
        c.clip_rounded_rect(Rect::from_xywh(i as f32, 0.0, 600.0, 400.0), 12.0);
    }
    c.fill_rect(Rect::from_xywh(0.0, 0.0, 160.0, 120.0), Color::WHITE);
    assert!(c.stats().flattened_clips >= 180);
    assert!(c.stats().clip_masks as usize <= crate::MAX_CLIP_MASKS);
}

#[test]
fn paths_strokes_fills_and_meshes_survive_hostile_numbers() {
    // The scenario that never returned: one point that is not a number
    // in a dashed polyline, and its relatives.
    for points in [
        vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(NAN, 0.0),
            Vec2::new(10.0, 10.0),
            Vec2::new(1.0e30, 10.0),
        ],
        vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(1.0e9, 0.0),
            Vec2::new(NAN, 0.0),
        ],
        vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(1.0e20, 0.0),
            Vec2::new(NAN, 0.0),
        ],
        vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(INF, 0.0),
            Vec2::new(NAN, 5.0),
        ],
        vec![
            Vec2::new(f32::MAX, 0.0),
            Vec2::new(f32::MAX, 10.0),
            Vec2::new(0.0, 10.0),
            Vec2::new(1.0e12, 10.0),
        ],
        vec![
            Vec2::new(0.0, 0.0),
            Vec2::new(1.0e6, 0.0),
            Vec2::new(0.0, 1.0),
        ],
    ] {
        for scale in [1.0, 2.0, 1.0e-3, 1.0e6] {
            survives("dashed polyline", scale, &mut |c| {
                c.scale_by(Vec2::new(scale, scale));
                c.polyline(
                    &points,
                    false,
                    Stroke::new(2.0).dashed(4.0, 4.0),
                    Color::WHITE,
                );
                c.polyline(
                    &points,
                    true,
                    Stroke::new(2.0).dashed(1.0e-6, 1.0e-6),
                    Color::WHITE,
                );
                let mut path = Path::new();
                path.polygon(&points);
                c.stroke_path(
                    &path,
                    Stroke::new(30.0).dashed(0.5, 0.5).round(),
                    Color::WHITE,
                );
                c.fill_path(&path, FillRule::EvenOdd, Color::rgba(1.0, 1.0, 1.0, 0.5));
            });
        }
    }
    sweep("paths", &mut |c, a, b| {
        let mut path = Path::new();
        path.move_to(Vec2::new(a, 10.0));
        path.line_to(Vec2::new(200.0, b));
        path.quad_to(Vec2::new(a, b), Vec2::new(60.0, 200.0));
        path.cubic_to(Vec2::new(b, a), Vec2::new(a, a), Vec2::new(30.0, 30.0));
        path.close();
        path.arc(Vec2::new(a, 100.0), b, a, b);
        path.arc_to(Vec2::new(100.0, b), a, b, a);
        path.rect(Rect::from_xywh(a, b, 50.0, 50.0));
        path.rounded_rect(Rect::from_xywh(20.0, 20.0, a, b), CornerRadii::all(b));
        path.circle(Vec2::new(a, b), a);
        path.ellipse(Vec2::new(120.0, 120.0), Vec2::new(a, b));
        path.polygon(&[Vec2::new(a, a), Vec2::new(b, b), Vec2::new(a, b)]);
        let _ = (path.bounds(), path.is_empty());
        for rule in [FillRule::NonZero, FillRule::EvenOdd] {
            let _ = path.contains(Vec2::new(a, b), rule, b);
            let _ = path.contains(Vec2::new(50.0, 50.0), rule, a);
            for paint in paints(a, b) {
                c.fill_path(&path, rule, paint);
            }
        }
        for stroke in strokes(a, b) {
            c.stroke_path(&path, stroke, Color::WHITE);
            c.stroke_path(&path, stroke, Color::rgba(1.0, 1.0, 1.0, 0.5));
        }
    });
    sweep("polygons", &mut |c, a, b| {
        let points = [
            Vec2::new(a, 20.0),
            Vec2::new(200.0, b),
            Vec2::new(b, a),
            Vec2::new(40.0, 160.0),
        ];
        let (p, q, r) = (points[0], points[1], points[2]);
        for stroke in strokes(a, b) {
            c.polyline(&points, false, stroke, Color::WHITE);
            c.polyline(&points, true, stroke, Color::rgba(1.0, 0.0, 0.0, 0.25));
            c.stroke_polygon(&points, stroke, Color::WHITE);
            c.stroke_triangle(p, q, r, stroke, Color::WHITE);
            c.stroke_bezier(p, q, r, points[3], stroke, Color::WHITE);
            c.arrow(p, q, stroke, a, Color::WHITE);
            c.arrow(q, r, stroke, b, Color::WHITE);
        }
        c.fill_triangle(p, q, r, Color::WHITE);
        c.fill_convex_polygon(&points, Color::WHITE);
        c.fill_convex_polygon(&points[..1], Color::WHITE);
        c.polyline(&[], true, 2.0, Color::WHITE);
        c.polyline(&points[..1], false, Stroke::new(a).round(), Color::WHITE);
    });
    sweep("meshes", &mut |c, a, b| {
        let vertices = [
            MeshVertex::new(Vec2::new(a, 0.0), Color::RED),
            MeshVertex::new(Vec2::new(100.0, b), Color::rgba(a, b, a, b)),
            MeshVertex {
                position: Vec2::new(b, a),
                uv: Vec2::new(a, b),
                color: Color::BLUE,
            },
        ];
        c.mesh(&vertices, &[0, 1, 2], None);
        // Indices past the end, and a count that is not a multiple of three.
        c.mesh(&vertices, &[0, 1, 7, 2, u32::MAX, 0, 1], None);
        c.mesh(&[], &[0, 1, 2], None);
    });
}

#[test]
fn images_survive_hostile_numbers() {
    // A handle no renderer gave out: recording needs no texture.
    let image = ImageId {
        index: u32::MAX,
        generation: 7,
        premultiplied: false,
    };
    sweep("images", &mut |c, a, b| {
        let dest = Rect::from_min_max(Vec2::new(a, 10.0), Vec2::new(200.0, b));
        let options = ImageOptions::tinted(Color::rgba(a, b, 1.0, a))
            .uv(Rect::from_min_max(Vec2::new(a, b), Vec2::new(b, a)))
            .rotation(a)
            .radii(CornerRadii::all(b))
            .flip_x(true)
            .flip_y(true)
            .alpha_mask(true);
        c.image(image, dest, &options);
        c.image(
            image,
            dest,
            &ImageOptions::region(Rect::from_xywh(a, a, b, b)).tint(Color::WHITE),
        );
        c.tiled_image(image, dest, Vec2::new(a, b), Vec2::new(b, a), &options);
        c.tiled_image(
            image,
            Rect::from_xywh(0.0, 0.0, 600.0, 400.0),
            Vec2::new(a, 1.0e-9),
            Vec2::ZERO,
            &options,
        );
        for method in [
            FillMethod::Horizontal { from_right: true },
            FillMethod::Vertical { from_bottom: false },
            FillMethod::Radial {
                start: a,
                clockwise: true,
            },
            FillMethod::Radial {
                start: b,
                clockwise: false,
            },
        ] {
            c.image_filled(image, dest, method, a, &options);
            c.image_filled(image, dest, method, b, &ImageOptions::default());
        }
        let slice = NineSlice::new(Vec2::new(a, b), Insets::new(a, b, a, b))
            .border_scale(b)
            .tile(true)
            .fill_center(true);
        c.nine_slice(image, dest, &slice, &options);
        let slice = NineSlice::new(Vec2::new(64.0, 64.0), Insets::all(a)).border_scale(a);
        c.nine_slice(
            image,
            Rect::from_xywh(0.0, 0.0, b, a),
            &slice,
            &ImageOptions::default(),
        );
        let vertex = |x: f32, y: f32| MeshVertex {
            position: Vec2::new(x, y),
            uv: Vec2::new(a, b),
            color: Color::WHITE,
        };
        c.mesh(
            &[vertex(0.0, 0.0), vertex(a, 50.0), vertex(50.0, b)],
            &[0, 1, 2],
            Some(image),
        );
    });
}

#[test]
fn text_survives_hostile_numbers_and_unknown_faces() {
    // No face is loaded: every face id is unknown.
    let fonts = FontLibrary::new();
    let mut scratch = TextLayout::default();
    sweep("text", &mut |c, a, b| {
        let face = FaceId(7);
        let effects = TextEffects::none()
            .outline(a, Color::rgba(a, b, 0.0, 1.0))
            .shadow(Vec2::new(a, b), b, Color::BLACK)
            .glow(b, Color::WHITE)
            .fill(LinearGradient::new(
                Vec2::new(a, 0.0),
                Vec2::new(0.0, b),
                Color::RED,
                Color::BLUE,
            ));
        let mut style = TextStyle::new(face, a);
        style.color = [a, b, a, b];
        c.text(&fonts, face, a, "label", Vec2::new(a, b), Color::WHITE);
        c.text(
            &fonts,
            face,
            16.0,
            "label",
            Vec2::new(b, a),
            Color::rgba(a, a, a, a),
        );
        c.text_with(
            &fonts,
            &style,
            "label\twith\nbreaks",
            Vec2::new(b, 20.0),
            &effects,
        );
        let options = LayoutOptions {
            max_width: a,
            max_height: b,
            ..LayoutOptions::default()
        };
        c.text_box(
            &fonts,
            &style,
            "a paragraph",
            Rect::from_xywh(a, b, b, a),
            &options,
            &effects,
        );
        c.set_sdf_text(true);
        c.scale_by(Vec2::new(b, a));
        c.text_with(
            &fonts,
            &TextStyle::new(face, b),
            "label",
            Vec2::new(10.0, 10.0),
            &effects,
        );
        let mut layout = TextLayout::default();
        layout.layout(&fonts, "laid out", &style, &options);
        c.text_layout(&fonts, &layout, Vec2::new(a, b));
        c.text_layout_with(&fonts, &layout, Vec2::new(b, a), &effects);
        let measured = c.measure_text(&fonts, face, a, "label");
        assert!(!measured.x.is_nan() && !measured.y.is_nan());
        let reach = c.text_effect_reach(a);
        assert!(reach.is_finite() && reach >= 0.0, "{reach}");
        c.set_sdf_text(false);
    });
    for bad in BAD {
        let size = crate::measure_text(
            &fonts,
            &TextStyle::new(FaceId(0), bad),
            "label",
            &mut scratch,
        );
        assert!(!size.x.is_nan() && !size.y.is_nan(), "{bad}");
    }
}

#[test]
fn paint_and_style_values_survive_hostile_numbers() {
    for a in BAD {
        for b in BAD {
            let stops = GradientStops::new(&[
                GradientStop::new(a, Color::RED),
                GradientStop::new(b, Color::BLUE),
                GradientStop::new(0.5, Color::rgba(a, b, a, b)),
            ]);
            assert!(stops.as_slice().len() <= crate::MAX_GRADIENT_STOPS);
            assert!(stops.as_slice().iter().all(|stop| stop.offset.is_finite()));
            assert!(stops.in_srgb().is_srgb());
            let _ = GradientStops::new(&[]);
            let _ = GradientStops::pair(Color::rgba(a, b, a, b), Color::WHITE);

            let dash = Dash::new(&[a, b, 3.0], b);
            assert!(dash.period() >= 0.0 && dash.period().is_finite(), "{a} {b}");
            assert!(dash.pattern().iter().all(|d| d.is_finite() && *d >= 0.0));
            let _ = Dash::simple(a, b);
            let _ = Dash::new(&[], a);
            let _ = Dash::new(&[b; 64], a);

            let radii = CornerRadii::new(a, b, a, b);
            let fitted = radii.grown(a).fitted(b, a).to_array();
            assert!(
                fitted.iter().all(|r| !r.is_nan() && *r >= 0.0),
                "{a} {b}: {fitted:?}"
            );
            let _ = (
                CornerRadii::all(a),
                CornerRadii::top(a),
                CornerRadii::bottom(b),
                CornerRadii::left(a),
                CornerRadii::right(b),
                Insets::all(a),
                Insets::new(a, b, a, b),
                Shadow::new(Vec2::new(a, b), a, Color::BLACK).spread(b),
                Wobble::new(a, b, a),
                LinearGradient::vertical(Rect::from_xywh(a, b, a, b), Color::RED, Color::BLUE),
                LinearGradient::horizontal(Rect::from_xywh(b, a, b, a), Color::RED, Color::BLUE),
                RadialGradient::new(Vec2::new(a, b), a, Color::RED, Color::BLUE),
                Stroke::new(a).miter_limit(b).dashed(a, b),
            );
        }
    }
}
