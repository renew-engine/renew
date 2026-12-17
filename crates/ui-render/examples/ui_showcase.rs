//! Renders four interface screens headless and writes them as PNGs:
//! a settings screen, an inventory, a HUD and a modal dialog, each at
//! 1920x1080 and 1280x720.
//!
//! ```text
//! cargo run -p renew-ui-render --release --example ui_showcase -- <output-directory>
//! ```
//!
//! Every screen is drawn twice: by the CPU reference rasteriser
//! (`<name>_<size>.png`) and, when a Vulkan device is available, through
//! the vector canvas on the GPU (`<name>_<size>_canvas.png`).
//!
//! Text is set in the built-in baked face unless the environment
//! variable `RENEW_UI_FONT` names a `.ttf` or `.otf` file, in which
//! case that face is used for both layout and drawing.

#![allow(
    clippy::disallowed_methods,
    reason = "this example is a tool whose whole purpose is writing image files"
)]
#![allow(
    clippy::too_many_lines,
    reason = "each screen is one linear build script"
)]
#![allow(
    clippy::print_stdout,
    reason = "the example reports the files it wrote"
)]

use renew_canvas::{Canvas, CanvasRenderer, LinearGradient, Stroke};
use renew_math::{Rect as CanvasRect, Vec2};
use renew_rhi::{ColorTarget, Device, DeviceDesc, Extent, Frame, FramePass, Target, Validation};
use renew_ui::Edges;
use renew_ui::kit::{
    AlignItems, Anchors, Axis, Color, Corners, DrawList, ElementId, Event, Fill, Fixed, Image,
    ImageFill, ImageId, ImageMask, InputEvent, Interface, Justify, Layout, Length, NavAction,
    Overflow, PointerButton, Prompt, Prop, ScaleMode, ScreenMatch, Shadow, Theme, WorldAnchor,
    class, px,
};
use renew_ui_render::{CanvasPainter, Fonts, SoftwareSurface};

/// The faces named by `RENEW_UI_FONT`, read once; empty when unset.
fn load_fonts() -> Fonts {
    let mut fonts = Fonts::new();
    if let Ok(path) = std::env::var("RENEW_UI_FONT") {
        match std::fs::read(&path) {
            Ok(bytes) => {
                if let Err(error) = fonts.load(bytes) {
                    println!("could not parse {path}: {error}");
                }
            }
            Err(error) => println!("could not read {path}: {error}"),
        }
    }
    fonts
}

fn metrics() -> &'static Fonts {
    static FONTS: std::sync::OnceLock<Fonts> = std::sync::OnceLock::new();
    FONTS.get_or_init(load_fonts)
}

fn f(value: i32) -> Fixed {
    Fixed::from_int(value)
}

fn frame() -> Fixed {
    Fixed::from_ratio(1, 60)
}

fn new_ui(width: u32, height: u32) -> Interface {
    let mut ui = Interface::new();
    ui.set_viewport(width, height);
    ui.set_scale_mode(ScaleMode::ScaleWithScreen {
        reference: (1920, 1080),
        fit: ScreenMatch::WidthOrHeight(Fixed::ONE),
    });
    ui.set_theme(&Theme::dark());
    ui
}

/// Step enough frames for transitions and timers to settle.
fn settle(ui: &mut Interface, frames: u32) {
    for _ in 0..frames {
        ui.update(frame(), metrics());
    }
}

fn row(ui: &mut Interface, parent: ElementId, gap: i32) -> ElementId {
    ui.add_layout(
        parent,
        Layout {
            align: AlignItems::Center,
            ..Layout::row().gapped(gap)
        },
    )
}

fn column(ui: &mut Interface, parent: ElementId, gap: i32) -> ElementId {
    ui.add_layout(parent, Layout::column().gapped(gap))
}

/// A settings row: a caption on the left, a control on the right.
fn setting(ui: &mut Interface, parent: ElementId, caption: &str) -> ElementId {
    let line = ui.add_layout(
        parent,
        Layout {
            align: AlignItems::Center,
            justify: Justify::SpaceBetween,
            min_height: px(52),
            ..Layout::row().gapped(24)
        },
    );
    ui.label(line, caption);
    line
}

