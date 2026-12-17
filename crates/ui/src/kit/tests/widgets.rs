//! Behaviour tests for the widgets, data binding, draw list and the
//! fixed-point helpers that the main kit tests do not reach.

#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "test fixtures turn small generated and solved numbers into coordinates"
)]

use super::widgets::Widget;
use super::*;

fn f(value: i32) -> Fixed {
    Fixed::from_int(value)
}

fn ui_at(width: u32, height: u32) -> Interface {
    let mut ui = Interface::new();
    ui.set_viewport(width, height);
    ui
}

fn step(ui: &mut Interface) {
    ui.update(Fixed::from_ratio(1, 60), &BakedMetrics);
}

fn center(ui: &Interface, id: ElementId) -> (i32, i32) {
    let (x, y) = ui.rect(id).expect("solved").center();
    (x.trunc_int() as i32, y.trunc_int() as i32)
}

fn click(ui: &mut Interface, x: i32, y: i32) {
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
}

fn key(ui: &mut Interface, key: Key, mods: Mods) {
    ui.input(InputEvent::Key {
        key,
        down: true,
        mods,
    });
    ui.input(InputEvent::Key {
        key,
        down: false,
        mods,
    });
}

fn nav(ui: &mut Interface, action: NavAction) {
    ui.input(InputEvent::Nav { action, down: true });
    ui.input(InputEvent::Nav {
        action,
        down: false,
    });
}

const NONE: Mods = Mods {
    shift: false,
    ctrl: false,
    alt: false,
};
const SHIFT: Mods = Mods {
    shift: true,
    ctrl: false,
    alt: false,
};
#[allow(dead_code)]
const CTRL: Mods = Mods {
    shift: false,
    ctrl: true,
    alt: false,
};

fn drawn(ui: &Interface) -> DrawList {
    let mut list = DrawList::default();
    ui.draw(&BakedMetrics, &mut list);
    list
}

fn drawn_text(list: &DrawList) -> Vec<String> {
    list.commands
        .iter()
        .filter_map(|command| match command {
            DrawCmd::Text { text, .. } => Some(list.text_of(text).to_owned()),
            _ => None,
        })
        .collect()
}

fn events(ui: &mut Interface) -> Vec<Event> {
    ui.drain_events().collect()
}

// ----- fixed-point helpers ------------------------------------------

#[test]
fn log2_and_exp2_invert_each_other_across_the_range() {
    assert_eq!(fx::log2(Fixed::ZERO), Fixed::ZERO);
    assert_eq!(fx::log2(-f(4)), Fixed::ZERO);
    assert_eq!(fx::log2(f(8)), f(3));
    // Above 2^14 the mantissa is shifted down, below it shifted up.
    assert_eq!(fx::log2(f(32768)), f(15));
    let big = fx::log2(f(20000));
    assert!((big - Fixed::from_ratio(14288, 1000)).abs() < Fixed::from_ratio(1, 100));
    let small = fx::log2(Fixed::from_ratio(1, 4));
    assert_eq!(small, -f(2));

    assert_eq!(fx::exp2(f(46)), Fixed::MAX, "saturates high");
    assert_eq!(fx::exp2(-f(18)), Fixed::ZERO, "underflows to zero");
    assert_eq!(fx::exp2(f(3)), f(8));
    // A whole part above 14 shifts the mantissa left instead of right.
    assert_eq!(fx::exp2(f(20)), f(1 << 20));
    let half = fx::exp2(Fixed::from_ratio(1, 2));
    assert!((half - Fixed::from_ratio(14142, 10000)).abs() < Fixed::from_ratio(1, 1000));
}

// ----- values -------------------------------------------------------

#[test]
fn values_convert_to_numbers_truths_and_text() {
    assert_eq!(Value::Bool(true).number(), Some(Fixed::ONE));
    assert_eq!(Value::Bool(false).number(), Some(Fixed::ZERO));
    assert_eq!(Value::Text("x".into()).number(), None);
    assert_eq!(Value::Int(i64::MAX).number(), Some(f(i32::MAX)));
    assert_eq!(Value::Int(i64::MIN).number(), Some(f(i32::MIN)));

    assert_eq!(Value::Number(f(2)).truth(), Some(true));
    assert_eq!(Value::Number(Fixed::ZERO).truth(), Some(false));
    assert_eq!(Value::Int(0).truth(), Some(false));
    assert_eq!(Value::Int(-3).truth(), Some(true));
    assert_eq!(Value::None.truth(), None);

    assert_eq!(Value::None.to_text(), "");
    assert_eq!(Value::Bool(true).to_text(), "On");
    assert_eq!(Value::Bool(false).to_text(), "Off");
    assert_eq!(Value::Int(-7).to_text(), "-7");
    assert_eq!(Value::Text("hi".into()).to_text(), "hi");
    assert_eq!(Value::Number(f(3)).to_text(), "3");
    assert_eq!(Value::Number(Fixed::from_ratio(5, 2)).to_text(), "2.5");
    assert_eq!(
        Value::Number(Fixed::from_ratio(-157, 100)).to_text(),
        "-1.57"
    );
    let mut ui = Interface::new();
    let id = ui.add(ui.root());
    assert_eq!(Value::Element(id).to_text(), format!("#{}", id.index()));
}

#[test]
fn bindings_follow_the_data_and_can_be_removed() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let label = ui.label(root, "x");
    // Data written before the bind is applied on the next update.
    ui.set_data("score", Value::Int(12));
    ui.bind(label, "score", BindTarget::Text);
    step(&mut ui);
    assert_eq!(ui.text(label), Some("12"));

    // Writing the same value again does not mark the key dirty.
    ui.set_text(label, "stale");
    ui.set_data("score", Value::Int(12));
    step(&mut ui);
    assert_eq!(ui.text(label), Some("stale"));

    ui.set_data("score", Value::Int(13));
    step(&mut ui);
    assert_eq!(ui.text(label), Some("13"));

    ui.unbind(label);
    ui.set_data("score", Value::Int(14));
    step(&mut ui);
    assert_eq!(
        ui.text(label),
        Some("13"),
        "an unbound element is left alone"
    );
    assert_eq!(ui.data("score"), Some(&Value::Int(14)));
    assert_eq!(ui.data("missing"), None);

    // A dead element cannot be bound.
    let gone = ui.label(root, "gone");
    ui.remove(gone);
    ui.bind(gone, "score", BindTarget::Text);
    step(&mut ui);
}

#[test]
fn every_bind_target_drives_its_part_of_the_element() {
    let mut ui = ui_at(400, 400);
    let root = ui.root();
    let tabs = ui.tabs(root);
    ui.tab(tabs, "a");
    ui.tab(tabs, "b");
    let panel = ui.panel(root);
    let image = ui.image(root, Image::solid(Color::WHITE));
    let input = ui.text_input(root, "name");
    ui.bind(tabs, "tab", BindTarget::Selected);
    ui.bind(panel, "show", BindTarget::Visible);
    ui.bind(panel, "on", BindTarget::Enabled);
    ui.bind(image, "fill", BindTarget::FillAmount);
    ui.bind(input, "name", BindTarget::Input);
    ui.set_data("tab", Value::Int(1));
    ui.set_data("show", Value::Bool(false));
    ui.set_data("on", Value::Bool(false));
    ui.set_data("fill", Value::Number(Fixed::from_ratio(1, 4)));
    ui.set_data("name", Value::Text("Ada".into()));
    step(&mut ui);
    assert_eq!(ui.selected(tabs), Some(1));
    assert!(!ui.is_visible(panel));
    assert!(!ui.is_enabled(panel));
    assert_eq!(
        ui.image_mut(image).unwrap().fill,
        ImageFill::Horizontal {
            amount: Fixed::from_ratio(1, 4),
            from_right: false
        }
    );
    assert_eq!(ui.input_text(input), "Ada");

    // The amount is clamped, and each fill shape keeps its own shape.
    for fill in [
        ImageFill::Horizontal {
            amount: Fixed::ZERO,
            from_right: true,
        },
        ImageFill::Vertical {
            amount: Fixed::ZERO,
            from_top: true,
        },
        ImageFill::Radial {
            amount: Fixed::ZERO,
            start: Angle::QUARTER,
            clockwise: true,
        },
    ] {
        ui.image_mut(image).unwrap().fill = fill;
        ui.set_data("fill", Value::Number(f(5)));
        step(&mut ui);
        let shown = ui.image_mut(image).unwrap().fill;
        let expected = match fill {
            ImageFill::Horizontal { from_right, .. } => ImageFill::Horizontal {
                amount: Fixed::ONE,
                from_right,
            },
            ImageFill::Vertical { from_top, .. } => ImageFill::Vertical {
                amount: Fixed::ONE,
                from_top,
            },
            ImageFill::Radial {
                start, clockwise, ..
            } => ImageFill::Radial {
                amount: Fixed::ONE,
                start,
                clockwise,
            },
            ImageFill::Full => unreachable!(),
        };
        assert_eq!(shown, expected);
        ui.set_data("fill", Value::Number(Fixed::ZERO));
        step(&mut ui);
    }

    // A value of the wrong kind leaves a text field alone.
    ui.set_data("name", Value::Int(5));
    step(&mut ui);
    assert_eq!(ui.input_text(input), "Ada");
}

