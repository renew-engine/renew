//! A lit, shadowed scene through the scene renderer plugin, with a
//! heads-up display from the canvas plugin laid over it.
//!
//! The game owns four handles and an angle. The render plugin owns the
//! renderer, clears the frame before the game draws and submits it
//! after; the canvas plugin's layer rides in that same frame, after the
//! post chain.
//!
//! ```text
//! cargo run -p renew-app --features render,canvas --example scene
//! cargo run -p renew-app --features render,canvas --example scene -- --shot scene.png --ticks 80
//! cargo run -p renew-app --features render,canvas --example scene -- --headless --ticks 600
//! ```

use renew_app::math::{Color, Mat4, Quat, Rect, Vec2, Vec3};
use renew_app::plugins::{CanvasLayer, CanvasPlugin, RenderPlugin};
use renew_app::{App, AppError, Context, ErrorContext, Game, KeyCode};
use renew_mesh::MeshData;
use renew_render::{
    Ambient, DirectionalLight, Frame, Light, Material, MaterialHandle, MeshHandle, PointLight,
    Renderer, SunShadows, View,
};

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

/// What the game drew with, once there is a renderer.
struct Assets {
    cube: MeshHandle,
    floor: MeshHandle,
    paint: MaterialHandle,
    stone: MaterialHandle,
}

struct Scene {
    /// The cube's angle in `1 / 2^32` turns, and one tick ago.
    angle: u32,
    previous: u32,
    spin: u32,
    assets: Option<Assets>,
}

impl Scene {
    fn new(ctx: &mut Context) -> Result<Self, AppError> {
        // No renderer in a headless run: the simulation runs without one.
        let assets = match ctx.resources.get_mut::<Renderer>() {
            Some(renderer) => Some(Assets {
                cube: renderer
                    .create_mesh(&cuboid(Vec3::new(0.5, 0.5, 0.5)))
                    .context("creating the cube")?,
                floor: renderer
                    .create_mesh(&cuboid(Vec3::new(6.0, 0.1, 6.0)))
                    .context("creating the floor")?,
                paint: renderer
                    .create_material(&Material::pbr([0.85, 0.2, 0.15, 1.0], 0.0, 0.45))
                    .context("creating the paint")?,
                stone: renderer
                    .create_material(&Material::pbr([0.30, 0.31, 0.34, 1.0], 0.0, 0.9))
                    .context("creating the stone")?,
            }),
            None => None,
        };
        let spin = (1_u32 << 30) / ctx.time.tick_rate().max(1);
        Ok(Self {
            angle: 0,
            previous: 0,
            spin,
            assets,
        })
    }
}

impl Game for Scene {
    fn fixed_update(&mut self, _ctx: &mut Context) -> Result<(), AppError> {
        self.previous = self.angle;
        self.angle = self.angle.wrapping_add(self.spin);
        Ok(())
    }

    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        if ctx.input.key_pressed(KeyCode::Escape) {
            ctx.quit();
        }
        Ok(())
    }

    fn render(&mut self, ctx: &mut Context, alpha: f32) -> Result<(), AppError> {
        let (Some(assets), Some(gpu)) = (&self.assets, &ctx.gpu) else {
            return Ok(());
        };
        let aspect = gpu.aspect();
        let travelled = f64::from(self.angle.wrapping_sub(self.previous).cast_signed());
        let turns = (f64::from(self.previous) + travelled * f64::from(alpha)) / 4_294_967_296.0;
        #[expect(
            clippy::cast_possible_truncation,
            reason = "an angle within one turn fits an f32"
        )]
        let angle = (turns * core::f64::consts::TAU) as f32;

        let frame = ctx.resources.require_mut::<Frame>()?;
        frame.views.push(View::new(
            Mat4::look_at(Vec3::new(2.6, 2.0, 3.4), Vec3::new(0.0, 0.3, 0.0), Vec3::Y),
            Mat4::perspective(50_f32.to_radians(), aspect, 0.1, 100.0),
        ));
        frame.environment.ambient = Ambient::Hemisphere {
            sky: [0.10, 0.14, 0.22],
            ground: [0.04, 0.035, 0.03],
        };
        frame.sun = Some(DirectionalLight {
            direction: Vec3::new(-0.5, -1.0, -0.35).normalize(),
            color: [1.0, 0.96, 0.9],
            illuminance: 1.3,
            shadows: Some(SunShadows::default()),
        });
        frame.lights.push(Light::Point(PointLight {
            position: Vec3::new(-1.6, 0.8, 1.2),
            color: [0.3, 0.6, 1.0],
            intensity: 3.0,
            range: 5.0,
            ..PointLight::default()
        }));
        let spin = Quat::from_axis_angle(Vec3::new(0.2, 1.0, 0.1).normalize(), angle);
        frame.draw(
            assets.cube,
            assets.paint,
            Mat4::from_rotation_translation(spin, Vec3::new(0.0, 0.75, 0.0)),
        );
        frame.draw(
            assets.floor,
            assets.stone,
            Mat4::from_translation(Vec3::new(0.0, -0.1, 0.0)),
        );

        // The heads-up display: how far round the cube is, as a dial.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "a fraction of a turn fits an f32"
        )]
        let turn = turns.rem_euclid(1.0) as f32;
        let canvas = ctx.resources.require_mut::<CanvasLayer>()?;
        let panel = Rect::from_xywh(24.0, 24.0, 96.0, 96.0);
        canvas.fill_rounded_rect(panel, 12.0, Color::rgba(0.02, 0.03, 0.05, 0.75));
        let centre = Vec2::new(72.0, 72.0);
        canvas.fill_circle(centre, 30.0, Color::rgba(1.0, 1.0, 1.0, 0.10));
        let hand = turn * core::f32::consts::TAU;
        canvas.fill_circle(
            centre + Vec2::new(hand.sin(), -hand.cos()) * 30.0,
            7.0,
            Color::rgba(1.0, 0.78, 0.2, 1.0),
        );
        Ok(())
    }

    fn digest(&self, _ctx: &Context) -> u64 {
        u64::from(self.angle) | (u64::from(self.previous) << 32)
    }
}

fn main() -> std::process::ExitCode {
    App::new("scene")
        .title("Scene")
        .size(960, 540)
        .plugin(RenderPlugin::new())
        .plugin(CanvasPlugin)
        .main(Scene::new)
}