fn settings_screen(ui: &mut Interface) -> ElementId {
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Center,
            justify: Justify::Center,
            ..Layout::column()
        },
    );
    let panel = ui.panel(root);
    ui.set_props(
        panel,
        &[
            Prop::Width(px(980)),
            Prop::MinHeight(px(760)),
            Prop::Padding(Edges::all(f(32))),
            Prop::Gap(f(20)),
        ],
    );
    let head = row(ui, panel, 16);
    if let Some(layout) = ui.layout_mut(head) {
        layout.justify = Justify::SpaceBetween;
    }
    let title = ui.label(head, "Settings");
    ui.add_class(title, class::TITLE);
    let version = ui.label(head, "Profile 1  |  [color=#5cd08a]saved[/color]");
    ui.add_class(version, class::MUTED);

    let tabs = ui.tabs(panel);
    if let Some(layout) = ui.layout_mut(tabs) {
        layout.grow = Fixed::ONE;
    }
    let graphics = ui.tab(tabs, "Graphics");
    let audio = ui.tab(tabs, "Audio");
    let controls = ui.tab(tabs, "Controls");
    ui.label(audio, "Audio settings");
    ui.label(controls, "Control bindings");

    let line = setting(ui, graphics, "Resolution");
    let resolution = ui.dropdown(
        line,
        &["1280 x 720", "1920 x 1080", "2560 x 1440", "3840 x 2160"],
        1,
    );
    ui.set_props(resolution, &[Prop::Width(px(300))]);

    let line = setting(ui, graphics, "Quality");
    let segments = row(ui, line, 4);
    ui.segment(segments, "Low", 1, false);
    ui.segment(segments, "Medium", 1, false);
    ui.segment(segments, "High", 1, true);
    ui.segment(segments, "Ultra", 1, false);

    let line = setting(ui, graphics, "Brightness");
    let slider_row = row(ui, line, 16);
    let brightness = ui.slider(slider_row, f(0), f(100), f(65));
    ui.set_props(brightness, &[Prop::Width(px(300))]);
    let readout = ui.label(slider_row, "65");
    ui.set_props(readout, &[Prop::Width(px(40))]);

    let line = setting(ui, graphics, "Field of view");
    let slider_row = row(ui, line, 16);
    let fov = ui.slider(slider_row, f(60), f(120), f(90));
    ui.set_props(fov, &[Prop::Width(px(300))]);
    let readout = ui.label(slider_row, "90");
    ui.set_props(readout, &[Prop::Width(px(40))]);

    let line = setting(ui, graphics, "Anti-aliasing");
    let smoothing = ui.selector(line, &["Off", "FXAA", "TAA", "MSAA 4x"], 2);
    ui.set_props(smoothing, &[Prop::Width(px(300))]);

    let line = setting(ui, graphics, "Vertical sync");
    ui.toggle(line, "", true);
    let line = setting(ui, graphics, "Motion blur");
    ui.toggle(line, "", false);
    let line = setting(ui, graphics, "Show frame rate");
    ui.checkbox(line, "", true);
    let line = setting(ui, graphics, "Shader cache");
    let cache = row(ui, line, 16);
    let bar = ui.progress(cache, Fixed::from_ratio(72, 100));
    ui.set_props(bar, &[Prop::Width(px(300))]);
    let percent = ui.label(cache, "72%");
    ui.set_props(percent, &[Prop::Width(px(40))]);

    ui.separator(panel);
    let foot = row(ui, panel, 12);
    if let Some(layout) = ui.layout_mut(foot) {
        layout.justify = Justify::SpaceBetween;
    }
    ui.prompt_row(
        foot,
        &[
            Prompt {
                key: "Tab",
                pad: "RB",
                label: "Next tab",
            },
            Prompt {
                key: "Enter",
                pad: "A",
                label: "Select",
            },
            Prompt {
                key: "Esc",
                pad: "B",
                label: "Back",
            },
        ],
    );
    let buttons = row(ui, foot, 12);
    let reset = ui.button(buttons, "Reset");
    ui.set_enabled(reset, false);
    let apply = ui.button(buttons, "Apply");
    ui.add_class(apply, class::PRIMARY);
    brightness
}

/// The colour an inventory item is drawn in, from its index.
fn item_colour(index: u32) -> Color {
    const PALETTE: [u32; 8] = [
        0x00e0_7b53,
        0x004c_8dff,
        0x005c_d08a,
        0x00d9_a441,
        0x00b0_6ee0,
        0x0056_c7d6,
        0x00e5_5b8a,
        0x009a_a7b8,
    ];
    Color::hex(PALETTE[(index.wrapping_mul(7) % 8) as usize])
}

fn fill_cell(ui: &mut Interface, cell: ElementId, index: u32) {
    ui.clear_children(cell);
    // The cell's own plate is its base look, so the theme's hover and
    // selected rules for list items still apply over it.
    if let Some(look) = ui.look_mut(cell) {
        look.background = Fill::Solid(Color::hex(0x0020_2733));
        look.border.color = Color::hex(0x003a_4354);
        look.border.width = f(1);
    }
    ui.set_props(
        cell,
        &[
            Prop::Padding(Edges::all(f(8))),
            Prop::Justify(Justify::Center),
            Prop::Align(AlignItems::Center),
        ],
    );
    let icon = ui.image(
        cell,
        Image::solid(item_colour(index)).masked(if index.is_multiple_of(3) {
            ImageMask::Ellipse
        } else {
            ImageMask::Box
        }),
    );
    ui.set_layout(icon, Layout::default().sized(56, 56));
    ui.set_props(icon, &[Prop::Radius(f(10))]);
    let count = (index * 37 + 3) % 99 + 1;
    if count > 1 {
        let badge = ui.label(cell, &count.to_string());
        ui.add_class(badge, class::BADGE);
        ui.set_layout(
            badge,
            Layout {
                offset: Edges::px(0, 4, 4, 0),
                ..Layout::absolute(Anchors::TOP_RIGHT)
            },
        );
    }
    let name = ui.label(cell, &format!("#{index}"));
    ui.add_class(name, class::MUTED);
    ui.set_props(name, &[Prop::FontSize(f(13))]);
    ui.set_layout(
        name,
        Layout {
            offset: Edges::px(6, 0, 0, 4),
            ..Layout::absolute(Anchors::BOTTOM_LEFT)
        },
    );
}

/// Fill every row a virtual list asked for.
fn bind_items(ui: &mut Interface) {
    let events: Vec<Event> = ui.drain_events().collect();
    for event in events {
        if let Event::BindItem { element, index, .. } = event {
            fill_cell(ui, element, index);
        }
    }
}

