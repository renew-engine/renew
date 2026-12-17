//! Tests of the kit as a game would use it: layout answers, focus
//! navigation, widget behaviour and styling.

#![allow(
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    reason = "test fixtures turn small generated and solved numbers into coordinates"
)]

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

fn boxed(ui: &mut Interface, parent: ElementId, width: i32, height: i32) -> ElementId {
    ui.add_layout(parent, Layout::default().sized(width, height))
}

fn click(ui: &mut Interface, x: i32, y: i32) {
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
}

fn center(ui: &Interface, id: ElementId) -> (i32, i32) {
    let (x, y) = ui.rect(id).expect("solved").center();
    (x.trunc_int() as i32, y.trunc_int() as i32)
}

#[test]
fn flex_grow_shares_leftover_and_respects_max() {
    let mut ui = ui_at(400, 100);
    let root = ui.root();
    let fixed = boxed(&mut ui, root, 100, 20);
    let a = ui.add_layout(root, Layout::default().growing(1));
    let b = ui.add_layout(
        root,
        Layout {
            max_width: px(50),
            ..Layout::default().growing(1)
        },
    );
    step(&mut ui);
    assert_eq!(ui.rect(fixed).unwrap().width, f(100));
    // b is capped at 50, so a takes the rest of the 300 left over.
    assert_eq!(ui.rect(b).unwrap().width, f(50));
    assert_eq!(ui.rect(a).unwrap().width, f(250));
    assert_eq!(ui.rect(b).unwrap().x, f(350));
    // Stretch is the default cross alignment.
    assert_eq!(ui.rect(a).unwrap().height, f(100));
}

#[test]
fn flex_shrink_wrap_gap_and_justify() {
    let mut ui = ui_at(200, 200);
    let root = ui.root();
    let row = ui.add_layout(
        root,
        Layout {
            width: px(200),
            ..Layout::default()
        },
    );
    let mut shrinkers = Vec::new();
    for _ in 0..2 {
        let id = ui.add_layout(
            row,
            Layout {
                shrink: Some(Fixed::ONE),
                ..Layout::default().sized(150, 10)
            },
        );
        shrinkers.push(id);
    }
    step(&mut ui);
    assert_eq!(ui.rect(shrinkers[0]).unwrap().width, f(100));
    assert_eq!(ui.rect(shrinkers[1]).unwrap().x, f(100));

    // Wrapping: five 60-wide boxes with a 10 gap in 200 make lines of
    // two (60 + 10 + 60 = 130; a third would need 200 exactly... 60*3 +
    // 20 = 200 fits), so three then two.
    let wrap = ui.add_layout(
        root,
        Layout {
            wrap: true,
            width: px(200),
            justify: Justify::Center,
            ..Layout::default().gapped(10)
        },
    );
    let cells: Vec<_> = (0..5).map(|_| boxed(&mut ui, wrap, 60, 30)).collect();
    if let Some(layout) = ui.layout_mut(root) {
        layout.axis = Axis::Column;
        layout.align = AlignItems::Start;
    }
    step(&mut ui);
    let r3 = ui.rect(cells[3]).unwrap();
    let r0 = ui.rect(cells[0]).unwrap();
    assert_eq!(
        r3.y - r0.y,
        f(40),
        "second line sits one row and one gap down"
    );
    assert_eq!(r0.x, f(0), "a full line has nothing to centre");
    assert_eq!(r3.x, f(35), "two cells centred in 200: (200 - 130) / 2");
    assert_eq!(ui.rect(wrap).unwrap().height, f(70));
}

#[test]
fn anchors_pivots_percent_and_aspect() {
    let mut ui = ui_at(800, 600);
    let root = ui.root();
    let corner = ui.add_layout(
        root,
        Layout {
            offset: Edges::px(0, 0, 20, 10),
            ..Layout::absolute(Anchors::BOTTOM_RIGHT).sized(100, 50)
        },
    );
    let band = ui.add_layout(
        root,
        Layout {
            height: px(40),
            offset: Edges::px(10, 0, 10, 0),
            ..Layout::absolute(Anchors::TOP_STRETCH)
        },
    );
    let centred = ui.add_layout(
        root,
        Layout {
            width: pct(50),
            aspect_ratio: Some(f(2)),
            ..Layout::absolute(Anchors::CENTER)
        },
    );
    step(&mut ui);
    assert_eq!(
        ui.rect(corner).unwrap(),
        Rect::new(f(680), f(540), f(100), f(50))
    );
    assert_eq!(
        ui.rect(band).unwrap(),
        Rect::new(f(10), f(0), f(780), f(40))
    );
    assert_eq!(
        ui.rect(centred).unwrap(),
        Rect::new(f(200), f(200), f(400), f(200))
    );
}

#[test]
fn grid_tracks_spans_and_auto_rows() {
    let mut ui = ui_at(320, 400);
    let root = ui.root();
    let grid = ui.add_layout(
        root,
        Layout {
            display: Display::Grid,
            columns: vec![Track::Px(f(100)), Track::Fr(f(1)), Track::Fr(f(1))],
            width: px(320),
            ..Layout::default().gapped(10)
        },
    );
    let a = boxed(&mut ui, grid, 10, 30);
    let wide = ui.add_layout(
        grid,
        Layout {
            height: px(20),
            column: Some((1, 2)),
            ..Layout::default()
        },
    );
    let c = ui.add_layout(
        grid,
        Layout {
            height: px(50),
            ..Layout::default()
        },
    );
    if let Some(layout) = ui.layout_mut(root) {
        layout.align = AlignItems::Start;
    }
    step(&mut ui);
    // 320 - 100 - 2 gaps of 10 = 200 shared by two fr columns.
    assert_eq!(
        ui.rect(wide).unwrap(),
        Rect::new(f(110), f(0), f(210), f(20))
    );
    // Auto-placed after the span: next row, first column, stretched.
    assert_eq!(ui.rect(c).unwrap(), Rect::new(f(0), f(40), f(100), f(50)));
    assert_eq!(
        ui.rect(a).unwrap().width,
        f(10),
        "an explicit width is kept"
    );
    assert_eq!(ui.rect(grid).unwrap().height, f(90));
}

#[test]
fn reference_resolution_scaling_and_safe_area() {
    let mut ui = ui_at(1280, 720);
    ui.set_scale_mode(ScaleMode::ScaleWithScreen {
        reference: (1920, 1080),
        fit: ScreenMatch::WidthOrHeight(Fixed::ONE),
    });
    assert_eq!(ui.scale(), Fixed::from_ratio(2, 3));
    ui.set_safe_area(Edges::px(40, 20, 40, 0));
    step(&mut ui);
    let root = ui.rect(ui.root()).unwrap();
    // 40 physical pixels are 60 logical at two thirds scale.
    assert_eq!(root.x, f(60));
    assert_eq!(root.y, f(30));
    assert_eq!(root.width, f(1920 - 120));
    // A 16:10 screen blended halfway sits between the two ratios.
    ui.set_viewport(1920, 1200);
    ui.set_scale_mode(ScaleMode::ScaleWithScreen {
        reference: (1920, 1080),
        fit: ScreenMatch::WidthOrHeight(Fixed::from_ratio(1, 2)),
    });
    let scale = ui.scale();
    assert!(scale > Fixed::ONE && scale < Fixed::from_ratio(1200, 1080));
    ui.set_dpi_scale(f(2));
    assert!(ui.scale() > f(2));
}

#[test]
fn text_wraps_inside_a_fixed_width_and_text_scale_grows_it() {
    let mut ui = ui_at(400, 400);
    let root = ui.root();
    if let Some(layout) = ui.layout_mut(root) {
        layout.axis = Axis::Column;
        layout.align = AlignItems::Start;
    }
    let label = ui.label(
        root,
        "a few words that will not fit on one line of this box",
    );
    ui.set_props(label, &[Prop::Wrap(true), Prop::Width(px(120))]);
    step(&mut ui);
    let before = ui.rect(label).unwrap();
    assert_eq!(before.width, f(120));
    assert!(
        before.height > f(40),
        "several lines tall: {:?}",
        before.height
    );
    ui.set_text_scale(Fixed::from_ratio(3, 2));
    step(&mut ui);
    assert!(ui.rect(label).unwrap().height > before.height);
}

/// A three-by-two grid of buttons, for navigation.
fn button_grid() -> (Interface, Vec<ElementId>) {
    let mut ui = ui_at(600, 400);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            padding: Edges::all(f(20)),
            ..Layout::grid(3).gapped(20)
        },
    );
    let buttons: Vec<_> = (0..6).map(|n| ui.button(root, &format!("B{n}"))).collect();
    step(&mut ui);
    (ui, buttons)
}

fn nav(ui: &mut Interface, action: NavAction) {
    ui.input(InputEvent::Nav { action, down: true });
    ui.input(InputEvent::Nav {
        action,
        down: false,
    });
}

#[test]
fn directional_navigation_finds_the_nearest_neighbour() {
    let (mut ui, b) = button_grid();
    nav(&mut ui, NavAction::Down);
    assert_eq!(ui.focus(), Some(b[0]), "with no focus, the first in order");
    nav(&mut ui, NavAction::Right);
    assert_eq!(ui.focus(), Some(b[1]));
    nav(&mut ui, NavAction::Down);
    assert_eq!(ui.focus(), Some(b[4]));
    nav(&mut ui, NavAction::Right);
    assert_eq!(ui.focus(), Some(b[5]));
    nav(&mut ui, NavAction::Right);
    assert_eq!(ui.focus(), Some(b[5]), "nothing further right: focus stays");
    nav(&mut ui, NavAction::Up);
    assert_eq!(ui.focus(), Some(b[2]));
    nav(&mut ui, NavAction::Next);
    assert_eq!(ui.focus(), Some(b[3]));
    nav(&mut ui, NavAction::Prev);
    nav(&mut ui, NavAction::Prev);
    assert_eq!(ui.focus(), Some(b[1]));
    assert_eq!(ui.navigation_order(), b);
}

#[test]
fn explicit_links_and_disabled_elements_shape_navigation() {
    let (mut ui, b) = button_grid();
    ui.set_focus(Some(b[0]));
    ui.set_nav_link(b[0], NavDir::Right, Some(b[5]));
    nav(&mut ui, NavAction::Right);
    assert_eq!(
        ui.focus(),
        Some(b[5]),
        "an explicit link wins over distance"
    );
    ui.set_enabled(b[4], false);
    step(&mut ui);
    nav(&mut ui, NavAction::Left);
    assert_eq!(ui.focus(), Some(b[3]), "a disabled button is skipped");
    assert!(!ui.navigation_order().contains(&b[4]));
}

#[test]
fn a_modal_traps_focus_and_blocks_what_is_behind() {
    let (mut ui, b) = button_grid();
    ui.set_focus(Some(b[2]));
    let modal = ui.open_modal();
    let yes = ui.button(modal, "Yes");
    let no = ui.button(modal, "No");
    step(&mut ui);
    assert_eq!(ui.navigation_order(), vec![yes, no]);
    nav(&mut ui, NavAction::Down);
    assert_eq!(ui.focus(), Some(yes));
    for _ in 0..5 {
        nav(&mut ui, NavAction::Next);
        assert!(matches!(ui.focus(), Some(id) if id == yes || id == no));
    }
    // A click on a button behind the backdrop does not reach it.
    ui.drain_events().for_each(drop);
    let (x, y) = center(&ui, b[0]);
    click(&mut ui, x, y);
    assert!(!ui.drain_events().any(|event| event == Event::Click(b[0])));
    // Cancel asks the game; closing restores the earlier focus.
    nav(&mut ui, NavAction::Cancel);
    assert!(
        ui.drain_events()
            .any(|event| event == Event::ModalDismissed(modal))
    );
    ui.close_modal(modal);
    assert_eq!(ui.focus(), Some(b[2]));
    assert!(!ui.is_live(yes));

    // With a pad in hand, a modal that opens takes focus on its first
    // control by itself; a second modal stacks and unstacks.
    let first = ui.open_modal();
    let ok = ui.button(first, "OK");
    step(&mut ui);
    assert_eq!(ui.focus(), Some(ok));
    let second = ui.open_modal();
    let confirm = ui.button(second, "Confirm");
    step(&mut ui);
    assert_eq!(ui.focus(), Some(confirm));
    assert_eq!(ui.navigation_order(), vec![confirm]);
    ui.close_modal(second);
    assert_eq!(
        ui.focus(),
        Some(ok),
        "closing the top modal returns to the one beneath"
    );
    assert_eq!(ui.top_modal(), Some(first));
    ui.close_modal(first);
    assert_eq!(ui.top_modal(), None);
}

#[test]
fn clicks_toggles_radios_and_sliders_report_changes() {
    let mut ui = ui_at(400, 400);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(8)
        },
    );
    let button = ui.button(root, "Go");
    let toggle = ui.toggle(root, "Sound", false);
    let r1 = ui.radio(root, "Low", 7, true);
    let r2 = ui.radio(root, "High", 7, false);
    let slider = ui.slider(root, f(0), f(100), f(50));
    ui.set_props(slider, &[Prop::Width(px(220))]);
    step(&mut ui);

    let (x, y) = center(&ui, button);
    click(&mut ui, x, y);
    let (x, y) = center(&ui, toggle);
    click(&mut ui, x, y);
    let (x, y) = center(&ui, r2);
    click(&mut ui, x, y);
    let events: Vec<_> = ui.drain_events().collect();
    assert!(events.contains(&Event::Click(button)));
    assert!(events.contains(&Event::Changed {
        id: toggle,
        value: Value::Bool(true)
    }));
    assert!(ui.is_checked(toggle) && ui.is_checked(r2) && !ui.is_checked(r1));
    assert_eq!(ui.radio_selected(7), Some(r2));

    // Dragging the slider to its right end, then stepping back by keys.
    let rect = ui.rect(slider).unwrap();
    let y = center(&ui, slider).1;
    ui.input(InputEvent::PointerMoved {
        x: rect.x.trunc_int() as i32 + 20,
        y,
    });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved { x: 390, y });
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    assert_eq!(ui.value(slider), Some(f(100)));
    assert_eq!(ui.focus(), Some(slider));
    nav(&mut ui, NavAction::Left);
    assert_eq!(ui.value(slider), Some(f(95)));
    // Dragging off a button abandons the click.
    ui.drain_events().for_each(drop);
    let (x, y) = center(&ui, button);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved { x: 399, y: 399 });
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    assert!(!ui.drain_events().any(|event| event == Event::Click(button)));
}

#[test]
fn hit_testing_respects_clipping_and_stacking() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let clip = ui.add_layout(
        root,
        Layout {
            overflow: Overflow::Clip,
            align_self: Some(AlignItems::Start),
            ..Layout::default().sized(100, 100)
        },
    );
    let poking = ui.button(clip, "wide");
    ui.set_props(poking, &[Prop::Width(px(200)), Prop::Height(px(50))]);
    let under = ui.add_layout(root, Layout::absolute(Anchors::BOTTOM_LEFT).sized(80, 80));
    ui.set_hit_mode(under, HitMode::Block);
    let over = ui.add_layout(
        root,
        Layout {
            z_index: -1,
            ..Layout::absolute(Anchors::BOTTOM_LEFT).sized(80, 80)
        },
    );
    ui.set_hit_mode(over, HitMode::Block);
    step(&mut ui);
    assert_eq!(ui.hit_test(f(50), f(20)), Some(poking));
    assert_ne!(
        ui.hit_test(f(150), f(20)),
        Some(poking),
        "cut off by the clip"
    );
    assert_eq!(
        ui.hit_test(f(10), f(290)),
        Some(under),
        "a lower z-index is underneath even when later"
    );
}

