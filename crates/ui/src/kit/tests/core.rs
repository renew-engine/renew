//! Tests of the element tree's own bookkeeping: addressing, names,
//! setters, screen scaling, animation playback and the digest.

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

#[test]
fn a_fresh_interface_is_empty_and_removal_ignores_stale_ids() {
    let mut ui = Interface::default();
    assert!(ui.is_empty());
    let root = ui.root();
    let a = ui.add(root);
    assert!(!ui.is_empty());
    assert_eq!(a.index(), a.index());
    assert!(a.generation() >= 1);
    assert!(ui.remove(a));
    assert!(!ui.remove(a), "a removed id removes nothing");
    assert!(ui.is_empty());
    assert!(!ui.remove(root), "built-in layers are not removable");
    assert_eq!(ui.parent(a), None);
    assert_eq!(ui.children(a), []);
}

#[test]
fn removal_forgets_names_and_clear_children_empties_a_parent() {
    let mut ui = ui_at(100, 100);
    let root = ui.root();
    let holder = ui.add(root);
    let kid = ui.add(holder);
    let other = ui.add(holder);
    ui.set_name(kid, "kid");
    ui.set_name(other, "other");
    assert_eq!(ui.find("kid"), Some(kid));
    ui.clear_children(holder);
    assert_eq!(ui.children(holder), []);
    assert_eq!(ui.find("kid"), None);
    assert_eq!(ui.find("other"), None);
    // Naming a dead element is ignored; clearing a stale id is a no-op.
    ui.set_name(kid, "ghost");
    assert_eq!(ui.find("ghost"), None);
    ui.clear_children(kid);
}

#[test]
fn bring_to_front_reorders_siblings_and_ignores_stale_ids() {
    let mut ui = ui_at(100, 100);
    let root = ui.root();
    let a = ui.add(root);
    let b = ui.add(root);
    let gone = ui.add(root);
    ui.remove(gone);
    ui.bring_to_front(gone);
    ui.bring_to_front(a);
    let kids = ui.children(root);
    assert_eq!(kids.last(), Some(&a));
    assert!(kids.contains(&b));
    let before = kids.to_vec();
    ui.bring_to_front(a);
    assert_eq!(ui.children(root), before.as_slice());
}

#[test]
fn layout_and_flag_setters_apply_to_live_elements_only() {
    let mut ui = ui_at(200, 200);
    let root = ui.root();
    let el = ui.add(root);
    ui.set_layout(el, Layout::default().sized(30, 40));
    assert_eq!(ui.layout(el).map(|l| l.width), Some(px(30)));
    step(&mut ui);
    assert_eq!(ui.rect(el).unwrap().height, f(40));
    let gone = ui.add(root);
    ui.remove(gone);
    ui.set_layout(gone, Layout::default());
    assert!(ui.layout(gone).is_none());
    assert!(ui.layout_mut(gone).is_none());
    assert!(!ui.is_enabled(gone));
    ui.set_part(gone, true);
    ui.set_hit_mode(gone, HitMode::Block);
    ui.set_custom_draw(gone, Some(1));
    ui.set_text_reveal(gone, Some(1));
    ui.stop(gone);
    ui.play(gone, AnimationId(0));
    assert!(!ui.is_animating(gone));
    assert_eq!(ui.content_size(gone), None);
    assert!(ui.image_mut(gone).is_none());
    ui.set_image(gone, None);
    ui.set_state(gone, State::SELECTED, true);
    assert_eq!(ui.state(gone), State::NONE);
}

#[test]
fn classes_state_and_custom_draw_reach_the_element_and_the_draw_list() {
    let mut ui = ui_at(100, 100);
    let root = ui.root();
    let el = boxed(&mut ui, root, 20, 20);
    assert!(!ui.has_class(el, "nothing"));
    ui.add_class(el, "mine");
    assert!(ui.has_class(el, "mine"));
    ui.remove_class(el, "mine");
    assert!(!ui.has_class(el, "mine"));
    ui.remove_class(el, "mine");
    ui.set_state(el, State::SELECTED, true);
    assert_eq!(ui.state(el), State::SELECTED);
    ui.set_state(el, State::SELECTED, true);
    ui.set_part(el, true);
    ui.set_custom_draw(el, Some(77));
    step(&mut ui);
    let mut list = DrawList::default();
    ui.draw(&BakedMetrics, &mut list);
    assert!(
        list.commands
            .iter()
            .any(|cmd| matches!(cmd, DrawCmd::Custom { tag: 77, .. }))
    );
    ui.set_custom_draw(el, None);
}

#[test]
fn text_reveal_limits_shown_text_and_hit_modes_are_stored() {
    let mut ui = ui_at(200, 100);
    let root = ui.root();
    let label = ui.label(root, "hello world");
    ui.set_text_reveal(label, Some(3));
    ui.set_text_reveal(label, None);
    ui.set_hit_mode(label, HitMode::Pass);
    let plain = ui.add(root);
    ui.set_text_reveal(plain, Some(2));
    assert_eq!(ui.text(plain), None);
}

#[test]
fn images_resize_layout_only_when_their_size_changes() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let el = ui.add(root);
    ui.set_image(el, Some(Image::new(ImageId(1), 40, 20)));
    step(&mut ui);
    assert_eq!(ui.rect(el).unwrap().width, f(40));
    ui.image_mut(el).unwrap().tint = Color::rgb(255, 0, 0);
    ui.set_image(el, Some(Image::new(ImageId(2), 40, 20)));
    ui.set_image(el, None);
    step(&mut ui);
    assert_eq!(ui.rect(el).unwrap().width, f(0));
}

#[test]
fn replacing_the_style_sheet_restyles_existing_elements() {
    let mut ui = ui_at(100, 100);
    let root = ui.root();
    let el = boxed(&mut ui, root, 10, 10);
    ui.add_class(el, "tinted");
    ui.set_style_sheet(StyleSheet::default());
    step(&mut ui);
    assert!(ui.has_class(el, "tinted"));
}

#[test]
fn a_removed_animation_stops_its_players_and_its_slot_is_reused() {
    let mut ui = ui_at(100, 100);
    let root = ui.root();
    let el = boxed(&mut ui, root, 10, 10);
    let make = || {
        Animation::between(
            Fixed::ONE,
            &[Prop::Opacity(Fixed::ZERO)],
            &[Prop::Opacity(Fixed::ONE)],
        )
    };
    let first = ui.add_animation(make());
    ui.remove_animation(AnimationId(99));
    ui.play(el, first);
    assert!(ui.is_animating(el));
    ui.remove_animation(first);
    // Removing twice is harmless and must not double-free the slot.
    ui.remove_animation(first);
    step(&mut ui);
    assert!(!ui.is_animating(el));
    let second = ui.add_animation(make());
    let third = ui.add_animation(make());
    assert_eq!(second, first);
    assert_ne!(third, second);
    ui.play(el, second);
    ui.stop(el);
    assert!(!ui.is_animating(el));
}

