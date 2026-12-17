//! A lit spinning cube: the smallest game that uses every part of the
//! framework, and runs in all three modes.
//!
//! ```text
//! cargo run -p renew-app --example spinning_cube                       # a window
//! cargo run -p renew-app --example spinning_cube -- --frames 300       # a window that closes itself
//! cargo run -p renew-app --example spinning_cube -- --headless --ticks 600
//! cargo run -p renew-app --example spinning_cube -- --shot cube.png --ticks 90 --size 960x540
//! ```
//!
//! Left / Right change the spin, P pauses, F fills the screen, Escape
//! quits.

use renew_app::math::{Mat4, Quat, Vec3};
use renew_app::rhi::{RenderDesc, color_attachment};
use renew_app::{App, AppError, Context, ErrorContext, Game, KeyCode};
use renew_render3d::{Camera, CameraRenderer, Scene};

/// One face: its outward normal and the two in-plane axes.
const FACES: [(Vec3, Vec3, Vec3, [f32; 4]); 6] = [
    (Vec3::X, Vec3::Y, Vec3::Z, [0.80, 0.25, 0.20, 1.0]),
    (NEG_X, Vec3::Z, Vec3::Y, [0.80, 0.55, 0.20, 1.0]),
    (Vec3::Y, Vec3::Z, Vec3::X, [0.85, 0.85, 0.80, 1.0]),
    (NEG_Y, Vec3::X, Vec3::Z, [0.30, 0.30, 0.35, 1.0]),
    (Vec3::Z, Vec3::X, Vec3::Y, [0.20, 0.45, 0.80, 1.0]),
    (NEG_Z, Vec3::Y, Vec3::X, [0.25, 0.65, 0.35, 1.0]),
];
const NEG_X: Vec3 = Vec3::new(-1.0, 0.0, 0.0);
const NEG_Y: Vec3 = Vec3::new(0.0, -1.0, 0.0);
const NEG_Z: Vec3 = Vec3::new(0.0, 0.0, -1.0);

/// The direction the light travels.
const LIGHT: Vec3 = Vec3::new(-0.45, -0.80, -0.40);
/// Light that reaches every surface regardless of facing.
const AMBIENT: f32 = 0.16;
/// Where the floor is.
const FLOOR_Y: f32 = -1.1;

/// A full turn in the simulation's angle units: the angle is a `u32`
/// that wraps, so a turn is the whole range and nothing ever drifts.
const TURN: f64 = 4_294_967_296.0;

/// What the device needs: the pipeline, and the scene the cube is
/// rebuilt into each frame (kept, so its buffers are reused).
struct Gfx {
    renderer: CameraRenderer,
    scene: Scene,
}

impl Gfx {
    fn new(ctx: &Context) -> Result<Option<Self>, AppError> {
        let Some(gpu) = &ctx.gpu else {
            // Headless: there is nothing to draw with, and nothing to build.
            return Ok(None);
        };
        let renderer =
            CameraRenderer::new(&gpu.device, gpu.format()).context("building the mesh pipeline")?;
        Ok(Some(Self {
            renderer,
            scene: Scene::with_capacity(FACES.len() + 1),
        }))
    }
}

/// The game. Its simulation state is three integers, so a headless run
/// is bit-identical everywhere.
struct SpinningCube {
    /// The cube's angle, in `1 / 2^32` turns.
    angle: u32,
    /// The angle one tick ago, for drawing between ticks.
    previous: u32,
    /// Angle units per tick; negative spins the other way.
    spin: i32,
    /// The spin a fresh cube has, and the step the keys change it by.
    base_spin: i32,
    gfx: Option<Gfx>,
}

impl SpinningCube {
    fn new(ctx: &mut Context) -> Result<Self, AppError> {
        // A quarter turn a second, whatever the tick rate.
        let per_tick = (1_i64 << 30) / i64::from(ctx.time.tick_rate());
        let base_spin = i32::try_from(per_tick).context("the tick rate is below one hertz")?;
        // The seed picks where the cube starts, so `--seed` is visible.
        let [a, b, c, d, ..] = ctx.seed().to_le_bytes();
        let angle = u32::from_le_bytes([a, b, c, d]).wrapping_mul(0x9E37_79B9);
        Ok(Self {
            angle,
            previous: angle,
            spin: base_spin,
            base_spin,
            gfx: Gfx::new(ctx)?,
        })
    }
}