#[test]
fn a_virtual_list_realises_only_what_is_visible() {
    let mut ui = ui_at(300, 400);
    let root = ui.root();
    let list = ui.virtual_list(root, 10_000, f(40), 1);
    ui.set_props(list, &[Prop::Width(px(300)), Prop::Height(px(400))]);
    step(&mut ui);
    let bound: Vec<u32> = ui
        .drain_events()
        .filter_map(|event| match event {
            Event::BindItem { index, .. } => Some(index),
            _ => None,
        })
        .collect();
    assert_eq!(
        bound,
        (0..12).collect::<Vec<_>>(),
        "ten rows fit, plus overscan"
    );
    assert_eq!(ui.scroll_limit(list).1, f(10_000 * 40 - 400));
    ui.scroll_to(list, f(0), f(200_000));
    step(&mut ui);
    let rows = ui.children(list).len();
    assert!(rows <= 14, "rows are recycled, not accumulated: {rows}");
    let first_visible = ui
        .children(list)
        .iter()
        .filter_map(|row| ui.item_index(*row))
        .min();
    assert_eq!(first_visible, Some(4999));
    // Wheel input moves it and stays inside the content.
    ui.input(InputEvent::PointerMoved { x: 100, y: 100 });
    ui.input(InputEvent::Wheel {
        dx: f(0),
        dy: f(-3),
    });
    assert_eq!(ui.scroll_offset(list).1, f(200_000 - 144));
}

#[test]
fn text_input_edits_selects_and_copies() {
    let mut ui = ui_at(300, 100);
    let root = ui.root();
    let field = ui.text_input(root, "name");
    step(&mut ui);
    ui.set_focus(Some(field));
    for ch in "hello".chars() {
        ui.input(InputEvent::Text(ch));
    }
    let key = |ui: &mut Interface, key: Key, shift: bool, ctrl: bool| {
        let mods = Mods {
            shift,
            ctrl,
            alt: false,
        };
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
    };
    key(&mut ui, Key::Backspace, false, false);
    assert_eq!(ui.input_text(field), "hell");
    key(&mut ui, Key::Left, true, false);
    key(&mut ui, Key::Left, true, false);
    assert_eq!(ui.input_selection(field), Some(2..4));
    ui.drain_events().for_each(drop);
    key(&mut ui, Key::C, false, true);
    assert!(
        ui.drain_events()
            .any(|event| event == Event::Copy("ll".to_owned()))
    );
    ui.input(InputEvent::Paste("y!".to_owned()));
    assert_eq!(ui.input_text(field), "hey!");
    step(&mut ui);
    key(&mut ui, Key::Enter, false, false);
    assert!(ui.drain_events().any(|event| event == Event::Submit(field)));
}

#[test]
fn state_rules_transition_and_bindings_track_dirt() {
    let mut ui = ui_at(300, 100);
    let root = ui.root();
    let mut sheet = StyleSheet::new();
    sheet
        .rule(
            Selector::class("chip"),
            &[
                Prop::Background(Fill::Solid(Color::rgb(0, 0, 0))),
                Prop::Transition(Transition::ms(100, Easing::Linear)),
            ],
        )
        .rule(
            Selector::class("chip").state(State::HOVER),
            &[Prop::Background(Fill::Solid(Color::rgb(200, 0, 0)))],
        );
    ui.add_style_sheet(&sheet);
    let chip = ui.add_layout(root, Layout::default().sized(50, 50));
    ui.add_class(chip, "chip");
    step(&mut ui);
    ui.input(InputEvent::PointerMoved { x: 10, y: 10 });
    ui.update(Fixed::ZERO, &BakedMetrics);
    ui.update(Fixed::from_ratio(1, 20), &BakedMetrics);
    let Fill::Solid(midway) = ui.shown_look(chip).unwrap().background else {
        panic!("a solid fill stays solid while it changes colour");
    };
    assert!(midway.r > 60 && midway.r < 140, "halfway red: {midway:?}");
    ui.update(Fixed::from_ratio(1, 10), &BakedMetrics);
    assert_eq!(
        ui.shown_look(chip).unwrap().background,
        Fill::Solid(Color::rgb(200, 0, 0))
    );
    assert!(!ui.is_animating(chip));

    let label = ui.label(root, "?");
    let slider = ui.slider(root, f(0), f(10), f(0));
    ui.bind(label, "hp", BindTarget::Text);
    ui.bind(slider, "volume", BindTarget::Value);
    ui.set_data("hp", Value::Int(42));
    ui.set_data("volume", Value::Number(f(4)));
    step(&mut ui);
    assert_eq!(ui.text(label), Some("42"));
    assert_eq!(ui.value(slider), Some(f(4)));
    ui.set_focus(Some(slider));
    nav(&mut ui, NavAction::Right);
    assert_eq!(ui.take_changed_data(), vec!["volume".to_owned()]);
    assert_eq!(
        ui.data("volume"),
        Some(&Value::Number(Fixed::from_ratio(9, 2)))
    );
}

#[test]
fn the_same_inputs_give_the_same_digest_and_draw_list() {
    let run = || {
        let (mut ui, b) = button_grid();
        let (x, y) = center(&ui, b[4]);
        click(&mut ui, x, y);
        nav(&mut ui, NavAction::Left);
        step(&mut ui);
        let mut list = DrawList::default();
        ui.draw(&BakedMetrics, &mut list);
        (ui.digest(), list)
    };
    let (digest_a, list_a) = run();
    let (digest_b, list_b) = run();
    assert_eq!(digest_a, digest_b);
    assert_eq!(list_a, list_b);
    assert!(list_a.commands.len() >= 12);
}

#[test]
fn a_world_anchor_follows_its_projection_and_clamps() {
    let mut ui = ui_at(800, 600);
    let root = ui.root();
    let tag = ui.add_layout(root, Layout::absolute(Anchors::TOP_LEFT).sized(40, 20));
    if let Some(layout) = ui.layout_mut(tag) {
        layout.pivot = (Fixed::from_ratio(1, 2), Fixed::ONE);
    }
    // Identity projection with w = 1: x and y are already clip space.
    let mut m = [Fixed::ZERO; 16];
    m[0] = Fixed::ONE;
    m[5] = Fixed::ONE;
    m[10] = Fixed::ONE;
    m[15] = Fixed::ONE;
    ui.set_view_projection(m);
    ui.set_world_anchor(
        tag,
        Some(WorldAnchor::at(
            Fixed::from_ratio(1, 2),
            Fixed::ZERO,
            Fixed::ZERO,
        )),
    );
    step(&mut ui);
    step(&mut ui);
    let rect = ui.rect(tag).unwrap();
    assert_eq!(rect.x + rect.width / f(2), f(600));
    assert_eq!(rect.bottom(), f(300));
    ui.set_world_anchor(
        tag,
        Some(WorldAnchor {
            clamp_margin: Some(f(30)),
            ..WorldAnchor::at(f(5), Fixed::ZERO, Fixed::ZERO)
        }),
    );
    step(&mut ui);
    assert!(ui.anchor_off_screen(tag));
    let rect = ui.rect(tag).unwrap();
    assert_eq!(rect.x + rect.width / f(2), f(770));
}

#[test]
fn tabs_dropdown_and_tree_change_selection() {
    let mut ui = ui_at(600, 500);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(8)
        },
    );
    let tabs = ui.tabs(root);
    let first = ui.tab(tabs, "One");
    let second = ui.tab(tabs, "Two");
    ui.label(first, "first page");
    ui.label(second, "second page");
    let dropdown = ui.dropdown(root, &["Low", "Medium", "High"], 0);
    let tree = ui.tree(root);
    let parent = ui.tree_item(tree, "Parent");
    let child = ui.tree_item(parent, "Child");
    step(&mut ui);
    assert!(ui.is_visible(first) && !ui.is_visible(second));
    assert!(
        !ui.navigation_order().contains(&child),
        "a collapsed row hides its children"
    );

    // The second tab header is the second child of the bar.
    let headers: Vec<_> = ui
        .navigation_order()
        .into_iter()
        .filter(|id| ui.kind(*id) == WidgetKind::Tab)
        .collect();
    let (x, y) = center(&ui, headers[1]);
    click(&mut ui, x, y);
    step(&mut ui);
    assert_eq!(ui.selected(tabs), Some(1));
    assert!(!ui.is_visible(first) && ui.is_visible(second));

    // Open the dropdown with Submit, move down twice, submit.
    ui.set_focus(Some(dropdown));
    nav(&mut ui, NavAction::Submit);
    step(&mut ui);
    nav(&mut ui, NavAction::Down);
    nav(&mut ui, NavAction::Down);
    nav(&mut ui, NavAction::Submit);
    step(&mut ui);
    assert_eq!(ui.selected(dropdown), Some(2));
    assert_eq!(ui.focus(), Some(dropdown), "focus returns to the face");
    let events: Vec<_> = ui.drain_events().collect();
    assert!(events.contains(&Event::Changed {
        id: dropdown,
        value: Value::Int(2)
    }));

    // The tree: selecting the parent expands it; left collapses.
    ui.set_focus(Some(parent));
    nav(&mut ui, NavAction::Submit);
    step(&mut ui);
    assert_eq!(ui.tree_selected(tree), Some(parent));
    assert!(ui.rect(child).is_some_and(|rect| rect.height > f(0)));
    assert!(ui.navigation_order().contains(&child));
    nav(&mut ui, NavAction::Left);
    step(&mut ui);
    assert!(
        !ui.navigation_order().contains(&child),
        "a collapsed row's children leave navigation"
    );
}

#[test]
fn drag_and_drop_reports_source_target_and_payload() {
    let mut ui = ui_at(400, 200);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::row().gapped(40)
        },
    );
    let item = ui.button(root, "item");
    ui.set_draggable(item, Some(77));
    let slot = ui.add_layout(root, Layout::default().sized(100, 100));
    ui.set_drop_target(slot, true);
    ui.set_hit_mode(slot, HitMode::Block);
    step(&mut ui);
    let (x, y) = center(&ui, item);
    let (tx, ty) = center(&ui, slot);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved { x: x + 20, y });
    assert_eq!(ui.dragging().map(|drag| (drag.0, drag.1)), Some((item, 77)));
    ui.input(InputEvent::PointerMoved { x: tx, y: ty });
    assert!(ui.state(slot).contains(State::DROP_HOVER));
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    let events: Vec<_> = ui.drain_events().collect();
    assert!(events.contains(&Event::DragStart {
        id: item,
        payload: 77
    }));
    assert!(events.contains(&Event::Drop {
        source: item,
        target: slot,
        payload: 77
    }));
    assert!(events.contains(&Event::DragEnd(item)));
    assert!(
        !events.contains(&Event::Click(item)),
        "a drag is not a click"
    );
    assert!(!ui.state(slot).contains(State::DROP_HOVER));
}

#[test]
fn timers_drive_toasts_tooltips_holds_and_key_repeat() {
    let mut ui = ui_at(500, 300);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(8)
        },
    );
    let hold = ui.hold_button(root, "Hold", Fixed::from_ratio(1, 2));
    let plain = ui.button(root, "Tip");
    ui.set_tooltip(plain, Some("what this does"));
    let below = ui.button(root, "Below");
    let last = ui.button(root, "Last");
    let toast = ui.toast("saved", Fixed::ONE);
    step(&mut ui);
    let before = ui.len();

    // Resting on the button long enough shows its tooltip; moving off hides it.
    let (x, y) = center(&ui, plain);
    ui.input(InputEvent::PointerMoved { x, y });
    for _ in 0..40 {
        step(&mut ui);
    }
    assert_eq!(ui.len(), before + 1, "one tooltip plate appeared");
    ui.input(InputEvent::PointerMoved { x: 480, y: 280 });
    step(&mut ui);
    assert_eq!(ui.len(), before);

    // The toast outlives half a second and not a second and a half.
    assert!(ui.is_live(toast));
    for _ in 0..50 {
        step(&mut ui);
    }
    assert!(!ui.is_live(toast));
    assert!(
        ui.drain_events()
            .any(|event| event == Event::ToastExpired(toast))
    );

    // A hold button fires once after its duration, not on a tap.
    let (x, y) = center(&ui, hold);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    for _ in 0..10 {
        step(&mut ui);
    }
    assert!(
        ui.value(hold)
            .is_some_and(|held| held > Fixed::ZERO && held < Fixed::ONE)
    );
    assert!(!ui.drain_events().any(|event| event == Event::Submit(hold)));
    for _ in 0..40 {
        step(&mut ui);
    }
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    let submits = ui
        .drain_events()
        .filter(|event| *event == Event::Submit(hold))
        .count();
    assert_eq!(submits, 1);

    // A held direction repeats after the delay.
    ui.set_key_repeat(Fixed::from_ratio(1, 5), Fixed::from_ratio(1, 10));
    ui.set_focus(Some(hold));
    ui.input(InputEvent::Nav {
        action: NavAction::Down,
        down: true,
    });
    assert_eq!(ui.focus(), Some(plain));
    for _ in 0..15 {
        step(&mut ui);
    }
    assert_eq!(
        ui.focus(),
        Some(below),
        "one repeat after a fifth of a second"
    );
    for _ in 0..6 {
        step(&mut ui);
    }
    assert_eq!(ui.focus(), Some(last), "and another a tenth later");
    ui.input(InputEvent::Nav {
        action: NavAction::Down,
        down: false,
    });
}

#[test]
fn keyframes_reduced_motion_and_localisation() {
    let mut ui = ui_at(300, 200);
    let root = ui.root();
    let plate = boxed(&mut ui, root, 40, 40);
    let grow = ui.add_animation(
        Animation::between(
            Fixed::ONE,
            &[Prop::Width(px(40)), Prop::Opacity(Fixed::ZERO)],
            &[Prop::Width(px(140)), Prop::Opacity(Fixed::ONE)],
        )
        .holding(),
    );
    step(&mut ui);
    ui.play(plate, grow);
    ui.update(Fixed::from_ratio(1, 2), &BakedMetrics);
    assert_eq!(
        ui.rect(plate).unwrap().width,
        f(90),
        "halfway through the keyframes"
    );
    assert_eq!(
        ui.shown_look(plate).unwrap().opacity,
        Fixed::from_ratio(1, 2)
    );
    ui.update(Fixed::ONE, &BakedMetrics);
    assert_eq!(
        ui.rect(plate).unwrap().width,
        f(140),
        "the last frame is held"
    );
    assert!(!ui.is_animating(plate) || ui.rect(plate).unwrap().width == f(140));

    // Reduced motion lands on the end state at once.
    let other = boxed(&mut ui, root, 40, 40);
    ui.set_reduced_motion(true);
    step(&mut ui);
    ui.play(other, grow);
    step(&mut ui);
    assert_eq!(ui.rect(other).unwrap().width, f(140));

    // Text keys show themselves until resolved, and re-resolve on demand.
    let label = ui.label_key(root, "menu.play");
    assert!(ui.needs_localize());
    assert_eq!(ui.text(label), Some("menu.play"));
    ui.localize(&|key| (key == "menu.play").then(|| "Play".to_owned()));
    assert_eq!(ui.text(label), Some("Play"));
    ui.localize(&|key| (key == "menu.play").then(|| "Jouer".to_owned()));
    assert_eq!(ui.text(label), Some("Jouer"));
    assert!(!ui.needs_localize());
}