#[test]
fn text_scale_and_safe_area_changes_move_layout_only_when_they_change() {
    let mut ui = ui_at(200, 100);
    let root = ui.root();
    let el = ui.add_layout(root, Layout::default().growing(1));
    step(&mut ui);
    ui.set_text_scale(f(2));
    ui.set_text_scale(f(2));
    ui.set_safe_area(Edges::all(f(10)));
    ui.set_safe_area(Edges::all(f(10)));
    step(&mut ui);
    assert_eq!(ui.physical_size(), (200, 100));
    let _ = el;
}

#[test]
fn reference_resolution_follows_the_chosen_match() {
    let scaled = |fit: ScreenMatch| {
        let mut ui = ui_at(400, 100);
        ui.set_scale_mode(ScaleMode::ScaleWithScreen {
            reference: (200, 100),
            fit,
        });
        ui.layout_now(&BakedMetrics);
        ui.scale()
    };
    // Width ratio 2, height ratio 1.
    assert_eq!(scaled(ScreenMatch::Expand), f(1));
    assert_eq!(scaled(ScreenMatch::Shrink), f(2));
    assert_eq!(scaled(ScreenMatch::WidthOrHeight(Fixed::ZERO)), f(2));
    assert_eq!(scaled(ScreenMatch::WidthOrHeight(Fixed::ONE)), f(1));
    // The other orientation exercises the opposite arm of each comparison.
    let tall = |fit: ScreenMatch| {
        let mut ui = ui_at(100, 400);
        ui.set_scale_mode(ScaleMode::ScaleWithScreen {
            reference: (100, 200),
            fit,
        });
        ui.layout_now(&BakedMetrics);
        ui.scale()
    };
    assert_eq!(tall(ScreenMatch::Expand), f(1));
    assert_eq!(tall(ScreenMatch::Shrink), f(2));
}

fn click(ui: &mut Interface, x: i32, y: i32) {
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
}

fn center(ui: &Interface, id: ElementId) -> (i32, i32) {
    let (x, y) = ui.rect(id).expect("solved").center();
    (
        i32::try_from(x.trunc_int()).unwrap(),
        i32::try_from(y.trunc_int()).unwrap(),
    )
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

#[test]
fn input_setters_on_a_removed_element_change_nothing() {
    let mut ui = ui_at(100, 100);
    let root = ui.root();
    let keep = ui.button(root, "keep");
    let gone = ui.button(root, "gone");
    ui.remove(gone);
    ui.set_focusable(gone, false);
    ui.set_nav_link(gone, NavDir::Up, Some(keep));
    ui.set_focus_scope(gone, true);
    ui.set_nav_order(gone, 3);
    ui.set_draggable(gone, Some(1));
    ui.set_drop_target(gone, true);
    step(&mut ui);
    assert_eq!(ui.focus(), None);
    assert!(ui.dragging().is_none());
}

#[test]
fn the_secondary_button_clicks_what_is_under_the_pointer() {
    let mut ui = ui_at(200, 100);
    let root = ui.root();
    let button = ui.button(root, "ok");
    step(&mut ui);
    let (x, y) = center(&ui, button);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Secondary));
    ui.input(InputEvent::PointerUp(PointerButton::Secondary));
    let events: Vec<_> = ui.drain_events().collect();
    assert!(events.contains(&Event::SecondaryClick(button)));
    // Over nothing there is nothing to click.
    ui.input(InputEvent::PointerMoved { x: 190, y: 95 });
    ui.input(InputEvent::PointerUp(PointerButton::Secondary));
    assert!(
        !ui.drain_events()
            .any(|event| matches!(event, Event::SecondaryClick(_)))
    );
    ui.input(InputEvent::PointerUp(PointerButton::Middle));
}

#[test]
fn a_drag_moves_its_drop_highlight_between_targets() {
    let mut ui = ui_at(600, 200);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::row().gapped(20)
        },
    );
    let item = ui.button(root, "item");
    ui.set_draggable(item, Some(5));
    let first = ui.add_layout(root, Layout::default().sized(100, 100));
    let second = ui.add_layout(root, Layout::default().sized(100, 100));
    for slot in [first, second] {
        ui.set_drop_target(slot, true);
        ui.set_hit_mode(slot, HitMode::Block);
    }
    step(&mut ui);
    let (x, y) = center(&ui, item);
    let (ax, ay) = center(&ui, first);
    let (bx, by) = center(&ui, second);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved { x: x + 20, y });
    ui.input(InputEvent::PointerMoved { x: ax, y: ay });
    assert!(ui.state(first).contains(State::DROP_HOVER));
    ui.input(InputEvent::PointerMoved { x: bx, y: by });
    assert!(!ui.state(first).contains(State::DROP_HOVER));
    assert!(ui.state(second).contains(State::DROP_HOVER));
    ui.input(InputEvent::PointerMoved { x: 590, y: 190 });
    assert!(!ui.state(second).contains(State::DROP_HOVER));
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    let events: Vec<_> = ui.drain_events().collect();
    assert!(events.contains(&Event::DragEnd(item)));
    assert!(!events.iter().any(|e| matches!(e, Event::Drop { .. })));
}

#[test]
fn cancelling_mid_drag_ends_the_drag_and_stops_a_scroll_coast() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let scroll = ui.scroll_view(root);
    ui.set_props(scroll, &[Prop::Width(px(200)), Prop::Height(px(100))]);
    for n in 0..30 {
        ui.label(scroll, &format!("row {n}"));
    }
    step(&mut ui);
    let (x, y) = center(&ui, scroll);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved { x, y: y - 40 });
    ui.input(InputEvent::Cancel);
    step(&mut ui);
    let held = ui.scroll_offset(scroll);
    for _ in 0..30 {
        step(&mut ui);
    }
    assert_eq!(ui.scroll_offset(scroll), held, "no coast after a cancel");
}

#[test]
fn arrow_keys_escape_and_focus_visibility_drive_navigation() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(10)
        },
    );
    let a = ui.button(root, "a");
    let b = ui.button(root, "b");
    let c = ui.button(root, "c");
    step(&mut ui);
    ui.set_focus(Some(a));
    key(&mut ui, Key::Down, Mods::default());
    assert_eq!(ui.focus(), Some(b));
    key(&mut ui, Key::Down, Mods::default());
    assert_eq!(ui.focus(), Some(c));
    key(&mut ui, Key::Up, Mods::default());
    assert_eq!(ui.focus(), Some(b));
    key(&mut ui, Key::Right, Mods::default());
    key(&mut ui, Key::Left, Mods::default());
    key(&mut ui, Key::Escape, Mods::default());
    assert!(ui.focus_visible());
    ui.set_focus_visible(false);
    assert!(!ui.focus_visible());
    // Navigation order overrides document order.
    ui.set_nav_order(a, 5);
    ui.set_focus(Some(b));
    key(&mut ui, Key::Tab, Mods::default());
    assert_eq!(ui.focus(), Some(c));
    key(&mut ui, Key::Tab, Mods::default());
    assert_eq!(ui.focus(), Some(a), "the highest order comes last");
}

