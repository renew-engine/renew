//! {{title}}: an interface (panel, labels, buttons) over a rendered 3D
//! scene.
//!
//! ```text
//! cargo run                                   # a window; click the buttons, Escape quits
//! cargo run -- --headless --ticks 600         # no window, no GPU: prints the simulation digest
//! cargo run -- --shot shot.png --ticks 120    # renders tick 120 offscreen and writes a PNG
//! cargo test                                  # the simulation's own tests
//! ```
//!
//! The interface is a resource (`UiLayer`): the game builds the tree once,
//! reads the frame's events in `update`, and turns them into commands the
//! fixed-step simulation applies. The UI plugin feeds, lays out and paints
//! it; with the render plugin it is drawn over the scene in the same frame.

use renew_app::math::{Mat4, Quat, Vec3};
use renew_app::plugins::{CanvasPlugin, RenderPlugin, UiLayer, UiPlugin};
use renew_app::{App, AppError, Context, ErrorContext, Game, KeyCode, RunMode};
use renew_mesh::MeshData;
use renew_render::{
    Ambient, DirectionalLight, Frame, Material, MaterialHandle, MeshHandle, Renderer, SunShadows,
    View,
};
use renew_ui::kit::{ElementId, Event as UiEvent};

/// The deterministic half: integers only.
mod sim {
    /// A change the interface asked for, applied on the next tick.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Command {
        Faster,
        Slower,
        Reset,
    }

    /// The whole simulation state: a turntable.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub struct Turntable {
        /// Angle in `1 / 2^32` turns.
        pub angle: u32,
        /// Speed in sixteenths of a turn per second, -64..=64.
        pub speed: i32,
        pub ticks: u64,
    }

    impl Turntable {
        pub fn new() -> Self {
            Self {
                angle: 0,
                speed: 4,
                ticks: 0,
            }
        }

        pub fn apply(&mut self, command: Command) {
            match command {
                Command::Faster => self.speed = (self.speed + 2).min(64),
                Command::Slower => self.speed = (self.speed - 2).max(-64),
                Command::Reset => *self = Self::new(),
            }
        }

        /// Advance one tick of `1 / tick_rate` seconds.
        pub fn step(&mut self, tick_rate: u32) {
            let per_tick = (i64::from(self.speed) << 28) / i64::from(tick_rate.max(1));
            self.angle = self.angle.wrapping_add(per_tick as u32);
            self.ticks += 1;
        }

        pub fn digest(&self) -> u64 {
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            for value in [u64::from(self.angle), u64::from(self.speed.cast_unsigned()), self.ticks] {
                for byte in value.to_le_bytes() {
                    hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
            hash
        }
    }
}

/// A box of the given half extents, flat shaded.
fn cuboid(half: Vec3) -> MeshData {
    let mut mesh = MeshData::default();
    let faces = [
        (Vec3::X, Vec3::Y, Vec3::Z),
        (Vec3::X * -1.0, Vec3::Z, Vec3::Y),
        (Vec3::Y, Vec3::Z, Vec3::X),
        (Vec3::Y * -1.0, Vec3::X, Vec3::Z),
        (Vec3::Z, Vec3::X, Vec3::Y),
        (Vec3::Z * -1.0, Vec3::Y, Vec3::X),
    ];
    for (normal, u, v) in faces {
        let base = u32::try_from(mesh.positions.len()).unwrap_or(0);
        for (a, b) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let corner = normal + u * a + v * b;
            mesh.positions
                .push([corner.x * half.x, corner.y * half.y, corner.z * half.z]);
            mesh.normals.push(normal.to_array());
        }
        mesh.indices
            .extend([base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    mesh
}

struct Assets {
    cube: MeshHandle,
    floor: MeshHandle,
    paint: MaterialHandle,
    stone: MaterialHandle,
}

/// The interface's elements the game reads or changes.
struct Ui {
    speed: ElementId,
    faster: ElementId,
    slower: ElementId,
    reset: ElementId,
}

struct GameUi {
    table: sim::Turntable,
    previous: u32,
    /// Commands from this frame's clicks, applied on the next tick.
    pending: Vec<sim::Command>,
    ui: Option<Ui>,
    assets: Option<Assets>,
    demo: bool,
}

impl GameUi {
    fn new(ctx: &mut Context) -> Result<Self, AppError> {
        let ui = match ctx.resources.get_mut::<UiLayer>() {
            Some(layer) => {
                let ui = &mut layer.ui;
                let panel = ui.panel(ui.root());
                ui.label(panel, "{{title}}");
                let speed = ui.label_plain(panel, "");
                let faster = ui.button(panel, "Faster");
                let slower = ui.button(panel, "Slower");
                let reset = ui.button(panel, "Reset");
                Some(Ui {
                    speed,
                    faster,
                    slower,
                    reset,
                })
            }
            None => None,
        };
        let assets = match ctx.resources.get_mut::<Renderer>() {
            Some(renderer) => Some(Assets {
                cube: renderer
                    .create_mesh(&cuboid(Vec3::new(0.6, 0.6, 0.6)))
                    .context("creating the cube")?,
                floor: renderer
                    .create_mesh(&cuboid(Vec3::new(5.0, 0.1, 5.0)))
                    .context("creating the floor")?,
                paint: renderer
                    .create_material(&Material::pbr([0.9, 0.3, 0.2, 1.0], 0.0, 0.4))
                    .context("creating the paint")?,
                stone: renderer
                    .create_material(&Material::pbr([0.3, 0.31, 0.34, 1.0], 0.0, 0.9))
                    .context("creating the stone")?,
            }),
            None => None,
        };
        Ok(Self {
            table: sim::Turntable::new(),
            previous: 0,
            pending: Vec::new(),
            ui,
            assets,
            demo: ctx.mode() != RunMode::Windowed,
        })
    }
}

impl Game for GameUi {
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        // Nobody clicks in a run without a window: speed up once a second.
        if self.demo && self.table.ticks % u64::from(ctx.time.tick_rate()) == 0 && self.table.ticks > 0 {
            self.pending.push(sim::Command::Faster);
        }
        for command in self.pending.drain(..) {
            self.table.apply(command);
        }
        self.previous = self.table.angle;
        self.table.step(ctx.time.tick_rate());
        Ok(())
    }

    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        if ctx.input.key_pressed(KeyCode::Escape) {
            ctx.quit();
        }
        let (Some(ui), Some(layer)) = (&self.ui, ctx.resources.get_mut::<UiLayer>()) else {
            return Ok(());
        };
        for event in layer.drain_events() {
            match event {
                UiEvent::Click(id) if id == ui.faster => self.pending.push(sim::Command::Faster),
                UiEvent::Click(id) if id == ui.slower => self.pending.push(sim::Command::Slower),
                UiEvent::Click(id) if id == ui.reset => self.pending.push(sim::Command::Reset),
                _ => {}
            }
        }
        let text = format!("speed: {}/16 turn/s", self.table.speed);
        layer.ui.set_plain_text(ui.speed, &text);
        Ok(())
    }

    fn render(&mut self, ctx: &mut Context, alpha: f32) -> Result<(), AppError> {
        let (Some(assets), Some(gpu)) = (&self.assets, &ctx.gpu) else {
            return Ok(());
        };
        let aspect = gpu.aspect();
        let travelled = f64::from(self.table.angle.wrapping_sub(self.previous).cast_signed());
        let turns = (f64::from(self.previous) + travelled * f64::from(alpha)) / 4_294_967_296.0;
        let angle = (turns * core::f64::consts::TAU) as f32;
        let frame = ctx.resources.require_mut::<Frame>()?;
        frame.views.push(View::new(
            Mat4::look_at(Vec3::new(3.0, 2.4, 4.0), Vec3::new(0.0, 0.5, 0.0), Vec3::Y),
            Mat4::perspective(50_f32.to_radians(), aspect, 0.1, 100.0),
        ));
        frame.environment.ambient = Ambient::Hemisphere {
            sky: [0.1, 0.14, 0.22],
            ground: [0.04, 0.035, 0.03],
        };
        frame.sun = Some(DirectionalLight {
            direction: Vec3::new(-0.5, -1.0, -0.35).normalize(),
            color: [1.0, 0.96, 0.9],
            illuminance: 1.3,
            shadows: Some(SunShadows::default()),
        });
        let spin = Quat::from_axis_angle(Vec3::Y, angle);
        frame.draw(
            assets.cube,
            assets.paint,
            Mat4::from_rotation_translation(spin, Vec3::new(0.0, 0.6, 0.0)),
        );
        frame.draw(
            assets.floor,
            assets.stone,
            Mat4::from_translation(Vec3::new(0.0, -0.1, 0.0)),
        );
        Ok(())
    }

    fn digest(&self, _ctx: &Context) -> u64 {
        self.table.digest()
    }
}

fn main() -> std::process::ExitCode {
    App::new("{{name}}")
        .title("{{title}}")
        .size(1280, 720)
        .tick_rate(60)
        .clear_color([0.03, 0.035, 0.05, 1.0])
        .plugin(RenderPlugin::new())
        .plugin(CanvasPlugin)
        .plugin(UiPlugin)
        .main(GameUi::new)
}

#[cfg(test)]
mod tests {
    use super::sim::{Command, Turntable};

    #[test]
    fn commands_change_the_speed_within_its_range() {
        let mut table = Turntable::new();
        for _ in 0..100 {
            table.apply(Command::Faster);
        }
        assert_eq!(table.speed, 64);
        table.apply(Command::Reset);
        assert_eq!(table, Turntable::new());
    }

    #[test]
    fn one_second_at_four_sixteenths_is_a_quarter_turn() {
        let mut table = Turntable::new();
        for _ in 0..60 {
            table.step(60);
        }
        let quarter = 1_u64 << 30;
        let error = (i64::from(table.angle) - quarter as i64).abs();
        assert!(error < 64, "angle {} is not a quarter turn", table.angle);
    }
}