#[test]
fn a_widget_changed_by_hand_writes_back_and_updates_siblings() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let slider = ui.slider(root, Fixed::ZERO, f(10), Fixed::ZERO);
    let readout = ui.label(root, "");
    ui.bind(slider, "volume", BindTarget::Value);
    ui.bind(readout, "volume", BindTarget::Text);
    step(&mut ui);
    ui.activate(slider);
    // Drive the slider through the keyboard so `changed` fires with a Number.
    ui.set_focus(Some(slider));
    nav(&mut ui, NavAction::Right);
    step(&mut ui);
    assert_eq!(ui.take_changed_data(), vec!["volume".to_owned()]);
    assert_eq!(ui.take_changed_data(), Vec::<String>::new());
    let now = ui.value(slider).unwrap();
    assert!(now > Fixed::ZERO);
    assert_eq!(ui.data("volume"), Some(&Value::Number(now)));
    assert_eq!(
        ui.text(readout),
        Some(Value::Number(now).to_text().as_str())
    );
    assert!(events(&mut ui).iter().any(
        |event| matches!(event, Event::Changed { id, value: Value::Number(_) } if *id == slider)
    ));

    // Every value kind folds into the replay record without failing.
    for value in [
        Value::None,
        Value::Bool(true),
        Value::Int(-1),
        Value::Text("abc".into()),
        Value::Element(readout),
    ] {
        ui.changed(slider, value.clone());
        assert!(events(&mut ui).contains(&Event::Changed { id: slider, value }));
    }
}

// ----- adopt --------------------------------------------------------

#[test]
fn adopted_nodes_keep_their_alignment() {
    use crate::{Align, Size, Style, Ui, UiLimits};
    let mut tree = Ui::new(UiLimits { nodes: 4 });
    let root = tree.root();
    let centred = tree.insert(root).unwrap();
    tree.set_style(
        centred,
        Style {
            width: Size::Px(f(10)),
            justify: Align::Center,
            align_cross: Align::Center,
            ..Style::default()
        },
    );
    let ended = tree.insert(root).unwrap();
    tree.set_style(
        ended,
        Style {
            width: Size::Px(f(10)),
            justify: Align::End,
            align_cross: Align::End,
            ..Style::default()
        },
    );
    let mut ui = ui_at(100, 100);
    let host = ui.root();
    let pairs = ui.adopt(host, &tree);
    assert_eq!(pairs.len(), 3);
    let layout = |node| {
        let (_, element) = pairs.iter().find(|pair| pair.0 == node).unwrap();
        ui.layout(*element).unwrap().clone()
    };
    assert_eq!(layout(centred).justify, Justify::Center);
    assert_eq!(layout(centred).align, AlignItems::Center);
    assert_eq!(layout(ended).justify, Justify::End);
    assert_eq!(layout(ended).align, AlignItems::End);
}

// ----- types --------------------------------------------------------

#[test]
fn gradient_blends_switch_axis_halfway() {
    let red = Color::rgba(255, 0, 0, 255);
    let blue = Color::rgba(0, 0, 255, 255);
    let a = Fill::vertical(red, blue);
    let b = Fill::horizontal(blue, red);
    let early = a.lerp(b, Fixed::from_ratio(1, 4));
    let late = a.lerp(b, Fixed::from_ratio(3, 4));
    let angle = |fill: Fill| match fill {
        Fill::Linear { angle, .. } => angle,
        _ => panic!("a gradient"),
    };
    assert_eq!(angle(early), Angle::ZERO);
    assert_eq!(angle(late), Angle::QUARTER);
}

#[test]
fn transforms_default_to_identity_and_images_take_builders() {
    assert_eq!(Transform2::default(), Transform2::IDENTITY);
    let borders = Edges::all(f(3));
    let tint = Color::rgba(10, 20, 30, 255);
    let image = Image::new(ImageId(4), 16, 16).sliced(borders).tinted(tint);
    assert_eq!(image.slice, Some(borders));
    assert_eq!(image.tint, tint);
    assert_eq!(image.id, ImageId(4));
}

// ----- the draw list ------------------------------------------------

#[test]
fn a_custom_draw_element_emits_its_tag_inside_its_rect() {
    let mut ui = ui_at(200, 200);
    let root = ui.root();
    let id = ui.add_layout(root, Layout::default().sized(50, 40));
    ui.set_custom_draw(id, Some(77));
    step(&mut ui);
    let list = drawn(&ui);
    let found = list.commands.iter().find_map(|command| match command {
        DrawCmd::Custom { tag, rect, element } => Some((*tag, *rect, *element)),
        _ => None,
    });
    let (tag, rect, element) = found.expect("a custom command");
    assert_eq!((tag, element), (77, id));
    assert_eq!((rect.width, rect.height), (f(50), f(40)));
}

#[test]
fn a_focused_text_field_draws_its_selection_and_a_blinking_caret() {
    let mut ui = ui_at(300, 100);
    let root = ui.root();
    let input = ui.text_input(root, "name");
    step(&mut ui);
    let (x, y) = center(&ui, input);
    click(&mut ui, x, y);
    for ch in "hello".chars() {
        ui.input(InputEvent::Text(ch));
    }
    step(&mut ui);
    let tint = ui.tokens.primary.with_alpha(110);
    let selections = |list: &DrawList| {
        list.commands
            .iter()
            .filter(
                |c| matches!(c, DrawCmd::Plate { fill: Fill::Solid(color), .. } if *color == tint),
            )
            .count()
    };
    let caret_color = ui.tokens.text;
    let carets = |list: &DrawList| {
        list.commands
            .iter()
            .filter(|c| matches!(c, DrawCmd::Plate { fill: Fill::Solid(color), radius, .. } if *color == caret_color && *radius == Corners::ZERO))
            .count()
    };
    let list = drawn(&ui);
    assert_eq!(selections(&list), 0, "nothing selected yet");
    assert_eq!(carets(&list), 1, "the caret is solid while editing");

    key(&mut ui, Key::Left, SHIFT);
    key(&mut ui, Key::Left, SHIFT);
    step(&mut ui);
    assert_eq!(selections(&drawn(&ui)), 1);
    assert_eq!(ui.input_selection(input), Some(3..5));

    // After a second without edits the caret blinks: on for the first
    // half of each second, off for the second half.
    for _ in 0..90 {
        step(&mut ui);
    }
    assert_eq!(carets(&drawn(&ui)), 0, "the caret is in its off phase");
    for _ in 0..30 {
        step(&mut ui);
    }
    assert_eq!(carets(&drawn(&ui)), 1, "and back on");
}