/// The angle `alpha` of the way from `previous` to `current`, by the
/// shortest way round, in radians.
fn radians(previous: u32, current: u32, alpha: f32) -> f32 {
    let travelled = f64::from(current.wrapping_sub(previous).cast_signed());
    let turns = (f64::from(previous) + travelled * f64::from(alpha)) / TURN;
    #[expect(
        clippy::cast_possible_truncation,
        reason = "an angle within one turn fits an f32"
    )]
    let radians = (turns * core::f64::consts::TAU) as f32;
    radians
}

/// `colour` as a surface facing `normal` shows it under [`LIGHT`].
fn lit(colour: [f32; 4], normal: Vec3) -> [f32; 4] {
    let facing = normal.dot(LIGHT.normalize() * -1.0).max(0.0);
    let shade = AMBIENT + (1.0 - AMBIENT) * facing;
    [
        colour[0] * shade,
        colour[1] * shade,
        colour[2] * shade,
        colour[3],
    ]
}

impl Game for SpinningCube {
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        // Inside a tick `ctx.input` holds per-tick edges and state: this
        // is the input a replay reproduces.
        let step = self.base_spin / 30;
        if ctx.input.key_down(KeyCode::ArrowRight) {
            self.spin = self.spin.saturating_add(step);
        }
        if ctx.input.key_down(KeyCode::ArrowLeft) {
            self.spin = self.spin.saturating_sub(step);
        }
        self.previous = self.angle;
        self.angle = self.angle.wrapping_add_signed(self.spin);
        Ok(())
    }

    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        // Outside a tick the same calls answer per frame: right for
        // anything that is not simulation.
        if ctx.input.key_pressed(KeyCode::Escape) {
            ctx.quit();
        }
        if ctx.input.key_pressed(KeyCode::KeyP) {
            let paused = ctx.time.paused();
            ctx.time.set_paused(!paused);
        }
        if ctx.input.key_pressed(KeyCode::KeyF) {
            let filling = ctx.window.fullscreen();
            ctx.window.set_fullscreen(!filling);
        }
        Ok(())
    }

    fn render(&mut self, ctx: &mut Context, alpha: f32) -> Result<(), AppError> {
        let (Some(gpu), Some(gfx)) = (ctx.gpu.as_mut(), self.gfx.as_mut()) else {
            return Ok(());
        };
        let rotation = Quat::from_axis_angle(
            Vec3::new(0.25, 1.0, 0.15).normalize(),
            radians(self.previous, self.angle, alpha),
        );

        // The mesh crate draws one camera per frame and shades by vertex
        // colour, so the cube is rebuilt in world space each frame with
        // the light folded into each face's colour: seven quads.
        gfx.scene.clear();
        gfx.scene.quad(
            [
                [-4.0, FLOOR_Y, -4.0],
                [4.0, FLOOR_Y, -4.0],
                [4.0, FLOOR_Y, 4.0],
                [-4.0, FLOOR_Y, 4.0],
            ],
            lit([0.42, 0.44, 0.48, 1.0], Vec3::Y),
        );
        for (normal, u, v, colour) in FACES {
            let corner =
                |a: f32, b: f32| rotation.rotate((normal + u * a + v * b) * 0.5).to_array();
            gfx.scene.quad(
                [
                    corner(-1.0, -1.0),
                    corner(1.0, -1.0),
                    corner(1.0, 1.0),
                    corner(-1.0, 1.0),
                ],
                lit(colour, rotation.rotate(normal)),
            );
        }
        let mesh = gfx
            .renderer
            .upload(&gpu.device, &gfx.scene)
            .context("uploading the cube")?;

        let view = Mat4::look_at(Vec3::new(2.4, 1.7, 3.2), Vec3::ZERO, Vec3::Y);
        let projection = Mat4::perspective(50_f32.to_radians(), gpu.aspect(), 0.1, 50.0);
        let camera = Camera::from_columns((projection * view).to_cols_array_2d());

        let items = [gfx.renderer.item(&mesh, &camera)];
        let color = [color_attachment(gpu.clear_color())];
        let passes = [renew_render3d::pass(&color, &items)];
        gpu.render(&RenderDesc::new(&passes))?;
        Ok(())
    }

    fn digest(&self, _ctx: &Context) -> u64 {
        // FNV-1a over every field that can affect a future tick.
        let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
        for word in [self.angle, self.previous, self.spin.cast_unsigned()] {
            for byte in word.to_le_bytes() {
                hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
        hash
    }
}

fn main() -> std::process::ExitCode {
    App::new("spinning-cube")
        .title("Spinning cube")
        .size(960, 540)
        .clear_color([0.035, 0.045, 0.07, 1.0])
        .main(SpinningCube::new)
}
