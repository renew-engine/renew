//! The kit's allocation contract: once an interface is built and has
//! settled, a frame — input, update, draw into a reused list — performs
//! no heap allocation, even while hover moves between elements and
//! their state transitions run, bound values change, marked-up text is
//! set again and directions are pressed.
//!
//! One test in this file: the counting allocator is process-wide, and
//! two counting tests in one binary race.
use renew_fixed::Fixed;
use renew_memory::{CountingAllocator, counters};
use renew_ui::kit::{
    AlignItems, BakedMetrics, BindTarget, DrawList, Event, InputEvent, Interface, Layout,
    NavAction, Prop, Value, px,
};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

#[test]
#[cfg_attr(
    feature = "sanitized",
    ignore = "allocation counting is invalid under instrumented allocators"
)]
#[allow(
    clippy::too_many_lines,
    reason = "one scenario, built and measured top to bottom"
)]
fn a_settled_interface_runs_its_frames_without_allocating() {
    let mut ui = Interface::new();
    ui.set_viewport(1280, 720);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(8).padded(16)
        },
    );
    let first = ui.button(root, "First");
    let second = ui.button(root, "Second");
    ui.toggle(root, "A switch", true);
    ui.slider(root, Fixed::ZERO, Fixed::from_int(10), Fixed::from_int(4));
    ui.progress(root, Fixed::from_ratio(1, 2));
    let wrapped = ui.label(
        root,
        "Some [b]rich[/b] text that wraps over a few lines in a narrow box.",
    );
    ui.set_props(wrapped, &[Prop::Wrap(true), Prop::Width(px(160))]);
    let list = ui.virtual_list(root, 1000, Fixed::from_int(32), 1);
    ui.set_props(list, &[Prop::Width(px(300)), Prop::Height(px(200))]);
    // Things that change while the window is open: a bound label and
    // bar, and a marked-up label set again every frame.
    let reading = ui.label(root, "0");
    let bar = ui.progress(root, Fixed::ZERO);
    ui.bind(reading, "level", BindTarget::Text);
    ui.bind(bar, "level", BindTarget::Value);
    let marked = ui.label(root, "");
    let markup = "[color=#ffcc00]gold[/color] and [size=20]large[/size] [b]text[/b]";

    let frame = Fixed::from_ratio(1, 60);
    let mut draw = DrawList::default();
    let centre = |ui: &Interface, id| {
        let (x, y) = ui.rect(id).expect("solved").center();
        (
            i32::try_from(x.trunc_int()).expect("on screen"),
            i32::try_from(y.trunc_int()).expect("on screen"),
        )
    };

    // Warm-up: realise the list's rows and fill them, visit both
    // buttons so every queue and scratch buffer reaches its size, and
    // let the transitions finish.
    for round in 0..40 {
        ui.update(frame, &BakedMetrics);
        let bound: Vec<_> = ui
            .drain_events()
            .filter_map(|event| match event {
                Event::BindItem { element, index, .. } => Some((element, index)),
                _ => None,
            })
            .collect();
        for (element, index) in bound {
            ui.clear_children(element);
            ui.label(element, &format!("row {index}"));
        }
        let (x, y) = centre(&ui, if round % 2 == 0 { first } else { second });
        ui.input(InputEvent::PointerMoved { x, y });
        ui.set_text(marked, markup);
        ui.set_data("level", Value::Number(Fixed::from_ratio(round % 10, 10)));
        let action = if round % 2 == 0 {
            NavAction::Down
        } else {
            NavAction::Up
        };
        ui.input(InputEvent::Nav { action, down: true });
        ui.input(InputEvent::Nav {
            action,
            down: false,
        });
        ui.draw(&BakedMetrics, &mut draw);
    }
    let (first_at, second_at) = (centre(&ui, first), centre(&ui, second));
    // Scroll the list a little way and back so its recycling lists and
    // the hold-back list reach their working size before the window.
    let mut bound = Vec::with_capacity(64);
    for round in 0..40 {
        ui.scroll_by(
            list,
            Fixed::ZERO,
            Fixed::from_int(if round < 20 { 9 } else { -9 }),
        );
        ui.update(frame, &BakedMetrics);
        bound.clear();
        bound.extend(ui.drain_events().filter_map(|event| match event {
            Event::BindItem { element, index, .. } => Some((element, index)),
            _ => None,
        }));
        for &(element, _) in &bound {
            if ui.children(element).is_empty() {
                ui.label(element, "row");
            }
        }
    }

    let mut frames = 0u32;
    let mut rebound = 0usize;
    let mut commands = 0usize;
    let verdict = counters::quiet_window(5, || {
        for round in 0..120 {
            // Hover hops between the two buttons every tenth frame, so
            // state rules re-resolve and transitions run in the window.
            let (x, y) = if (round / 10) % 2 == 0 {
                first_at
            } else {
                second_at
            };
            ui.input(InputEvent::PointerMoved { x, y });
            // The same marked-up text set again, a bound value that
            // changes, and a direction pressed: none may allocate.
            ui.set_text(marked, markup);
            ui.set_data("level", Value::Number(Fixed::from_ratio(round % 10, 10)));
            let action = if round % 2 == 0 {
                NavAction::Down
            } else {
                NavAction::Up
            };
            ui.input(InputEvent::Nav { action, down: true });
            ui.input(InputEvent::Nav {
                action,
                down: false,
            });
            // The virtual list scrolls across row boundaries; its
            // recycled rows are refilled in place.
            ui.scroll_by(list, Fixed::ZERO, Fixed::from_int(7));
            ui.update(frame, &BakedMetrics);
            bound.clear();
            bound.extend(ui.drain_events().filter_map(|event| match event {
                Event::BindItem { element, index, .. } => Some((element, index)),
                _ => None,
            }));
            for &(element, _) in &bound {
                if let Some(label) = ui.children(element).first().copied() {
                    ui.set_plain_text(label, "row");
                }
            }
            rebound += bound.len();
            ui.draw(&BakedMetrics, &mut draw);
            frames += 1;
            commands = commands.max(draw.commands.len());
        }
    });
    assert!(frames >= 120, "the window must really run its frames");
    assert!(rebound >= 20, "and really recycle list rows: {rebound}");
    assert!(commands > 20, "and really draw: {commands} commands");
    verdict.expect("a settled interface's frames stay heap-silent");

    // A modal with nothing in it that can take focus, while keys drive:
    // looking for a place to put focus every frame must not allocate.
    let modal = ui.open_modal();
    ui.label(modal, "Saving, please wait");
    for _ in 0..20 {
        ui.input(InputEvent::Nav {
            action: NavAction::Down,
            down: true,
        });
        ui.input(InputEvent::Nav {
            action: NavAction::Down,
            down: false,
        });
        ui.update(frame, &BakedMetrics);
        ui.drain_events().for_each(drop);
        ui.draw(&BakedMetrics, &mut draw);
    }
    assert_eq!(ui.focus(), None, "the fixture's modal must have no focus");
    let verdict = counters::quiet_window(5, || {
        for _ in 0..60 {
            ui.input(InputEvent::Nav {
                action: NavAction::Down,
                down: true,
            });
            ui.input(InputEvent::Nav {
                action: NavAction::Down,
                down: false,
            });
            ui.update(frame, &BakedMetrics);
            ui.drain_events().for_each(drop);
            ui.draw(&BakedMetrics, &mut draw);
        }
    });
    verdict.expect("a modal without a focusable child stays heap-silent");
}