#[test]
fn typewriter_reveal_cuts_runs_and_the_ellipsis_waits_for_the_end() {
    let mut ui = ui_at(400, 200);
    let root = ui.root();
    let plain = ui.label_plain(root, "hello world");
    ui.set_text_reveal(plain, Some(5));
    step(&mut ui);
    assert_eq!(drawn_text(&drawn(&ui)), vec!["hello".to_owned()]);

    // A marked-up run is cut in the middle of its own span.
    let marked = ui.label(root, "ab[b]cdef[/b]gh");
    ui.set_text_reveal(marked, Some(4));
    step(&mut ui);
    let shown = drawn_text(&drawn(&ui));
    assert!(shown.contains(&"ab".to_owned()), "{shown:?}");
    assert!(shown.contains(&"cd".to_owned()), "{shown:?}");
    assert!(!shown.iter().any(|s| s.contains('g')), "{shown:?}");

    // Underlined text revealed halfway underlines only the shown part.
    let rule = ui.label(root, "[u]abcdef[/u]");
    ui.set_text_reveal(rule, Some(3));
    step(&mut ui);
    let list = drawn(&ui);
    assert!(drawn_text(&list).contains(&"abc".to_owned()));

    // A one-line label too wide for its box ends in an ellipsis once the
    // reveal has caught up with the line, and not before.
    let narrow = ui.add_layout(root, Layout::default().sized(40, 20));
    let text = ui.label_plain(narrow, "a very long caption indeed");
    ui.set_prop(text, Prop::Ellipsis(true));
    if let Some(layout) = ui.layout_mut(text) {
        layout.width = px(40);
    }
    step(&mut ui);
    assert!(drawn_text(&drawn(&ui)).iter().any(|s| s == "..."));
    ui.set_text_reveal(text, Some(0));
    step(&mut ui);
    assert!(!drawn_text(&drawn(&ui)).iter().any(|s| s == "..."));
}

// ----- scrolling ----------------------------------------------------

fn scroller_with_content(ui: &mut Interface, axis: Axis, width: i32, height: i32) -> ElementId {
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column()
        },
    );
    let scroll = ui.scroll_view(root);
    ui.set_props(scroll, &[Prop::Width(px(100)), Prop::Height(px(100))]);
    if let Some(layout) = ui.layout_mut(scroll) {
        layout.axis = axis;
        layout.shrink = None;
    }
    let content = ui.add_layout(scroll, Layout::default().sized(width, height));
    ui.set_hit_mode(content, HitMode::Pass);
    step(ui);
    scroll
}

#[test]
fn the_horizontal_scroll_bar_drags_the_thumb_and_jumps_on_the_track() {
    let mut ui = ui_at(300, 300);
    let scroll = scroller_with_content(&mut ui, Axis::Row, 400, 100);
    let index = ui.idx(scroll).unwrap();
    let (vertical, horizontal) = ui.scroll_bars(index);
    assert!(
        vertical.is_none(),
        "the content is not taller than the view"
    );
    let thumb = horizontal.expect("wider content has a bar");

    // Pressing on the thumb keeps the grab point and drags with it.
    let (tx, ty) = (
        thumb.center().0.trunc_int() as i32,
        thumb.center().1.trunc_int() as i32,
    );
    ui.input(InputEvent::PointerMoved { x: tx, y: ty });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved { x: tx + 20, y: ty });
    let dragged = ui.scroll_offset(scroll).0;
    assert!(dragged > Fixed::ZERO, "the view followed the thumb");
    ui.input(InputEvent::PointerUp(PointerButton::Primary));

    // Pressing on the empty track jumps the thumb's middle to the pointer.
    let (_, horizontal) = ui.scroll_bars(index);
    let thumb = horizontal.unwrap();
    let before = ui.scroll_offset(scroll).0;
    let x = (thumb.right().trunc_int() as i32 + 8).min(94);
    ui.input(InputEvent::PointerMoved { x, y: ty });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    assert!(ui.scroll_offset(scroll).0 > before);
    // Moving the pointer back left pulls the content back with it.
    ui.input(InputEvent::PointerMoved { x: 5, y: ty });
    assert_eq!(ui.scroll_offset(scroll).0, Fixed::ZERO);
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
}

#[test]
fn the_wheel_and_page_keys_scroll_the_hovered_view() {
    let mut ui = ui_at(300, 300);
    let scroll = scroller_with_content(&mut ui, Axis::Column, 100, 500);
    // Nothing hovered: the wheel does nothing.
    ui.input(InputEvent::PointerLeft);
    ui.input(InputEvent::Wheel {
        dx: Fixed::ZERO,
        dy: Fixed::ONE,
    });
    assert_eq!(ui.scroll_offset(scroll), (Fixed::ZERO, Fixed::ZERO));

    ui.input(InputEvent::PointerMoved { x: 50, y: 40 });
    ui.input(InputEvent::Wheel {
        dx: Fixed::ZERO,
        dy: Fixed::ONE,
    });
    assert!(ui.scroll_offset(scroll).1 > Fixed::ZERO);
    // Wheeling against the start edge leaves the view where it is.
    ui.input(InputEvent::Wheel {
        dx: Fixed::ZERO,
        dy: -f(1000),
    });
    assert_eq!(ui.scroll_offset(scroll).1, Fixed::ZERO);

    key(&mut ui, Key::PageDown, NONE);
    let page = ui.scroll_offset(scroll).1;
    assert!(
        (page - f(90)).abs() < Fixed::from_ratio(1, 100),
        "a page is nine tenths of the view: {page:?}"
    );
    key(&mut ui, Key::PageUp, NONE);
    assert_eq!(ui.scroll_offset(scroll).1, Fixed::ZERO);
    key(&mut ui, Key::End, NONE);
    assert_eq!(ui.scroll_offset(scroll).1, ui.scroll_limit(scroll).1);
    key(&mut ui, Key::Home, NONE);
    assert_eq!(ui.scroll_offset(scroll).1, Fixed::ZERO);
    // A view nothing is over or focused in ignores page keys.
    ui.input(InputEvent::PointerLeft);
    ui.set_focus(None);
    key(&mut ui, Key::End, NONE);
    assert_eq!(ui.scroll_offset(scroll).1, Fixed::ZERO);
}

#[test]
fn a_fast_fling_coasts_into_the_end_and_stops_there() {
    for axis in [Axis::Row, Axis::Column] {
        let (w, h) = if axis == Axis::Row {
            (300, 100)
        } else {
            (100, 300)
        };
        let mut ui = ui_at(300, 300);
        let scroll = scroller_with_content(&mut ui, axis, w, h);
        let limit = ui.scroll_limit(scroll);
        let along = |(x, y): (Fixed, Fixed)| if axis == Axis::Row { x } else { y };
        assert_eq!(along(limit), f(200));
        let at = |n: i32| {
            if axis == Axis::Row { (n, 50) } else { (50, n) }
        };
        let (x, y) = at(90);
        ui.input(InputEvent::PointerMoved { x, y });
        ui.input(InputEvent::PointerDown(PointerButton::Primary));
        // A drag that is updated with no time passing leaves the speed alone.
        let (x, y) = at(60);
        ui.input(InputEvent::PointerMoved { x, y });
        ui.update(Fixed::ZERO, &BakedMetrics);
        for n in [40, 20, 5] {
            let (x, y) = at(n);
            ui.input(InputEvent::PointerMoved { x, y });
            step(&mut ui);
        }
        ui.input(InputEvent::PointerUp(PointerButton::Primary));
        for _ in 0..200 {
            step(&mut ui);
        }
        let rest = ui.scroll_offset(scroll);
        assert!(along(rest) > f(80), "{rest:?}");
        for _ in 0..30 {
            step(&mut ui);
        }
        assert_eq!(ui.scroll_offset(scroll), rest, "and it has stopped");

        // Flung against the far end, the view stops dead instead of creeping.
        ui.scroll_to(scroll, limit.0 - f(1), limit.1 - f(1));
        let (x, y) = at(90);
        ui.input(InputEvent::PointerMoved { x, y });
        ui.input(InputEvent::PointerDown(PointerButton::Primary));
        for n in [60, 30, 5] {
            let (x, y) = at(n);
            ui.input(InputEvent::PointerMoved { x, y });
            step(&mut ui);
        }
        ui.input(InputEvent::PointerUp(PointerButton::Primary));
        step(&mut ui);
        step(&mut ui);
        assert_eq!(along(ui.scroll_offset(scroll)), f(200));
    }
}

#[test]
fn scroll_to_item_brings_a_row_into_view_from_either_side() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let list = ui.virtual_list(root, 100, f(20), 2);
    ui.set_props(list, &[Prop::Width(px(200)), Prop::Height(px(100))]);
    step(&mut ui);
    // Item 60 sits on row 30, 600 pixels down, below the view.
    ui.scroll_to_item(list, 60);
    assert_eq!(
        ui.scroll_offset(list).1,
        f(520),
        "its bottom meets the view's"
    );
    // Item 0 is above the new view: its top moves to the view's.
    ui.scroll_to_item(list, 0);
    assert_eq!(ui.scroll_offset(list).1, Fixed::ZERO);
    // Already visible: nothing moves.
    ui.scroll_to_item(list, 3);
    assert_eq!(ui.scroll_offset(list).1, Fixed::ZERO);
    // Not a virtual list, or not an element: nothing happens either.
    let plain = ui.scroll_view(root);
    ui.scroll_to_item(plain, 5);
    let gone = ui.add(root);
    ui.remove(gone);
    ui.scroll_to_item(gone, 5);
    ui.scroll_to(gone, f(1), f(1));
    assert_eq!(ui.scroll_limit(gone), (Fixed::ZERO, Fixed::ZERO));
}