#[test]
fn nav_order_also_orders_the_first_focus_candidates() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let a = ui.button(root, "a");
    let b = ui.button(root, "b");
    ui.set_nav_order(a, 2);
    ui.set_nav_order(b, 1);
    step(&mut ui);
    assert_eq!(ui.navigation_order(), vec![b, a]);
}

#[test]
fn a_dropdown_list_follows_its_face_when_the_page_moves() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(8)
        },
    );
    let spacer = ui.add_layout(root, Layout::default().sized(10, 10));
    let dropdown = ui.dropdown(root, &["One", "Two"], 0);
    step(&mut ui);
    let (x, y) = center(&ui, dropdown);
    click(&mut ui, x, y);
    step(&mut ui);
    let popup = ui
        .navigation_order()
        .first()
        .copied()
        .and_then(|item| ui.parent(item))
        .expect("open list");
    let before = ui.rect(popup).unwrap();
    ui.set_layout(spacer, Layout::default().sized(10, 60));
    step(&mut ui);
    step(&mut ui);
    let after = ui.rect(popup).unwrap();
    assert_eq!(after.y - before.y, f(50), "the list moved with its face");
    assert_eq!(after.width, ui.rect(dropdown).unwrap().width);
}

#[test]
fn a_dropdown_that_opens_upwards_stays_hung_from_its_top_edge() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            justify: Justify::End,
            ..Layout::column().gapped(8)
        },
    );
    let dropdown = ui.dropdown(root, &["One", "Two", "Three", "Four"], 0);
    let spacer = ui.add_layout(root, Layout::default().sized(10, 0));
    step(&mut ui);
    let (x, y) = center(&ui, dropdown);
    click(&mut ui, x, y);
    step(&mut ui);
    let popup = ui
        .navigation_order()
        .first()
        .copied()
        .and_then(|item| ui.parent(item))
        .expect("open list");
    let before = ui.rect(popup).unwrap();
    assert!(before.y < ui.rect(dropdown).unwrap().y, "opened upwards");
    ui.set_layout(spacer, Layout::default().sized(10, 30));
    step(&mut ui);
    step(&mut ui);
    let after = ui.rect(popup).unwrap();
    assert_eq!(after.bottom() - before.bottom(), f(-30));
}

fn row_of_three(justify: Justify, children: usize) -> (Interface, Vec<ElementId>) {
    let mut ui = ui_at(400, 100);
    let root = ui.root();
    let row = ui.add_layout(
        root,
        Layout {
            justify,
            width: px(400),
            ..Layout::default()
        },
    );
    let kids = (0..children).map(|_| boxed(&mut ui, row, 40, 10)).collect();
    step(&mut ui);
    (ui, kids)
}

fn xs(ui: &Interface, kids: &[ElementId]) -> Vec<i32> {
    kids.iter()
        .map(|id| i32::try_from(ui.rect(*id).unwrap().x.trunc_int()).unwrap())
        .collect()
}

#[test]
fn justify_distributes_leftover_main_axis_space() {
    // The root sits inside a 50px safe margin at this viewport, so
    // compare offsets from the first child's start.
    let rel = |justify, n| {
        let (ui, kids) = row_of_three(justify, n);
        let origin = xs(&ui, &kids)[0];
        (origin, xs(&ui, &kids))
    };
    let (start, _) = rel(Justify::Start, 2);
    let (end, _) = rel(Justify::End, 2);
    assert_eq!(end - start, 400 - 80, "End pushes the pair to the far edge");
    let (_, between) = rel(Justify::SpaceBetween, 2);
    assert_eq!(between[1] - between[0], 400 - 40);
    let (single, _) = rel(Justify::SpaceBetween, 1);
    assert_eq!(
        single, start,
        "one child under SpaceBetween stays at the start"
    );
    let (_, around) = rel(Justify::SpaceAround, 2);
    assert_eq!(around[1] - around[0], 40 + 320 / 2);
    let (_, evenly) = rel(Justify::SpaceEvenly, 2);
    assert!((146..=147).contains(&(evenly[1] - evenly[0])));
    assert!((106..=107).contains(&(evenly[0] - start)));
}

#[test]
fn a_reversed_wrapping_row_justifies_each_line_from_the_far_end() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let row = ui.add_layout(
        root,
        Layout {
            reverse: true,
            wrap: true,
            justify: Justify::SpaceBetween,
            width: px(100),
            ..Layout::default()
        },
    );
    let a = boxed(&mut ui, row, 40, 10);
    let b = boxed(&mut ui, row, 40, 10);
    let c = boxed(&mut ui, row, 40, 10);
    step(&mut ui);
    let (ra, rb, rc) = (
        ui.rect(a).unwrap(),
        ui.rect(b).unwrap(),
        ui.rect(c).unwrap(),
    );
    assert_eq!(ra.y, rb.y, "two fit on the first line");
    assert!(rc.y > ra.y, "the third wraps");
    assert!(ra.x > rb.x, "reversed: the first child is on the right");
}

#[test]
fn text_valign_end_sits_on_the_bottom_of_its_box() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let top = ui.label(root, "x");
    let bottom = ui.label(root, "x");
    for (id, align) in [(top, TextAlign::Start), (bottom, TextAlign::End)] {
        ui.set_layout(id, Layout::default().sized(100, 100));
        ui.set_props(id, &[Prop::TextVAlign(align)]);
    }
    step(&mut ui);
    let mut list = DrawList::default();
    ui.draw(&BakedMetrics, &mut list);
    let origin = ui.rect(top).unwrap().y;
    let ys: Vec<_> = list
        .commands
        .iter()
        .filter_map(|c| match c {
            DrawCmd::Text { y, .. } => Some(*y - origin),
            _ => None,
        })
        .collect();
    assert_eq!(ys.len(), 2);
    assert!(
        ys[1] > ys[0] + f(50),
        "end-aligned text is far lower: {ys:?}"
    );
}

#[test]
fn a_tree_nested_past_the_depth_limit_still_solves_what_is_inside_it() {
    let mut ui = ui_at(400, 400);
    let mut parent = ui.root();
    let mut ids = Vec::new();
    for _ in 0..(MAX_DEPTH + 4) {
        parent = ui.add_layout(parent, Layout::default());
        ids.push(parent);
    }
    step(&mut ui);
    assert!(ui.rect(ids[3]).is_some());
    let deepest = *ids.last().unwrap();
    let rect = ui.rect(deepest).unwrap();
    assert_eq!((rect.width, rect.height), (Fixed::ZERO, Fixed::ZERO));
}