fn inventory_screen(ui: &mut Interface) -> ElementId {
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Center,
            justify: Justify::Center,
            ..Layout::row()
        },
    );
    let panel = ui.panel(root);
    ui.set_props(
        panel,
        &[
            Prop::Width(px(1500)),
            Prop::Height(px(860)),
            Prop::Padding(Edges::all(f(28))),
            Prop::Gap(f(18)),
        ],
    );
    let head = row(ui, panel, 16);
    if let Some(layout) = ui.layout_mut(head) {
        layout.justify = Justify::SpaceBetween;
    }
    let title = ui.label(head, "Inventory");
    ui.add_class(title, class::TITLE);
    let search = ui.text_input(head, "Search 5,000 items");
    ui.set_props(search, &[Prop::Width(px(340))]);

    let body = ui.add_layout(
        panel,
        Layout {
            grow: Fixed::ONE,
            ..Layout::row().gapped(24)
        },
    );
    let well = ui.add_with(body, class::WELL);
    ui.set_layout(
        well,
        Layout {
            grow: Fixed::ONE,
            padding: Edges::all(f(12)),
            ..Layout::column()
        },
    );
    let grid = ui.virtual_list(well, 5000, f(104), 8);
    ui.set_virtual_cells(grid, f(10), None);
    if let Some(layout) = ui.layout_mut(grid) {
        layout.grow = Fixed::ONE;
        layout.padding = Edges::px(0, 0, 16, 0);
    }

    let detail = column(ui, body, 14);
    ui.set_props(detail, &[Prop::Width(px(380))]);
    let preview = ui.add_with(detail, class::WELL);
    ui.set_layout(
        preview,
        Layout {
            height: px(200),
            align: AlignItems::Center,
            justify: Justify::Center,
            ..Layout::row()
        },
    );
    let big = ui.image(preview, Image::solid(item_colour(1238)));
    ui.set_layout(big, Layout::default().sized(120, 120));
    ui.set_props(
        big,
        &[
            Prop::Radius(f(20)),
            Prop::Shadow(Shadow::glow(30, item_colour(1238).with_alpha(120))),
            Prop::Background(Fill::Solid(Color::TRANSPARENT)),
        ],
    );
    let name = ui.label(
        detail,
        "Tempered Coil  [color=#d9a441][size=15]RARE[/size][/color]",
    );
    ui.add_class(name, class::TITLE);
    let text = ui.label(
        detail,
        "A wound spring of blued steel. [b]Stores a charge[/b] when struck and gives it back on the next swing. \
         Stacks to ninety-nine and sells well to any smith.",
    );
    ui.add_class(text, class::MUTED);
    ui.set_props(text, &[Prop::Wrap(true)]);
    for (caption, value) in [("Power", 78), ("Weight", 35), ("Durability", 91)] {
        let line = row(ui, detail, 12);
        let label = ui.label(line, caption);
        ui.set_props(label, &[Prop::Width(px(110))]);
        let bar = ui.progress(line, Fixed::from_ratio(value, 100));
        if let Some(layout) = ui.layout_mut(bar) {
            layout.grow = Fixed::ONE;
        }
        let number = ui.label(line, &value.to_string());
        ui.set_props(number, &[Prop::Width(px(32))]);
    }
    let rarity = row(ui, detail, 12);
    let label = ui.label(rarity, "Charges");
    ui.set_props(label, &[Prop::Width(px(110))]);
    ui.pips(rarity, 3, 6);
    let spacer = ui.add(detail);
    if let Some(layout) = ui.layout_mut(spacer) {
        layout.grow = Fixed::ONE;
    }
    let actions = row(ui, detail, 12);
    let equip = ui.button(actions, "Equip");
    ui.add_class(equip, class::PRIMARY);
    if let Some(layout) = ui.layout_mut(equip) {
        layout.grow = Fixed::ONE;
    }
    ui.button(actions, "Drop");
    ui.hold_button(actions, "Hold to sell", Fixed::ONE);
    grid
}

fn hud_bar(ui: &mut Interface, parent: ElementId, caption: &str, value: i32, colour: Color) {
    let line = row(ui, parent, 12);
    let label = ui.label(line, caption);
    ui.set_props(
        label,
        &[
            Prop::Width(px(34)),
            Prop::Bold(true),
            Prop::Halo(Color::rgba(0, 0, 0, 200)),
        ],
    );
    let bar = ui.progress(line, Fixed::from_ratio(value, 100));
    ui.set_props(bar, &[Prop::Width(px(360)), Prop::Height(px(18))]);
    let fill = ui.children(bar).first().copied();
    if let Some(fill) = fill {
        ui.set_props(
            fill,
            &[Prop::Background(Fill::horizontal(
                colour.lerp(Color::BLACK, Fixed::from_ratio(1, 3)),
                colour,
            ))],
        );
    }
    let number = ui.label(line, &format!("{value}"));
    ui.set_props(number, &[Prop::Halo(Color::rgba(0, 0, 0, 200))]);
}