// ----- tabs, selectors, menus -------------------------------------

fn tab_headers(ui: &Interface, tabs: ElementId) -> Vec<ElementId> {
    let Some(Widget::Tabs { bar, .. }) = ui.el(tabs).map(|el| el.widget.clone()) else {
        panic!("not a tab set");
    };
    ui.children(bar).to_vec()
}

#[test]
fn tabs_cycle_and_wrap_and_only_report_real_changes() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let tabs = ui.tabs(root);
    let lone = ui.tabs(root);
    ui.tab(lone, "only");
    let pages: Vec<_> = ["a", "b", "c"].iter().map(|t| ui.tab(tabs, t)).collect();
    step(&mut ui);
    assert_eq!(ui.selected(tabs), Some(0));
    assert!(ui.is_visible(pages[0]) && !ui.is_visible(pages[1]));

    ui.cycle_tab(tabs, true);
    assert_eq!(ui.selected(tabs), Some(1));
    assert!(ui.is_visible(pages[1]) && !ui.is_visible(pages[0]));
    ui.cycle_tab(tabs, false);
    ui.cycle_tab(tabs, false);
    assert_eq!(
        ui.selected(tabs),
        Some(2),
        "back from the first wraps to the last"
    );
    ui.cycle_tab(tabs, true);
    assert_eq!(
        ui.selected(tabs),
        Some(0),
        "forward from the last wraps to the first"
    );
    assert!(events(&mut ui).contains(&Event::Changed {
        id: tabs,
        value: Value::Int(2)
    }));

    // A single tab, a non-tab and a missing element have nothing to cycle.
    ui.cycle_tab(lone, true);
    assert_eq!(ui.selected(lone), Some(0));
    ui.cycle_tab(root, true);
    assert_eq!(events(&mut ui), Vec::new());

    // Activating the selected header changes nothing; another one does.
    let headers = tab_headers(&ui, tabs);
    ui.activate(headers[0]);
    assert_eq!(events(&mut ui), Vec::new());
    ui.activate(headers[2]);
    assert_eq!(ui.selected(tabs), Some(2));
    assert_ne!(events(&mut ui), Vec::new());

    // Adding a tab to something that is not a tab set makes a plain child.
    let page = ui.tab(root, "x");
    assert_eq!(ui.parent(page), Some(root));
}

#[test]
fn selectors_step_both_ways_and_ignore_what_cannot_step() {
    let mut ui = ui_at(400, 200);
    let root = ui.root();
    let selector = ui.selector(root, &["low", "mid", "high"], 0);
    let single = ui.selector(root, &["one"], 0);
    let plain = ui.label(root, "x");
    step(&mut ui);
    ui.step_selector(selector, false);
    assert_eq!(ui.selected(selector), Some(2), "back from the first wraps");
    ui.step_selector(selector, true);
    assert_eq!(ui.selected(selector), Some(0));
    ui.step_selector(single, true);
    assert_eq!(ui.selected(single), Some(0));
    ui.step_selector(plain, true);
    assert_eq!(ui.selected(plain), None);

    // The keyboard steps a focused selector; other directions fall through.
    ui.set_focus(Some(selector));
    nav(&mut ui, NavAction::Right);
    assert_eq!(ui.selected(selector), Some(1));
    nav(&mut ui, NavAction::Left);
    assert_eq!(ui.selected(selector), Some(0));
    assert!(!ui.widget_nav(NavAction::Up));
}

#[test]
fn a_radio_group_keeps_one_choice_and_reports_each_change() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let a = ui.radio(root, "a", 1, true);
    let b = ui.radio(root, "b", 1, false);
    let other = ui.radio(root, "c", 2, true);
    assert_eq!(ui.radio_selected(1), Some(a));
    assert_eq!(ui.radio_selected(3), None);
    ui.activate(b);
    assert!(ui.is_checked(b) && !ui.is_checked(a) && ui.is_checked(other));
    let seen = events(&mut ui);
    assert!(seen.contains(&Event::Changed {
        id: a,
        value: Value::Bool(false)
    }));
    assert!(seen.contains(&Event::Changed {
        id: b,
        value: Value::Bool(true)
    }));
    // Choosing the one already chosen reports nothing.
    ui.activate(b);
    assert_eq!(events(&mut ui), Vec::new());
}

#[test]
fn a_dropdown_opens_below_or_above_and_reports_only_new_choices() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            justify: Justify::End,
            align: AlignItems::Start,
            ..Layout::column()
        },
    );
    let dropdown = ui.dropdown(root, &["a", "b", "c", "d", "e", "f", "g", "h"], 1);
    step(&mut ui);
    let face = ui.rect(dropdown).unwrap();
    let (x, y) = center(&ui, dropdown);
    click(&mut ui, x, y);
    step(&mut ui);
    let (_, popup) = ui.open_dropdown.expect("opened");
    let placed = ui.rect(popup).unwrap();
    assert!(
        placed.bottom() <= face.y,
        "no room below, so it opens upward"
    );
    // Pressing the face again closes it.
    ui.activate(dropdown);
    assert!(ui.open_dropdown.is_none());

    ui.activate(dropdown);
    step(&mut ui);
    let (_, popup) = ui.open_dropdown.unwrap();
    let items = ui.children(popup).to_vec();
    // The one already selected closes the list without a report.
    ui.activate(items[1]);
    assert!(ui.open_dropdown.is_none());
    assert!(
        !events(&mut ui)
            .iter()
            .any(|e| matches!(e, Event::Changed { .. }))
    );
    ui.activate(dropdown);
    step(&mut ui);
    let (_, popup) = ui.open_dropdown.unwrap();
    let items = ui.children(popup).to_vec();
    ui.activate(items[4]);
    assert_eq!(ui.selected(dropdown), Some(4));
    assert!(events(&mut ui).contains(&Event::Changed {
        id: dropdown,
        value: Value::Int(4)
    }));
    // The face shows the choice.
    assert_eq!(ui.kind(dropdown), WidgetKind::Dropdown);
}

#[test]
fn a_popup_menu_reports_every_choice_and_cancel_dismisses_it() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let before = ui.button(root, "before");
    ui.set_focus(Some(before));
    let menu = ui.popup_menu(f(390), f(290), &["copy", "paste"]);
    step(&mut ui);
    let items = ui.children(menu).to_vec();
    assert_eq!(items.len(), 2);
    let rect = ui.rect(menu).unwrap();
    assert!(
        rect.right() <= f(400) && rect.bottom() <= f(300),
        "kept on screen"
    );
    ui.activate(items[1]);
    assert!(ui.open_dropdown.is_none());
    for _ in 0..2 {
        ui.activate(items[1]);
    }
    let seen = events(&mut ui);
    assert!(seen.contains(&Event::Changed {
        id: menu,
        value: Value::Int(1)
    }));
    assert_eq!(ui.focus(), Some(before), "focus went back to where it was");

    // Cancel closes an open menu without a report.
    let menu = ui.popup_menu(f(10), f(10), &["x"]);
    nav(&mut ui, NavAction::Cancel);
    assert!(ui.open_dropdown.is_none() && !ui.is_live(menu));
    assert!(
        !events(&mut ui)
            .iter()
            .any(|e| matches!(e, Event::Changed { .. }))
    );
    // With nothing open, Cancel is reported to the game.
    nav(&mut ui, NavAction::Cancel);
    assert!(events(&mut ui).contains(&Event::Cancel));
}

// ----- lists, grids and trees --------------------------------------