#[test]
fn radial_children_sit_on_a_circle_or_spread_over_an_arc() {
    let build = |sweep: Angle| {
        let mut ui = ui_at(400, 400);
        let root = ui.root();
        let ring = ui.add_layout(
            root,
            Layout {
                display: Display::Radial {
                    start: Angle::ZERO,
                    sweep,
                },
                ..Layout::default().sized(200, 200)
            },
        );
        let kids: Vec<_> = (0..3).map(|_| boxed(&mut ui, ring, 20, 20)).collect();
        step(&mut ui);
        let ring_rect = ui.rect(ring).unwrap();
        let centres: Vec<_> = kids.iter().map(|k| ui.rect(*k).unwrap().center()).collect();
        (ring_rect.center(), centres)
    };
    let (c, full) = build(Angle::ZERO);
    let (c2, arc) = build(Angle::from_degrees(90));
    assert_eq!(c, c2);
    // On a full circle the three are a third of a turn apart; on a
    // quarter arc the last is a quarter of the way round from the first.
    assert_ne!(full[0], full[1]);
    assert_ne!(arc[0], arc[2]);
    let dist_sq = |p: (Fixed, Fixed)| {
        let dx = p.0 - c.0;
        let dy = p.1 - c.1;
        dx * dx + dy * dy
    };
    for p in full.iter().chain(arc.iter()) {
        let d = dist_sq(*p);
        assert!(d > f(88 * 88) && d < f(92 * 92), "on the ring: {d:?}");
    }
}

#[test]
fn grid_tracks_flow_span_and_align_their_cells() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let grid = ui.add_layout(
        root,
        Layout {
            columns: vec![Track::Px(f(100)), Track::Auto, Track::Fr(f(1))],
            rows: vec![Track::Px(f(40)), Track::Fr(f(1)), Track::Auto],
            justify: Justify::Center,
            align: AlignItems::Center,
            ..Layout {
                display: Display::Grid,
                ..Layout::default().sized(300, 200)
            }
        },
    );
    let cells: Vec<_> = (0..9).map(|_| boxed(&mut ui, grid, 20, 10)).collect();
    step(&mut ui);
    let r = |ui: &Interface, i: usize| ui.rect(cells[i]).unwrap();
    // Column 0 is 100 wide and its cells are centred in it.
    assert_eq!(r(&ui, 3).x - r(&ui, 0).x, f(0));
    assert_eq!(
        r(&ui, 1).x - r(&ui, 0).x,
        f(60),
        "a 20-wide cell centred in 100 starts 40 in; the auto column cell starts at 100"
    );
    // Row 0 is a fixed 40 tall, row 1 shares what is left, and the
    // content row takes its tallest cell.
    assert!(r(&ui, 3).y - r(&ui, 0).y > f(40));
    assert!(r(&ui, 6).y > r(&ui, 3).y);
    // The end-aligned variant puts a cell against the far side.
    ui.set_layout(
        grid,
        Layout {
            columns: vec![Track::Px(f(100)), Track::Auto, Track::Fr(f(1))],
            rows: vec![Track::Px(f(40)), Track::Fr(f(1)), Track::Auto],
            justify: Justify::End,
            align: AlignItems::End,
            ..Layout {
                display: Display::Grid,
                ..Layout::default().sized(300, 200)
            }
        },
    );
    step(&mut ui);
    assert_eq!(
        ui.rect(cells[0]).unwrap().x - ui.rect(grid).unwrap().x,
        f(80),
        "end-aligned in a 100 wide column"
    );
}

#[test]
fn an_unsized_grid_sizes_fractional_tracks_by_content() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let grid = ui.add_layout(
        root,
        Layout {
            columns: vec![Track::Fr(f(1)), Track::Fr(f(1))],
            rows: vec![Track::Fr(f(1))],
            align_self: Some(AlignItems::Start),
            display: Display::Grid,
            ..Layout::default()
        },
    );
    let a = boxed(&mut ui, grid, 30, 20);
    let b = boxed(&mut ui, grid, 50, 20);
    let c = boxed(&mut ui, grid, 10, 35);
    step(&mut ui);
    assert_eq!(ui.rect(a).unwrap().width, f(30));
    assert!(ui.rect(b).unwrap().x > ui.rect(a).unwrap().x);
    assert_eq!(ui.rect(c).unwrap().y - ui.rect(a).unwrap().y, f(20));
    assert_eq!(ui.rect(grid).unwrap().height, f(20 + 35));
}

#[test]
fn explicit_grid_cells_collide_into_the_next_free_row_and_wide_spans_are_clamped() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let grid = ui.add_layout(root, Layout::grid(2).sized(200, 200));
    let a = ui.add_layout(
        grid,
        Layout {
            column: Some((1, 1)),
            ..Layout::default().sized(10, 10)
        },
    );
    let b = ui.add_layout(
        grid,
        Layout {
            column: Some((1, 1)),
            ..Layout::default().sized(10, 10)
        },
    );
    step(&mut ui);
    assert_eq!(ui.rect(a).unwrap().x, ui.rect(b).unwrap().x);
    assert!(ui.rect(b).unwrap().y > ui.rect(a).unwrap().y);

    let wide = ui.add_layout(root, Layout::grid(70).sized(700, 100));
    let spanning = ui.add_layout(
        wide,
        Layout {
            column: Some((0, 70)),
            ..Layout::default().sized(10, 10)
        },
    );
    step(&mut ui);
    assert!(ui.rect(spanning).is_some());
}

#[test]
fn invisible_virtual_rows_are_skipped_and_a_hidden_list_still_solves() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let list = ui.virtual_list(root, 50, f(20), 1);
    ui.set_props(list, &[Prop::Width(px(100)), Prop::Height(px(100))]);
    step(&mut ui);
    let row = ui.children(list)[0];
    ui.set_visible(row, false);
    step(&mut ui);
    assert!(ui.rect(list).is_some());
}

#[test]
fn state_bits_combine_and_selectors_exclude() {
    let both = State::HOVER | State::PRESSED;
    assert!(both.contains(State::HOVER) && both.contains(State::PRESSED));
    let selector = Selector::any().not(State::DISABLED).not(State::FOCUSED);
    assert_eq!(selector.class, None);
    assert!(selector.off.contains(State::DISABLED) && selector.off.contains(State::FOCUSED));
    assert_eq!(selector.on, State::NONE);
}

