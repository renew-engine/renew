//! {{title}}: a lit, shadowed 3D scene with fixed-point rigid-body
//! physics, keyboard control, post-processing and a canvas overlay.
//!
//! ```text
//! cargo run                                   # a window; WASD moves the pusher, Escape quits
//! cargo run -- --headless --ticks 600         # no window, no GPU: prints the simulation digest
//! cargo run -- --shot shot.png --ticks 240    # renders tick 240 offscreen and writes a PNG
//! cargo test                                  # the simulation's own tests
//! ```
//!
//! The simulation ([`sim`]) is the deterministic half: fixed-point numbers,
//! a fixed tick, no clock, no device. The game ([`Game3d`]) turns input
//! into a command per tick and draws the last two simulation states.

use renew_app::math::{Color, Mat4, Quat, Rect, Vec2, Vec3};
use renew_app::plugins::{CanvasLayer, CanvasPlugin, RenderPlugin};
use renew_app::{App, AppError, Binding, Context, ErrorContext, Game, KeyCode, RunMode};
use renew_mesh::MeshData;
use renew_render::{
    Ambient, DirectionalLight, Frame, Material, MaterialHandle, MeshHandle, Renderer, SunShadows,
    View,
};

/// The deterministic half. Nothing in here knows what a frame is.
mod sim {
    use renew_fixed::{Fixed, Quat, Vec3};
    use renew_rigid::{BodyDesc, BodyHandle, ColliderDesc, World, WorldConfig};

    /// Half the side of one crate, in metres.
    pub const CRATE_HALF: Fixed = Fixed::HALF;
    /// The pusher's half extents, in metres.
    pub const PUSHER_HALF: [i32; 3] = [1, 1, 1];
    /// How fast the pusher moves, metres per second.
    const PUSHER_SPEED: i32 = 4;
    /// The pusher stays inside this square, metres from the centre.
    const PUSHER_RANGE: i32 = 6;

    /// What the player asked for this tick: -1, 0 or +1 on each axis.
    #[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
    pub struct Command {
        pub x: i32,
        pub z: i32,
    }

    /// The whole simulation state.
    pub struct Sim {
        pub world: World,
        pub crates: Vec<BodyHandle>,
        pub pusher: BodyHandle,
        /// Where the pusher is going (it is moved, not pushed).
        target: Vec3,
        ticks: u64,
    }

    /// A body could not be built; the message names what.
    #[derive(Debug)]
    pub struct BuildError(pub String);

    impl Sim {
        /// A fresh scene: a floor, a pyramid of crates, the pusher.
        ///
        /// # Errors
        ///
        /// When the physics world refuses a collider.
        pub fn new() -> Result<Self, BuildError> {
            let mut world = World::new(WorldConfig::default());
            let floor = world.create_body(&BodyDesc::fixed());
            world
                .create_collider(floor, &ColliderDesc::plane())
                .map_err(|error| BuildError(format!("the floor: {error}")))?;

            let mut crates = Vec::new();
            for layer in 0..4_i32 {
                for column in 0..(4 - layer) {
                    let x = Fixed::from_int(column * 2 - (3 - layer)) * Fixed::from_ratio(11, 20);
                    let y = Fixed::from_ratio(1, 2) + Fixed::from_int(layer) * Fixed::from_ratio(21, 20);
                    let body = world.create_body(&BodyDesc::dynamic().at(Vec3::new(x, y, Fixed::ZERO)));
                    world
                        .create_collider(
                            body,
                            &ColliderDesc::cuboid(Vec3::splat(CRATE_HALF))
                                .with_density(Fixed::from_int(400))
                                .with_friction(Fixed::from_ratio(6, 10)),
                        )
                        .map_err(|error| BuildError(format!("a crate: {error}")))?;
                    crates.push(body);
                }
            }

            let start = Vec3::new(Fixed::ZERO, Fixed::from_int(PUSHER_HALF[1]), Fixed::from_int(-5));
            let pusher = world.create_body(&BodyDesc::kinematic().at(start));
            world
                .create_collider(
                    pusher,
                    &ColliderDesc::cuboid(Vec3::new(
                        Fixed::from_int(PUSHER_HALF[0]),
                        Fixed::from_int(PUSHER_HALF[1]),
                        Fixed::from_int(PUSHER_HALF[2]),
                    )),
                )
                .map_err(|error| BuildError(format!("the pusher: {error}")))?;
            Ok(Self {
                world,
                crates,
                pusher,
                target: start,
                ticks: 0,
            })
        }