fn hud_screen(ui: &mut Interface) {
    let root = ui.root();
    ui.set_layout(root, Layout::row());
    ui.set_safe_area(Edges::ZERO);

    // Vitals, top left.
    let vitals = ui.add_layout(
        root,
        Layout {
            axis: Axis::Column,
            gap: f(8),
            offset: Edges::px(48, 40, 0, 0),
            ..Layout::absolute(Anchors::TOP_LEFT)
        },
    );
    hud_bar(ui, vitals, "HP", 72, Color::hex(0x00e5_5b5b));
    hud_bar(ui, vitals, "ST", 45, Color::hex(0x005c_d08a));
    hud_bar(ui, vitals, "MP", 88, Color::hex(0x004c_8dff));

    // Minimap frame and objective, top right.
    let corner = ui.add_layout(
        root,
        Layout {
            axis: Axis::Column,
            gap: f(12),
            align: AlignItems::End,
            offset: Edges::px(0, 40, 48, 0),
            ..Layout::absolute(Anchors::TOP_RIGHT)
        },
    );
    let map = ui.add_layout(corner, Layout::default().sized(220, 220));
    ui.set_props(
        map,
        &[
            Prop::Corners(Corners::FULL),
            Prop::Background(Fill::vertical(
                Color::rgba(20, 44, 38, 235),
                Color::rgba(12, 26, 30, 235),
            )),
            Prop::BorderColor(Color::hex(0x00e8_ecf3)),
            Prop::BorderWidth(f(3)),
            Prop::Shadow(Shadow::drop(6, 20, Color::rgba(0, 0, 0, 160))),
        ],
    );
    ui.set_custom_draw(map, Some(1));
    if let Some(layout) = ui.layout_mut(map) {
        layout.overflow = Overflow::Clip;
    }
    for (x, y, colour) in [
        (60, 70, 0x00e5_5b5b),
        (150, 120, 0x00ff_c857),
        (110, 110, 0x00ff_ffff),
        (90, 160, 0x004c_8dff),
    ] {
        let blip = ui.image(
            map,
            Image::solid(Color::hex(colour)).masked(ImageMask::Ellipse),
        );
        ui.set_layout(
            blip,
            Layout {
                offset: Edges::px(x, y, 0, 0),
                ..Layout::absolute(Anchors::TOP_LEFT).sized(12, 12)
            },
        );
    }
    let north = ui.label(map, "N");
    ui.set_layout(
        north,
        Layout {
            offset: Edges::px(0, 8, 0, 0),
            ..Layout::absolute(Anchors::TOP)
        },
    );
    ui.set_props(north, &[Prop::Bold(true)]);
    let objective = ui.add_with(corner, class::PANEL);
    ui.set_layout(objective, Layout::column().gapped(4).padded(14));
    ui.set_props(objective, &[Prop::Width(px(320))]);
    let head = ui.label(objective, "[color=#ffc857]OBJECTIVE[/color]");
    ui.set_props(head, &[Prop::FontSize(f(14)), Prop::Bold(true)]);
    let line = ui.label(
        objective,
        "Reach the signal tower before the storm closes the pass.",
    );
    ui.set_props(line, &[Prop::Wrap(true)]);
    let distance = ui.label(objective, "340 m  north-east");
    ui.add_class(distance, class::MUTED);

    // Ability bar with cooldown sweeps, bottom centre.
    let bar = ui.add_layout(
        root,
        Layout {
            gap: f(14),
            align: AlignItems::End,
            offset: Edges::px(0, 0, 0, 44),
            ..Layout::absolute(Anchors::BOTTOM)
        },
    );
    for (slot, (key, cooldown, colour)) in [
        ("1", 0, 0x00e0_7b53),
        ("2", 35, 0x004c_8dff),
        ("3", 80, 0x005c_d08a),
        ("4", 0, 0x00b0_6ee0),
    ]
    .into_iter()
    .enumerate()
    {
        let tile = ui.add_layout(bar, Layout::default().sized(88, 88));
        ui.set_props(
            tile,
            &[
                Prop::Radius(f(14)),
                Prop::Background(Fill::vertical(
                    Color::hex(0x0033_3c4d),
                    Color::hex(0x001a_1f29),
                )),
                Prop::BorderColor(if slot == 0 {
                    Color::hex(0x00ff_c857)
                } else {
                    Color::hex(0x003a_4354)
                }),
                Prop::BorderWidth(f(if slot == 0 { 3 } else { 2 })),
                Prop::Shadow(Shadow::drop(4, 14, Color::rgba(0, 0, 0, 170))),
                Prop::Align(AlignItems::Center),
                Prop::Justify(Justify::Center),
            ],
        );
        if let Some(layout) = ui.layout_mut(tile) {
            layout.overflow = Overflow::Clip;
        }
        let icon = ui.image(
            tile,
            Image::solid(Color::hex(colour)).masked(ImageMask::Ellipse),
        );
        ui.set_layout(icon, Layout::default().sized(48, 48));
        if cooldown > 0 {
            // A dark clockwise sweep over what is left of the cooldown.
            let sweep = ui.image(
                tile,
                Image::solid(Color::rgba(6, 8, 12, 190)).filled(ImageFill::Radial {
                    amount: Fixed::from_ratio(cooldown, 100),
                    start: renew_ui::kit::Angle::ZERO,
                    clockwise: false,
                }),
            );
            ui.set_layout(sweep, Layout::absolute(Anchors::STRETCH));
            let seconds = ui.label(tile, &format!("{}", cooldown / 10 + 1));
            ui.set_layout(seconds, Layout::absolute(Anchors::CENTER));
            ui.set_props(seconds, &[Prop::FontSize(f(28)), Prop::Bold(true)]);
        }
        let cap = ui.add_with(tile, class::PROMPT_GLYPH);
        ui.set_layout(
            cap,
            Layout {
                offset: Edges::px(4, 4, 0, 0),
                ..Layout::absolute(Anchors::TOP_LEFT)
            },
        );
        ui.set_props(
            cap,
            &[
                Prop::Height(px(22)),
                Prop::MinWidth(px(22)),
                Prop::FontSize(f(13)),
            ],
        );
        ui.label(cap, key);
    }
    // A ring gauge beside the bar: charge as a radial ring.
    let ring = ui.image(
        bar,
        Image::solid(Color::hex(0x00ff_c857))
            .masked(ImageMask::Ring(f(8)))
            .filled(ImageFill::Radial {
                amount: Fixed::from_ratio(68, 100),
                start: renew_ui::kit::Angle::ZERO,
                clockwise: true,
            }),
    );
    ui.set_layout(
        ring,
        Layout {
            align: AlignItems::Center,
            justify: Justify::Center,
            ..Layout::default().sized(88, 88)
        },
    );
    let charge = ui.label(ring, "68");
    ui.set_props(
        charge,
        &[
            Prop::FontSize(f(24)),
            Prop::Bold(true),
            Prop::Halo(Color::rgba(0, 0, 0, 200)),
        ],
    );

    // A banner in a nine-sliced textured frame: the corners keep their
    // size while the edges and the middle stretch.
    let banner = ui.image(
        root,
        Image::new(FRAME, 32, 32).sliced(Edges::px(10, 10, 10, 10)),
    );
    ui.set_layout(
        banner,
        Layout {
            offset: Edges::px(0, 0, 0, 160),
            padding: Edges::symmetric(f(28), f(14)),
            align: AlignItems::Center,
            ..Layout::absolute(Anchors::BOTTOM)
        },
    );
    ui.label(
        banner,
        "Entering the high pass [img=1] [color=#97a1b3][i]storm in 4 min[/i][/color]",
    );

    // Prompts, bottom left; ammunition pips, bottom right.
    let prompts = ui.add_layout(
        root,
        Layout {
            offset: Edges::px(48, 0, 0, 48),
            ..Layout::absolute(Anchors::BOTTOM_LEFT)
        },
    );
    ui.prompt_row(
        prompts,
        &[
            Prompt {
                key: "E",
                pad: "X",
                label: "Interact",
            },
            Prompt {
                key: "Shift",
                pad: "LT",
                label: "Sprint",
            },
            Prompt {
                key: "M",
                pad: "Back",
                label: "Map",
            },
        ],
    );
    let ammo = ui.add_layout(
        root,
        Layout {
            axis: Axis::Column,
            gap: f(6),
            align: AlignItems::End,
            offset: Edges::px(0, 0, 48, 48),
            ..Layout::absolute(Anchors::BOTTOM_RIGHT)
        },
    );
    let count = ui.label(
        ammo,
        "[size=44][b]18[/b][/size] [color=#97a1b3]/ 90[/color]",
    );
    ui.set_props(count, &[Prop::Halo(Color::rgba(0, 0, 0, 200))]);
    ui.pips(ammo, 5, 8);

    // A nameplate following a point in the world.
    let plate = ui.add_with(root, class::PANEL);
    ui.set_layout(
        plate,
        Layout {
            axis: Axis::Column,
            align: AlignItems::Center,
            gap: f(4),
            padding: Edges::symmetric(f(12), f(6)),
            pivot: (Fixed::from_ratio(1, 2), Fixed::ONE),
            ..Layout::absolute(Anchors::TOP_LEFT)
        },
    );
    ui.label(plate, "Warden  [color=#e55b5b]Lv 14[/color]");
    let health = ui.progress(plate, Fixed::from_ratio(6, 10));
    ui.set_props(health, &[Prop::Width(px(150)), Prop::Height(px(8))]);
    let mut projection = [Fixed::ZERO; 16];
    projection[0] = Fixed::ONE;
    projection[5] = Fixed::ONE;
    projection[10] = Fixed::ONE;
    projection[15] = Fixed::ONE;
    ui.set_view_projection(projection);
    ui.set_world_anchor(
        plate,
        Some(WorldAnchor::at(
            Fixed::from_ratio(-1, 4),
            Fixed::from_ratio(-1, 10),
            Fixed::ZERO,
        )),
    );

    let toasts = ui.toast_layer();
    if let Some(layout) = ui.layout_mut(toasts) {
        layout.align = AlignItems::Center;
        layout.padding = Edges::all(f(40));
    }
    ui.toast("Checkpoint reached", f(5));
    ui.toast("New entry in the journal", f(5));
}