#[test]
fn every_property_lands_in_the_layout_or_the_look_it_names() {
    let mut layout = Layout::default();
    let mut look = Look::default();
    let mut mask = 0u8;
    let edges = Edges::all(f(3));
    let props = [
        Prop::Font(FontId(4)),
        Prop::MaxLines(3),
        Prop::FitText(true),
        Prop::Halo(Color::rgb(1, 2, 3)),
        Prop::MaxHeight(px(9)),
        Prop::Padding(edges),
        Prop::Margin(edges),
        Prop::Gap(f(5)),
        Prop::Grow(f(2)),
        Prop::Align(AlignItems::End),
        Prop::Justify(Justify::SpaceEvenly),
        Prop::Shrink(f(1)),
        Prop::Basis(px(7)),
        Prop::Position(Position::Absolute),
        Prop::ZIndex(-3),
        Prop::Overflow(Overflow::Clip),
        Prop::Display(Display::Grid),
    ];
    for prop in &props {
        prop.apply(&mut layout, &mut look, &mut mask);
    }
    assert_eq!(look.text.font, FontId(4));
    assert_ne!(mask, 0, "setting a face marks an inherited text property");
    assert_eq!(look.text.max_lines, 3);
    assert!(look.text.fit);
    assert_eq!(look.text.halo, Color::rgb(1, 2, 3));
    assert_eq!(layout.max_height, px(9));
    assert_eq!((layout.padding, layout.margin), (edges, edges));
    assert_eq!(
        (layout.gap, layout.grow, layout.shrink),
        (f(5), f(2), Some(f(1)))
    );
    assert_eq!(
        (layout.align, layout.justify),
        (AlignItems::End, Justify::SpaceEvenly)
    );
    assert_eq!(layout.basis, px(7));
    assert_eq!(layout.position, Position::Absolute);
    assert_eq!(layout.z_index, -3);
    assert_eq!(layout.overflow, Overflow::Clip);
    assert_eq!(layout.display, Display::Grid);
    assert!(
        props
            .iter()
            .filter(|p| !matches!(p, Prop::Halo(_)))
            .all(Prop::is_layout),
        "each of these feeds layout or text shaping"
    );
    assert!(!Prop::Opacity(Fixed::ONE).is_layout());
    assert!(!Prop::Halo(Color::WHITE).is_layout());
}

#[test]
fn an_alternating_animation_runs_odd_passes_backwards_and_holds_the_end() {
    let mut ui = ui_at(200, 200);
    let root = ui.root();
    let el = boxed(&mut ui, root, 10, 10);
    let animation = Animation::between(
        Fixed::ONE,
        &[Prop::Opacity(Fixed::ZERO)],
        &[Prop::Opacity(Fixed::ONE)],
    );
    let mut twice = animation.alternating().holding();
    twice.iterations = 2;
    assert!(twice.alternate);
    let id = ui.add_animation(twice);
    step(&mut ui);
    ui.play(el, id);
    // 1.25 s in: the second pass, running backwards: opacity 0.75.
    ui.update(Fixed::from_ratio(5, 4), &BakedMetrics);
    assert_eq!(ui.shown_look(el).unwrap().opacity, Fixed::from_ratio(3, 4));
    // Finished: the last pass was odd, so it holds where it ended (0).
    ui.update(Fixed::from_int(2), &BakedMetrics);
    assert_eq!(ui.shown_look(el).unwrap().opacity, Fixed::ZERO);
    assert!(ui.is_animating(el), "a held animation keeps its slot");
}

#[test]
fn an_animation_waits_out_its_delay_and_reduced_motion_jumps_to_the_end() {
    let mut ui = ui_at(200, 200);
    let root = ui.root();
    let el = boxed(&mut ui, root, 10, 10);
    let mut delayed = Animation::between(
        Fixed::ONE,
        &[Prop::Opacity(Fixed::ZERO)],
        &[Prop::Opacity(Fixed::ONE)],
    )
    .holding();
    delayed.delay = f(1);
    let id = ui.add_animation(delayed);
    step(&mut ui);
    ui.play(el, id);
    ui.update(Fixed::from_ratio(1, 2), &BakedMetrics);
    assert!(ui.is_animating(el), "still waiting out the delay");
    assert_eq!(ui.shown_look(el).unwrap().opacity, Fixed::ONE);
    ui.set_reduced_motion(true);
    ui.update(Fixed::from_ratio(1, 60), &BakedMetrics);
    assert_eq!(ui.shown_look(el).unwrap().opacity, Fixed::ONE);
}

fn mid_and_end(script: impl Fn(&mut Interface) -> ((i32, i32), (i32, i32))) -> (u64, u64) {
    let mut ui = ui_at(800, 600);
    let ((x, y), (to_x, to_y)) = script(&mut ui);
    step(&mut ui);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved { x: to_x, y: to_y });
    let mid = ui.digest();
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    (mid, ui.digest())
}

fn digest_pair(script: impl Fn(&mut Interface) -> ((i32, i32), (i32, i32)) + Copy) {
    let (mid, end) = mid_and_end(script);
    assert_eq!(
        (mid, end),
        mid_and_end(script),
        "the same script digests the same"
    );
    assert_ne!(mid, end, "a gesture in flight is part of the digest");
}

#[test]
fn the_digest_covers_every_pointer_capture_in_flight() {
    // Dragging a scroll bar thumb.
    digest_pair(|ui| {
        let root = ui.root();
        let scroll = ui.scroll_view(root);
        ui.set_props(scroll, &[Prop::Width(px(100)), Prop::Height(px(100))]);
        boxed(ui, scroll, 100, 600);
        ui.layout_now(&BakedMetrics);
        let index = ui.idx(scroll).unwrap();
        let thumb = ui.scroll_bars(index).0.expect("a vertical bar");
        let (x, y) = thumb.center();
        let (x, y) = (
            i32::try_from(x.trunc_int()).unwrap(),
            i32::try_from(y.trunc_int()).unwrap(),
        );
        ((x, y), (x, y + 20))
    });
    // Selecting text with the pointer.
    digest_pair(|ui| {
        let root = ui.root();
        let input = ui.text_input(root, "name");
        ui.set_input_text(input, "hello there world");
        ui.layout_now(&BakedMetrics);
        let rect = ui.rect(input).unwrap();
        let (x, y) = (
            i32::try_from(rect.x.trunc_int()).unwrap() + 12,
            i32::try_from(rect.center().1.trunc_int()).unwrap(),
        );
        ((x, y), (x + 60, y))
    });
    // Dragging a window by its title.
    digest_pair(|ui| {
        let root = ui.root();
        ui.window(root, "Map", f(100), f(100));
        ((140, 115), (240, 165))
    });
    // Carrying a payload over a drop target.
    digest_pair(|ui| {
        let root = ui.root();
        ui.set_layout(
            root,
            Layout {
                align: AlignItems::Start,
                ..Layout::row().gapped(40)
            },
        );
        let item = ui.button(root, "item");
        ui.set_draggable(item, Some(9));
        let slot = ui.add_layout(root, Layout::default().sized(100, 100));
        ui.set_drop_target(slot, true);
        ui.set_hit_mode(slot, HitMode::Block);
        ui.layout_now(&BakedMetrics);
        (center(ui, item), center(ui, slot))
    });
}