        /// Advance one tick of `1 / tick_rate` seconds.
        pub fn step(&mut self, command: Command, tick_rate: u32) {
            let rate = i32::try_from(tick_rate.max(1)).unwrap_or(i32::MAX);
            let step = Fixed::from_ratio(PUSHER_SPEED, rate);
            let limit = Fixed::from_int(PUSHER_RANGE);
            let moved = |value: Fixed, direction: i32| {
                (value + step * Fixed::from_int(direction)).clamp(-limit, limit)
            };
            self.target = Vec3::new(
                moved(self.target.x, command.x),
                self.target.y,
                moved(self.target.z, command.z),
            );
            let pose = renew_fixed::Transform3::new(self.target, Quat::IDENTITY);
            self.world.set_kinematic_target(self.pusher, pose);
            self.world.step(Fixed::from_ratio(1, rate));
            self.ticks += 1;
        }

        /// What plays when nobody is at the keyboard: sweep across the
        /// scene and back, through the pyramid.
        pub fn autopilot(&self) -> Command {
            let phase = (self.ticks / 192) % 2;
            Command {
                x: 0,
                z: if phase == 0 { 1 } else { -1 },
            }
        }

        /// Everything that can affect a future tick, hashed.
        pub fn digest(&self) -> u64 {
            let mut hash = self.world.digest();
            for value in [self.target.x, self.target.y, self.target.z] {
                for byte in value.to_bits().to_le_bytes() {
                    hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
                }
            }
            hash
        }
    }
}

/// What the player can do. Bound to keys once, read by name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Left,
    Right,
    Forward,
    Back,
}

/// A box of the given half extents, flat shaded: four vertices a face.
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

/// The GPU objects the game draws with; `None` in a headless run.
struct Assets {
    crate_mesh: MeshHandle,
    floor: MeshHandle,
    pusher: MeshHandle,
    wood: MaterialHandle,
    stone: MaterialHandle,
    paint: MaterialHandle,
}

impl Assets {
    fn new(renderer: &mut Renderer) -> Result<Self, AppError> {
        let crate_half = sim::CRATE_HALF.to_f32();
        let [px, py, pz] = sim::PUSHER_HALF.map(|v| v as f32);
        Ok(Self {
            crate_mesh: renderer
                .create_mesh(&cuboid(Vec3::new(crate_half, crate_half, crate_half)))
                .context("creating the crate mesh")?,
            floor: renderer
                .create_mesh(&cuboid(Vec3::new(10.0, 0.1, 10.0)))
                .context("creating the floor mesh")?,
            pusher: renderer
                .create_mesh(&cuboid(Vec3::new(px, py, pz)))
                .context("creating the pusher mesh")?,
            wood: renderer
                .create_material(&Material::pbr([0.72, 0.48, 0.25, 1.0], 0.0, 0.7))
                .context("creating the wood material")?,
            stone: renderer
                .create_material(&Material::pbr([0.30, 0.31, 0.34, 1.0], 0.0, 0.9))
                .context("creating the stone material")?,
            paint: renderer
                .create_material(&Material::pbr([0.15, 0.45, 0.9, 1.0], 0.0, 0.4))
                .context("creating the paint material")?,
        })
    }
}

/// A body's pose as a presentation matrix.
fn pose(world: &renew_rigid::World, body: renew_rigid::BodyHandle) -> Mat4 {
    world.body(body).map_or(Mat4::IDENTITY, |body| {
        let [x, y, z] = body.position().to_f32();
        let [qx, qy, qz, qw] = body.rotation().to_f32();
        Mat4::from_rotation_translation(Quat::new(qx, qy, qz, qw), Vec3::new(x, y, z))
    })
}

/// The game.
struct Game3d {
    sim: sim::Sim,
    /// Play by itself (always, in a run without a window).
    demo: bool,
    assets: Option<Assets>,
}

impl Game3d {
    fn new(ctx: &mut Context) -> Result<Self, AppError> {
        for (key, action) in [
            (KeyCode::KeyA, Action::Left),
            (KeyCode::ArrowLeft, Action::Left),
            (KeyCode::KeyD, Action::Right),
            (KeyCode::ArrowRight, Action::Right),
            (KeyCode::KeyW, Action::Forward),
            (KeyCode::ArrowUp, Action::Forward),
            (KeyCode::KeyS, Action::Back),
            (KeyCode::ArrowDown, Action::Back),
        ] {
            ctx.input.bind(Binding::key(key), action);
        }
        let sim = sim::Sim::new().map_err(|error| AppError::game("building the scene", error.0))?;
        // No renderer in a headless run: the simulation runs without one.
        let assets = match ctx.resources.get_mut::<Renderer>() {
            Some(renderer) => Some(Assets::new(renderer)?),
            None => None,
        };
        Ok(Self {
            sim,
            demo: ctx.arg_flag("--demo") || ctx.mode() != RunMode::Windowed,
            assets,
        })
    }