#[test]
fn a_window_drags_by_its_title_and_reports_closing() {
    let mut ui = ui_at(800, 600);
    let root = ui.root();
    let window = ui.window(root, "Map", f(100), f(100));
    let body = ui.window_body(window);
    ui.label(body, "content of the window");
    step(&mut ui);
    let before = ui.rect(window).unwrap();
    ui.input(InputEvent::PointerMoved { x: 140, y: 115 });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved { x: 240, y: 165 });
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    step(&mut ui);
    let after = ui.rect(window).unwrap();
    assert_eq!((after.x - before.x, after.y - before.y), (f(100), f(50)));
    let close = ui
        .navigation_order()
        .into_iter()
        .find(|id| ui.kind(*id) == WidgetKind::WindowClose)
        .expect("the close button is focusable");
    let (x, y) = center(&ui, close);
    click(&mut ui, x, y);
    assert!(
        ui.drain_events()
            .any(|event| event == Event::Closed(window))
    );
}

#[test]
fn a_compact_tree_is_adopted_with_its_layout() {
    use crate::{Size, Style, Ui, UiLimits};
    let mut tree = Ui::new(UiLimits { nodes: 8 });
    let root = tree.root();
    tree.set_style(
        root,
        Style {
            direction: crate::Direction::Column,
            padding: Edges::all(f(10)),
            gap: f(5),
            ..Style::default()
        },
    );
    let mut nodes = Vec::new();
    for height in [20, 30] {
        let node = tree.insert(root).unwrap();
        tree.set_style(
            node,
            Style {
                width: Size::Px(f(100)),
                height: Size::Px(f(height)),
                background: [128, 0, 0, 128],
                ..Style::default()
            },
        );
        nodes.push(node);
    }
    tree.solve(f(400), f(300));

    let mut ui = ui_at(400, 300);
    let host = ui.root();
    let pairs = ui.adopt(host, &tree);
    assert_eq!(pairs.len(), 3);
    assert_eq!(pairs[1].0, nodes[0], "document order is kept");
    step(&mut ui);
    // The kit solves the adopted layout to the rectangles the compact
    // tree solved it to.
    for (node, element) in &pairs {
        assert_eq!(ui.rect(*element), tree.rect(*node));
    }
    assert_eq!(
        ui.shown_look(pairs[1].1).unwrap().background,
        Fill::Solid(Color::rgba(255, 0, 0, 128)),
        "premultiplied bytes become straight alpha"
    );
}

#[test]
fn overlays_respect_the_safe_area_and_offscreen_rows_are_not_drawn() {
    let mut ui = ui_at(800, 600);
    ui.set_safe_area(Edges::px(50, 30, 50, 30));
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(8)
        },
    );
    let dropdown = ui.dropdown(root, &["One", "Two"], 0);
    let scroll = ui.scroll_view(root);
    ui.set_props(scroll, &[Prop::Width(px(200)), Prop::Height(px(100))]);
    for n in 0..200 {
        ui.label(scroll, &format!("row {n}"));
    }
    step(&mut ui);
    let face = ui.rect(dropdown).unwrap();
    assert_eq!(
        (face.x, face.y),
        (f(50), f(30)),
        "the root starts inside the safe area"
    );
    let (x, y) = center(&ui, dropdown);
    click(&mut ui, x, y);
    step(&mut ui);
    let popup = ui
        .navigation_order()
        .first()
        .copied()
        .and_then(|item| ui.parent(item))
        .expect("the open popup traps navigation");
    let placed = ui.rect(popup).unwrap();
    assert_eq!(placed.x, face.x, "the popup hangs under its face");
    assert_eq!(placed.y, face.bottom() + f(4));

    // Two hundred rows, a handful on screen: the list draws those only.
    let mut list = DrawList::default();
    ui.draw(&BakedMetrics, &mut list);
    let rows = list
        .commands
        .iter()
        .filter(|command| matches!(command, DrawCmd::Text { text, .. } if list.text_of(text).starts_with("row ")))
        .count();
    assert!((4..12).contains(&rows), "{rows} rows drawn");
}

#[test]
fn a_wheel_a_menu_and_marked_up_text() {
    let mut ui = ui_at(600, 600);
    let root = ui.root();
    let wheel = ui.add_layout(
        root,
        Layout {
            ..Layout::radial().sized(300, 300)
        },
    );
    let spokes: Vec<_> = (0..4).map(|_| boxed(&mut ui, wheel, 40, 40)).collect();
    let text = ui.label(root, "plain [u]under[/u] [i]slanted[/i] [s]struck[/s]");
    step(&mut ui);
    // Four children: up, right, down, left of the centre at (150, 150),
    // on a circle of radius (300 - 40) / 2.
    let centres: Vec<_> = spokes.iter().map(|id| center(&ui, *id)).collect();
    assert_eq!(centres, vec![(150, 20), (280, 150), (150, 280), (20, 150)]);
    // Directional navigation follows the wheel.
    for spoke in &spokes {
        ui.set_focusable(*spoke, true);
    }
    ui.set_focus(Some(spokes[0]));
    nav(&mut ui, NavAction::Down);
    assert_eq!(ui.focus(), Some(spokes[2]));

    assert_eq!(ui.text(text), Some("plain under slanted struck"));
    let mut list = DrawList::default();
    ui.draw(&BakedMetrics, &mut list);
    let rules = list
        .commands
        .iter()
        .filter(|command| matches!(command, DrawCmd::Plate { rect, .. } if rect.height <= f(2) && rect.width > f(20)))
        .count();
    assert_eq!(rules, 2, "one underline and one strike-through");
    assert!(
        list.commands
            .iter()
            .any(|command| matches!(command, DrawCmd::PushTransform { .. }))
    );

    // A context menu reports the entry chosen and goes away.
    let menu = ui.popup_menu(f(590), f(590), &["Use", "Drop", "Inspect"]);
    step(&mut ui);
    let placed = ui.rect(menu).unwrap();
    assert!(
        placed.right() <= f(600) && placed.bottom() <= f(600),
        "kept on screen: {placed:?}"
    );
    let entries = ui.navigation_order();
    assert_eq!(entries.len(), 3, "navigation is trapped in the menu");
    let (x, y) = center(&ui, entries[1]);
    ui.drain_events().for_each(drop);
    click(&mut ui, x, y);
    assert!(ui.drain_events().any(|event| event
        == Event::Changed {
            id: menu,
            value: Value::Int(1)
        }));
    assert!(!ui.is_live(menu));
}

#[test]
fn a_deep_tree_solves_in_linear_work() {
    // Twenty levels of centred rows inside centred columns: the nesting
    // that makes a container measure each child twice. With a single
    // remembered measurement per element this doubles per level.
    let mut ui = ui_at(800, 600);
    let mut parent = ui.root();
    for level in 0..20 {
        let layout = Layout {
            align: AlignItems::Center,
            justify: Justify::Center,
            ..if level % 2 == 0 {
                Layout::row()
            } else {
                Layout::column()
            }
        };
        let child = ui.add_layout(parent, layout.padded(2));
        ui.label(child, "side");
        parent = child;
    }
    let leaf = ui.label(parent, "the leaf");
    step(&mut ui);
    assert!(ui.rect(leaf).is_some_and(|rect| rect.width > f(0)));
    let elements = u32::try_from(ui.len()).unwrap();
    assert!(
        ui.last_solve_measures() <= elements * 4,
        "{} measurements for {elements} elements",
        ui.last_solve_measures()
    );
}

#[test]
fn a_selector_steps_with_arrows_and_with_left_and_right() {
    let mut ui = ui_at(400, 200);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column()
        },
    );
    let selector = ui.selector(root, &["Low", "Medium", "High"], 0);
    ui.set_props(selector, &[Prop::Width(px(240))]);
    let other = ui.button(root, "Other");
    step(&mut ui);
    assert!(ui.focus_first_in(root));
    assert_eq!(ui.focus(), Some(selector), "the arrows are not focus stops");
    nav(&mut ui, NavAction::Right);
    nav(&mut ui, NavAction::Right);
    nav(&mut ui, NavAction::Right);
    assert_eq!(
        ui.selected(selector),
        Some(0),
        "three steps wrap round three options"
    );
    nav(&mut ui, NavAction::Left);
    assert_eq!(ui.selected(selector), Some(2));
    assert_eq!(
        ui.focus(),
        Some(selector),
        "left and right belong to the selector"
    );
    // The right arrow is the selector's last child.
    let arrow = *ui.children(selector).last().unwrap();
    let (x, y) = center(&ui, arrow);
    ui.drain_events().for_each(drop);
    click(&mut ui, x, y);
    assert_eq!(ui.selected(selector), Some(0));
    assert!(ui.drain_events().any(|event| event
        == Event::Changed {
            id: selector,
            value: Value::Int(0)
        }));
    nav(&mut ui, NavAction::Down);
    assert_eq!(ui.focus(), Some(other));
}

#[test]
fn dragging_a_scroll_view_scrolls_it_and_it_coasts_to_a_stop() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column()
        },
    );
    let scroll = ui.scroll_view(root);
    ui.set_props(scroll, &[Prop::Width(px(200)), Prop::Height(px(200))]);
    let mut rows = Vec::new();
    for n in 0..100 {
        rows.push(ui.button(scroll, &format!("row {n}")));
    }
    step(&mut ui);
    assert!(ui.scroll_limit(scroll).1 > f(1000));

    // Press on a row and drag up by 90 pixels over three frames.
    ui.input(InputEvent::PointerMoved { x: 100, y: 150 });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    for y in [120, 90, 60] {
        ui.input(InputEvent::PointerMoved { x: 100, y });
        step(&mut ui);
    }
    assert_eq!(
        ui.scroll_offset(scroll).1,
        f(90),
        "the content follows the pointer"
    );
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    let clicked = ui
        .drain_events()
        .any(|event| matches!(event, Event::Click(_)));
    assert!(!clicked, "a drag that scrolled is not a click on the row");

    // It keeps moving after release, slows, and stops.
    step(&mut ui);
    let after_one = ui.scroll_offset(scroll).1;
    assert!(after_one > f(90), "inertia carries it on: {after_one:?}");
    for _ in 0..240 {
        step(&mut ui);
    }
    let rest = ui.scroll_offset(scroll).1;
    step(&mut ui);
    assert_eq!(ui.scroll_offset(scroll).1, rest, "and it comes to rest");
    assert!(rest > after_one && rest < ui.scroll_limit(scroll).1);

    // A press and release without moving still clicks the row under it.
    let visible = rows
        .iter()
        .copied()
        .find(|row| {
            ui.rect(*row)
                .is_some_and(|rect| rect.y > f(40) && rect.bottom() < f(180))
        })
        .expect("some row is fully in view");
    let (x, y) = center(&ui, visible);
    click(&mut ui, x, y);
    assert!(
        ui.drain_events()
            .any(|event| event == Event::Click(visible))
    );

    // Dragging the scroll bar thumb to the bottom reaches the end.
    let view = ui.rect(scroll).unwrap();
    let bar_x = (view.right() - f(5)).trunc_int() as i32;
    ui.input(InputEvent::PointerMoved { x: bar_x, y: 100 });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved { x: bar_x, y: 400 });
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    assert_eq!(ui.scroll_offset(scroll).1, ui.scroll_limit(scroll).1);
}

/// A small deterministic generator, so the stress run below is the
/// same run every time.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 33) as u32
    }

    fn below(&mut self, limit: u32) -> u32 {
        self.next() % limit.max(1)
    }
}

/// One scripted session of arbitrary building, restyling, removing and
/// input. Answers the digest at the end.
fn stress_session(seed: u64) -> u64 {
    let mut rng = Lcg(seed);
    let mut ui = ui_at(640, 480);
    let mut live = vec![ui.root()];
    for round in 0..250 {
        let pick = live[rng.below(live.len() as u32) as usize];
        match rng.below(22) {
            0..=4 => {
                let mut layout = match rng.below(5) {
                    0 => Layout::column(),
                    1 => Layout::grid((rng.below(4) + 1) as u16),
                    2 => Layout::radial(),
                    3 => Layout::absolute(Anchors::CENTER),
                    _ => Layout::row(),
                };
                layout.wrap = rng.below(3) == 0;
                layout.grow = f(rng.below(3) as i32);
                layout.shrink = match rng.below(3) {
                    0 => None,
                    n => Some(f(n as i32 - 1)),
                };
                layout.gap = f(rng.below(12) as i32 - 2);
                layout.padding = Edges::all(f(rng.below(10) as i32));
                layout.width = match rng.below(4) {
                    0 => px(rng.below(300) as i32),
                    1 => pct(rng.below(120) as i32),
                    _ => Length::Auto,
                };
                layout.height = match rng.below(4) {
                    0 => px(rng.below(200) as i32),
                    1 => pct(rng.below(120) as i32),
                    _ => Length::Auto,
                };
                if rng.below(6) == 0 {
                    layout.aspect_ratio = Some(Fixed::from_ratio(rng.below(4) as i32, 2));
                }
                if rng.below(5) == 0 {
                    layout.overflow = Overflow::Clip;
                }
                layout.z_index = rng.below(5) as i16 - 2;
                live.push(ui.add_layout(pick, layout));
            }
            5 => live.push(ui.button(pick, "button")),
            6 => live.push(ui.toggle(pick, "toggle", rng.below(2) == 0)),
            7 => live.push(ui.slider(pick, f(0), f(rng.below(3) as i32), f(1))),
            8 => live.push(ui.text_input(pick, "type")),
            9 => {
                let list =
                    ui.virtual_list(pick, rng.below(500), f(rng.below(40) as i32), rng.below(4));
                live.push(list);
            }
            10 => live.push(ui.dropdown(pick, &["a", "b", "c"], rng.below(5))),
            11 => {
                let tabs = ui.tabs(pick);
                live.push(ui.tab(tabs, "one"));
                live.push(ui.tab(tabs, "two"));
                live.push(tabs);
            }
            12 => {
                let label = ui.label(pick, "some [b]text[/b] to [i]lay[/i] out [[ and [u]wrap");
                ui.set_props(
                    label,
                    &[
                        Prop::Wrap(rng.below(2) == 0),
                        Prop::Ellipsis(rng.below(2) == 0),
                    ],
                );
                live.push(label);
            }
            13 => {
                if live.len() > 1 {
                    let at = rng.below(live.len() as u32 - 1) as usize + 1;
                    ui.remove(live.swap_remove(at));
                }
            }
            14 => ui.set_visible(pick, rng.below(4) != 0),
            15 => ui.set_enabled(pick, rng.below(4) != 0),
            16 => {
                let modal = ui.open_modal();
                live.push(ui.button(modal, "ok"));
                if rng.below(2) == 0 {
                    ui.close_modal(modal);
                }
            }
            17 => {
                ui.toast("toast", Fixed::from_ratio(1, 4));
                ui.set_tooltip(pick, Some("tip"));
            }
            18 => {
                let tree = ui.tree(pick);
                let row = ui.tree_item(tree, "row");
                live.push(ui.tree_item(row, "child"));
                ui.set_expanded(row, rng.below(2) == 0);
            }
            19 => {
                ui.set_viewport(rng.below(900), rng.below(700));
                ui.set_text_scale(Fixed::from_ratio(rng.below(40) as i32, 10));
                ui.set_safe_area(Edges::all(f(rng.below(400) as i32)));
            }
            20 => {
                live.push(ui.selector(pick, &["x", "y"], 0));
                ui.popup_menu(f(rng.below(700) as i32), f(rng.below(500) as i32), &["m"]);
            }
            _ => {
                live.push(ui.window(
                    pick,
                    "window",
                    f(rng.below(300) as i32),
                    f(rng.below(300) as i32),
                ));
                live.push(ui.hold_button(pick, "hold", Fixed::from_ratio(1, 10)));
            }
        }
        live.retain(|id| ui.is_live(*id));
        if live.is_empty() {
            live.push(ui.root());
        }
        // A burst of input between edits.
        for _ in 0..rng.below(6) {
            let event = match rng.below(12) {
                0..=3 => InputEvent::PointerMoved {
                    x: rng.below(700) as i32 - 30,
                    y: rng.below(520) as i32 - 20,
                },
                4 => InputEvent::PointerDown(PointerButton::Primary),
                5 => InputEvent::PointerUp(PointerButton::Primary),
                6 => InputEvent::Wheel {
                    dx: f(rng.below(5) as i32 - 2),
                    dy: f(rng.below(9) as i32 - 4),
                },
                7 => InputEvent::Text(['a', 'é', '\u{1f600}', ' '][rng.below(4) as usize]),
                8 => InputEvent::Key {
                    key: [
                        Key::Left,
                        Key::Backspace,
                        Key::Delete,
                        Key::Home,
                        Key::End,
                        Key::A,
                        Key::X,
                        Key::Enter,
                        Key::Tab,
                        Key::PageDown,
                    ][rng.below(10) as usize],
                    down: rng.below(3) != 0,
                    mods: Mods {
                        shift: rng.below(2) == 0,
                        ctrl: rng.below(2) == 0,
                        alt: false,
                    },
                },
                9 => InputEvent::Paste("pasted é text".to_owned()),
                _ => InputEvent::Nav {
                    action: [
                        NavAction::Up,
                        NavAction::Down,
                        NavAction::Left,
                        NavAction::Right,
                        NavAction::Next,
                        NavAction::Prev,
                        NavAction::Submit,
                        NavAction::Cancel,
                    ][rng.below(8) as usize],
                    down: rng.below(3) != 0,
                },
            };
            ui.input(event);
        }
        ui.update(Fixed::from_ratio(rng.below(5) as i32, 60), &BakedMetrics);
        ui.drain_events().for_each(drop);
        if round % 16 == 0 {
            let mut list = DrawList::default();
            ui.draw(&BakedMetrics, &mut list);
        }
    }
    ui.digest()
}

