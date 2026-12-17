//! 2D canvas recording timings: the CPU half of a frame of vector
//! drawing, recorded from scratch each iteration. The page holds 900
//! rounded rectangles, 900 circles and 900 lines (2,700 primitives),
//! the mix of a busy interface.
//!
//! Only recording is timed here — turning the commands into batched
//! vertices is the canvas renderer's job and needs a GPU device. The
//! canvas's own tests gate that a steady frame allocates nothing.

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use renew_canvas::Canvas;
use renew_math::{Color, Rect, Vec2};

fn page(canvas: &mut Canvas) {
    canvas.begin_frame(Vec2::new(1920.0, 1080.0), 1.0);
    for index in 0..900_u16 {
        let x = f32::from(index % 30) * 64.0;
        let y = f32::from(index / 30) * 36.0;
        let shade = f32::from(index % 7) / 7.0;
        canvas.fill_rounded_rect(
            Rect::from_xywh(x, y, 56.0, 28.0),
            6.0,
            Color::rgba(0.1 + shade * 0.5, 0.2, 0.3, 0.9),
        );
        canvas.fill_circle(
            Vec2::new(x + 14.0, y + 14.0),
            9.0,
            Color::rgba(0.9, 0.6 + shade * 0.3, 0.2, 1.0),
        );
        canvas.line(
            Vec2::new(x + 28.0, y + 8.0),
            Vec2::new(x + 52.0, y + 20.0),
            2.0,
            Color::rgba(1.0, 1.0, 1.0, 0.7),
        );
    }
}

fn canvas(c: &mut Criterion) {
    let mut canvas = Canvas::new();
    // One unmeasured frame first, so the recorder's buffers are warm as
    // they are in a running game.
    page(&mut canvas);
    c.bench_function("canvas_record_2700_primitives", |b| {
        b.iter(|| {
            page(&mut canvas);
            black_box(canvas.stats());
        });
    });
}

criterion_group!(benches, canvas);
criterion_main!(benches);