    fn command(&self, ctx: &Context) -> sim::Command {
        if self.demo {
            return self.sim.autopilot();
        }
        let axis = |negative, positive| {
            i32::from(ctx.input.held(positive)) - i32::from(ctx.input.held(negative))
        };
        sim::Command {
            x: axis(Action::Left, Action::Right),
            // Forward is -Z: the camera looks down -Z.
            z: axis(Action::Forward, Action::Back),
        }
    }
}

impl Game for Game3d {
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        let command = self.command(ctx);
        self.sim.step(command, ctx.time.tick_rate());
        Ok(())
    }

    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        if ctx.input.key_pressed(KeyCode::Escape) {
            ctx.quit();
        }
        Ok(())
    }

    fn render(&mut self, ctx: &mut Context, _alpha: f32) -> Result<(), AppError> {
        let (Some(assets), Some(gpu)) = (&self.assets, &ctx.gpu) else {
            return Ok(());
        };
        let aspect = gpu.aspect();
        let frame = ctx.resources.require_mut::<Frame>()?;
        frame.views.push(View::new(
            Mat4::look_at(Vec3::new(9.0, 7.0, 11.0), Vec3::new(0.0, 1.0, 0.0), Vec3::Y),
            Mat4::perspective(45_f32.to_radians(), aspect, 0.1, 200.0),
        ));
        frame.environment.ambient = Ambient::Hemisphere {
            sky: [0.12, 0.16, 0.24],
            ground: [0.05, 0.045, 0.04],
        };
        frame.sun = Some(DirectionalLight {
            direction: Vec3::new(-0.45, -1.0, -0.3).normalize(),
            color: [1.0, 0.96, 0.9],
            illuminance: 1.4,
            shadows: Some(SunShadows::default()),
        });
        // Post-processing: the defaults (ACES tone mapping, dithering) plus
        // a little bloom and a vignette.
        let mut post = renew_post::PostSettings::default();
        post.bloom.enabled = true;
        post.bloom.intensity = 0.04;
        post.vignette.enabled = true;
        post.vignette.intensity = 0.25;
        frame.post = Some(post);

        frame.draw(
            assets.floor,
            assets.stone,
            Mat4::from_translation(Vec3::new(0.0, -0.1, 0.0)),
        );
        for body in &self.sim.crates {
            frame.draw(assets.crate_mesh, assets.wood, pose(&self.sim.world, *body));
        }
        frame.draw(
            assets.pusher,
            assets.paint,
            pose(&self.sim.world, self.sim.pusher),
        );

        // The overlay: how many crates are still standing on the pyramid
        // (above the first layer), as a bar.
        let standing = self
            .sim
            .crates
            .iter()
            .filter(|body| {
                self.sim
                    .world
                    .body(**body)
                    .is_some_and(|body| body.position().y.to_f32() > 0.9)
            })
            .count();
        let canvas = ctx.resources.require_mut::<CanvasLayer>()?;
        let panel = Rect::from_xywh(24.0, 24.0, 220.0, 36.0);
        canvas.fill_rounded_rect(panel, 10.0, Color::rgba(0.02, 0.03, 0.05, 0.7));
        let fraction = standing as f32 / 6.0;
        canvas.fill_rounded_rect(
            Rect::from_xywh(34.0, 36.0, 200.0 * fraction.min(1.0), 12.0),
            6.0,
            Color::rgba(1.0, 0.75, 0.25, 1.0),
        );
        canvas.fill_circle(Vec2::new(236.0, 42.0), 4.0, Color::rgba(1.0, 1.0, 1.0, 0.5));
        Ok(())
    }

    fn digest(&self, _ctx: &Context) -> u64 {
        self.sim.digest()
    }
}

fn main() -> std::process::ExitCode {
    App::new("{{name}}")
        .title("{{title}}")
        .size(1280, 720)
        .tick_rate(64)
        .clear_color([0.05, 0.06, 0.08, 1.0])
        .plugin(RenderPlugin::new())
        .plugin(CanvasPlugin)
        .main(Game3d::new)
}

#[cfg(test)]
mod tests {
    use super::sim::{Command, Sim};

    fn run(ticks: u32) -> u64 {
        let mut sim = Sim::new().expect("the scene builds");
        for _ in 0..ticks {
            let command = sim.autopilot();
            sim.step(command, 64);
        }
        sim.digest()
    }

    #[test]
    fn the_same_commands_give_the_same_world() {
        assert_eq!(run(300), run(300));
        assert_ne!(run(10), run(300));
    }

    #[test]
    fn crates_rest_on_the_floor_when_left_alone() {
        let mut sim = Sim::new().expect("the scene builds");
        for _ in 0..128 {
            sim.step(Command::default(), 64);
        }
        for body in &sim.crates {
            let y = sim.world.body(*body).expect("alive").position().y.to_f32();
            assert!(y > 0.4, "a crate fell through the floor: y = {y}");
        }
    }
}