fn modal_dialog(ui: &mut Interface) {
    let modal = ui.open_modal();
    ui.set_props(modal, &[Prop::Width(px(560))]);
    let title = ui.label(modal, "Quit to desktop?");
    ui.add_class(title, class::TITLE);
    let text = ui.label(
        modal,
        "Progress since the last checkpoint will be lost. The last save was [b]4 minutes[/b] ago.",
    );
    ui.add_class(text, class::MUTED);
    ui.set_props(text, &[Prop::Wrap(true)]);
    ui.checkbox(modal, "Do not ask again", false);
    let buttons = row(ui, modal, 12);
    if let Some(layout) = ui.layout_mut(buttons) {
        layout.justify = Justify::End;
    }
    ui.button(buttons, "Cancel");
    let quit = ui.button(buttons, "Quit");
    ui.add_class(quit, class::PRIMARY);
    ui.set_props(quit, &[Prop::MinWidth(Length::Px(f(120)))]);
    settle(ui, 2);
    // Gamepad focus lands on the first button and shows its ring.
    ui.input(InputEvent::Nav {
        action: NavAction::Down,
        down: true,
    });
    ui.input(InputEvent::Nav {
        action: NavAction::Down,
        down: false,
    });
    ui.input(InputEvent::Nav {
        action: NavAction::Right,
        down: true,
    });
    ui.input(InputEvent::Nav {
        action: NavAction::Right,
        down: false,
    });
}

/// A codex page: entries down the left, the chosen entry's paragraphs
/// in a scroll view on the right. The paragraphs are plain wrapping
/// labels in the view's column: they keep their lines, and the view
/// scrolls over them. Focus is set by the game before any input, as a
/// pad-first game's first screen does, so its ring shows.
fn codex_screen(ui: &mut Interface) -> (ElementId, ElementId) {
    let root = ui.root();
    ui.set_layout(
        root,
        Layout {
            align: AlignItems::Center,
            justify: Justify::Center,
            ..Layout::column()
        },
    );
    let panel = ui.panel(root);
    ui.set_props(
        panel,
        &[
            Prop::Width(px(1200)),
            Prop::Height(px(600)),
            Prop::Padding(Edges::all(f(32))),
            Prop::Gap(f(20)),
        ],
    );
    let title = ui.label(panel, "Codex");
    ui.add_class(title, class::TITLE);
    // The body takes the panel's leftover height (a zero basis, so its
    // content's height does not count), and the page inside it scrolls.
    let body = row(ui, panel, 28);
    if let Some(layout) = ui.layout_mut(body) {
        layout.grow = Fixed::ONE;
        layout.basis = px(0);
        layout.align = AlignItems::Stretch;
    }
    let entries = column(ui, body, 8);
    ui.set_props(entries, &[Prop::Width(px(300))]);
    let mut first = None;
    for entry in [
        "The Drowned Archive",
        "Tidewardens",
        "Glass Lanterns",
        "The Long Ebb",
        "Salt Script",
    ] {
        let button = ui.button(entries, entry);
        first.get_or_insert(button);
    }
    let page = ui.scroll_view(body);
    if let Some(layout) = ui.layout_mut(page) {
        // Takes exactly the room the entries leave.
        layout.grow = Fixed::ONE;
        layout.basis = px(0);
        layout.gap = f(18);
        layout.padding = Edges::px(4, 4, 24, 4);
    }
    let heading = ui.label(page, "The Drowned Archive");
    ui.add_class(heading, class::TITLE);
    for paragraph in [
        "Below the harbour the old archive still stands, its shelves sealed in wax against the sea. The \
         tide fills the lower galleries twice a day, and the wardens read by lantern in the hours \
         between.",
        "Every book is copied before it is shelved. The copy stays dry in the upper rooms; the original \
         goes down with the tide, because the founders held that a text which has not been tested by \
         water cannot be trusted.",
        "[b]Salt script[/b] is written with a reed dipped in brine. It is invisible on dry vellum and \
         rises, white and sharp, when the page is wetted. Most of the archive's maps are drawn in it.",
        "Visitors may read in the upper rooms by appointment. Those who wish to descend must be \
         accompanied by a warden, carry no open flame, and sign the ledger at the stair; the ledger has \
         not been missing a name in three hundred years.",
        "The wardens keep a second ledger, kept below the waterline, that lists what the sea has \
         returned: a key, a child's shoe, eleven pages of a book the archive never held.",
        "No warden may hold the keys to both ledgers. The upper keys pass from hand to hand each season; \
         the lower keys are kept by the eldest, who reads the second ledger aloud once a year on the \
         night of the lowest tide.",
        "Scholars from the inland colleges have asked to borrow the sealed originals. The answer has \
         always been the same: the archive lends nothing that has not first gone under, and nothing comes \
         back from under unchanged.",
        "[i]Note for travellers:[/i] the stair is cut into the harbour wall and is slick in every season. \
         Lanterns are given at the gate. Bring nothing you would mind the sea keeping.",
    ] {
        let text = ui.label(page, paragraph);
        ui.set_props(text, &[Prop::Wrap(true)]);
    }
    (page, first.unwrap_or(ElementId::NONE))
}