#[test]
fn arbitrary_sessions_neither_panic_nor_diverge() {
    for seed in 1..=4u64 {
        let first = stress_session(seed);
        assert_eq!(
            first,
            stress_session(seed),
            "seed {seed} must replay to the same digest"
        );
    }
}

#[test]
fn fitted_text_shrinks_into_its_box_instead_of_overflowing() {
    let mut ui = ui_at(400, 200);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(4)
        },
    );
    let size_of = |ui: &Interface, id: ElementId| {
        let mut list = DrawList::default();
        ui.draw(&BakedMetrics, &mut list);
        let box_ = ui.physical_rect(id).unwrap();
        list.commands
            .iter()
            .find_map(|command| match command {
                DrawCmd::Text { size, y, .. } if *y >= box_.y && *y < box_.bottom() => Some(*size),
                _ => None,
            })
            .expect("the label draws text")
    };
    let short = ui.label(root, "OK");
    let long = ui.label(root, "A rather longer label");
    for label in [short, long] {
        ui.set_props(
            label,
            &[
                Prop::Width(px(120)),
                Prop::Height(px(24)),
                Prop::FitText(true),
            ],
        );
    }
    step(&mut ui);
    assert_eq!(size_of(&ui, short), f(18), "text that fits keeps its size");
    let shrunk = size_of(&ui, long);
    assert!(
        shrunk < f(18) && shrunk > f(9),
        "shrunk, but not to the floor: {shrunk:?}"
    );
    // The shrunk line fits the box it was shrunk for.
    let mut list = DrawList::default();
    ui.draw(&BakedMetrics, &mut list);
    let width: Fixed = "A rather longer label"
        .chars()
        .map(|ch| BakedMetrics.advance(FontId(0), shrunk, ch))
        .fold(Fixed::ZERO, |sum, advance| sum + advance);
    assert!(width <= f(120), "{width:?}");
}

#[test]
fn an_inline_image_takes_its_place_in_a_line_of_text() {
    let mut ui = ui_at(400, 100);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column()
        },
    );
    let plain = ui.label(root, "Press  to jump");
    let glyph = ui.label(root, "Press [img=7] to jump");
    step(&mut ui);
    let (without, with) = (ui.rect(plain).unwrap().width, ui.rect(glyph).unwrap().width);
    assert!(
        with > without + f(16),
        "the image widens the line by about an em: {without:?} {with:?}"
    );
    let mut list = DrawList::default();
    ui.draw(&BakedMetrics, &mut list);
    let images: Vec<_> = list
        .commands
        .iter()
        .filter_map(|command| match command {
            DrawCmd::Image { rect, image, .. } => Some((*rect, image.id)),
            _ => None,
        })
        .collect();
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].1, ImageId(7));
    assert_eq!(
        (images[0].0.width, images[0].0.height),
        (f(18), f(18)),
        "one em square"
    );
    let line = ui.rect(glyph).unwrap();
    assert!(images[0].0.y >= line.y - f(2) && images[0].0.bottom() <= line.bottom() + f(2));
    assert!(
        !list.text.contains('\u{fffc}'),
        "the placeholder is never drawn as text"
    );
}

// ---------------------------------------------------------------------
// Regression tests. Each is named for what it guards.
// ---------------------------------------------------------------------

/// Everything one scripted set of drags leaves behind.
#[derive(Debug, PartialEq, Eq)]
struct DragOutcome {
    window: Rect,
    slider: Option<Fixed>,
    thumb_scroll: (Fixed, Fixed),
    content_scroll: (Fixed, Fixed),
    drops: Vec<Event>,
}

/// Press at `from`, move to `to` in `moves` equal steps sent
/// `per_frame` at a time, then run `then` before releasing.
fn drag_gesture(
    ui: &mut Interface,
    from: (i32, i32),
    to: (i32, i32),
    moves: i32,
    per_frame: i32,
    then: &mut dyn FnMut(&mut Interface),
) {
    ui.input(InputEvent::PointerMoved {
        x: from.0,
        y: from.1,
    });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    for n in 1..=moves {
        ui.input(InputEvent::PointerMoved {
            x: from.0 + (to.0 - from.0) * n / moves,
            y: from.1 + (to.1 - from.1) * n / moves,
        });
        if n % per_frame == 0 {
            step(ui);
        }
    }
    step(ui);
    then(ui);
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    step(ui);
}

fn drag_session(per_frame: i32) -> DragOutcome {
    let mut ui = ui_at(900, 700);
    let root = ui.root();
    let window = ui.window(root, "Window", f(100), f(100));
    let body = ui.window_body(window);
    ui.label(body, "some content inside the window");
    let slider = ui.slider(root, f(0), f(100), f(10));
    ui.set_layout(
        slider,
        Layout {
            offset: Edges::px(40, 400, 0, 0),
            padding: Edges::symmetric(f(10), Fixed::ZERO),
            ..Layout::absolute(Anchors::TOP_LEFT).sized(320, 30)
        },
    );
    let mut scrolls = Vec::new();
    for x in [450, 680] {
        let scroll = ui.scroll_view(root);
        ui.set_layout(
            scroll,
            Layout {
                offset: Edges::px(x, 60, 0, 0),
                overflow: Overflow::Clip,
                axis: Axis::Column,
                ..Layout::absolute(Anchors::TOP_LEFT).sized(200, 300)
            },
        );
        for n in 0..80 {
            ui.label(scroll, &format!("row {n}"));
        }
        scrolls.push(scroll);
    }
    let item = ui.button(root, "item");
    ui.set_layout(
        item,
        Layout {
            offset: Edges::px(40, 500, 0, 0),
            ..Layout::absolute(Anchors::TOP_LEFT).sized(80, 40)
        },
    );
    ui.set_draggable(item, Some(9));
    let slot = ui.add_layout(
        root,
        Layout {
            offset: Edges::px(300, 480, 0, 0),
            ..Layout::absolute(Anchors::TOP_LEFT).sized(120, 120)
        },
    );
    ui.set_drop_target(slot, true);
    ui.set_hit_mode(slot, HitMode::Block);
    step(&mut ui);
    ui.drain_events().for_each(drop);

    let mut nothing = |_: &mut Interface| {};
    // The window, by its title bar.
    drag_gesture(
        &mut ui,
        (140, 115),
        (340, 215),
        400,
        per_frame,
        &mut nothing,
    );
    // The slider, from near its left end to three quarters along.
    drag_gesture(&mut ui, (60, 415), (275, 415), 400, per_frame, &mut nothing);
    // A scroll bar thumb.
    let bar = ui.rect(scrolls[0]).unwrap();
    let bar_x = (bar.right() - f(5)).trunc_int() as i32;
    drag_gesture(
        &mut ui,
        (bar_x, 70),
        (bar_x, 190),
        400,
        per_frame,
        &mut nothing,
    );
    // The content of the other view, read before the release so inertia
    // has not started.
    let mut content_scroll = (Fixed::ZERO, Fixed::ZERO);
    let other = scrolls[1];
    drag_gesture(&mut ui, (760, 300), (760, 120), 400, per_frame, &mut |ui| {
        content_scroll = ui.scroll_offset(other);
    });
    // Drag and drop.
    ui.drain_events().for_each(drop);
    drag_gesture(&mut ui, (80, 520), (360, 540), 400, per_frame, &mut nothing);
    let drops = ui
        .drain_events()
        .filter(|event| matches!(event, Event::Drop { .. } | Event::DragEnd(_)))
        .collect();
    DragOutcome {
        window: ui.rect(window).unwrap(),
        slider: ui.value(slider),
        thumb_scroll: ui.scroll_offset(scrolls[0]),
        content_scroll,
        drops,
    }
}

/// Every draggable thing follows the pointer from where the press
/// began, so the number of pointer events between layouts cannot matter.
#[test]
fn a_drag_gives_the_same_result_at_any_pointer_event_rate() {
    let once = drag_session(1);
    assert_eq!(
        (once.window.x, once.window.y),
        (f(300), f(200)),
        "the window moved by exactly the pointer's travel"
    );
    assert!(
        once.slider
            .is_some_and(|value| value > f(60) && value < f(80)),
        "{:?}",
        once.slider
    );
    assert!(once.thumb_scroll.1 > f(100), "{:?}", once.thumb_scroll);
    assert_eq!(
        once.content_scroll.1,
        f(180),
        "content follows the pointer one for one"
    );
    assert_eq!(
        once.drops.len(),
        2,
        "one drop and one drag end: {:?}",
        once.drops
    );
    for per_frame in [2, 8, 50] {
        assert_eq!(
            drag_session(per_frame),
            once,
            "{per_frame} pointer events per frame"
        );
    }
}

/// The modal, popup, toast and tooltip layers take their text style
/// from the root, in every theme and when the game restyles the root.
#[test]
fn overlay_text_inherits_the_root_text_style() {
    for theme in [Theme::dark(), Theme::light(), Theme::high_contrast()] {
        let mut ui = ui_at(800, 600);
        ui.set_theme(&theme);
        let root = ui.root();
        let dropdown = ui.dropdown(root, &["One", "Two"], 0);
        let modal = ui.open_modal();
        let in_modal = ui.label(modal, "modal text");
        let toast = ui.toast("toast text", f(5));
        let menu = ui.popup_menu(f(10), f(10), &["Entry"]);
        step(&mut ui);
        let ink = |ui: &Interface, id: ElementId| {
            let look = ui.shown_look(id).unwrap();
            (look.text.color, look.text.size)
        };
        let expected = (theme.tokens.text, theme.tokens.font_size);
        assert_eq!(ink(&ui, in_modal), expected, "modal label");
        let toast_label = ui.children(toast)[0];
        assert_eq!(ink(&ui, toast_label), expected, "toast label");
        let entry = ui.children(ui.children(menu)[0])[0];
        assert_eq!(ink(&ui, entry), expected, "menu entry");
        // A font size and colour the game sets on its root reach them too.
        ui.set_props(
            root,
            &[Prop::FontSize(f(26)), Prop::TextColor(Color::rgb(1, 2, 3))],
        );
        step(&mut ui);
        assert_eq!(ink(&ui, in_modal), (Color::rgb(1, 2, 3), f(26)));
        assert_eq!(ink(&ui, toast_label), (Color::rgb(1, 2, 3), f(26)));
        let _ = dropdown;
    }
}

/// The ink and ground of every piece of text a draw list paints: for
/// each text command, the fill of the last plate before it that covers
/// its origin.
fn inks_and_grounds(list: &DrawList, canvas: Color) -> Vec<(String, Color, Color)> {
    let mut pairs = Vec::new();
    for (at, command) in list.commands.iter().enumerate() {
        let DrawCmd::Text {
            x,
            y,
            text,
            color,
            size,
            ..
        } = command
        else {
            continue;
        };
        let probe = (*x + Fixed::ONE, *y + *size / f(2));
        let mut ground = canvas;
        for earlier in &list.commands[..at] {
            match earlier {
                DrawCmd::Plate { rect, fill, .. } if rect.contains_point(probe.0, probe.1) => {
                    let over = match fill {
                        Fill::Solid(color) => Some(*color),
                        // The darker-on-light or lighter-on-dark stop is
                        // the harder one; take whichever is closer to
                        // the ink.
                        Fill::Linear { from, to, .. } => {
                            Some(if color.contrast(*from) < color.contrast(*to) {
                                *from
                            } else {
                                *to
                            })
                        }
                        Fill::None => None,
                    };
                    if let Some(over) = over {
                        ground =
                            ground.lerp(over.with_alpha(255), fx_ratio(i32::from(over.a), 255));
                    }
                }
                DrawCmd::Image { rect, image, .. }
                    if image.id == ImageId::WHITE && rect.contains_point(probe.0, probe.1) =>
                {
                    ground = ground.lerp(
                        image.tint.with_alpha(255),
                        fx_ratio(i32::from(image.tint.a), 255),
                    );
                }
                _ => {}
            }
        }
        let ink = ground.lerp(color.with_alpha(255), fx_ratio(i32::from(color.a), 255));
        pairs.push((list.text_of(text).to_owned(), ink, ground));
    }
    pairs
}

fn fx_ratio(numerator: i32, denominator: i32) -> Fixed {
    Fixed::from_ratio(numerator, denominator)
}

