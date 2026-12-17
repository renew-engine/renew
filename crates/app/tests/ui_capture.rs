//! The UI plugin painting into a capture: the painter exists with a
//! device, the game's custom draw runs for tagged elements, and the
//! resulting picture is written.

#![cfg(feature = "ui")]

use std::cell::Cell;
use std::rc::Rc;

use renew_app::plugins::{CanvasPlugin, UiLayer, UiPlugin};
use renew_app::{App, AppError, Context, Game};

struct Plain;
impl Game for Plain {}

#[test]
fn a_tagged_element_calls_the_games_custom_draw_with_its_box() {
    let path =
        std::env::temp_dir().join(format!("renew-app-ui-capture-{}.png", std::process::id()));
    let calls = Rc::new(Cell::new(Vec::<u32>::new()));
    let log = calls.clone();
    let has_painter = Rc::new(Cell::new(false));
    let painter_seen = has_painter.clone();
    let outcome = App::new("ui-capture")
        .size(64, 48)
        .shot(&path)
        .ticks(Some(2))
        .plugin(CanvasPlugin)
        .plugin(UiPlugin)
        .run_with(move |ctx: &mut Context| -> Result<Plain, AppError> {
            let layer = ctx.resources.require_mut::<UiLayer>()?;
            painter_seen.set(layer.painter().is_some());
            assert!(format!("{layer:?}").contains("has_painter"));
            let slot = layer.ui.button(layer.ui.root(), "custom");
            layer.ui.set_custom_draw(slot, Some(41));
            layer.set_custom_draw(move |tag, rect, _canvas| {
                let mut seen = log.take();
                seen.push(tag);
                assert!(rect.width() > 0.0 && rect.height() > 0.0, "{rect:?}");
                log.set(seen);
            });
            Ok(Plain)
        });
    if matches!(outcome, Err(AppError::Device { .. })) {
        assert!(
            std::env::var_os("RENEW_FRAME_STRICT").is_none(),
            "no GPU on a lane that requires one: {outcome:?}"
        );
        return;
    }
    outcome.unwrap();
    assert!(has_painter.get());
    assert!(
        calls.take().contains(&41),
        "the custom draw ran for its tag"
    );
    assert!(path.is_file());
    let _ = std::fs::remove_file(&path);
}