#[test]
fn a_grid_list_moves_focus_by_cells_and_realises_rows_on_demand() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let list = ui.virtual_list(root, 90, f(30), 3);
    ui.set_props(list, &[Prop::Width(px(300)), Prop::Height(px(90))]);
    ui.set_virtual_cells(list, f(4), Some(f(90)));
    // A negative gap is no gap; a missing list is ignored.
    ui.set_virtual_cells(list, -f(4), Some(f(90)));
    ui.set_virtual_cells(root, f(4), None);
    step(&mut ui);
    let slots = ui.children(list).to_vec();
    assert_ne!(slots, Vec::new());
    let first = slots
        .iter()
        .copied()
        .find(|s| ui.item_index(*s) == Some(0))
        .unwrap();
    ui.set_focus(Some(first));

    nav(&mut ui, NavAction::Right);
    assert_eq!(ui.focus().and_then(|id| ui.item_index(id)), Some(1));
    nav(&mut ui, NavAction::Left);
    assert_eq!(ui.focus().and_then(|id| ui.item_index(id)), Some(0));
    // The left edge of a row has nothing to its left, the top nothing above.
    assert!(!ui.widget_nav(NavAction::Left));
    assert!(!ui.widget_nav(NavAction::Up));
    nav(&mut ui, NavAction::Right);
    nav(&mut ui, NavAction::Right);
    assert!(
        !ui.widget_nav(NavAction::Right),
        "the row ends at column three"
    );
    assert!(!ui.widget_nav(NavAction::Next));

    // Walking down past what is realised scrolls the next row in and
    // focuses it once it exists.
    for _ in 0..6 {
        nav(&mut ui, NavAction::Down);
        step(&mut ui);
        step(&mut ui);
    }
    let focused = ui.focus().and_then(|id| ui.item_index(id));
    assert_eq!(focused, Some(20), "six rows of three down from item two");
    assert!(ui.scroll_offset(list).1 > Fixed::ZERO);

    // Choosing a row selects its item and reports it.
    events(&mut ui);
    let slot = ui.focus().unwrap();
    ui.activate(slot);
    assert_eq!(ui.selected(list), Some(20));
    let seen = events(&mut ui);
    assert!(seen.contains(&Event::Changed {
        id: list,
        value: Value::Int(20)
    }));
    assert!(seen.contains(&Event::Click(slot)));
    // Choosing it again is a click only.
    ui.activate(slot);
    let seen = events(&mut ui);
    assert!(seen.contains(&Event::Click(slot)));
    assert!(!seen.iter().any(|e| matches!(e, Event::Changed { .. })));

    // Selecting by index marks exactly the realised slot of that item,
    // and the mark follows the item when rows are rebound.
    ui.set_selected(list, 21);
    let marked: Vec<_> = ui
        .children(list)
        .iter()
        .copied()
        .filter(|s| ui.state(*s).contains(State::SELECTED))
        .collect();
    assert_eq!(marked.len(), 1);
    assert_eq!(ui.item_index(marked[0]), Some(21));
    ui.set_virtual_count(list, 30);
    ui.refresh_virtual(list);
    ui.refresh_virtual(root);
    step(&mut ui);
    step(&mut ui);
    assert!(ui.scroll_limit(list).1 > Fixed::ZERO);
}

#[test]
fn a_tree_expands_selects_and_navigates_by_arrows() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let tree = ui.tree(root);
    let parent = ui.tree_item(tree, "parent");
    let Widget::TreeItem { body, .. } = ui.el(parent).unwrap().widget.clone() else {
        panic!("a tree row")
    };
    let child = ui.tree_item(parent, "child");
    let leaf = ui.tree_item(tree, "leaf");
    step(&mut ui);
    assert_eq!(ui.tree_selected(tree), None);
    assert_eq!(ui.tree_selected(root), None, "not a tree");

    // A leaf has no arrow to turn, and a non-row cannot expand.
    ui.set_expanded(leaf, true);
    ui.set_expanded(root, true);
    ui.set_expanded(parent, true);
    assert!(ui.is_visible(body));
    ui.set_expanded(parent, false);
    assert!(!ui.is_visible(body));

    // Right opens a closed row with children; a leaf ignores it.
    ui.set_focus(Some(parent));
    nav(&mut ui, NavAction::Right);
    assert!(ui.is_visible(body));
    ui.set_focus(Some(leaf));
    assert!(!ui.widget_nav(NavAction::Right));

    // Choosing rows moves the selection and clears the old mark.
    ui.activate(child);
    assert_eq!(ui.tree_selected(tree), Some(child));
    ui.activate(leaf);
    assert_eq!(ui.tree_selected(tree), Some(leaf));
    assert!(!ui.state(child).contains(State::SELECTED) && ui.state(leaf).contains(State::SELECTED));
    assert!(events(&mut ui).contains(&Event::Changed {
        id: tree,
        value: Value::Element(leaf)
    }));
    // Activating a row with children toggles it and keeps the selection logic.
    ui.activate(parent);
    assert!(!ui.is_visible(body));
    assert_eq!(ui.tree_selected(tree), Some(parent));
    ui.remove(parent);
    assert_eq!(
        ui.tree_selected(tree),
        None,
        "a removed row is no longer selected"
    );
}

// ----- text fields --------------------------------------------------

fn focused_field(ui: &mut Interface) -> ElementId {
    let root = ui.root();
    let input = ui.text_input(root, "name");
    step(ui);
    let (x, y) = center(ui, input);
    click(ui, x, y);
    step(ui);
    assert_eq!(ui.focus(), Some(input));
    input
}

fn type_text(ui: &mut Interface, text: &str) {
    for ch in text.chars() {
        ui.input(InputEvent::Text(ch));
    }
}

#[test]
fn text_keys_move_the_caret_by_whole_characters_and_collapse_selections() {
    let mut ui = ui_at(300, 100);
    let input = focused_field(&mut ui);
    type_text(&mut ui, "héllo");
    assert_eq!(ui.input_text(input), "héllo");
    assert_eq!(
        ui.input_selection(input),
        Some(6..6),
        "six bytes, caret at the end"
    );

    key(&mut ui, Key::Left, NONE);
    assert_eq!(ui.input_selection(input), Some(5..5));
    key(&mut ui, Key::Home, NONE);
    assert_eq!(ui.input_selection(input), Some(0..0));
    key(&mut ui, Key::Right, NONE);
    key(&mut ui, Key::Right, NONE);
    assert_eq!(
        ui.input_selection(input),
        Some(3..3),
        "é is one step of two bytes"
    );

    // Shift extends; a plain arrow then collapses to the matching edge.
    key(&mut ui, Key::Left, SHIFT);
    assert_eq!(ui.input_selection(input), Some(1..3));
    key(&mut ui, Key::Left, NONE);
    assert_eq!(ui.input_selection(input), Some(1..1));
    key(&mut ui, Key::Right, SHIFT);
    key(&mut ui, Key::Right, NONE);
    assert_eq!(ui.input_selection(input), Some(3..3));
    key(&mut ui, Key::End, NONE);
    assert_eq!(ui.input_selection(input), Some(6..6));

    // Letters and the space bar arrive as text, so the keys are consumed;
    // vertical keys are left for focus navigation.
    for letter in [Key::Space, Key::A, Key::C, Key::V, Key::X] {
        key(&mut ui, letter, NONE);
    }
    assert_eq!(ui.input_text(input), "héllo");
    ui.input(InputEvent::Key {
        key: Key::PageUp,
        down: true,
        mods: NONE,
    });
    assert!(!ui.text_key(Key::Up, NONE));
}