/// No built-in theme ships text below a readable contrast ratio, on
/// the page or in any overlay, in any widget state.
#[test]
fn every_theme_keeps_text_readable_in_every_widget_state() {
    let states = [
        State::NONE,
        State::HOVER,
        State::PRESSED,
        State::FOCUSED,
        State::CHECKED,
        State::SELECTED,
        State::OPEN,
        State::HOVER.with(State::CHECKED),
        State::HOVER.with(State::SELECTED),
        State::FOCUS_RING.with(State::FOCUSED),
        State::DISABLED,
    ];
    let mut failures = Vec::new();
    for (name, theme) in [
        ("dark", Theme::dark()),
        ("light", Theme::light()),
        ("high contrast", Theme::high_contrast()),
    ] {
        for state in states {
            let mut ui = ui_at(1280, 900);
            ui.set_theme(&theme);
            ui.set_reduced_motion(true);
            let root = ui.root();
            ui.set_layout(
                root,
                Layout {
                    align: AlignItems::Start,
                    wrap: true,
                    ..Layout::row().gapped(8)
                },
            );
            let panel = ui.panel(root);
            let mut widgets = vec![
                ui.button(panel, "Button"),
                ui.toggle(panel, "Toggle", false),
                ui.checkbox(panel, "Check", false),
                ui.radio(panel, "Radio", 1, false),
                ui.segment(panel, "Segment", 2, false),
                ui.dropdown(panel, &["Option"], 0),
                ui.selector(panel, &["Choice", "Other"], 0),
                ui.text_input(panel, "placeholder"),
                ui.hold_button(panel, "Hold", Fixed::ONE),
            ];
            let primary = ui.button(panel, "Primary");
            ui.add_class(primary, class::PRIMARY);
            widgets.push(primary);
            let title = ui.label(panel, "Title");
            ui.add_class(title, class::TITLE);
            let muted = ui.label(panel, "Muted");
            ui.add_class(muted, class::MUTED);
            let badge = ui.label(panel, "7");
            ui.add_class(badge, class::BADGE);
            let tabs = ui.tabs(panel);
            let page = ui.tab(tabs, "Tab one");
            ui.tab(tabs, "Tab two");
            ui.label(page, "Page text");
            let tree = ui.tree(panel);
            widgets.push(ui.tree_item(tree, "Tree row"));
            ui.prompt_row(
                panel,
                &[Prompt {
                    key: "E",
                    pad: "A",
                    label: "Use",
                }],
            );
            let list = ui.virtual_list(panel, 3, f(32), 1);
            ui.set_props(list, &[Prop::Width(px(200)), Prop::Height(px(100))]);
            let window = ui.window(root, "Window title", f(700), f(40));
            let window_body = ui.window_body(window);
            ui.label(window_body, "Window text");
            ui.set_tooltip(widgets[0], Some("Tooltip text"));
            let modal = ui.open_modal();
            ui.label(modal, "Modal text");
            widgets.push(ui.button(modal, "Modal button"));
            ui.toast("Toast text", f(60));
            let menu = ui.popup_menu(f(900), f(500), &["Menu entry", "Second entry"]);
            widgets.extend(ui.children(menu).iter().copied());
            step(&mut ui);
            let rows: Vec<(ElementId, u32)> = ui
                .drain_events()
                .filter_map(|event| match event {
                    Event::BindItem { element, index, .. } => Some((element, index)),
                    _ => None,
                })
                .collect();
            for (row, index) in rows {
                ui.label(row, &format!("List row {index}"));
                widgets.push(row);
            }
            // Tab headers too.
            let headers: Vec<_> = ui.children(ui.children(tabs)[0]).to_vec();
            widgets.extend(headers);
            for widget in &widgets {
                if state == State::DISABLED {
                    ui.set_enabled(*widget, false);
                } else {
                    ui.set_state(*widget, state, true);
                }
            }
            // Rest the pointer on the first button long enough for its tooltip.
            if state == State::NONE {
                let (x, y) = center(&ui, widgets[0]);
                ui.close_modal(modal);
                ui.close_dropdown();
                ui.input(InputEvent::PointerMoved { x, y });
                for _ in 0..45 {
                    step(&mut ui);
                }
            }
            step(&mut ui);
            step(&mut ui);
            let mut list = DrawList::default();
            ui.draw(&BakedMetrics, &mut list);
            let pairs = inks_and_grounds(&list, theme.tokens.background);
            assert!(
                pairs.len() > 20,
                "{name}: the screen must really draw its text"
            );
            // Disabled controls are exempt from the reading ratio but
            // must stay discernible.
            let needed = if state == State::DISABLED {
                f(2)
            } else {
                Fixed::from_ratio(9, 2)
            };
            for (text, ink, ground) in pairs {
                let ratio = ink.contrast(ground);
                if ratio < needed {
                    failures.push(format!(
                        "{name} theme, state {:#x}: {text:?} is #{:02x}{:02x}{:02x} on #{:02x}{:02x}{:02x}, contrast {}.{:02}",
                        state.0,
                        ink.r,
                        ink.g,
                        ink.b,
                        ground.r,
                        ground.g,
                        ground.b,
                        ratio.trunc_int(),
                        (ratio.fract() * f(100)).trunc_int()
                    ));
                }
            }
        }
    }
    failures.sort();
    failures.dedup();
    assert!(
        failures.is_empty(),
        "text below a readable contrast:
{}",
        failures.join(
            "
"
        )
    );
}

/// Focus never rests on an element that is not shown, and a hidden
/// element cannot be activated.
#[test]
fn focus_leaves_an_element_that_becomes_hidden() {
    let mut ui = ui_at(600, 400);
    let root = ui.root();
    let tabs = ui.tabs(root);
    let first = ui.tab(tabs, "A");
    let second = ui.tab(tabs, "B");
    let on_a = ui.button(first, "on A");
    let on_b = ui.button(second, "on B");
    step(&mut ui);
    ui.set_focus(Some(on_a));
    ui.cycle_tab(tabs, true);
    ui.drain_events().for_each(drop);
    nav(&mut ui, NavAction::Submit);
    step(&mut ui);
    let events: Vec<_> = ui.drain_events().collect();
    assert!(
        !events.contains(&Event::Click(on_a)),
        "a button on a hidden tab was clicked: {events:?}"
    );
    assert_ne!(ui.focus(), Some(on_a), "focus stayed on a hidden element");
    assert!(
        events.iter().any(
            |event| matches!(event, Event::FocusChanged { from: Some(id), .. } if *id == on_a)
        )
    );
    // Activating a hidden element directly is refused too.
    ui.activate(on_a);
    assert!(!ui.drain_events().any(|event| event == Event::Click(on_a)));
    // An ancestor hidden or disabled moves focus off its subtree.
    ui.set_focus(Some(on_b));
    ui.set_visible(second, false);
    step(&mut ui);
    assert_ne!(ui.focus(), Some(on_b));
    ui.set_visible(second, true);
    step(&mut ui);
    ui.set_focus(Some(on_b));
    ui.set_enabled(tabs, false);
    step(&mut ui);
    assert_eq!(
        ui.focus(),
        None,
        "nothing under a disabled ancestor can hold focus"
    );
}

/// A closed dropdown lets Up and Down pass; Submit opens it.
#[test]
fn directions_navigate_past_a_closed_dropdown() {
    let mut ui = ui_at(400, 400);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(8)
        },
    );
    let above = ui.button(root, "Above");
    let dropdown = ui.dropdown(root, &["One", "Two", "Three"], 0);
    let below = ui.button(root, "Below");
    step(&mut ui);
    ui.set_focus(Some(above));
    nav(&mut ui, NavAction::Down);
    assert_eq!(ui.focus(), Some(dropdown));
    nav(&mut ui, NavAction::Down);
    assert_eq!(ui.focus(), Some(below), "Down must pass a closed dropdown");
    nav(&mut ui, NavAction::Up);
    nav(&mut ui, NavAction::Up);
    assert_eq!(ui.focus(), Some(above));
    // Submit opens it, directions then move inside the list.
    nav(&mut ui, NavAction::Down);
    nav(&mut ui, NavAction::Submit);
    step(&mut ui);
    nav(&mut ui, NavAction::Down);
    nav(&mut ui, NavAction::Submit);
    assert_eq!(ui.selected(dropdown), Some(1));
}

/// A value the player changes reaches every other element bound to
/// the same key, and a radio unchecked by its sibling writes back.
#[test]
fn a_player_change_reaches_everything_bound_to_the_key() {
    let mut ui = ui_at(500, 400);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(8)
        },
    );
    let slider = ui.slider(root, f(0), f(10), f(0));
    ui.set_slider_step(slider, f(1));
    let label = ui.label(root, "?");
    let twin = ui.slider(root, f(0), f(10), f(0));
    ui.bind(slider, "vol", BindTarget::Value);
    ui.bind(label, "vol", BindTarget::Text);
    ui.bind(twin, "vol", BindTarget::Value);
    ui.set_data("vol", Value::Number(f(3)));
    step(&mut ui);
    assert_eq!(ui.text(label), Some("3"));
    ui.set_focus(Some(slider));
    nav(&mut ui, NavAction::Right);
    step(&mut ui);
    assert_eq!(ui.value(slider), Some(f(4)));
    assert_eq!(
        ui.text(label),
        Some("4"),
        "the label bound to the same key must follow"
    );
    assert_eq!(ui.value(twin), Some(f(4)));
    assert_eq!(ui.take_changed_data(), vec!["vol".to_owned()]);

    let low = ui.radio(root, "Low", 3, true);
    let high = ui.radio(root, "High", 3, false);
    ui.bind(low, "low", BindTarget::Checked);
    ui.bind(high, "high", BindTarget::Checked);
    ui.set_data("low", Value::Bool(true));
    ui.set_data("high", Value::Bool(false));
    step(&mut ui);
    let (x, y) = center(&ui, high);
    click(&mut ui, x, y);
    assert_eq!(ui.data("high"), Some(&Value::Bool(true)));
    assert_eq!(
        ui.data("low"),
        Some(&Value::Bool(false)),
        "the radio that lost the choice writes back"
    );
}

/// When content shrinks under a scrolled view, the offset comes back
/// inside it.
#[test]
fn a_scroll_offset_is_clamped_when_content_shrinks() {
    let mut ui = ui_at(400, 400);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::row().gapped(8)
        },
    );
    let list = ui.virtual_list(root, 1000, f(32), 1);
    ui.set_props(list, &[Prop::Width(px(150)), Prop::Height(px(200))]);
    let view = ui.scroll_view(root);
    ui.set_props(view, &[Prop::Width(px(150)), Prop::Height(px(200))]);
    let rows: Vec<_> = (0..50)
        .map(|n| ui.button(view, &format!("row {n}")))
        .collect();
    step(&mut ui);
    ui.scroll_to(list, f(0), f(1_000_000));
    ui.scroll_to(view, f(0), f(1_000_000));
    step(&mut ui);
    assert!(ui.scroll_offset(list).1 > f(30_000));
    assert!(ui.scroll_offset(view).1 > f(1000));

    ui.set_virtual_count(list, 5);
    for row in &rows[3..] {
        ui.remove(*row);
    }
    ui.drain_events().for_each(drop);
    step(&mut ui);
    assert_eq!(ui.scroll_offset(list).1, f(0));
    assert_eq!(ui.scroll_offset(view).1, f(0));
    let realised = ui
        .children(list)
        .iter()
        .filter(|row| ui.item_index(**row).is_some())
        .count();
    assert_eq!(realised, 5, "the shrunken list shows its rows");
    assert_eq!(
        ui.rect(rows[0]).unwrap().y,
        ui.rect(view).unwrap().y,
        "the first row is back at the top"
    );
    let events: Vec<_> = ui.drain_events().collect();
    assert!(events.contains(&Event::Scrolled(list)) && events.contains(&Event::Scrolled(view)));
}

/// Losing the pointer, or an explicit cancel, ends every capture,
/// press, drag and repeat.
#[test]
fn a_lost_pointer_or_a_cancel_ends_what_was_held() {
    let mut ui = ui_at(500, 300);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(8)
        },
    );
    let slider = ui.slider(root, f(0), f(100), f(50));
    ui.set_props(slider, &[Prop::Width(px(300))]);
    let a = ui.button(root, "A");
    let b = ui.button(root, "B");
    let c = ui.button(root, "C");
    ui.set_draggable(c, Some(1));
    step(&mut ui);
    let (x, y) = center(&ui, slider);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    let held = ui.value(slider);
    ui.input(InputEvent::PointerLeft);
    assert_eq!(
        ui.pressed(),
        None,
        "the press ends when the pointer is lost"
    );
    ui.input(InputEvent::PointerMoved { x: 30, y });
    step(&mut ui);
    assert_eq!(
        ui.value(slider),
        held,
        "a hover after the pointer came back must not drag the slider"
    );

    // A drag in progress ends with its event.
    let (x, y) = center(&ui, c);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved { x: x + 40, y });
    assert!(ui.dragging().is_some());
    ui.drain_events().for_each(drop);
    ui.input(InputEvent::Cancel);
    assert!(ui.dragging().is_none());
    assert!(ui.drain_events().any(|event| event == Event::DragEnd(c)));
    assert!(!ui.state(c).contains(State::DRAGGING));

    // A held direction stops repeating.
    ui.set_key_repeat(Fixed::from_ratio(1, 10), Fixed::from_ratio(1, 10));
    ui.set_focus(Some(slider));
    ui.input(InputEvent::Nav {
        action: NavAction::Down,
        down: true,
    });
    assert_eq!(ui.focus(), Some(a));
    ui.input(InputEvent::Cancel);
    for _ in 0..30 {
        step(&mut ui);
    }
    assert_eq!(
        ui.focus(),
        Some(a),
        "a cancelled direction must not keep repeating"
    );
    let _ = b;
}

/// Dragged content follows the pointer exactly at a fractional
/// scale, there and back.
#[test]
fn drag_scrolling_follows_the_pointer_at_a_fractional_scale() {
    let mut ui = ui_at(1280, 720);
    ui.set_scale_mode(ScaleMode::ScaleWithScreen {
        reference: (1920, 1080),
        fit: ScreenMatch::WidthOrHeight(Fixed::ONE),
    });
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column()
        },
    );
    let view = ui.scroll_view(root);
    ui.set_props(view, &[Prop::Width(px(300)), Prop::Height(px(600))]);
    for n in 0..200 {
        ui.label(view, &format!("row {n}"));
    }
    step(&mut ui);
    ui.input(InputEvent::PointerMoved { x: 100, y: 300 });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    for n in 1..=100 {
        ui.input(InputEvent::PointerMoved { x: 100, y: 300 - n });
    }
    step(&mut ui);
    // One physical pixel is one and a half logical ones here.
    assert_eq!(ui.scroll_offset(view).1, f(150));
    for n in 1..=100 {
        ui.input(InputEvent::PointerMoved { x: 100, y: 200 + n });
    }
    step(&mut ui);
    assert_eq!(
        ui.scroll_offset(view).1,
        f(0),
        "back where the pointer started"
    );
}

/// Removing a modal's plate takes its backdrop with it.
#[test]
fn removing_a_modal_plate_closes_the_modal() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let behind = ui.button(root, "behind");
    step(&mut ui);
    let before = ui.len();
    let modal = ui.open_modal();
    ui.label(modal, "text");
    step(&mut ui);
    assert!(ui.remove(modal));
    step(&mut ui);
    assert_eq!(ui.top_modal(), None);
    assert_eq!(ui.len(), before, "nothing of the modal is left behind");
    let (x, y) = center(&ui, behind);
    ui.drain_events().for_each(drop);
    click(&mut ui, x, y);
    assert!(ui.drain_events().any(|event| event == Event::Click(behind)));
}

