//! A small world built entirely by this crate and drawn by the scene
//! renderer, offscreen, to a PNG: a composite path swept into a road with
//! kerbs and lane dashes, a pipe beside it, supports under it, chunked
//! terrain with trees scattered on it, a row of primitives, an extruded
//! outline with a hole and a lathed shape.
//!
//! ```sh
//! cargo run -p renew-geom --example world -- out.png
//! ```

use renew_geom::path::{Path, PathBuilder};
use renew_geom::sweep::{Profile, SweepOptions, extrude, lathe, sweep, sweep_dashed};
use renew_geom::terrain::Heightfield;
use renew_geom::{GeomError, ops, primitives, scatter};
use renew_math::{Mat4, Vec2, Vec3};
use renew_mesh::MeshData;
use renew_render::{
    DirectionalLight, Frame, Material, Renderer, RendererDesc, SunShadows, TextureDesc, View,
};
use renew_rhi::{Device, DeviceDesc, Extent, Validation};

const WIDTH: u16 = 1600;
const HEIGHT: u16 = 1000;

fn tint(mesh: &mut MeshData, color: [f32; 4]) {
    mesh.colors = vec![color; mesh.positions.len()];
}

fn place(into: &mut MeshData, mesh: &MeshData, at: Vec3) {
    ops::merge(into, mesh, &Mat4::from_translation(at));
}

/// The line the road follows: every kind of segment, banked through the
/// first bend about its inner edge.
fn road_path() -> Path {
    PathBuilder::new(Vec3::new(0.0, 0.5, -30.0), Vec3::Z, Vec3::Y)
        .bank_pivot(-2.9)
        .straight(10.0)
        .bank(-0.35)
        .turn(14.0, 1.4)
        .bank(0.0)
        .crest(16.0, 3.0)
        .vertical_loop(6.0, 6.0)
        .s_bend(14.0, -5.0)
        .helix(8.0, -1.25, 7.0)
        .straight(6.0)
        .corkscrew(24.0, 3.0, 1.0)
        .straight(6.0)
        .build()
}

/// The road itself: a deck with a kerb either side, swept in one go.
fn road(path: &Path) -> MeshData {
    let slab = |left: f32, right: f32, top: f32, bottom: f32, color: [f32; 4]| {
        Profile::polygon(&[
            Vec2::new(left, bottom),
            Vec2::new(right, bottom),
            Vec2::new(right, top),
            Vec2::new(left, top),
        ])
        .with_color(color)
    };
    let profile = slab(-2.5, 2.5, 0.0, -0.25, [0.62, 0.64, 0.7, 1.0])
        .combined(&slab(2.5, 2.9, 0.45, 0.0, [0.9, 0.2, 0.15, 1.0]))
        .combined(&slab(-2.9, -2.5, 0.45, 0.0, [0.15, 0.4, 0.9, 1.0]));
    let options = SweepOptions {
        uv_per_metre: 0.125,
        cap_start: true,
        cap_end: true,
        ..SweepOptions::default()
    };
    sweep(&profile, path, &options)
}

/// What stands on and beside the road: a pipe, lane dashes, supports
/// under the raised parts, and trees on the ground away from it.
fn furniture(path: &Path, field: &Heightfield) -> Result<MeshData, GeomError> {
    let capped = SweepOptions {
        cap_start: true,
        cap_end: true,
        ..SweepOptions::default()
    };
    let pipe = Profile::circle(0.25, 12).with_color([0.95, 0.8, 0.2, 1.0]);
    let mut all = sweep(&pipe, &path.offset(3.6, -0.4), &capped);
    let dashes = sweep_dashed(
        &Profile::ribbon(0.18),
        &path.offset(0.0, 0.02),
        &SweepOptions::default(),
        2.0,
        2.0,
    );
    place(&mut all, &dashes, Vec3::ZERO);
    for frame in path.sample_even(28) {
        if frame.normal.y > 0.6 && frame.position.y > 1.2 {
            let height = frame.position.y - 0.3;
            let mut post = primitives::cylinder(0.25, height, 10, true);
            tint(&mut post, [0.75, 0.75, 0.78, 1.0]);
            let foot = Vec3::new(frame.position.x, height * 0.5 - 0.3, frame.position.z);
            place(&mut all, &post, foot);
        }
    }
    let mut tree = primitives::cone(0.7, 2.2, 8, true);
    tint(&mut tree, [0.12, 0.34, 0.16, 1.0]);
    for p in scatter::poisson_disc(Vec2::new(4.0, 4.0), Vec2::new(124.0, 124.0), 5.0, 7)? {
        let at = Vec3::new(p.x - 64.0, field.height_at(p.x, p.y), p.y - 64.0);
        if path.closest_point(at + Vec3::Y * 3.0).distance > 7.0 {
            place(&mut all, &tree, at + Vec3::Y * 1.1);
        }
    }
    Ok(all)
}

/// The terrain, in chunks at mixed levels of detail with skirts.
fn ground(field: &Heightfield) -> MeshData {
    let greens = [
        [0.3, 0.52, 0.26, 1.0],
        [0.34, 0.58, 0.28, 1.0],
        [0.27, 0.48, 0.25, 1.0],
    ];
    let mut all = MeshData::default();
    let (chunks_x, chunks_z) = field.chunk_count(32);
    for z in 0..chunks_z {
        for x in 0..chunks_x {
            let level = (x + z) % 3;
            let mut chunk = field.chunk_mesh(x, z, 32, level, 1.0);
            tint(&mut chunk, greens[level as usize]);
            place(&mut all, &chunk, Vec3::new(-64.0, 0.0, -64.0));
        }
    }
    all
}