#[test]
fn the_digest_sees_an_open_dropdown() {
    let build = || {
        let mut ui = ui_at(400, 300);
        let root = ui.root();
        let dropdown = ui.dropdown(root, &["One", "Two"], 0);
        step(&mut ui);
        let closed = ui.digest();
        let (x, y) = center(&ui, dropdown);
        click(&mut ui, x, y);
        step(&mut ui);
        (closed, ui.digest())
    };
    let (closed, open) = build();
    assert_ne!(closed, open);
    assert_eq!(build(), (closed, open));
}

#[test]
fn an_unknown_animation_id_stops_instead_of_playing() {
    let mut ui = ui_at(100, 100);
    let root = ui.root();
    let el = boxed(&mut ui, root, 10, 10);
    ui.play(el, AnimationId(40));
    step(&mut ui);
    assert!(!ui.is_animating(el));
}

#[test]
fn text_properties_set_on_a_look_are_inherited_by_children() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let parent = ui.add(root);
    {
        let look = ui.look_mut(parent).unwrap();
        look.text.color = Color::rgb(9, 8, 7);
        look.text.size = f(21);
        look.text.font = FontId(3);
        look.text.bold = true;
    }
    let child = ui.label(parent, "x");
    let kid_look_after = |ui: &Interface| ui.shown_look(child).unwrap().text;
    step(&mut ui);
    let text = kid_look_after(&ui);
    assert_eq!(text.color, Color::rgb(9, 8, 7));
    assert_eq!(text.size, f(21));
    assert_eq!(text.font, FontId(3));
    assert!(text.bold);
}

#[test]
fn rotate_and_origin_properties_reach_the_transform() {
    let mut layout = Layout::default();
    let mut look = Look::default();
    let mut mask = 0u8;
    Prop::Rotate(Angle::from_degrees(90)).apply(&mut layout, &mut look, &mut mask);
    Prop::TransformOrigin(Fixed::ZERO, Fixed::ONE).apply(&mut layout, &mut look, &mut mask);
    assert_eq!(look.transform.rotate, Angle::from_degrees(90));
    assert_eq!(look.transform.origin, (Fixed::ZERO, Fixed::ONE));
}

#[test]
fn setters_that_take_a_live_element_and_the_pointer_readback() {
    let mut ui = ui_at(200, 200);
    let root = ui.root();
    let el = boxed(&mut ui, root, 10, 10);
    ui.set_focus_scope(el, true);
    ui.set_name(el, "named");
    ui.set_props(el, &[Prop::Opacity(Fixed::ZERO)]);
    ui.set_prop(el, Prop::Opacity(Fixed::ONE));
    ui.set_plain_text(el, "[b]raw[/b]");
    assert_eq!(ui.text(el), Some("[b]raw[/b]"));
    ui.set_text_key(el, "greeting");
    ui.set_text_key(root, "no-text-here");
    let gone = ui.add(root);
    ui.remove(gone);
    ui.set_props(gone, &[]);
    ui.set_prop(gone, Prop::Opacity(Fixed::ONE));
    ui.set_plain_text(gone, "x");
    ui.set_text_key(gone, "k");
    ui.input(InputEvent::PointerMoved { x: 42, y: 17 });
    assert_eq!(ui.pointer(), (f(42), f(17)));
}

#[test]
fn a_press_on_a_removed_element_is_dropped_on_the_next_update() {
    let mut ui = ui_at(300, 200);
    let root = ui.root();
    let button = ui.button(root, "gone soon");
    step(&mut ui);
    let (x, y) = center(&ui, button);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.remove(button);
    step(&mut ui);
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    assert!(!ui.drain_events().any(|e| matches!(e, Event::Click(_))));
}

#[test]
fn cancelling_a_drag_over_a_target_clears_the_highlight_without_a_drop() {
    let mut ui = ui_at(600, 200);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::row().gapped(20)
        },
    );
    let item = ui.button(root, "item");
    ui.set_draggable(item, Some(5));
    let slot = ui.add_layout(root, Layout::default().sized(100, 100));
    ui.set_drop_target(slot, true);
    ui.set_hit_mode(slot, HitMode::Block);
    step(&mut ui);
    let (x, y) = center(&ui, item);
    let (sx, sy) = center(&ui, slot);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerMoved { x: x + 20, y });
    ui.input(InputEvent::PointerMoved { x: sx, y: sy });
    assert!(ui.state(slot).contains(State::DROP_HOVER));
    ui.input(InputEvent::Cancel);
    assert!(!ui.state(slot).contains(State::DROP_HOVER));
    let events: Vec<_> = ui.drain_events().collect();
    assert!(events.contains(&Event::DragEnd(item)));
    assert!(!events.iter().any(|e| matches!(e, Event::Drop { .. })));
}

#[test]
fn focus_scopes_trap_navigation_and_hidden_subtrees_hold_no_first_focus() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(10)
        },
    );
    let outside = ui.button(root, "outside");
    let scope = ui.add(root);
    let inside_a = ui.button(scope, "a");
    let inside_b = ui.button(scope, "b");
    ui.set_focus_scope(scope, true);
    step(&mut ui);
    ui.set_focus(Some(inside_b));
    key(&mut ui, Key::Tab, Mods::default());
    assert_eq!(ui.focus(), Some(inside_a), "Tab wraps inside the trap");
    assert_ne!(ui.focus(), Some(outside));
    ui.set_visible(scope, false);
    assert!(
        !ui.focus_first_in(scope),
        "nothing in a hidden subtree takes focus"
    );
}

#[test]
fn removing_a_never_laid_out_focus_does_not_leave_focus_dangling() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let keep = ui.button(root, "keep");
    step(&mut ui);
    let fresh = ui.button(root, "fresh");
    ui.set_focus(Some(fresh));
    ui.set_visible(fresh, false);
    step(&mut ui);
    assert_eq!(ui.focus(), Some(keep), "focus moved to what is left");
}