/// Building under a stale parent builds nothing.
#[test]
fn building_under_a_stale_parent_is_a_miss() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let panel = ui.panel(root);
    step(&mut ui);
    ui.remove(panel);
    let before = (ui.len(), ui.children(root).len());
    let orphan = ui.button(panel, "late");
    let plain = ui.add(panel);
    let nested = ui.label(orphan, "inside");
    assert!(!ui.is_live(orphan) && !ui.is_live(plain) && !ui.is_live(nested));
    assert_eq!(
        (ui.len(), ui.children(root).len()),
        before,
        "nothing landed on the root"
    );
    assert!(!ui.is_live(ElementId::NONE));
}

/// A size transition under way survives an unrelated style change.
#[test]
fn a_running_size_transition_survives_another_style_change() {
    let mut ui = ui_at(600, 300);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::row()
        },
    );
    let plate = ui.add(root);
    ui.set_props(
        plate,
        &[
            Prop::Width(px(100)),
            Prop::Height(px(40)),
            Prop::Transition(Transition::ms(1000, Easing::Linear)),
        ],
    );
    step(&mut ui);
    ui.set_prop(plate, Prop::Width(px(300)));
    ui.update(Fixed::ZERO, &BakedMetrics);
    ui.update(Fixed::from_ratio(1, 2), &BakedMetrics);
    assert_eq!(ui.rect(plate).unwrap().width, f(200));
    ui.set_prop(plate, Prop::Background(Fill::Solid(Color::rgb(200, 0, 0))));
    ui.update(Fixed::from_ratio(1, 100), &BakedMetrics);
    let width = ui.rect(plate).unwrap().width;
    assert!(
        width >= f(200) && width < f(215),
        "the width jumped to {width:?}"
    );
    ui.update(f(2), &BakedMetrics);
    assert_eq!(ui.rect(plate).unwrap().width, f(300));
}

/// An explicit link is followed only to something that can take
/// focus now; otherwise the geometric search decides.
#[test]
fn a_navigation_link_to_an_unreachable_element_is_not_followed() {
    let (mut ui, b) = button_grid();
    ui.set_focus(Some(b[0]));
    ui.set_nav_link(b[0], NavDir::Right, Some(b[5]));
    ui.set_enabled(b[5], false);
    nav(&mut ui, NavAction::Right);
    assert_eq!(
        ui.focus(),
        Some(b[1]),
        "a disabled link target falls through to the neighbour"
    );
    ui.set_enabled(b[5], true);
    ui.set_visible(b[5], false);
    ui.set_focus(Some(b[0]));
    nav(&mut ui, NavAction::Right);
    assert_eq!(ui.focus(), Some(b[1]), "so does a hidden one");
    // A link out of an open modal is not followed either.
    ui.set_visible(b[5], true);
    let modal = ui.open_modal();
    let inside = ui.button(modal, "inside");
    step(&mut ui);
    ui.set_focus(Some(inside));
    ui.set_nav_link(inside, NavDir::Down, Some(b[0]));
    nav(&mut ui, NavAction::Down);
    assert_eq!(
        ui.focus(),
        Some(inside),
        "focus must not leave the modal by a link"
    );
}

/// With nothing in line, a sideways press does not wander to
/// whatever is slightly further along.
#[test]
fn a_sideways_press_in_a_vertical_menu_goes_nowhere() {
    let mut ui = ui_at(600, 400);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(8)
        },
    );
    let play = ui.button(root, "Play");
    let options = ui.button(root, "Options and accessibility");
    let quit = ui.button(root, "Quit");
    step(&mut ui);
    ui.set_focus(Some(play));
    nav(&mut ui, NavAction::Right);
    assert_eq!(ui.focus(), Some(play));
    nav(&mut ui, NavAction::Down);
    assert_eq!(ui.focus(), Some(options));
    nav(&mut ui, NavAction::Left);
    assert_eq!(ui.focus(), Some(options));
    nav(&mut ui, NavAction::Down);
    assert_eq!(ui.focus(), Some(quit));
}

/// Focus is never dropped without saying so, and navigation carries
/// on from where it was.
#[test]
fn losing_the_focused_element_is_reported_and_navigation_carries_on() {
    let (mut ui, b) = button_grid();
    ui.set_focus(Some(b[4]));
    step(&mut ui);
    ui.drain_events().for_each(drop);
    ui.remove(b[4]);
    let events: Vec<_> = ui.drain_events().collect();
    assert!(
        events.contains(&Event::FocusChanged {
            from: Some(b[4]),
            to: None
        }),
        "removing the focused element must say so: {events:?}"
    );
    step(&mut ui);
    nav(&mut ui, NavAction::Right);
    assert_eq!(
        ui.focus(),
        Some(b[5]),
        "the neighbour of where focus was, not the first element"
    );

    // A context menu gives focus back to what had it.
    ui.set_focus(Some(b[1]));
    let menu = ui.popup_menu(f(50), f(50), &["One", "Two"]);
    step(&mut ui);
    assert!(
        ui.focus().is_some_and(|id| id != b[1]),
        "a pad opens the menu focused"
    );
    nav(&mut ui, NavAction::Cancel);
    assert!(!ui.is_live(menu));
    assert_eq!(ui.focus(), Some(b[1]));

    // Jumping a virtual list to its end keeps focus in the list.
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let list = ui.virtual_list(root, 200, f(30), 1);
    ui.set_props(list, &[Prop::Width(px(200)), Prop::Height(px(240))]);
    step(&mut ui);
    let first = ui.children(list)[0];
    ui.set_focus(Some(first));
    ui.input(InputEvent::Key {
        key: Key::End,
        down: true,
        mods: Mods::default(),
    });
    ui.input(InputEvent::Key {
        key: Key::End,
        down: false,
        mods: Mods::default(),
    });
    step(&mut ui);
    step(&mut ui);
    let focused = ui.focus().expect("focus stays in the list");
    assert!(
        ui.item_index(focused).is_some_and(|item| item >= 190),
        "{:?}",
        ui.item_index(focused)
    );
}

/// A recycled row is not drawn until it has been laid out with its
/// new item.
#[test]
fn a_recycled_row_never_shows_its_previous_item() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let list = ui.virtual_list(root, 1000, f(30), 1);
    ui.set_props(list, &[Prop::Width(px(200)), Prop::Height(px(240))]);
    let fill = |ui: &mut Interface| {
        let rows: Vec<_> = ui
            .drain_events()
            .filter_map(|event| match event {
                Event::BindItem { element, index, .. } => Some((element, index)),
                _ => None,
            })
            .collect();
        for (row, index) in rows {
            ui.clear_children(row);
            ui.label(row, &format!("item {index}"));
        }
    };
    let drawn = |ui: &Interface| {
        let mut list = DrawList::default();
        ui.draw(&BakedMetrics, &mut list);
        list.commands
            .iter()
            .filter_map(|command| match command {
                DrawCmd::Text { text, .. } => Some(list.text_of(text).to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    step(&mut ui);
    fill(&mut ui);
    step(&mut ui);
    assert!(drawn(&ui).contains(&"item 0".to_owned()));
    // Jump far away: the frame drawn before the game has filled the rows
    // must not show the old items in them.
    ui.scroll_to(list, f(0), f(15_000));
    step(&mut ui);
    let stale = drawn(&ui);
    assert!(
        stale.is_empty(),
        "rows awaiting their content were drawn: {stale:?}"
    );
    fill(&mut ui);
    step(&mut ui);
    assert!(drawn(&ui).contains(&"item 500".to_owned()));
}

/// Markup that changes without the letters changing still lays out
/// again.
#[test]
fn a_change_of_markup_alone_relayouts() {
    let mut ui = ui_at(600, 300);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column()
        },
    );
    let label = ui.label(root, "[size=16]Hi[/size]");
    step(&mut ui);
    let small = ui.rect(label).unwrap();
    ui.set_text(label, "[size=64]Hi[/size]");
    step(&mut ui);
    let large = ui.rect(label).unwrap();
    assert!(large.height > small.height * f(3), "{small:?} -> {large:?}");
    let keyed = ui.label_key(root, "k");
    ui.localize(&|_| Some("[size=16]Yo[/size]".to_owned()));
    step(&mut ui);
    let before = ui.rect(keyed).unwrap();
    ui.localize(&|_| Some("[size=64]Yo[/size]".to_owned()));
    step(&mut ui);
    assert!(ui.rect(keyed).unwrap().height > before.height * f(3));
}

/// A disabled control does not show hover or press.
#[test]
fn a_disabled_control_does_not_look_hovered() {
    let mut ui = ui_at(300, 200);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column()
        },
    );
    let button = ui.button(root, "Off");
    ui.set_enabled(button, false);
    ui.set_reduced_motion(true);
    step(&mut ui);
    let resting = *ui.shown_look(button).unwrap();
    let (x, y) = center(&ui, button);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    step(&mut ui);
    assert_eq!(*ui.shown_look(button).unwrap(), resting);
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
}

/// Popups are placed where they can be seen, and let go when the
/// page moves under them.
#[test]
fn popups_are_placed_in_view_and_follow_their_owner() {
    let mut ui = ui_at(800, 600);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column()
        },
    );
    let page = ui.scroll_view(root);
    ui.set_props(page, &[Prop::Width(px(400)), Prop::Height(px(300))]);
    let options: Vec<String> = (0..30).map(|n| format!("Option {n}")).collect();
    let borrowed: Vec<&str> = options.iter().map(String::as_str).collect();
    let dropdown = ui.dropdown(page, &borrowed, 25);
    for n in 0..40 {
        ui.label(page, &format!("line {n}"));
    }
    let tipped = ui.button(root, "tip");
    ui.set_layout(tipped, Layout::absolute(Anchors::BOTTOM_RIGHT));
    ui.set_tooltip(
        tipped,
        Some("a tooltip long enough that it would poke out of the right edge"),
    );
    step(&mut ui);

    // Opened by keys, the chosen option is focused and in view.
    ui.set_focus(Some(dropdown));
    nav(&mut ui, NavAction::Submit);
    step(&mut ui);
    step(&mut ui);
    let chosen = ui.focus().expect("the selected option takes focus");
    let popup = ui.parent(chosen).unwrap();
    let (view, row) = (ui.rect(popup).unwrap(), ui.rect(chosen).unwrap());
    assert!(
        row.y >= view.y && row.bottom() <= view.bottom(),
        "option at {row:?} outside {view:?}"
    );
    assert!(ui.scroll_offset(popup).1 > f(0));
    // Scrolling the page under the list closes it rather than strand it.
    ui.scroll_to(page, f(0), f(120));
    step(&mut ui);
    assert!(!ui.is_live(popup));
    assert_eq!(ui.focus(), Some(dropdown));

    // A tooltip is never drawn outside the screen, and its delay is the
    // game's to set.
    ui.set_tooltip_delay(Fixed::from_ratio(1, 10));
    let (x, y) = center(&ui, tipped);
    ui.input(InputEvent::PointerMoved { x, y });
    let mut seen = false;
    for _ in 0..20 {
        step(&mut ui);
        let mut list = DrawList::default();
        ui.draw(&BakedMetrics, &mut list);
        for command in &list.commands {
            if let DrawCmd::Text { x, text, .. } = command
                && list.text_of(text).starts_with("a tooltip")
            {
                seen = true;
                assert!(*x < f(800) - f(100), "the tooltip was drawn at x {x:?}");
            }
        }
    }
    assert!(seen, "the tooltip shows after its shortened delay");
}

/// No number a caller passes makes the interface do unbounded work,
/// divide by zero or panic.
#[test]
fn hostile_numbers_are_bounded_and_never_panic() {
    let mut ui = ui_at(800, 600);
    let root = ui.root();
    let list = ui.virtual_list(root, u32::MAX, f(1), u32::MAX);
    ui.set_props(list, &[Prop::Width(px(800)), Prop::Height(px(600))]);
    step(&mut ui);
    assert!(
        ui.children(list).len() <= 4096,
        "{} rows realised",
        ui.children(list).len()
    );
    ui.scroll_to(list, Fixed::MAX, Fixed::MAX);
    step(&mut ui);
    assert!(ui.children(list).len() <= 4096 * 2);
    ui.remove(list);

    let grid = ui.add_layout(root, Layout::grid(2));
    let far = ui.add_layout(
        grid,
        Layout {
            row: Some((60_000, 60_000)),
            column: Some((60_000, 60_000)),
            ..Layout::default().sized(10, 10)
        },
    );
    ui.add_layout(grid, Layout::default().sized(10, 10));
    step(&mut ui);
    assert!(ui.last_solve_measures() < 64);
    assert!(
        ui.rect(far).unwrap().y < f(700),
        "a far row index is clamped, not laid out a mile down"
    );

    // Reversed, zero, negative and extreme values through every setter.
    let slider = ui.slider(root, f(10), f(-10), Fixed::MAX);
    ui.set_slider_step(slider, -f(3));
    ui.set_value(slider, Fixed::MIN);
    let zero_range = ui.slider(root, f(5), f(5), f(5));
    ui.set_value(zero_range, f(9));
    ui.progress(root, Fixed::MIN);
    ui.pips(root, u32::MAX, u32::MAX);
    ui.hold_button(root, "hold", -f(1));
    let odd = ui.add_layout(
        root,
        Layout {
            aspect_ratio: Some(Fixed::ZERO),
            gap: Fixed::MIN,
            grow: -f(5),
            shrink: Some(Fixed::MAX),
            width: Length::Percent(Fixed::MAX),
            height: Length::Px(Fixed::MIN),
            min_width: Length::Px(Fixed::MAX),
            max_width: Length::Px(Fixed::MIN),
            padding: Edges::all(Fixed::MAX),
            margin: Edges::all(Fixed::MIN),
            columns: vec![
                Track::Fr(Fixed::ZERO),
                Track::Fr(-f(1)),
                Track::Px(Fixed::MIN),
            ],
            display: Display::Grid,
            ..Layout::default()
        },
    );
    ui.label(odd, "text in an impossible box");
    ui.set_props(
        odd,
        &[
            Prop::Transition(Transition {
                duration: -f(1),
                delay: Fixed::MAX,
                easing: Easing::Steps(0),
            }),
            Prop::Scale(Fixed::ZERO),
            Prop::Opacity(Fixed::MAX),
            Prop::FontSize(Fixed::ZERO),
        ],
    );
    let animation = ui.add_animation(Animation::between(
        Fixed::ZERO,
        &[Prop::Width(px(0))],
        &[Prop::Width(px(-5))],
    ));
    ui.play(odd, animation);
    ui.set_key_repeat(-f(1), Fixed::ZERO);
    ui.set_tooltip_delay(Fixed::MIN);
    ui.set_text_scale(Fixed::ZERO);
    ui.set_dpi_scale(Fixed::ZERO);
    ui.set_scale_mode(ScaleMode::ScaleWithScreen {
        reference: (0, 0),
        fit: ScreenMatch::WidthOrHeight(Fixed::MAX),
    });
    ui.set_safe_area(Edges::all(Fixed::MAX));
    ui.set_view_projection([Fixed::MAX; 16]);
    ui.set_world_anchor(
        odd,
        Some(WorldAnchor {
            clamp_margin: Some(Fixed::MAX),
            ..WorldAnchor::at(Fixed::MIN, Fixed::MAX, Fixed::ZERO)
        }),
    );
    ui.set_scrollbar_style(Some(ScrollbarStyle {
        thickness: Fixed::MIN,
        inset: Fixed::MAX,
        min_length: Fixed::MIN,
        radius: Fixed::MIN,
        color: Color::WHITE,
    }));
    for (width, height) in [(0, 0), (1, u32::MAX), (u32::MAX, u32::MAX), (640, 480)] {
        ui.set_viewport(width, height);
        ui.input(InputEvent::PointerMoved {
            x: i32::MIN,
            y: i32::MAX,
        });
        ui.input(InputEvent::PointerDown(PointerButton::Primary));
        ui.input(InputEvent::Wheel {
            dx: Fixed::MAX,
            dy: Fixed::MIN,
        });
        ui.input(InputEvent::PointerUp(PointerButton::Primary));
        ui.update(Fixed::MAX, &BakedMetrics);
        ui.update(Fixed::MIN, &BakedMetrics);
        ui.update(Fixed::ZERO, &BakedMetrics);
        let mut list = DrawList::default();
        ui.draw(&BakedMetrics, &mut list);
        let _ = ui.digest();
    }
}