/// The id of the showcase's one texture: a frame to nine-slice.
const FRAME: ImageId = ImageId(1);
const FRAME_SIZE: u32 = 32;

/// A small frame texture: a bright rim with rounded corners around a
/// translucent dark middle, so stretching it wrongly would show.
fn frame_texture() -> Vec<u8> {
    let mut pixels = Vec::with_capacity((FRAME_SIZE * FRAME_SIZE * 4) as usize);
    let last = i64::from(FRAME_SIZE) - 1;
    for y in 0..i64::from(FRAME_SIZE) {
        for x in 0..i64::from(FRAME_SIZE) {
            // Distance into the texture from its nearest edges, with the
            // corners rounded by measuring diagonally there.
            let (dx, dy) = (x.min(last - x), y.min(last - y));
            let corner = 8;
            let inset = if dx < corner && dy < corner {
                let (cx, cy) = (corner - dx, corner - dy);
                corner - isqrt(cx * cx + cy * cy)
            } else {
                dx.min(dy)
            };
            let texel: [u8; 4] = match inset {
                i64::MIN..=-1 => [0, 0, 0, 0],
                0..=1 => [255, 214, 120, 255],
                2..=3 => [150, 104, 40, 255],
                4 => [255, 236, 190, 200],
                _ => [16, 22, 32, 215],
            };
            pixels.extend_from_slice(&texel);
        }
    }
    pixels
}

fn isqrt(value: i64) -> i64 {
    let mut root = 0;
    while (root + 1) * (root + 1) <= value {
        root += 1;
    }
    root
}

fn render(ui: &Interface, scene: bool) -> (u32, u32, Vec<u8>) {
    let (width, height) = ui.physical_size();
    let mut list = DrawList::default();
    ui.draw(metrics(), &mut list);
    let mut surface = SoftwareSurface::new(width, height);
    surface.set_fonts(load_fonts());
    surface.set_image(FRAME, FRAME_SIZE, FRAME_SIZE, frame_texture());
    if scene {
        surface.clear_gradient(Color::hex(0x0058_7a9c), Color::hex(0x002a_3a2c));
    } else {
        surface.clear(ui.tokens().background);
    }
    surface.render(&list);
    (width, height, surface.to_rgba8())
}