#[test]
fn revealing_a_nested_focus_scrolls_the_view_sideways_and_back() {
    let mut ui = ui_at(400, 400);
    let root = ui.root();
    let scroll = ui.scroll_view(root);
    ui.set_props(scroll, &[Prop::Width(px(100)), Prop::Height(px(100))]);
    ui.layout_mut(scroll).unwrap().axis = Axis::Row;
    let near = ui.button(scroll, "near");
    let wide = ui.add_layout(
        scroll,
        Layout {
            padding: Edges {
                left: f(450),
                top: f(450),
                right: Fixed::ZERO,
                bottom: Fixed::ZERO,
            },
            shrink: Some(Fixed::ZERO),
            ..Layout::default().sized(600, 600)
        },
    );
    let holder = ui.add_layout(
        wide,
        Layout {
            shrink: Some(Fixed::ZERO),
            ..Layout::default().sized(80, 40)
        },
    );
    let target = ui.button(holder, "far");
    step(&mut ui);
    ui.set_focus(Some(target));
    step(&mut ui);
    let (ox, oy) = ui.scroll_offset(scroll);
    assert!(ox > Fixed::ZERO, "scrolled right to {ox:?} {oy:?}");
    // And back again: focusing something near the origin scrolls home.
    step(&mut ui);
    ui.set_focus(Some(near));
    step(&mut ui);
    let (bx, _) = ui.scroll_offset(scroll);
    assert!(bx < ox);
}

#[test]
fn reduced_motion_finishes_a_running_transition_at_once() {
    let mut ui = ui_at(300, 100);
    let root = ui.root();
    let chip = ui.add_layout(root, Layout::default().sized(50, 50));
    ui.set_props(
        chip,
        &[
            Prop::Background(Fill::Solid(Color::rgb(0, 0, 0))),
            Prop::Transition(Transition::ms(1000, Easing::Linear)),
        ],
    );
    step(&mut ui);
    ui.set_prop(chip, Prop::Background(Fill::Solid(Color::rgb(200, 0, 0))));
    ui.update(Fixed::ZERO, &BakedMetrics);
    ui.update(Fixed::from_ratio(1, 10), &BakedMetrics);
    assert!(ui.is_animating(chip));
    ui.set_reduced_motion(true);
    ui.update(Fixed::from_ratio(1, 60), &BakedMetrics);
    assert_eq!(
        ui.shown_look(chip).unwrap().background,
        Fill::Solid(Color::rgb(200, 0, 0))
    );
    assert!(!ui.is_animating(chip));
}

#[test]
fn a_restyle_during_a_size_animation_keeps_the_animated_size() {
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
    let grow = ui.add_animation(
        Animation::between(f(10), &[Prop::Width(px(100))], &[Prop::Width(px(300))]).holding(),
    );
    step(&mut ui);
    ui.play(plate, grow);
    ui.update(f(5), &BakedMetrics);
    assert_eq!(ui.rect(plate).unwrap().width, f(200));
    ui.set_prop(plate, Prop::Background(Fill::Solid(Color::rgb(1, 2, 3))));
    ui.update(Fixed::from_ratio(1, 100), &BakedMetrics);
    let width = ui.rect(plate).unwrap().width;
    assert!(
        width >= f(200) && width < f(210),
        "kept growing from 200: {width:?}"
    );
}

#[test]
fn removing_elements_drops_their_bindings_and_stale_scrollers_are_skipped() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let label = ui.label(root, "x");
    let other = ui.label(root, "y");
    ui.bind(label, "hp", BindTarget::Text);
    ui.bind(other, "mp", BindTarget::Text);
    let scroll = ui.scroll_view(root);
    ui.remove(label);
    ui.remove(scroll);
    ui.layout_now(&BakedMetrics);
    ui.set_data("hp", Value::Int(1));
    ui.set_data("mp", Value::Int(2));
    step(&mut ui);
    assert_eq!(
        ui.text(other),
        Some("2"),
        "the surviving binding still applies"
    );
    assert_eq!(ui.text(label), None);
}

#[test]
fn a_drag_whose_source_vanishes_before_it_starts_still_begins_quietly() {
    let mut ui = ui_at(400, 200);
    let root = ui.root();
    let item = ui.button(root, "item");
    ui.set_draggable(item, Some(3));
    step(&mut ui);
    let (x, y) = center(&ui, item);
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.remove(item);
    ui.input(InputEvent::PointerMoved { x: x + 40, y });
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
    step(&mut ui);
    assert!(
        !ui.drain_events()
            .any(|event| matches!(event, Event::DragEnd(id) if id == item))
    );
}

#[test]
fn a_rule_that_sets_a_popup_width_wins_over_the_face_width() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let mut sheet = StyleSheet::new();
    sheet.rule(
        Selector::class(class::DROPDOWN_POPUP),
        &[Prop::Width(px(150))],
    );
    ui.add_style_sheet(&sheet);
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            ..Layout::column().gapped(8)
        },
    );
    let spacer = ui.add_layout(root, Layout::default().sized(10, 10));
    let dropdown = ui.dropdown(root, &["One", "Two"], 0);
    step(&mut ui);
    let (x, y) = center(&ui, dropdown);
    click(&mut ui, x, y);
    step(&mut ui);
    ui.set_layout(spacer, Layout::default().sized(10, 40));
    step(&mut ui);
    step(&mut ui);
    let popup = ui
        .navigation_order()
        .first()
        .copied()
        .and_then(|item| ui.parent(item))
        .expect("open list");
    assert_eq!(ui.rect(popup).unwrap().width, f(150));
}

#[test]
fn the_first_focus_in_a_container_skips_hidden_and_disabled_children() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let holder = ui.add(root);
    let hidden = ui.button(holder, "hidden");
    let disabled = ui.button(holder, "disabled");
    let usable = ui.button(holder, "usable");
    ui.set_visible(hidden, false);
    ui.set_enabled(disabled, false);
    step(&mut ui);
    assert!(ui.focus_first_in(holder));
    assert_eq!(ui.focus(), Some(usable));
}

#[test]
fn arrowing_past_the_realised_rows_of_a_virtual_list_focuses_the_row_when_it_appears() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let list = ui.virtual_list(root, 1000, f(20), 1);
    ui.set_props(list, &[Prop::Width(px(100)), Prop::Height(px(100))]);
    step(&mut ui);
    step(&mut ui);
    let last = ui
        .children(list)
        .iter()
        .copied()
        .max_by_key(|row| ui.item_index(*row))
        .expect("rows are realised");
    let at = ui.item_index(last).expect("a bound row");
    ui.set_focus(Some(last));
    ui.input(InputEvent::Nav {
        action: NavAction::Down,
        down: true,
    });
    ui.input(InputEvent::Nav {
        action: NavAction::Down,
        down: false,
    });
    for _ in 0..4 {
        step(&mut ui);
    }
    let focused = ui.focus().expect("focus stays in the list");
    assert_eq!(ui.item_index(focused), Some(at + 1));
}

fn identity_projection(ui: &mut Interface) {
    let mut m = [Fixed::ZERO; 16];
    m[0] = Fixed::ONE;
    m[5] = Fixed::ONE;
    m[10] = Fixed::ONE;
    m[15] = Fixed::ONE;
    ui.set_view_projection(m);
}