/// A press and a drag inside one frame select from the press; the
/// caret steps over whole clusters.
#[test]
fn text_selection_starts_at_the_press_and_steps_whole_clusters() {
    let mut ui = ui_at(400, 100);
    let root = ui.root();
    let field = ui.text_input(root, "");
    ui.set_props(field, &[Prop::Width(px(300))]);
    step(&mut ui);
    ui.set_focus(Some(field));
    for ch in "0123456789012345678901234567".chars() {
        ui.input(InputEvent::Text(ch));
    }
    step(&mut ui);
    let rect = ui.rect(field).unwrap();
    let left = rect.x.trunc_int() as i32 + 12;
    let y = center(&ui, field).1;
    // Digits are 7/13 of the 18 px size wide: about 9.7 px each.
    ui.input(InputEvent::PointerMoved { x: left + 49, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved { x: left + 97, y });
    step(&mut ui);
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    assert_eq!(
        ui.input_selection(field),
        Some(5..10),
        "from the press point, not the old caret"
    );

    // One Backspace removes a whole joined emoji, an accented letter, a flag.
    let family = "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}";
    for cluster in [
        family,
        "e\u{301}",
        "\u{1f1eb}\u{1f1f7}",
        "\u{1f44d}\u{1f3fd}",
    ] {
        ui.set_input_text(field, &format!("a{cluster}"));
        ui.input(InputEvent::Key {
            key: Key::Backspace,
            down: true,
            mods: Mods::default(),
        });
        ui.input(InputEvent::Key {
            key: Key::Backspace,
            down: false,
            mods: Mods::default(),
        });
        assert_eq!(
            ui.input_text(field),
            "a",
            "one press must remove all of {cluster:?}"
        );
    }
}

/// A press on coasting content stops it.
#[test]
fn a_press_stops_a_coasting_list() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let scroll = ui.scroll_view(root);
    ui.set_props(scroll, &[Prop::Width(px(200)), Prop::Height(px(200))]);
    for n in 0..200 {
        ui.label(scroll, &format!("row {n}"));
    }
    step(&mut ui);
    ui.input(InputEvent::PointerMoved { x: 100, y: 180 });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    for y in [150, 110, 60] {
        ui.input(InputEvent::PointerMoved { x: 100, y });
        step(&mut ui);
    }
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    step(&mut ui);
    let coasting = ui.scroll_offset(scroll).1;
    step(&mut ui);
    assert!(
        ui.scroll_offset(scroll).1 > coasting,
        "the fixture must really coast"
    );
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    let held = ui.scroll_offset(scroll).1;
    for _ in 0..10 {
        step(&mut ui);
    }
    assert_eq!(
        ui.scroll_offset(scroll).1,
        held,
        "content held under a still pointer must not move"
    );
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    for _ in 0..10 {
        step(&mut ui);
    }
    assert_eq!(
        ui.scroll_offset(scroll).1,
        held,
        "and a still release does not fling it"
    );
}

/// A drag whose source was removed ends quietly; no event names a
/// dead element.
#[test]
fn a_drag_whose_source_was_removed_names_no_dead_element() {
    let mut ui = ui_at(400, 200);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::row().gapped(40)
        },
    );
    let item = ui.button(root, "item");
    ui.set_draggable(item, Some(1));
    let slot = ui.add_layout(root, Layout::default().sized(100, 100));
    ui.set_drop_target(slot, true);
    ui.set_hit_mode(slot, HitMode::Block);
    step(&mut ui);
    let (x, y) = center(&ui, item);
    let (tx, ty) = center(&ui, slot);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved { x: tx, y: ty });
    ui.remove(item);
    ui.remove(slot);
    ui.drain_events().for_each(drop);
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    step(&mut ui);
    let events: Vec<_> = ui.drain_events().collect();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::Drop { .. } | Event::DragEnd(_))),
        "{events:?}"
    );
    assert!(ui.dragging().is_none());
}

/// State that changes what the next input does is in the digest.
#[test]
fn the_digest_sees_captures_popups_and_how_focus_is_driven() {
    let build = || {
        let mut ui = ui_at(400, 300);
        let root = ui.root();
        ui.set_layout(
            root,
            Layout {
                align: AlignItems::Start,
                ..Layout::column()
            },
        );
        let dropdown = ui.dropdown(root, &["a", "b"], 0);
        let slider = ui.slider(root, f(0), f(10), f(5));
        ui.set_props(slider, &[Prop::Width(px(200))]);
        step(&mut ui);
        (ui, dropdown, slider)
    };
    let (plain, _, _) = build();
    let (mut pressed, _, slider) = build();
    let (x, y) = center(&pressed, slider);
    pressed.input(InputEvent::PointerMoved { x, y });
    pressed.input(InputEvent::PointerDown(PointerButton::Primary));
    let (mut hovering, _, slider) = build();
    let (x, y) = center(&hovering, slider);
    hovering.input(InputEvent::PointerMoved { x, y });
    assert_ne!(
        pressed.digest(),
        hovering.digest(),
        "a held slider is not a hovered one"
    );

    // Two presses that leave everything visible the same — pointer,
    // pressed element, scroll offset — but were made two pixels apart:
    // the next move scrolls them differently, so they are not one state.
    let held_at = |press_y: i32| {
        let mut ui = ui_at(300, 300);
        let root = ui.root();
        let scroll = ui.scroll_view(root);
        ui.set_props(scroll, &[Prop::Width(px(200)), Prop::Height(px(200))]);
        for n in 0..60 {
            ui.label(scroll, &format!("row {n}"));
        }
        step(&mut ui);
        ui.input(InputEvent::PointerMoved { x: 100, y: press_y });
        ui.input(InputEvent::PointerDown(PointerButton::Primary));
        ui.input(InputEvent::PointerMoved { x: 100, y: 150 });
        (ui.scroll_offset(scroll), ui.pressed(), ui.digest())
    };
    let (near, far) = (held_at(150), held_at(152));
    assert_eq!(
        (near.0, near.1),
        (far.0, far.1),
        "the fixture must differ only in the capture"
    );
    assert_ne!(
        near.2, far.2,
        "where a drag was pressed changes what the next move does"
    );
    let (mut by_keys, dropdown, _) = build();
    let (mut by_pointer, other, _) = build();
    by_keys.set_focus(Some(dropdown));
    by_pointer.set_focus(Some(other));
    by_keys.input(InputEvent::Key {
        key: Key::A,
        down: true,
        mods: Mods::default(),
    });
    assert_ne!(
        by_keys.digest(),
        by_pointer.digest(),
        "focus driven by keys is not focus by pointer"
    );
    assert_ne!(plain.digest(), by_pointer.digest());
}

/// Text that comes from data is shown as written.
#[test]
fn data_text_is_never_read_as_markup() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column()
        },
    );
    let hostile = "[size=512]x[img=3]";
    let bound = ui.label(root, "");
    ui.bind(bound, "name", BindTarget::Text);
    ui.set_data("name", Value::Text(hostile.to_owned()));
    let plain = ui.label_plain(root, hostile);
    let escaped = ui.label(root, &escape_markup(hostile));
    let dropdown = ui.dropdown(root, &[hostile], 0);
    step(&mut ui);
    for id in [bound, plain, escaped, ui.children(dropdown)[0]] {
        assert_eq!(ui.text(id), Some(hostile));
        assert!(
            ui.rect(id).unwrap().height < f(40),
            "the size tag was obeyed"
        );
    }
}

/// The game's rules survive a theme switch, rules can reach every
/// layout field, and wrapping text gives way in a row.
#[test]
fn game_rules_outlive_the_theme_and_wrapping_text_gives_way() {
    let mut ui = ui_at(600, 400);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column()
        },
    );
    let mut sheet = StyleSheet::new();
    sheet.rule(
        Selector::class("card"),
        &[
            Prop::Width(px(300)),
            Prop::Background(Fill::Solid(Color::rgb(9, 9, 9))),
            Prop::Overflow(Overflow::Clip),
            Prop::ZIndex(3),
            Prop::Gap(f(12)),
        ],
    );
    sheet.rule(
        Selector::class("fixed"),
        &[
            Prop::Shrink(Fixed::ZERO),
            Prop::Basis(px(64)),
            Prop::Height(px(64)),
        ],
    );
    ui.add_style_sheet(&sheet);
    let card = ui.add_with(root, "card");
    let icon = ui.add_with(card, "fixed");
    let text = ui.label(
        card,
        "a description long enough that it has to wrap inside the card it sits in",
    );
    ui.set_prop(text, Prop::Wrap(true));
    step(&mut ui);
    let look = |ui: &Interface| ui.shown_look(card).unwrap().background;
    assert_eq!(look(&ui), Fill::Solid(Color::rgb(9, 9, 9)));
    ui.set_theme(&Theme::light());
    step(&mut ui);
    assert_eq!(
        look(&ui),
        Fill::Solid(Color::rgb(9, 9, 9)),
        "the game's sheet must survive a theme switch"
    );
    assert_eq!(ui.tokens().background, Theme::light().tokens.background);

    let (card_rect, icon_rect, text_rect) = (
        ui.rect(card).unwrap(),
        ui.rect(icon).unwrap(),
        ui.rect(text).unwrap(),
    );
    assert_eq!(icon_rect.width, f(64));
    assert_eq!(
        text_rect.right(),
        card_rect.right(),
        "the text takes exactly the room that is left"
    );
    assert!(text_rect.height > f(40), "and wraps there");
}

/// Prompt rows and animations that are removed leave nothing
/// behind.
#[test]
fn removed_prompt_rows_and_animations_do_not_accumulate() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    for _ in 0..50 {
        let row = ui.prompt_row(
            root,
            &[Prompt {
                key: "E",
                pad: "A",
                label: "Use",
            }],
        );
        ui.remove(row);
    }
    assert!(
        ui.prompts.len() <= 1,
        "{} prompt glyphs kept",
        ui.prompts.len()
    );
    let plate = boxed(&mut ui, root, 40, 40);
    let mut ids = Vec::new();
    for _ in 0..50 {
        let id = ui.add_animation(pulse(Fixed::ONE, Fixed::ZERO));
        ui.play(plate, id);
        ui.remove_animation(id);
        ids.push(id);
    }
    assert!(
        ids.iter().all(|id| *id == ids[0]),
        "the freed slot is used again"
    );
    assert!(!ui.is_animating(plate));
    step(&mut ui);
}

/// A caption-less toggle lines up, the ring follows keys only, and
/// scroll bars take a style.
#[test]
fn toggles_line_up_rings_follow_keys_and_scroll_bars_take_a_style() {
    let mut ui = ui_at(500, 400);
    ui.set_reduced_motion(true);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::End,
            ..Layout::column().gapped(8)
        },
    );
    let button = ui.button(root, "Button");
    let toggle = ui.toggle(root, "", true);
    let check = ui.checkbox(root, "", true);
    let view = ui.scroll_view(root);
    ui.set_props(view, &[Prop::Width(px(200)), Prop::Height(px(100))]);
    for n in 0..40 {
        ui.label(view, &format!("row {n}"));
    }
    step(&mut ui);
    let edge = ui.rect(button).unwrap().right();
    for id in [toggle, check] {
        let mark = ui.children(id)[0];
        assert_eq!(
            ui.rect(mark).unwrap().right(),
            edge,
            "the mark ends flush with the other controls"
        );
    }
    // A click focuses without the ring; a key brings it out.
    let (x, y) = center(&ui, button);
    click(&mut ui, x, y);
    step(&mut ui);
    assert_eq!(ui.focus(), Some(button));
    assert!(!ui.state(button).contains(State::FOCUS_RING));
    assert_ne!(
        ui.shown_look(button).unwrap().border.color,
        ui.tokens().focus
    );
    ui.input(InputEvent::Key {
        key: Key::A,
        down: true,
        mods: Mods::default(),
    });
    step(&mut ui);
    assert!(ui.state(button).contains(State::FOCUS_RING));
    assert_eq!(
        ui.shown_look(button).unwrap().border.color,
        ui.tokens().focus
    );

    let style = ScrollbarStyle {
        thickness: f(12),
        inset: f(2),
        min_length: f(40),
        radius: Fixed::ZERO,
        color: Color::rgb(1, 200, 3),
    };
    ui.set_scrollbar_style(Some(style));
    let mut list = DrawList::default();
    ui.draw(&BakedMetrics, &mut list);
    assert!(list.commands.iter().any(|command| matches!(
        command,
        DrawCmd::Plate { rect, fill: Fill::Solid(color), .. } if *color == style.color && rect.width == f(12) && rect.height >= f(40)
    )));
}

/// Setting a bar to the value it already shows does no work.
#[test]
fn an_unchanged_progress_value_does_not_dirty_layout() {
    let mut ui = ui_at(300, 200);
    let root = ui.root();
    let empty = ui.progress(root, Fixed::ZERO);
    let half = ui.progress(root, Fixed::from_ratio(1, 2));
    step(&mut ui);
    assert!(!ui.layout_dirty);
    ui.set_value(empty, Fixed::ZERO);
    ui.set_value(half, Fixed::from_ratio(1, 2));
    assert!(
        !ui.layout_dirty && !ui.style_dirty,
        "an unchanged value must not ask for a new layout"
    );
    ui.set_value(empty, Fixed::from_ratio(1, 4));
    assert!(ui.layout_dirty);
    step(&mut ui);
    let fill = ui.children(empty)[0];
    assert_eq!(
        ui.rect(fill).unwrap().width,
        ui.rect(empty).unwrap().width / f(4)
    );
}

// ----- second review ---------------------------------------------------