/// A row of primitives, an extruded star with a hole, and a lathed vase.
fn shapes(field: &Heightfield) -> MeshData {
    let mut all = MeshData::default();
    let row = [
        primitives::rounded_box(Vec3::new(1.6, 1.6, 1.6), 0.3, 6),
        primitives::uv_sphere(0.9, 32, 16),
        primitives::capsule(0.5, 1.0, 32, 8),
        primitives::torus(0.7, 0.28, 40, 20),
        primitives::cone(0.8, 1.8, 32, true),
        primitives::stairs(Vec3::new(1.6, 1.4, 1.8), 5),
        primitives::tube(0.9, 0.6, 1.4, 32),
        primitives::arrow(2.0, 0.14, 0.7, 0.4, 24),
        primitives::prism(6, 0.9, 1.6),
    ];
    let mut x = -22.0;
    for shape in &row {
        let stand = Vec3::new(x, field.height_at(x + 64.0, 18.0) + 1.4, -46.0);
        place(&mut all, shape, stand);
        x += 2.6;
    }
    let ring = |count: u8, radius: &dyn Fn(u8) -> f32| -> Vec<Vec2> {
        (0..count)
            .map(|i| {
                let angle = f32::from(i) * std::f32::consts::TAU / f32::from(count);
                Vec2::new(radius(i) * angle.cos(), radius(i) * angle.sin())
            })
            .collect()
    };
    let star = ring(10, &|i| if i % 2 == 0 { 4.0 } else { 2.0 });
    let mut tower = extrude(&star, &[ring(12, &|_| 1.0)], 3.0);
    ops::project_uv_box(&mut tower, 0.25);
    place(&mut all, &tower, Vec3::new(8.0, -1.0, -38.0));
    let vase = lathe(
        &[
            Vec2::new(0.0, 4.0),
            Vec2::new(1.0, 4.0),
            Vec2::new(0.6, 3.0),
            Vec2::new(1.6, 1.5),
            Vec2::new(1.0, 0.0),
            Vec2::new(0.0, 0.0),
        ],
        32,
        std::f32::consts::TAU,
    );
    place(&mut all, &vase, Vec3::new(15.0, -1.0, -36.0));
    all
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "world.png".to_owned());
    let (width, height) = (u32::from(WIDTH), u32::from(HEIGHT));
    let device = Device::new(&DeviceDesc {
        app_name: "world",
        validation: Validation::IfAvailable,
    })?;
    let mut target = device.create_offscreen_target(Extent { width, height })?;
    let mut renderer = Renderer::new(
        &device,
        &RendererDesc {
            output_format: target.surface_format(),
            ..RendererDesc::default()
        },
    )?;

    // A checker texture, so texture coordinates can be read off the
    // picture.
    let mut squares = Vec::with_capacity(64 * 64 * 4);
    for y in 0..64 {
        for x in 0..64 {
            let value = if ((x / 8) + (y / 8)) % 2 == 0 {
                235
            } else {
                150
            };
            squares.extend_from_slice(&[value, value, value, 255]);
        }
    }
    let squares = renderer.create_texture(&TextureDesc::srgb(64, 64, &squares))?;
    let textured = renderer.create_material(&Material {
        base_color_texture: Some(squares),
        ..Material::pbr([1.0, 1.0, 1.0, 1.0], 0.0, 0.75)
    })?;
    let plain = renderer.create_material(&Material::pbr([1.0, 1.0, 1.0, 1.0], 0.0, 0.85))?;

    let path = road_path();
    let field = Heightfield::from_fn(129, 129, 1.0, |x, z| {
        ((x * 0.11).sin() * (z * 0.09).cos()) * 2.2 - 2.6
    });
    let drawn = [
        (renderer.create_mesh(&road(&path))?, textured),
        (renderer.create_mesh(&furniture(&path, &field)?)?, plain),
        (renderer.create_mesh(&ground(&field))?, plain),
        (renderer.create_mesh(&shapes(&field))?, textured),
    ];
    let mut frame = Frame::new();
    frame.views.push(View::new(
        Mat4::look_at(
            Vec3::new(-26.0, 24.0, -74.0),
            Vec3::new(0.0, 1.0, -18.0),
            Vec3::Y,
        ),
        Mat4::perspective(0.8, f32::from(WIDTH) / f32::from(HEIGHT), 0.5, 400.0),
    ));
    frame.sun = Some(DirectionalLight {
        direction: Vec3::new(0.45, -0.8, 0.4).normalize(),
        color: [1.0, 0.96, 0.88],
        illuminance: 2.2,
        shadows: Some(SunShadows {
            distance: 160.0,
            ..SunShadows::default()
        }),
    });
    for (mesh, material) in drawn {
        frame.draw(mesh, material, Mat4::IDENTITY);
    }
    renderer.render_offscreen(&mut target, &frame, &mut [])?;
    let mut pixels = vec![0_u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    let png = renew_png::encode(width, height, &pixels)?;
    #[allow(
        clippy::disallowed_methods,
        reason = "an example program writing its own picture"
    )]
    std::fs::write(&out, png)?;
    Ok(())
}