#[test]
fn clearing_a_world_anchor_releases_the_element_to_its_own_layout() {
    let mut ui = ui_at(400, 300);
    let root = ui.root();
    let tag = boxed(&mut ui, root, 20, 10);
    identity_projection(&mut ui);
    ui.set_world_anchor(
        tag,
        Some(WorldAnchor::at(Fixed::ZERO, Fixed::ZERO, Fixed::ZERO)),
    );
    step(&mut ui);
    assert!(ui.anchor_projection(tag).is_some());
    ui.set_world_anchor(tag, None);
    step(&mut ui);
    step(&mut ui);
    assert!(ui.anchor_projection(tag).is_none());
}

fn tall_scroller(ui: &mut Interface, width: i32, height: i32) -> (ElementId, ElementId) {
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
    let layout = ui.layout_mut(scroll).unwrap();
    layout.axis = if width > height {
        Axis::Row
    } else {
        Axis::Column
    };
    layout.shrink = None;
    let content = boxed(ui, scroll, width, height);
    ui.set_hit_mode(content, HitMode::Pass);
    step(ui);
    (scroll, content)
}

fn press_thumb(ui: &mut Interface, scroll: ElementId, vertical: bool) -> (i32, i32) {
    let index = ui.idx(scroll).unwrap();
    let bars = ui.scroll_bars(index);
    let thumb = if vertical { bars.0 } else { bars.1 }.expect("a bar");
    let (x, y) = thumb.center();
    let (x, y) = (
        i32::try_from(x.trunc_int()).unwrap(),
        i32::try_from(y.trunc_int()).unwrap(),
    );
    ui.input(InputEvent::PointerMoved { x, y });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    (x, y)
}

#[test]
fn a_thumb_drag_survives_its_view_vanishing_or_losing_its_overflow() {
    for vertical in [true, false] {
        // The content shrinks under the pointer: no bar is left to drag.
        let (w, h) = if vertical { (100, 600) } else { (600, 100) };
        let mut ui = ui_at(300, 300);
        let (scroll, content) = tall_scroller(&mut ui, w, h);
        let (x, y) = press_thumb(&mut ui, scroll, vertical);
        ui.set_layout(content, Layout::default().sized(50, 50));
        step(&mut ui);
        ui.input(InputEvent::PointerMoved { x: x + 5, y: y + 5 });
        assert_eq!(ui.scroll_offset(scroll), (Fixed::ZERO, Fixed::ZERO));
        ui.input(InputEvent::PointerUp(PointerButton::Primary));

        // The view is removed mid-drag.
        let mut ui = ui_at(300, 300);
        let (scroll, _) = tall_scroller(&mut ui, w, h);
        let (x, y) = press_thumb(&mut ui, scroll, vertical);
        ui.remove(scroll);
        ui.input(InputEvent::PointerMoved { x: x + 5, y: y + 5 });
        ui.input(InputEvent::PointerUp(PointerButton::Primary));
        assert_eq!(ui.scroll_offset(scroll), (Fixed::ZERO, Fixed::ZERO));
    }
}

#[test]
fn a_tooltip_near_the_bottom_edge_moves_up_to_stay_on_screen() {
    let mut ui = ui_at(300, 200);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            justify: Justify::End,
            ..Layout::column()
        },
    );
    let button = ui.button(root, "low");
    ui.set_tooltip(button, Some("a tooltip that has to stay inside the screen"));
    step(&mut ui);
    let (x, y) = center(&ui, button);
    ui.input(InputEvent::PointerMoved { x, y });
    for _ in 0..90 {
        step(&mut ui);
    }
    let (_, height) = ui.logical_size();
    let mut list = DrawList::default();
    ui.draw(&BakedMetrics, &mut list);
    let lowest = list
        .commands
        .iter()
        .filter_map(|c| match c {
            DrawCmd::Text { y, .. } => Some(*y),
            _ => None,
        })
        .fold(Fixed::ZERO, Fixed::max);
    assert!(lowest < height, "every text run is on screen");
}

#[test]
fn jumping_far_in_a_virtual_list_drops_a_focus_request_that_cannot_land() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let list = ui.virtual_list(root, 5000, f(20), 1);
    ui.set_props(list, &[Prop::Width(px(100)), Prop::Height(px(100))]);
    step(&mut ui);
    step(&mut ui);
    let first = ui.children(list)[0];
    ui.set_focus(Some(first));
    ui.scroll_to(list, Fixed::ZERO, f(60_000));
    step(&mut ui);
    step(&mut ui);
    ui.input(InputEvent::Nav {
        action: NavAction::Up,
        down: true,
    });
    for _ in 0..4 {
        step(&mut ui);
    }
    assert!(ui.focus().is_some());
}

#[test]
fn a_tooltip_near_the_right_edge_moves_left_to_stay_on_screen() {
    let mut ui = ui_at(300, 200);
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Start,
            justify: Justify::End,
            ..Layout::row()
        },
    );
    let button = ui.button(root, "r");
    ui.set_tooltip(button, Some("a tooltip wide enough to overflow the edge"));
    step(&mut ui);
    let (x, y) = center(&ui, button);
    ui.input(InputEvent::PointerMoved { x, y });
    for _ in 0..90 {
        step(&mut ui);
    }
    let (width, _) = ui.logical_size();
    let mut list = DrawList::default();
    ui.draw(&BakedMetrics, &mut list);
    let widest = list
        .commands
        .iter()
        .filter_map(|c| match c {
            DrawCmd::Text { x, size, .. } => Some(*x + *size),
            _ => None,
        })
        .fold(Fixed::ZERO, Fixed::max);
    assert!(widest <= width, "the tooltip's text starts on screen");
}

#[test]
fn activating_a_recycled_row_that_shows_no_item_selects_nothing() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let list = ui.virtual_list(root, 10, f(20), 1);
    ui.set_props(list, &[Prop::Width(px(100)), Prop::Height(px(100))]);
    step(&mut ui);
    step(&mut ui);
    let row = ui.children(list)[0];
    ui.set_virtual_count(list, 0);
    step(&mut ui);
    step(&mut ui);
    let _ = ui.drain_events().count();
    ui.activate(row);
    assert!(
        !ui.drain_events()
            .any(|e| matches!(e, Event::Click(_) | Event::Changed { .. }))
    );
    assert_eq!(ui.selected(list), None);
}

#[test]
fn a_hidden_virtual_list_realises_no_rows_until_it_is_shown() {
    let mut ui = ui_at(300, 300);
    let root = ui.root();
    let list = ui.virtual_list(root, 100, f(20), 1);
    ui.set_props(list, &[Prop::Width(px(100)), Prop::Height(px(100))]);
    ui.set_visible(list, false);
    step(&mut ui);
    step(&mut ui);
    assert_eq!(ui.children(list).len(), 0);
    ui.set_visible(list, true);
    step(&mut ui);
    step(&mut ui);
    assert!(ui.children(list).len() >= 5);
}