/// Paragraphs in a column keep their lines: a scroll view of them
/// scrolls, a short dialog does not squash its body, and an explicit
/// shrink of zero opts out of the row default.
#[test]
fn wrapped_paragraphs_in_a_column_keep_their_lines_and_scroll() {
    let text =
        "a paragraph of the codex long enough to wrap over about four lines in a narrow view";
    let mut ui = ui_at(800, 600);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::row().gapped(20)
        },
    );
    let view = ui.scroll_view(root);
    ui.set_props(view, &[Prop::Width(px(300)), Prop::Height(px(200))]);
    let line = ui.label(view, "x");
    let paragraphs: Vec<_> = (0..8)
        .map(|_| {
            let id = ui.label(view, text);
            ui.set_prop(id, Prop::Wrap(true));
            id
        })
        .collect();
    // The same paragraph with all the room it wants, for its natural
    // height.
    let free = ui.add_layout(root, Layout::column());
    ui.set_props(free, &[Prop::Width(px(300))]);
    let natural = ui.label(free, text);
    ui.set_prop(natural, Prop::Wrap(true));
    // A short dialog: title, body, button.
    let dialog = ui.add_layout(root, Layout::column());
    ui.set_props(dialog, &[Prop::Width(px(300)), Prop::Height(px(100))]);
    ui.label(dialog, "Title");
    let body = ui.label(dialog, text);
    ui.set_prop(body, Prop::Wrap(true));
    ui.button(dialog, "OK");
    // An explicit shrink in a column still stops at the content.
    let tight = ui.add_layout(root, Layout::column());
    ui.set_props(tight, &[Prop::Width(px(300)), Prop::Height(px(40))]);
    let squeezed = ui.label(tight, text);
    ui.set_props(squeezed, &[Prop::Wrap(true), Prop::Shrink(Fixed::ONE)]);
    step(&mut ui);

    let one_line = ui.rect(line).unwrap().height;
    let full = ui.rect(natural).unwrap().height;
    assert!(full >= one_line * f(3), "the fixture must wrap: {full:?}");
    let mut bottom = ui.rect(line).unwrap().bottom();
    for id in &paragraphs {
        let rect = ui.rect(*id).unwrap();
        assert_eq!(rect.height, full, "a paragraph was squashed");
        assert!(rect.y >= bottom, "paragraphs overlap");
        bottom = rect.bottom();
    }
    assert!(
        ui.scroll_limit(view).1 >= full * f(8) + one_line - f(200),
        "the view must scroll over all of it: {:?}",
        ui.scroll_limit(view)
    );
    assert_eq!(ui.rect(body).unwrap().height, full, "the dialog body");
    assert_eq!(ui.rect(squeezed).unwrap().height, full, "content floor");

    // In a row the default still lets wrapping text give way; zero
    // opts out.
    let card = ui.add_layout(ui.root(), Layout::row());
    ui.set_props(card, &[Prop::Width(px(300))]);
    boxed(&mut ui, card, 64, 64);
    let gives = ui.label(card, text);
    ui.set_prop(gives, Prop::Wrap(true));
    let card2 = ui.add_layout(ui.root(), Layout::row());
    ui.set_props(card2, &[Prop::Width(px(300))]);
    boxed(&mut ui, card2, 64, 64);
    let stays = ui.label(card2, text);
    ui.set_props(stays, &[Prop::Wrap(true), Prop::Shrink(Fixed::ZERO)]);
    step(&mut ui);
    assert_eq!(
        ui.rect(gives).unwrap().right(),
        ui.rect(card).unwrap().right()
    );
    assert!(
        ui.rect(stays).unwrap().right() > ui.rect(card2).unwrap().right(),
        "an explicit zero must not shrink"
    );
}

/// A virtual list refreshed, or grown, every frame keeps drawing its
/// rows, and a refresh leaves focus where it is.
#[test]
fn a_refreshed_or_growing_virtual_list_keeps_its_rows_and_focus() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let list = ui.virtual_list(root, 50, f(30), 1);
    ui.set_props(list, &[Prop::Width(px(200)), Prop::Height(px(240))]);
    let fill = |ui: &mut Interface| {
        let rows: Vec<_> = ui
            .drain_events()
            .filter_map(|event| match event {
                Event::BindItem { element, index, .. } => Some((element, index)),
                _ => None,
            })
            .collect();
        for (row, index) in rows {
            ui.clear_children(row);
            ui.label(row, &format!("item {index}"));
        }
    };
    let drawn = |ui: &Interface| {
        let mut list = DrawList::default();
        ui.draw(&BakedMetrics, &mut list);
        list.commands
            .iter()
            .filter(|command| matches!(command, DrawCmd::Text { .. }))
            .count()
    };
    step(&mut ui);
    fill(&mut ui);
    step(&mut ui);
    let settled = drawn(&ui);
    assert!(settled >= 8, "{settled}");
    for frame in 0..6 {
        ui.refresh_virtual(list);
        step(&mut ui);
        assert_eq!(drawn(&ui), settled, "refreshed, frame {frame}");
        fill(&mut ui);
    }
    let mut count = 50;
    for frame in 0..6 {
        count += 1;
        ui.set_virtual_count(list, count);
        step(&mut ui);
        assert!(drawn(&ui) >= settled, "growing, frame {frame}");
        fill(&mut ui);
    }
    // Focus on item 2 survives a refresh untouched.
    let row = ui
        .children(list)
        .iter()
        .copied()
        .find(|row| ui.item_index(*row) == Some(2))
        .unwrap();
    ui.set_focus(Some(row));
    step(&mut ui);
    ui.drain_events().for_each(drop);
    ui.refresh_virtual(list);
    step(&mut ui);
    let events: Vec<_> = ui.drain_events().collect();
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Event::FocusChanged { .. })),
        "{events:?}"
    );
    assert!(events.contains(&Event::BindItem {
        list,
        element: row,
        index: 2
    }));
    assert_eq!(ui.focus(), Some(row));
}

/// Focus the game sets before any input shows its ring; the game can
/// say which device drives it.
#[test]
fn focus_set_before_any_input_shows_its_ring() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let menu = ui.add_layout(root, Layout::column().gapped(8));
    let play = ui.button(menu, "Play");
    let options = ui.button(menu, "Options");
    assert!(ui.focus_first_in(menu));
    for _ in 0..30 {
        step(&mut ui);
    }
    assert_eq!(ui.focus(), Some(play));
    assert!(ui.state(play).contains(State::FOCUS_RING));
    assert_eq!(
        ui.shown_look(play).unwrap().border.color,
        ui.tokens().focus,
        "the ring is drawn"
    );
    // A pointer press hides it, as before.
    let (x, y) = center(&ui, options);
    click(&mut ui, x, y);
    step(&mut ui);
    assert_eq!(ui.focus(), Some(options));
    assert!(!ui.state(options).contains(State::FOCUS_RING));
    // The game says a pad drives it now.
    ui.drain_events().for_each(drop);
    ui.set_input_device(InputDevice::Gamepad);
    assert_eq!(ui.last_device(), InputDevice::Gamepad);
    assert!(ui.state(options).contains(State::FOCUS_RING));
    assert!(
        ui.drain_events()
            .any(|event| event == Event::DeviceChanged(InputDevice::Gamepad))
    );
    ui.set_focus_visible(false);
    assert!(!ui.state(options).contains(State::FOCUS_RING));
}

/// A size transition keeps its own clock however often something else
/// is restyled.
#[test]
fn a_restyle_every_frame_does_not_restart_a_size_transition() {
    for (easing, seconds) in [(Easing::Linear, 20), (Easing::InQuad, 120)] {
        let mut ui = ui_at(600, 300);
        let root = ui.root();
        ui.set_layout(
            root,
            Layout {
                align: AlignItems::Start,
                ..Layout::row()
            },
        );
        let plate = ui.add(root);
        ui.set_props(
            plate,
            &[
                Prop::Width(px(300)),
                Prop::Height(px(40)),
                Prop::Transition(Transition::ms(300, easing)),
            ],
        );
        step(&mut ui);
        ui.set_prop(plate, Prop::Width(px(100)));
        // `seconds` sixtieths of a second, the colour changing each one.
        for frame in 0..seconds {
            ui.set_prop(
                plate,
                Prop::Background(Fill::Solid(Color::rgb((frame % 200) as u8, 0, 0))),
            );
            step(&mut ui);
        }
        assert_eq!(
            ui.rect(plate).unwrap().width,
            f(100),
            "{easing:?}: the width must have arrived"
        );
    }
}

/// An open dropdown moves with its face and stays open; it closes when
/// the face is hidden.
#[test]
fn an_open_dropdown_follows_its_face() {
    let mut ui = ui_at(800, 600);
    ui.set_reduced_motion(true);
    let root = ui.root();
    let row = ui.add_layout(
        root,
        Layout {
            justify: Justify::Center,
            align: AlignItems::Center,
            ..Layout::row().gapped(8)
        },
    );
    let ping = ui.label(row, "Ping 9 ms");
    let dropdown = ui.dropdown(row, &["Low", "High"], 0);
    // A game rule pads the face while it is open.
    let mut sheet = StyleSheet::new();
    sheet.rule(
        Selector::class(class::DROPDOWN).state(State::OPEN),
        &[Prop::Padding(Edges::all(f(14)))],
    );
    ui.add_style_sheet(&sheet);
    step(&mut ui);
    let (x, y) = center(&ui, dropdown);
    click(&mut ui, x, y);
    step(&mut ui);
    step(&mut ui);
    let popup = ui
        .open_dropdown
        .map(|(_, popup)| popup)
        .expect("the dropdown opens despite its open style");
    let face = ui.rect(dropdown).unwrap();
    assert_eq!(ui.rect(popup).unwrap().x, face.x);
    ui.set_text(ping, "Ping 10 ms and climbing");
    step(&mut ui);
    assert!(ui.is_live(popup), "the list closed when its face moved");
    let face = ui.rect(dropdown).unwrap();
    let list = ui.rect(popup).unwrap();
    assert_eq!((list.x, list.width), (face.x, face.width));
    assert!(list.y > face.bottom());
    ui.set_visible(row, false);
    step(&mut ui);
    assert!(!ui.is_live(popup), "a hidden face takes its list with it");
}

/// Focus on an element that is hidden or disabled goes to the
/// element nearest to it, as after a removal.
#[test]
fn hidden_or_disabled_focus_moves_to_the_nearest_neighbour() {
    let mut ui = ui_at(600, 400);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(8)
        },
    );
    let back = ui.button(root, "Back");
    for n in 0..4 {
        ui.label(root, &format!("filler {n}"));
    }
    let section = ui.add_layout(root, Layout::row().gapped(8));
    ui.button(section, "X");
    let y = ui.button(section, "Y");
    let trade = ui.add_layout(root, Layout::row().gapped(8));
    let buy = ui.button(trade, "Buy");
    let sell = ui.button(trade, "Sell");
    step(&mut ui);
    ui.set_focus(Some(y));
    step(&mut ui);
    ui.set_visible(section, false);
    step(&mut ui);
    let moved = ui.focus();
    assert!(
        moved == Some(buy) || moved == Some(sell),
        "focus went to {moved:?}, not a neighbour (back is {back:?})"
    );
    ui.set_focus(Some(buy));
    step(&mut ui);
    ui.drain_events().for_each(drop);
    ui.set_enabled(buy, false);
    assert_eq!(ui.focus(), Some(sell), "a disabled button hands focus on");
    assert!(ui.drain_events().any(|event| event
        == Event::FocusChanged {
            from: Some(buy),
            to: Some(sell)
        }));
    // Focus set and removed with no update between still remembers
    // where it was.
    let (mut ui, b) = button_grid();
    ui.set_focus(Some(b[0]));
    step(&mut ui);
    ui.set_focus(Some(b[4]));
    ui.remove(b[4]);
    nav(&mut ui, NavAction::Right);
    let next = ui.focus();
    assert!(
        next.is_some() && next != Some(b[0]),
        "focus went back to the first element: {next:?}"
    );
}

/// The game's toggle rules reach a toggle built without a caption.
#[test]
fn a_caption_less_toggle_takes_the_games_toggle_rules() {
    let mut ui = ui_at(600, 400);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(8)
        },
    );
    let mut sheet = StyleSheet::new();
    sheet.rule(
        Selector::class(class::TOGGLE),
        &[Prop::Padding(Edges::all(f(20)))],
    );
    ui.add_style_sheet(&sheet);
    let captioned = ui.toggle(root, "VSync", true);
    let bare = ui.toggle(root, "", true);
    step(&mut ui);
    let (a, b) = (ui.rect(captioned).unwrap(), ui.rect(bare).unwrap());
    assert_eq!(a.height, b.height, "{a:?} against {b:?}");
    assert!(b.height >= f(66));
}

/// A grid of more than 1024 automatically placed rows gives each child
/// its own row; children pushed out of any room are left out, never
/// stacked.
#[test]
fn a_long_grid_never_stacks_children() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let grid = ui.add_layout(
        root,
        Layout {
            auto_row: Track::Px(f(10)),
            ..Layout::grid(1)
        },
    );
    let cells: Vec<_> = (0..1030).map(|_| ui.add(grid)).collect();
    step(&mut ui);
    for pair in cells.windows(2) {
        let (a, b) = (ui.rect(pair[0]).unwrap(), ui.rect(pair[1]).unwrap());
        assert!(b.y >= a.bottom(), "{a:?} then {b:?}");
    }
    // Explicit placements that cannot all fit: the extras are left
    // out, neither drawn nor hit.
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let grid = ui.add_layout(root, Layout::grid(1));
    let tall: Vec<_> = (0..3)
        .map(|_| {
            let id = ui.add(grid);
            ui.set_layout(
                id,
                Layout {
                    row: Some((0, u16::MAX)),
                    ..Layout::default()
                },
            );
            id
        })
        .collect();
    step(&mut ui);
    let placed = tall
        .iter()
        .filter(|id| ui.el(**id).is_some_and(super::tree::Element::shown_at_all))
        .count();
    assert!((1..3).contains(&placed), "{placed}");
}

/// Bound numbers saturate toward their sign.
#[test]
fn a_huge_bound_integer_saturates_toward_its_sign() {
    assert_eq!(Value::Int(i64::MIN).number(), Some(f(i32::MIN)));
    assert_eq!(Value::Int(i64::MAX).number(), Some(f(i32::MAX)));
    let mut ui = ui_at(300, 200);
    let slider = ui.slider(ui.root(), f(0), f(10), f(5));
    ui.bind(slider, "v", BindTarget::Value);
    ui.set_data("v", Value::Int(i64::MIN));
    step(&mut ui);
    assert_eq!(ui.value(slider), Some(f(0)));
}

/// The state round one added is in the digest.
#[test]
fn the_digest_sees_where_focus_was_and_what_waits() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let list = ui.virtual_list(root, 50, f(30), 1);
    ui.set_props(list, &[Prop::Width(px(200)), Prop::Height(px(240))]);
    step(&mut ui);
    let mut last = ui.digest();
    let mut changed = |ui: &Interface, what: &str| {
        let now = ui.digest();
        assert_ne!(now, last, "{what} is not in the digest");
        last = now;
    };
    ui.last_focus_rect = Some(Rect::new(f(1), f(2), f(3), f(4)));
    changed(&ui, "where focus last was");
    ui.menu_return = Some(list);
    changed(&ui, "what a menu gives focus back to");
    ui.submit_held = true;
    changed(&ui, "a held Submit");
    ui.reveal_pending = true;
    changed(&ui, "a focus waiting to be revealed");
    let index = ui.idx(list).unwrap();
    if let super::widgets::Widget::Scroll(state) = &mut ui.els[index as usize].widget {
        state.pending_focus = Some(7);
    }
    changed(&ui, "a list's pending focus");
    if let super::widgets::Widget::Scroll(state) = &mut ui.els[index as usize].widget {
        state.refresh = true;
    }
    changed(&ui, "a pending refresh");
}