#[test]
fn copy_cut_paste_delete_and_submit_edit_the_text() {
    let mut ui = ui_at(300, 100);
    let input = focused_field(&mut ui);
    type_text(&mut ui, "hello world");
    events(&mut ui);

    // Nothing selected: copy and cut ask for nothing.
    key(&mut ui, Key::C, CTRL);
    key(&mut ui, Key::X, CTRL);
    assert!(!events(&mut ui).iter().any(|e| matches!(e, Event::Copy(_))));

    key(&mut ui, Key::A, CTRL);
    assert_eq!(ui.input_selection(input), Some(0..11));
    key(&mut ui, Key::C, CTRL);
    assert!(events(&mut ui).contains(&Event::Copy("hello world".to_owned())));
    assert_eq!(ui.input_text(input), "hello world");
    key(&mut ui, Key::X, CTRL);
    assert!(events(&mut ui).contains(&Event::Copy("hello world".to_owned())));
    assert_eq!(ui.input_text(input), "");

    key(&mut ui, Key::V, CTRL);
    assert!(events(&mut ui).contains(&Event::PasteRequested(input)));
    // Pasted text loses its control characters; an empty paste is a no-op.
    ui.input(InputEvent::Paste("ab\ncd\tef".to_owned()));
    assert_eq!(ui.input_text(input), "abcdef");
    events(&mut ui);
    ui.input(InputEvent::Paste(String::new()));
    assert!(
        events(&mut ui).is_empty(),
        "nothing changed, nothing reported"
    );

    key(&mut ui, Key::Backspace, NONE);
    assert_eq!(ui.input_text(input), "abcde");
    key(&mut ui, Key::Home, NONE);
    key(&mut ui, Key::Delete, NONE);
    assert_eq!(ui.input_text(input), "bcde");
    key(&mut ui, Key::Right, SHIFT);
    key(&mut ui, Key::Right, SHIFT);
    key(&mut ui, Key::Backspace, NONE);
    assert_eq!(ui.input_text(input), "de", "a selection is deleted whole");
    assert!(events(&mut ui).contains(&Event::Changed {
        id: input,
        value: Value::Text("de".to_owned())
    }));

    key(&mut ui, Key::Enter, NONE);
    assert!(events(&mut ui).contains(&Event::Submit(input)));
    key(&mut ui, Key::Escape, NONE);
    assert_eq!(ui.focus(), None);
}

#[test]
fn a_field_with_a_limit_keeps_what_fits() {
    let mut ui = ui_at(300, 100);
    let input = focused_field(&mut ui);
    ui.set_input_limit(input, 5);
    type_text(&mut ui, "abcdefgh");
    assert_eq!(ui.input_text(input), "abcde");
    // A selection makes room for what replaces it.
    key(&mut ui, Key::Left, SHIFT);
    key(&mut ui, Key::Left, SHIFT);
    ui.input(InputEvent::Paste("WXYZ".to_owned()));
    assert_eq!(ui.input_text(input), "abcWX");
    // Zero lifts the limit; a non-field ignores one.
    ui.set_input_limit(input, 0);
    type_text(&mut ui, "123");
    assert_eq!(ui.input_text(input), "abcWX123");
    let root = ui.root();
    let label = ui.label(root, "x");
    ui.set_input_limit(label, 2);
    ui.set_input_text(label, "ignored");
    assert_eq!(ui.input_selection(label), None);
}

#[test]
fn a_caret_inside_a_character_is_pulled_back_to_its_edge() {
    let mut ui = ui_at(300, 100);
    let input = focused_field(&mut ui);
    ui.set_input_text(input, "aé");
    let index = ui.idx(input).unwrap();
    let set_caret = |ui: &mut Interface, caret: u32, anchor: u32| {
        if let Widget::TextInput(state) = &mut ui.els[index as usize].widget {
            state.caret = caret;
            state.anchor = anchor;
        }
    };
    // Byte 2 is the middle of the two-byte é.
    set_caret(&mut ui, 2, 2);
    // Editing there changes nothing rather than splitting the character.
    type_text(&mut ui, "x");
    assert_eq!(ui.input_text(input), "aé");
    key(&mut ui, Key::Left, NONE);
    assert_eq!(
        ui.input_selection(input),
        Some(0..0),
        "stepped back from the edge at 1"
    );
    set_caret(&mut ui, 2, 0);
    key(&mut ui, Key::Right, SHIFT);
    assert_eq!(ui.input_selection(input), Some(0..3));
}

#[test]
fn a_long_line_scrolls_to_keep_the_caret_in_view() {
    let mut ui = ui_at(300, 100);
    let root = ui.root();
    let input = ui.text_input(root, "name");
    ui.set_props(input, &[Prop::Width(px(60))]);
    step(&mut ui);
    let (x, y) = center(&ui, input);
    click(&mut ui, x, y);
    step(&mut ui);
    type_text(&mut ui, "the quick brown fox jumps");
    step(&mut ui);
    let index = ui.idx(input).unwrap();
    let scroll_of = |ui: &Interface| match &ui.els[index as usize].widget {
        Widget::TextInput(state) => state.scroll,
        _ => unreachable!(),
    };
    assert!(scroll_of(&ui) > f(50), "the end of the text is in view");
    key(&mut ui, Key::Home, NONE);
    step(&mut ui);
    assert_eq!(
        scroll_of(&ui),
        Fixed::ZERO,
        "and the start again after Home"
    );
}

#[test]
fn dragging_in_a_field_selects_and_a_vanished_field_is_left_alone() {
    let mut ui = ui_at(300, 100);
    let input = focused_field(&mut ui);
    type_text(&mut ui, "hello world");
    step(&mut ui);
    let rect = ui.rect(input).unwrap();
    let y = center(&ui, input).1;
    ui.input(InputEvent::PointerMoved {
        x: rect.x.trunc_int() as i32 + 4,
        y,
    });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved {
        x: rect.x.trunc_int() as i32 + 60,
        y,
    });
    step(&mut ui);
    let selected = ui.input_selection(input).unwrap();
    assert!(
        selected.end > selected.start,
        "the drag selected text: {selected:?}"
    );
    // The field disappears under the drag: moving on is harmless.
    ui.remove(input);
    ui.input(InputEvent::PointerMoved { x: 10, y });
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    step(&mut ui);
}

// ----- small queries and mutators ---------------------------------

#[test]
fn widgets_answer_only_the_queries_that_make_sense_for_them() {
    let mut ui = ui_at(400, 400);
    let root = ui.root();
    let gone = ui.add(root);
    ui.remove(gone);
    let label = ui.label(root, "plain");
    let pips = ui.pips(root, 2, 4);
    let slider = ui.slider(root, Fixed::ZERO, f(10), f(5));
    let hold = ui.hold_button(root, "hold", f(1));
    let progress = ui.progress(root, Fixed::ONE);
    step(&mut ui);

    assert_eq!(ui.value(pips), Some(f(2)));
    assert_eq!(ui.value(hold), Some(Fixed::ZERO));
    assert_eq!(ui.value(progress), Some(Fixed::ONE));
    assert_eq!(ui.value(label), None);
    assert_eq!(ui.value(gone), None);
    assert_eq!(ui.children(pips).len(), 4);
    let lit = ui
        .children(pips)
        .iter()
        .filter(|pip| ui.state(**pip).contains(State::CHECKED))
        .count();
    assert_eq!(lit, 2);
    ui.set_value(pips, f(4));
    assert_eq!(ui.value(pips), Some(f(4)));
    ui.set_value(pips, -f(3));
    assert_eq!(
        ui.value(pips),
        Some(Fixed::ZERO),
        "a count never goes negative"
    );

    // Mutators aimed at the wrong kind of element, or none, do nothing.
    ui.set_value(label, f(3));
    ui.set_value(gone, f(3));
    ui.set_checked(label, true);
    ui.set_checked(gone, true);
    assert!(!ui.is_checked(label));
    ui.set_selected(label, 3);
    ui.set_selected(gone, 3);
    assert_eq!(ui.selected(label), None);
    ui.set_slider_step(label, f(2));
    ui.set_slider_step(slider, f(4));
    ui.set_value(slider, f(5));
    assert_eq!(
        ui.value(slider),
        Some(f(4)),
        "snapped to a multiple of the step"
    );
    ui.set_slider_step(slider, -f(1));
    ui.set_value(slider, Fixed::from_ratio(55, 10));
    assert_eq!(
        ui.value(slider),
        Some(Fixed::from_ratio(55, 10)),
        "no step, no snapping"
    );
    ui.set_tooltip(gone, Some("never"));
    ui.set_tooltip(label, Some("shown"));
    ui.set_tooltip(label, None);
    ui.set_virtual_count(label, 3);
    ui.set_virtual_count(gone, 3);
    ui.refresh_virtual(label);
    assert_eq!(ui.window_body(label), label, "not a window: itself");
    assert_eq!(ui.scroll_offset(gone), (Fixed::ZERO, Fixed::ZERO));
    let layer = ui.toast_layer();
    let toast = ui.toast("hi", f(1));
    assert_eq!(ui.parent(toast), Some(layer));
}

