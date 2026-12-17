//! A 2D frame drawn on the canvas plugin: shapes in logical pixels,
//! sharp at any display scale.
//!
//! ```text
//! cargo run -p renew-app --features canvas --example hud
//! cargo run -p renew-app --features canvas --example hud -- --shot hud.png --ticks 90
//! ```

use renew_app::math::{Color, Rect, Vec2};
use renew_app::plugins::{CanvasLayer, CanvasPlugin};
use renew_app::{App, AppError, Context, Game, KeyCode};

/// A meter that fills over two seconds and starts again.
struct Hud {
    ticks: u32,
}

impl Game for Hud {
    fn fixed_update(&mut self, _ctx: &mut Context) -> Result<(), AppError> {
        self.ticks = self.ticks.wrapping_add(1);
        Ok(())
    }

    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        if ctx.input.key_pressed(KeyCode::Escape) {
            ctx.quit();
        }
        Ok(())
    }

    fn render(&mut self, ctx: &mut Context, _alpha: f32) -> Result<(), AppError> {
        let period = ctx.time.tick_rate().max(1) * 2;
        #[expect(
            clippy::cast_precision_loss,
            reason = "a tick count within one two-second period"
        )]
        let filled = (self.ticks % period) as f32 / period as f32;
        let pointer = ctx.input.pointer();
        let scale = ctx.window.scale_factor();

        let canvas = ctx.resources.require_mut::<CanvasLayer>()?;
        let size = canvas.size();
        let panel = Rect::from_xywh(32.0, 32.0, 320.0, 120.0);
        canvas.fill_rounded_rect(panel, 14.0, Color::rgba(0.10, 0.12, 0.17, 0.92));
        // The meter's track, then its filled part.
        let track = Rect::from_xywh(56.0, 96.0, 272.0, 20.0);
        canvas.fill_rounded_rect(track, 10.0, Color::rgba(1.0, 1.0, 1.0, 0.10));
        let level = Rect::from_xywh(56.0, 96.0, 272.0 * filled.max(0.08), 20.0);
        canvas.fill_rounded_rect(level, 10.0, Color::rgba(0.25, 0.72, 1.0, 1.0));
        // Three pips above it.
        for (index, lit) in [true, true, false].into_iter().enumerate() {
            #[expect(clippy::cast_precision_loss, reason = "an index below three")]
            let centre = Vec2::new(66.0 + 28.0 * index as f32, 66.0);
            let colour = if lit {
                Color::rgba(1.0, 0.78, 0.2, 1.0)
            } else {
                Color::rgba(1.0, 1.0, 1.0, 0.18)
            };
            canvas.fill_circle(centre, 9.0, colour);
        }
        // A marker in the opposite corner, and one under the pointer.
        canvas.fill_circle(
            Vec2::new(size.x - 48.0, size.y - 48.0),
            16.0,
            Color::rgba(0.9, 0.3, 0.35, 1.0),
        );
        if let Some([x, y]) = pointer {
            // The pointer is in physical pixels; the canvas is logical.
            canvas.fill_circle(
                Vec2::new(x / scale, y / scale),
                6.0,
                Color::rgba(1.0, 1.0, 1.0, 0.8),
            );
        }
        Ok(())
    }

    fn digest(&self, _ctx: &Context) -> u64 {
        u64::from(self.ticks)
    }
}

fn main() -> std::process::ExitCode {
    App::new("hud")
        .title("HUD")
        .size(640, 360)
        .clear_color([0.03, 0.035, 0.05, 1.0])
        .plugin(CanvasPlugin)
        .main(|_ctx: &mut Context| Ok(Hud { ticks: 0 }))
}