/// The same frame through the vector canvas on a device, read back.
fn render_canvas(ui: &Interface, device: &Device, scene: bool) -> Result<Vec<u8>, String> {
    let (width, height) = ui.physical_size();
    let mut list = DrawList::default();
    ui.draw(metrics(), &mut list);
    let mut target = device
        .create_offscreen_target(Extent { width, height })
        .map_err(|error| error.to_string())?;
    let mut renderer =
        CanvasRenderer::new(device, target.surface_format()).map_err(|error| error.to_string())?;
    let mut painter =
        CanvasPainter::new(device, &mut renderer).map_err(|error| error.to_string())?;
    let texture = frame_texture();
    let frame = renderer
        .create_image(
            device,
            &renew_canvas::ImageSource::new(FRAME_SIZE, FRAME_SIZE, &texture),
        )
        .map_err(|error| error.to_string())?;
    painter.set_image(FRAME, frame, (FRAME_SIZE, FRAME_SIZE));
    let mut canvas = Canvas::new();
    #[allow(clippy::cast_precision_loss, reason = "screen sizes are small")]
    let size = Vec2::new(width as f32, height as f32);
    canvas.begin_frame(size, 1.0);
    let ground = renew_math::Color::from_srgba8({
        let color = ui.tokens().background;
        [color.r, color.g, color.b, 255]
    });
    let whole = CanvasRect::from_xywh(0.0, 0.0, size.x, size.y);
    if scene {
        canvas.fill_rect(
            whole,
            LinearGradient::vertical(
                whole,
                renew_math::Color::from_hex(0x0058_7a9c),
                renew_math::Color::from_hex(0x002a_3a2c),
            ),
        );
    } else {
        canvas.fill_rect(whole, ground);
    }
    // The minimap's custom draw: the game's own picture inside the
    // frame the interface laid out and clipped.
    painter.paint(&list, &mut canvas, metrics(), &mut |tag, area, canvas| {
        if tag == 1 {
            let road = renew_math::Color::from_hex(0x0037_5a4f);
            let (x, y, w, h) = (
                area.min.x,
                area.min.y,
                area.max.x - area.min.x,
                area.max.y - area.min.y,
            );
            canvas.line(
                Vec2::new(x, y + h * 0.3),
                Vec2::new(x + w, y + h * 0.7),
                Stroke::new(w * 0.06),
                road,
            );
            canvas.line(
                Vec2::new(x + w * 0.4, y),
                Vec2::new(x + w * 0.55, y + h),
                Stroke::new(w * 0.04),
                road,
            );
        }
    });
    renderer
        .prepare(device, &mut canvas)
        .map_err(|error| error.to_string())?;
    let mut draws = renew_rhi::DrawList::new();
    renderer.draws(&canvas, &mut draws);
    let writes = renderer.writes(&canvas);
    target
        .render_frame(&Frame {
            writes: &writes,
            passes: &[FramePass::new(&[ColorTarget::clear(
                Target::Surface,
                renew_rhi::Color::new(0.0, 0.0, 0.0, 1.0),
            )])
            .draws(&draws)],
        })
        .map_err(|error| error.to_string())?;
    let mut pixels = vec![0u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    println!(
        "  canvas: {} draw commands became {} draw calls",
        list.commands.len(),
        renderer.draw_calls()
    );
    Ok(pixels)
}

/// The same frame as plain sprites: the fallback for targets without
/// the vector canvas. Laid out with the baked face it draws with.
fn render_sprites(ui: &mut Interface, device: &Device) -> Result<Vec<u8>, String> {
    use renew_ui::kit::BakedMetrics;
    let (width, height) = ui.physical_size();
    ui.layout_now(&BakedMetrics);
    let mut list = DrawList::default();
    ui.draw(&BakedMetrics, &mut list);
    let canvas = renew_render2d::Canvas::new(width, height).ok_or("empty canvas")?;
    let capacity = core::num::NonZeroU32::new(renew_ui_render::sprite_budget(&list).max(1))
        .ok_or("no sprites")?;
    let pixels = renew_ui_render::atlas::pixels();
    let mut sprites = renew_render2d::SpriteRenderer::new(
        device,
        &renew_render2d::AtlasDesc::new(
            Extent {
                width: renew_ui_render::atlas::WIDTH,
                height: renew_ui_render::atlas::HEIGHT,
            },
            &pixels,
        )
        .filter(renew_rhi::Filter::Linear),
        canvas,
        renew_rhi::TargetFormat::Rgba8Srgb,
        capacity,
    )
    .map_err(|error| format!("{error:?}"))?;
    let mut target = device
        .create_offscreen_target(Extent { width, height })
        .map_err(|error| error.to_string())?;
    sprites.begin();
    renew_ui_render::emit_draw_list(&list, &mut sprites);
    println!(
        "  sprites: {} draw commands became {} sprites",
        list.commands.len(),
        sprites.sprites()
    );
    let clear = renew_rhi::Color {
        r: renew_rhi::srgb::decode(0x58),
        g: renew_rhi::srgb::decode(0x7a),
        b: renew_rhi::srgb::decode(0x9c),
        a: 1.0,
    };
    let color = [renew_rhi::color_attachment(clear)];
    let items = [sprites.item()];
    let passes = [renew_rhi::Pass::new(&color, &items)];
    target
        .render(&renew_rhi::RenderDesc::new(&passes))
        .map_err(|error| error.to_string())?;
    let mut bytes = vec![0u8; target.byte_len()];
    target.read_back_into(&mut bytes);
    Ok(bytes)
}

fn open_device() -> Option<Device> {
    match Device::new(&DeviceDesc {
        app_name: "renew-ui-showcase",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => Some(device),
        Err(error) => {
            println!("no device, canvas pictures skipped: {error}");
            None
        }
    }
}

fn main() {
    let directory = std::env::args().nth(1).unwrap_or_else(|| ".".to_owned());
    let device = open_device();
    let device = device.as_ref();
    for (width, height) in [(1920u32, 1080u32), (1280, 720)] {
        // Settings, with the pointer resting on a tab and a dropdown open.
        let mut ui = new_ui(width, height);
        let brightness = settings_screen(&mut ui);
        settle(&mut ui, 3);
        ui.set_focus(Some(brightness));
        settle(&mut ui, 20);
        save(&directory, "settings", &ui, false, device);

        // The same screen with its dropdown open under the pointer.
        let target = first_of_kind(&ui, renew_ui::kit::WidgetKind::Dropdown);
        if let Some(rect) = target.and_then(|id| ui.physical_rect(id)) {
            let (x, y) = rect.center();
            click(&mut ui, x, y);
            settle(&mut ui, 3);
            ui.input(InputEvent::PointerMoved {
                x: i32::try_from(x.trunc_int()).unwrap_or(0),
                y: i32::try_from((rect.bottom() + rect.height * f(2)).trunc_int()).unwrap_or(0),
            });
            settle(&mut ui, 20);
        }
        save(&directory, "settings_dropdown", &ui, false, device);

        // Accessibility: the high-contrast theme at 150% text.
        let mut ui = new_ui(width, height);
        ui.set_theme(&Theme::high_contrast());
        ui.set_text_scale(Fixed::from_ratio(3, 2));
        let brightness = settings_screen(&mut ui);
        settle(&mut ui, 3);
        ui.input(InputEvent::Nav {
            action: NavAction::Down,
            down: true,
        });
        ui.input(InputEvent::Nav {
            action: NavAction::Down,
            down: false,
        });
        ui.set_focus(Some(brightness));
        settle(&mut ui, 20);
        save(&directory, "settings_high_contrast", &ui, false, device);

        // The modal over the settings screen.
        let mut ui = new_ui(width, height);
        settings_screen(&mut ui);
        settle(&mut ui, 3);
        modal_dialog(&mut ui);
        settle(&mut ui, 20);
        save(&directory, "modal", &ui, false, device);

        // The overlays in the other two themes: a dropdown open, then a
        // modal with a toast above it. Overlay text takes the root's
        // style, so it must read as well there as on the page.
        for (name, theme) in [
            ("light", Theme::light()),
            ("high_contrast", Theme::high_contrast()),
        ] {
            let mut ui = new_ui(width, height);
            ui.set_theme(&theme);
            settings_screen(&mut ui);
            settle(&mut ui, 3);
            let target = first_of_kind(&ui, renew_ui::kit::WidgetKind::Dropdown);
            if let Some(rect) = target.and_then(|id| ui.physical_rect(id)) {
                let (x, y) = rect.center();
                click(&mut ui, x, y);
                settle(&mut ui, 3);
                ui.input(InputEvent::PointerMoved {
                    x: i32::try_from(x.trunc_int()).unwrap_or(0),
                    y: i32::try_from((rect.bottom() + rect.height * f(2)).trunc_int()).unwrap_or(0),
                });
                settle(&mut ui, 20);
            }
            save(
                &directory,
                &format!("settings_dropdown_{name}"),
                &ui,
                false,
                device,
            );

            let mut ui = new_ui(width, height);
            ui.set_theme(&theme);
            settings_screen(&mut ui);
            settle(&mut ui, 3);
            modal_dialog(&mut ui);
            ui.toast("Settings saved", f(30));
            settle(&mut ui, 30);
            save(&directory, &format!("modal_{name}"), &ui, false, device);
        }

        // A codex: a scroll view of wrapped paragraphs, part-way down,
        // with focus put on the first entry before any input.
        let mut ui = new_ui(width, height);
        let (page, entry) = codex_screen(&mut ui);
        ui.set_focus(Some(entry));
        settle(&mut ui, 3);
        ui.scroll_to(page, Fixed::ZERO, f(160));
        settle(&mut ui, 20);
        println!(
            "codex: page scrolls {:?} of {:?}",
            ui.scroll_offset(page).1.trunc_int(),
            ui.scroll_limit(page).1.trunc_int()
        );
        save(&directory, "codex", &ui, false, device);

        // Inventory: a virtual grid scrolled part-way, a cell hovered
        // long enough for its tooltip.
        let mut ui = new_ui(width, height);
        let grid = inventory_screen(&mut ui);
        settle(&mut ui, 2);
        bind_items(&mut ui);
        ui.scroll_to(grid, Fixed::ZERO, f(17_500));
        settle(&mut ui, 2);
        bind_items(&mut ui);
        ui.set_selected(grid, 1238);
        let cell = ui
            .children(grid)
            .iter()
            .copied()
            .find(|cell| ui.item_index(*cell) == Some(1245));
        if let Some(cell) = cell {
            ui.set_tooltip(
                cell,
                Some("Tempered Coil x 12. Hold to compare with what is equipped."),
            );
            settle(&mut ui, 2);
            if let Some(rect) = ui.physical_rect(cell) {
                let (x, y) = rect.center();
                ui.input(InputEvent::PointerMoved {
                    x: i32::try_from(x.trunc_int()).unwrap_or(0),
                    y: i32::try_from(y.trunc_int()).unwrap_or(0),
                });
            }
        }
        settle(&mut ui, 45);
        bind_items(&mut ui);
        settle(&mut ui, 2);
        println!(
            "inventory: {} of 5000 items realised as {} elements in total",
            ui.children(grid).len(),
            ui.len()
        );
        save(&directory, "inventory", &ui, false, device);

        // HUD over a stand-in scene.
        let mut ui = new_ui(width, height);
        hud_screen(&mut ui);
        settle(&mut ui, 30);
        save(&directory, "hud", &ui, true, device);
        if let Some(device) = device {
            let path = format!("{directory}/hud_{width}x{height}_sprites.png");
            match render_sprites(&mut ui, device) {
                Ok(pixels) => match std::fs::write(&path, png(width, height, &pixels)) {
                    Ok(()) => println!("wrote {path}"),
                    Err(error) => println!("could not write {path}: {error}"),
                },
                Err(error) => println!("sprite render failed: {error}"),
            }
        }
    }
}

fn first_of_kind(ui: &Interface, kind: renew_ui::kit::WidgetKind) -> Option<ElementId> {
    let mut pending = vec![ui.root()];
    while let Some(id) = pending.pop() {
        if ui.kind(id) == kind {
            return Some(id);
        }
        pending.extend(ui.children(id).iter().rev());
    }
    None
}

fn click(ui: &mut Interface, x: Fixed, y: Fixed) {
    ui.input(InputEvent::PointerMoved {
        x: i32::try_from(x.trunc_int()).unwrap_or(0),
        y: i32::try_from(y.trunc_int()).unwrap_or(0),
    });
    ui.input(InputEvent::PointerDown(PointerButton::Primary));
    ui.input(InputEvent::PointerUp(PointerButton::Primary));
}

fn save(directory: &str, name: &str, ui: &Interface, scene: bool, device: Option<&Device>) {
    let (width, height, pixels) = render(ui, scene);
    let path = format!("{directory}/{name}_{width}x{height}.png");
    match std::fs::write(&path, png(width, height, &pixels)) {
        Ok(()) => println!("wrote {path}"),
        Err(error) => println!("could not write {path}: {error}"),
    }
    if let Some(device) = device {
        let path = format!("{directory}/{name}_{width}x{height}_canvas.png");
        match render_canvas(ui, device, scene) {
            Ok(pixels) => match std::fs::write(&path, png(width, height, &pixels)) {
                Ok(()) => println!("wrote {path}"),
                Err(error) => println!("could not write {path}: {error}"),
            },
            Err(error) => println!("canvas render of {name} failed: {error}"),
        }
    }
}

/// A minimal PNG: 8-bit RGBA, stored (uncompressed) deflate blocks.
fn png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    fn crc(bytes: &[u8]) -> u32 {
        let mut crc = u32::MAX;
        for &byte in bytes {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 == 1 {
                    (crc >> 1) ^ 0xedb8_8320
                } else {
                    crc >> 1
                };
            }
        }
        !crc
    }
    fn chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
        out.extend_from_slice(&u32::try_from(data.len()).unwrap_or(0).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(&kind);
        out.extend_from_slice(data);
        let sum = crc(&out[start..]);
        out.extend_from_slice(&sum.to_be_bytes());
    }
    let stride = width as usize * 4;
    let mut raw = Vec::with_capacity((stride + 1) * height as usize);
    for line in rgba.chunks_exact(stride) {
        raw.push(0);
        raw.extend_from_slice(line);
    }
    let mut zlib = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65_535).peekable();
    while let Some(block) = blocks.next() {
        zlib.push(u8::from(blocks.peek().is_none()));
        let length = u16::try_from(block.len()).unwrap_or(u16::MAX);
        zlib.extend_from_slice(&length.to_le_bytes());
        zlib.extend_from_slice(&(!length).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(&mut out, *b"IHDR", &header);
    chunk(&mut out, *b"IDAT", &zlib);
    chunk(&mut out, *b"IEND", &[]);
    out
}