#[test]
fn a_slider_or_progress_bar_missing_its_parts_still_takes_values() {
    let mut ui = ui_at(300, 200);
    let root = ui.root();
    let slider = ui.slider(root, Fixed::ZERO, f(10), Fixed::ZERO);
    let progress = ui.progress(root, Fixed::ZERO);
    step(&mut ui);
    for id in [slider, progress] {
        let parts: Vec<_> = ui.children(id).to_vec();
        for part in parts {
            ui.remove(part);
        }
    }
    ui.set_value(slider, f(7));
    ui.set_value(progress, Fixed::from_ratio(1, 2));
    assert_eq!(ui.value(slider), Some(f(7)));
    assert_eq!(ui.value(progress), Some(Fixed::from_ratio(1, 2)));
}

#[test]
fn a_slider_drag_follows_the_pointer_until_the_slider_goes() {
    let mut ui = ui_at(300, 200);
    let root = ui.root();
    let slider = ui.slider(root, Fixed::ZERO, f(100), Fixed::ZERO);
    step(&mut ui);
    let rect = ui.rect(slider).unwrap();
    let y = center(&ui, slider).1;
    let left = rect.x.trunc_int() as i32;
    ui.input(InputEvent::PointerMoved { x: left + 5, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    let quarter = rect.width.trunc_int() as i32 / 4;
    ui.input(InputEvent::PointerMoved {
        x: left + quarter,
        y,
    });
    let first = ui.value(slider).unwrap();
    assert!(first > f(10));
    ui.input(InputEvent::PointerMoved {
        x: left + 3 * quarter,
        y,
    });
    assert!(ui.value(slider).unwrap() > first);
    // Without its rail the drag has nothing to measure against.
    let Widget::Slider { rail, .. } = ui.el(slider).unwrap().widget.clone() else {
        unreachable!()
    };
    let before = ui.value(slider);
    ui.remove(rail);
    ui.input(InputEvent::PointerMoved { x: left, y });
    assert_eq!(ui.value(slider), before);
    // And without the slider at all it is just ignored.
    ui.remove(slider);
    ui.input(InputEvent::PointerMoved { x: left + 30, y });
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
}

#[test]
fn focus_first_in_takes_the_first_control_or_says_there_is_none() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let gone = ui.add(root);
    ui.remove(gone);
    let panel = ui.panel(root);
    assert!(!ui.focus_first_in(panel), "nothing focusable in it");
    let first = ui.button(panel, "one");
    ui.button(panel, "two");
    step(&mut ui);
    assert!(!ui.focus_first_in(gone));
    ui.set_visible(panel, false);
    assert!(!ui.focus_first_in(panel), "hidden: unreachable");
    ui.set_visible(panel, true);
    assert!(ui.focus_first_in(panel));
    assert_eq!(ui.focus(), Some(first));
}

#[test]
fn spacers_push_what_follows_and_separators_are_dividers() {
    let mut ui = ui_at(300, 100);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::row()
        },
    );
    let before = ui.add_layout(root, Layout::default().sized(20, 20));
    let spacer = ui.spacer(root);
    let after = ui.add_layout(root, Layout::default().sized(20, 20));
    let rule = ui.separator(root);
    step(&mut ui);
    assert_eq!(ui.rect(before).unwrap().x, Fixed::ZERO);
    assert_eq!(ui.rect(after).unwrap().x, f(280), "pushed to the far end");
    assert!(ui.rect(spacer).unwrap().width > f(200));
    assert!(ui.has_class(rule, class::SEPARATOR));
}

// ----- modals, toasts, windows -------------------------------------

#[test]
fn modals_that_lose_their_plate_are_cleaned_up_and_toasts_may_vanish_early() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let outside = ui.button(root, "outside");
    ui.set_focus(Some(outside));
    let panel = ui.open_modal();
    let inside = ui.button(panel, "ok");
    step(&mut ui);
    assert_eq!(ui.top_modal(), Some(panel));
    // Closing something that is not a modal does nothing.
    ui.close_modal(outside);
    assert_eq!(ui.top_modal(), Some(panel));
    // The plate is removed behind the stack's back.
    ui.remove(panel);
    step(&mut ui);
    assert_eq!(ui.top_modal(), None);
    assert!(!ui.is_live(inside));

    // With a pad in hand an open modal with no focus takes it.
    ui.set_input_device(InputDevice::Gamepad);
    ui.set_focus(None);
    let panel = ui.open_modal();
    let ok = ui.button(panel, "ok");
    ui.set_focus(None);
    step(&mut ui);
    assert_eq!(ui.focus(), Some(ok));

    // A toast removed before its time is not reported as expired.
    let toast = ui.toast("hello", f(1));
    ui.remove(toast);
    for _ in 0..90 {
        step(&mut ui);
    }
    assert!(!events(&mut ui).contains(&Event::ToastExpired(toast)));
    let toast = ui.toast("again", f(1));
    for _ in 0..90 {
        step(&mut ui);
    }
    assert!(events(&mut ui).contains(&Event::ToastExpired(toast)));
}

#[test]
fn a_window_drag_ends_quietly_when_the_window_is_removed() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let window = ui.window(root, "title", f(50), f(50));
    step(&mut ui);
    let title = ui
        .navigation_order()
        .into_iter()
        .find(|id| ui.kind(*id) == WidgetKind::WindowClose)
        .and_then(|close| ui.parent(close))
        .expect("the title bar holds the close button");
    let rect = ui.rect(title).unwrap();
    let (x, y) = (rect.x.trunc_int() as i32 + 8, rect.y.trunc_int() as i32 + 8);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved {
        x: x + 40,
        y: y + 30,
    });
    step(&mut ui);
    assert!(ui.rect(window).unwrap().x > f(80));
    ui.remove(window);
    ui.input(InputEvent::PointerMoved {
        x: x + 60,
        y: y + 60,
    });
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    step(&mut ui);
}

// ----- anchors, prompts, tooltips ----------------------------------

#[test]
fn world_anchors_clamp_cull_and_report_where_they_project() {
    let mut ui = ui_at(800, 600);
    let root = ui.root();
    let tag = ui.add_layout(root, Layout::absolute(Anchors::TOP_LEFT).sized(40, 20));
    let plain = ui.add_layout(root, Layout::default().sized(10, 10));
    // Looking down -z from the origin: w is the negated z distance.
    let mut m = [Fixed::ZERO; 16];
    m[0] = Fixed::ONE;
    m[5] = Fixed::ONE;
    m[10] = Fixed::ONE;
    m[11] = -Fixed::ONE;
    m[14] = Fixed::ZERO;
    m[15] = Fixed::ZERO;
    ui.set_view_projection(m);
    step(&mut ui);

    assert_eq!(ui.anchor_projection(tag), None, "no anchor, no projection");
    assert!(!ui.anchor_off_screen(tag));
    // In front of the camera (w = 2): on screen at the middle.
    let ahead = WorldAnchor::at(Fixed::ZERO, Fixed::ZERO, -f(2));
    ui.set_world_anchor(tag, Some(ahead));
    let (x, y, behind) = ui.anchor_projection(tag).unwrap();
    assert!(!behind && x == f(400) && y == f(300));
    assert!(!ui.anchor_off_screen(tag));
    step(&mut ui);
    assert!(!ui.state(tag).contains(State::DISABLED));

    // Behind the camera it is culled unless it asks to be clamped.
    let back = WorldAnchor::at(f(1), Fixed::ZERO, f(2));
    ui.set_world_anchor(tag, Some(back));
    assert!(ui.anchor_projection(tag).unwrap().2);
    assert!(ui.anchor_off_screen(tag));
    step(&mut ui);
    assert!(ui.els[ui.idx(tag).unwrap() as usize].culled);
    ui.set_world_anchor(
        tag,
        Some(WorldAnchor {
            clamp_margin: Some(f(10)),
            ..back
        }),
    );
    step(&mut ui);
    let rect = ui.rect(tag).unwrap();
    let el = &ui.els[ui.idx(tag).unwrap() as usize];
    assert!(!el.culled);
    let (cx, cy) = (
        el.rect.x + el.shift.0 + rect.width / f(2),
        el.rect.y + el.shift.1,
    );
    assert!(
        cx >= f(0) && cx <= f(800) && cy >= f(0) && cy <= f(600),
        "{cx:?} {cy:?}"
    );
    assert!(el.shift != (Fixed::ZERO, Fixed::ZERO));

    // Removing the anchor puts the element back where layout wants it.
    ui.set_world_anchor(tag, None);
    assert_eq!(
        ui.els[ui.idx(tag).unwrap() as usize].shift,
        (Fixed::ZERO, Fixed::ZERO)
    );
    // The root has no parent to carry an offset from.
    ui.set_world_anchor(root, Some(ahead));
    step(&mut ui);
    ui.set_world_anchor(root, None);
    // A missing element takes no anchor.
    let gone = ui.add(root);
    ui.remove(gone);
    ui.set_world_anchor(gone, Some(ahead));
    ui.set_world_anchor(plain, Some(ahead));
    ui.remove(plain);
    step(&mut ui);
}

