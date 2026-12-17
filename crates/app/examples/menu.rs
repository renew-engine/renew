//! A menu built with the UI plugin: a panel, a label, three buttons.
//!
//! The interface is a resource. The game builds the tree once, reads
//! the frame's events in `update`, and never touches a device: the UI
//! plugin feeds, updates and paints it, the canvas plugin shows it.
//!
//! ```text
//! cargo run -p renew-app --features ui --example menu
//! cargo run -p renew-app --features ui --example menu -- --shot menu.png --ticks 30
//! ```

use renew_app::plugins::{CanvasPlugin, UiLayer, UiPlugin};
use renew_app::{App, AppError, Context, Game};
use renew_ui::kit::{ElementId, Event as UiEvent};

struct Menu {
    start: ElementId,
    mute: ElementId,
    quit: ElementId,
    /// How many times Start was clicked: the whole "simulation".
    starts: u64,
}

impl Menu {
    fn new(ctx: &mut Context) -> Result<Self, AppError> {
        let ui = &mut ctx.resources.require_mut::<UiLayer>()?.ui;
        let panel = ui.panel(ui.root());
        ui.label(panel, "Spinning Cube");
        let start = ui.button(panel, "Start");
        let mute = ui.checkbox(panel, "Mute", false);
        let quit = ui.button(panel, "Quit");
        Ok(Self {
            start,
            mute,
            quit,
            starts: 0,
        })
    }
}

impl Game for Menu {
    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        let mut quit = false;
        let mut muted = None;
        let ui = ctx.resources.require_mut::<UiLayer>()?;
        for event in ui.drain_events() {
            match event {
                UiEvent::Click(id) if id == self.start => self.starts += 1,
                UiEvent::Click(id) if id == self.quit => quit = true,
                UiEvent::Changed { id, .. } if id == self.mute => muted = Some(()),
                _ => {}
            }
        }
        if muted.is_some() {
            let on = ctx.resources.require::<UiLayer>()?.is_checked(self.mute);
            ctx.info(if on { "muted" } else { "unmuted" });
        }
        if quit {
            ctx.quit();
        }
        Ok(())
    }

    fn digest(&self, _ctx: &Context) -> u64 {
        self.starts
    }
}

fn main() -> std::process::ExitCode {
    App::new("menu")
        .title("Menu")
        .size(640, 360)
        .clear_color([0.02, 0.025, 0.04, 1.0])
        .plugin(CanvasPlugin)
        .plugin(UiPlugin)
        .main(Menu::new)
}