#[test]
fn prompt_glyphs_follow_the_device_in_use() {
    let mut ui = ui_at(400, 100);
    let root = ui.root();
    ui.set_input_device(InputDevice::Gamepad);
    let row = ui.prompt_row(
        root,
        &[Prompt {
            key: "E",
            pad: "A",
            label: "Open",
        }],
    );
    step(&mut ui);
    let texts = |ui: &Interface| drawn_text(&drawn(ui));
    assert!(texts(&ui).contains(&"A".to_owned()), "{:?}", texts(&ui));
    ui.set_input_device(InputDevice::Keyboard);
    step(&mut ui);
    assert!(texts(&ui).contains(&"E".to_owned()));
    assert!(texts(&ui).contains(&"Open".to_owned()));
    // A row that is removed leaves nothing behind to refresh.
    ui.remove(row);
    ui.set_input_device(InputDevice::Gamepad);
    step(&mut ui);
}

#[test]
fn tooltips_wait_follow_the_focus_and_stay_on_screen() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::End,
            justify: Justify::End,
            ..Layout::column()
        },
    );
    let button = ui.button(root, "edge");
    ui.set_tooltip(
        button,
        Some("a tooltip that is long enough to overflow the corner"),
    );
    ui.set_tooltip_delay(Fixed::from_ratio(1, 10));
    step(&mut ui);

    // By pointer: nothing at first, then a plate near the pointer that is
    // pulled back inside the screen.
    let (x, y) = center(&ui, button);
    ui.input(InputEvent::PointerMoved { x, y });
    step(&mut ui);
    assert!(ui.tooltip.shown.is_none());
    for _ in 0..10 {
        step(&mut ui);
    }
    let shown = ui.tooltip.shown.expect("the delay passed");
    for _ in 0..3 {
        step(&mut ui);
    }
    let rect = ui.rect(shown).unwrap();
    assert!(
        rect.right() <= f(400) && rect.bottom() <= f(300),
        "{rect:?}"
    );
    ui.input(InputEvent::PointerLeft);
    step(&mut ui);
    assert!(ui.tooltip.shown.is_none());

    // By keys: the plate sits under the focused control.
    ui.set_focus(Some(button));
    nav(&mut ui, NavAction::Right);
    for _ in 0..12 {
        step(&mut ui);
    }
    assert!(ui.tooltip.shown.is_some());
    assert!(
        drawn_text(&drawn(&ui))
            .iter()
            .any(|t| t.starts_with("a tooltip"))
    );
}

#[test]
fn values_of_the_wrong_kind_leave_bound_elements_alone() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let tabs = ui.tabs(root);
    ui.tab(tabs, "a");
    ui.tab(tabs, "b");
    let panel = ui.panel(root);
    let slider = ui.slider(root, Fixed::ZERO, f(10), f(3));
    let toggle = ui.toggle(root, "t", true);
    let solid = ui.image(root, Image::solid(Color::WHITE));
    ui.bind(tabs, "k", BindTarget::Selected);
    ui.bind(panel, "k", BindTarget::Visible);
    ui.bind(panel, "k", BindTarget::Enabled);
    ui.bind(slider, "k", BindTarget::Value);
    ui.bind(toggle, "k", BindTarget::Checked);
    ui.bind(solid, "k", BindTarget::FillAmount);
    ui.set_data("k", Value::Text("nope".into()));
    step(&mut ui);
    assert_eq!(ui.selected(tabs), Some(0));
    assert!(ui.is_visible(panel) && ui.is_enabled(panel));
    assert_eq!(ui.value(slider), Some(f(3)));
    assert!(ui.is_checked(toggle));
    assert_eq!(ui.image_mut(solid).unwrap().fill, ImageFill::Full);
    // A removed element bound to a key is skipped when the key changes
    // through another element.
    ui.remove(panel);
    ui.set_data("k", Value::Int(1));
    step(&mut ui);
    assert_eq!(ui.selected(tabs), Some(1));
}

#[test]
fn image_builders_and_zero_tests() {
    let image = Image::new(ImageId(2), 8, 8)
        .filled(ImageFill::Vertical {
            amount: Fixed::from_ratio(1, 2),
            from_top: false,
        })
        .masked(ImageMask::Box);
    assert_eq!(
        image.fill,
        ImageFill::Vertical {
            amount: Fixed::from_ratio(1, 2),
            from_top: false
        }
    );
    assert_eq!(image.mask, ImageMask::Box);
}

#[test]
fn an_image_element_is_drawn_with_its_tint_faded_by_opacity() {
    let mut ui = ui_at(200, 200);
    let root = ui.root();
    let image = ui.image(root, Image::new(ImageId(9), 20, 20));
    ui.set_prop(image, Prop::Opacity(Fixed::from_ratio(1, 2)));
    if let Some(layout) = ui.layout_mut(image) {
        *layout = Layout::default().sized(20, 20);
    }
    step(&mut ui);
    step(&mut ui);
    let list = drawn(&ui);
    let found = list.commands.iter().find_map(|c| match c {
        DrawCmd::Image { image, rect, .. } if image.id == ImageId(9) => Some((image.tint, *rect)),
        _ => None,
    });
    let (tint, rect) = found.expect("the image is drawn");
    assert_eq!(rect.width, f(20));
    assert!(
        tint.a < 255 && tint.a > 100,
        "faded to about half: {}",
        tint.a
    );
}

#[test]
fn corners_know_when_they_are_square() {
    assert!(Corners::ZERO.is_zero());
    assert!(!Corners::all(f(2)).is_zero());
}

#[test]
fn localizing_rewrites_keyed_text_and_skips_removed_elements() {
    let mut ui = ui_at(300, 100);
    let root = ui.root();
    let keyed = ui.label_key(root, "greeting");
    let gone = ui.label_key(root, "farewell");
    let fixed = ui.label(root, "untouched");
    ui.remove(gone);
    assert!(ui.needs_localize());
    ui.localize(&|key| (key == "greeting").then(|| "Hello".to_owned()));
    assert!(!ui.needs_localize());
    assert_eq!(ui.text(keyed), Some("Hello"));
    assert_eq!(ui.text(fixed), Some("untouched"));
    // The same answer again changes nothing; an unknown key shows itself.
    ui.localize(&|_| None);
    assert_eq!(ui.text(keyed), Some("greeting"));
}

#[test]
fn a_fully_transparent_adopted_background_is_left_unset() {
    use crate::{Size, Style, Ui, UiLimits};
    let mut tree = Ui::new(UiLimits { nodes: 2 });
    let root = tree.root();
    let node = tree.insert(root).unwrap();
    tree.set_style(
        node,
        Style {
            width: Size::Px(f(10)),
            background: [0, 0, 0, 0],
            ..Style::default()
        },
    );
    let mut ui = ui_at(100, 100);
    let host = ui.root();
    let pairs = ui.adopt(host, &tree);
    let (_, element) = pairs.iter().find(|p| p.0 == node).unwrap();
    assert!(!ui.look_mut(*element).unwrap().background.is_visible());
}

#[test]
fn an_inline_image_not_yet_revealed_draws_nothing() {
    let mut ui = ui_at(300, 100);
    let root = ui.root();
    let label = ui.label(root, "a[img=3]b");
    step(&mut ui);
    let images = |ui: &Interface| {
        drawn(ui)
            .commands
            .iter()
            .filter(|c| matches!(c, DrawCmd::Image { image, .. } if image.id == ImageId(3)))
            .count()
    };
    assert_eq!(images(&ui), 1);
    ui.set_text_reveal(label, Some(1));
    step(&mut ui);
    assert_eq!(images(&ui), 0);
}

#[test]
fn expanding_a_removed_row_does_nothing() {
    let mut ui = ui_at(200, 200);
    let root = ui.root();
    let tree = ui.tree(root);
    let row = ui.tree_item(tree, "row");
    ui.remove(row);
    ui.set_expanded(row, true);
    assert_eq!(ui.tree_selected(tree), None);
}
