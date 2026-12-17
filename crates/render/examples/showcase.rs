//! Renders one frame that exercises the renderer end to end and writes
//! it as a PNG: a ground plane, spheres sweeping roughness and
//! metalness, cel-shaded objects with outlines, a skinned bending
//! cylinder, a hundred coloured point lights, a shadowed spot light, sun
//! shadows, a gradient sky, fog, debug shapes and billboards.
//!
//! Usage: `cargo run -p renew-render --example showcase -- <out.png> [day|night|post|views|close|sky|cube|sun|mirror|shadows|lightcount|cascades|stress]`
//!
//! `post` adds the post-processing chain (bloom, ambient occlusion, vignette,
//! anti-aliasing) over a depth and normal prepass; `views` adds a render
//! target shown on a cube, a second camera in a corner viewport, and an
//! extension that draws into the transparent phase.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "procedural test geometry over small integers"
)]

use renew_math::{Mat4, Quat, Vec3};
use renew_mesh::MeshData;
use renew_render::{
    AlphaMode, Ambient, Billboard, BillboardBlend, DebugDepth, DirectionalLight, Fog, FogMode,
    Frame, HeightFog, Light, LocalShadows, Material, MeshOptions, Outline, OutlineColor, Phase,
    PhaseItems, PointLight, RenderExtension, Renderer, RendererDesc, Sky, SpotLight, SunDisc,
    SunShadows, TextureDesc, ToonParams, View, ViewContext, ViewTarget,
};
use renew_rhi::{
    BindEntry, BindGroup, BlendState, ColorTargetState, DepthStencilState, Device, DeviceDesc,
    Draw, Extent, Format, GraphicsPipeline, GraphicsPipelineDesc, ImageDesc, ImageRegion,
    LayoutEntry, SamplerInfo, Stages, Validation, bytes,
};

const WIDTH: u32 = 1280;
const HEIGHT: u32 = 720;

fn plane(half: f32, tiles: f32) -> MeshData {
    MeshData {
        positions: vec![
            [-half, 0.0, -half],
            [-half, 0.0, half],
            [half, 0.0, half],
            [half, 0.0, -half],
        ],
        normals: vec![[0.0, 1.0, 0.0]; 4],
        uv0: vec![[0.0, 0.0], [0.0, tiles], [tiles, tiles], [tiles, 0.0]],
        indices: vec![0, 1, 2, 0, 2, 3],
        ..MeshData::default()
    }
}

fn sphere(radius: f32, rings: u32, sectors: u32) -> MeshData {
    let mut mesh = MeshData::default();
    for ring in 0..=rings {
        let v = ring as f32 / rings as f32;
        let polar = v * core::f32::consts::PI;
        for sector in 0..=sectors {
            let u = sector as f32 / sectors as f32;
            let around = u * core::f32::consts::TAU;
            let normal = [
                polar.sin() * around.cos(),
                polar.cos(),
                polar.sin() * around.sin(),
            ];
            mesh.positions
                .push([normal[0] * radius, normal[1] * radius, normal[2] * radius]);
            mesh.normals.push(normal);
            mesh.uv0.push([u, v]);
        }
    }
    let stride = sectors + 1;
    for ring in 0..rings {
        for sector in 0..sectors {
            let a = ring * stride + sector;
            let b = a + stride;
            mesh.indices
                .extend_from_slice(&[a, a + 1, b, a + 1, b + 1, b]);
        }
    }
    mesh
}

fn cube(half: f32) -> MeshData {
    let mut mesh = MeshData::default();
    let faces = [
        (Vec3::X, Vec3::Y, Vec3::Z),
        (-Vec3::X, Vec3::Z, Vec3::Y),
        (Vec3::Y, Vec3::Z, Vec3::X),
        (-Vec3::Y, Vec3::X, Vec3::Z),
        (Vec3::Z, Vec3::X, Vec3::Y),
        (-Vec3::Z, Vec3::Y, Vec3::X),
    ];
    for (normal, u, v) in faces {
        let base = mesh.positions.len() as u32;
        for (su, sv) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
            let p = (normal + u * su + v * sv) * half;
            mesh.positions.push([p.x, p.y, p.z]);
            mesh.normals.push([normal.x, normal.y, normal.z]);
            mesh.uv0.push([su * 0.5 + 0.5, sv * 0.5 + 0.5]);
        }
        mesh.indices
            .extend_from_slice(&[base, base + 1, base + 2, base, base + 2, base + 3]);
    }
    mesh
}

/// A cylinder along +Y, skinned to `joints` joints spaced evenly up it.
fn skinned_cylinder(radius: f32, height: f32, rings: u32, sectors: u32, joints: u32) -> MeshData {
    let mut mesh = MeshData::default();
    for ring in 0..=rings {
        let t = ring as f32 / rings as f32;
        let along = t * (joints - 1) as f32;
        let lower = (along.floor() as u32).min(joints - 2);
        let blend = along - lower as f32;
        for sector in 0..=sectors {
            let around = sector as f32 / sectors as f32 * core::f32::consts::TAU;
            let normal = [around.cos(), 0.0, around.sin()];
            mesh.positions
                .push([normal[0] * radius, t * height, normal[2] * radius]);
            mesh.normals.push(normal);
            mesh.uv0
                .push([sector as f32 / sectors as f32 * 4.0, t * 4.0]);
            mesh.joints.push([lower as u16, lower as u16 + 1, 0, 0]);
            mesh.weights.push([1.0 - blend, blend, 0.0, 0.0]);
        }
    }
    let stride = sectors + 1;
    for ring in 0..rings {
        for sector in 0..sectors {
            let a = ring * stride + sector;
            let b = a + stride;
            mesh.indices
                .extend_from_slice(&[a, b, a + 1, a + 1, b, b + 1]);
        }
    }
    mesh
}

fn checker(size: u32, cells: u32, a: [u8; 4], b: [u8; 4]) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let on = ((x * cells / size) + (y * cells / size)).is_multiple_of(2);
            pixels.extend_from_slice(if on { &a } else { &b });
        }
    }
    pixels
}

fn glow(size: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let falloff = (1.0 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            pixels.extend_from_slice(&[255, 255, 255, (falloff * falloff * 255.0) as u8]);
        }
    }
    pixels
}

/// An extension that paints an image over the sky: one full-screen
/// triangle at the far plane in the transparent phase, depth tested, so it
/// only lands where no geometry is.
struct Backdrop {
    pipeline: GraphicsPipeline,
    group: BindGroup,
}

impl Backdrop {
    fn new(device: &Device, renderer: &Renderer) -> Result<Self, Box<dyn std::error::Error>> {
        let layout =
            device.create_bind_group_layout(&[LayoutEntry::sampled(0, Stages::FRAGMENT)])?;
        let image = device.create_image(&ImageDesc::texture(
            Format::Rgba8Srgb,
            Extent {
                width: 64,
                height: 64,
            },
        ))?;
        image.write(
            ImageRegion::level(&image, 0, 0),
            &checker(64, 8, [40, 90, 200, 255], [250, 250, 255, 255]),
        )?;
        let sampler = device.create_sampler_with(&SamplerInfo::nearest())?;
        let group = device.create_bind_group(&layout, &[BindEntry::image(0, &image, &sampler)])?;
        let pipeline = device.create_graphics_pipeline(
            &GraphicsPipelineDesc::new(
                include_bytes!("../shaders/fullscreen.vert.spv"),
                include_bytes!("../shaders/resolve.frag.spv"),
            )
            .bind_groups(&[&layout])
            .push_constants(32)
            .color_targets(&[ColorTargetState::blended(
                renderer.phase_format(Phase::Transparent),
                BlendState::PREMULTIPLIED,
            )])
            .depth(DepthStencilState::read_only(Renderer::DEPTH_FORMAT)),
        )?;
        Ok(Self { pipeline, group })
    }
}

impl RenderExtension for Backdrop {
    fn contribute(&mut self, phase: Phase, view: &ViewContext, out: &mut PhaseItems<'_>) {
        if phase != Phase::Transparent || view.view_index != 0 {
            return;
        }
        // exposure, curve, encode, unused; then the source rectangle.
        let push = [0.6_f32, 0.0, 0.0, 0.0, 0.0, 0.0, 8.0, 4.5];
        let draw = Draw::new(&self.pipeline)
            .bind(0, &self.group)
            .vertices(0, 3);
        out.push_sorted(f32::MAX, draw, bytes::of_f32(&push));
    }
}

fn hue(h: f32) -> [f32; 3] {
    let channel = |offset: f32| {
        let k = (offset + h * 6.0) % 6.0;
        1.0 - (k.min(4.0 - k)).clamp(0.0, 1.0)
    };
    [channel(5.0), channel(3.0), channel(1.0)]
}

/// Prints what the engine reports (skipped draws, device warnings) to the console.
struct Console;

impl renew_diag::Sink for Console {
    fn write(&self, record: &renew_diag::Record<'_>) {
        eprintln!(
            "[{}] {}: {}",
            record.level().as_str(),
            record.target(),
            record.message()
        );
    }
}

static CONSOLE: Console = Console;

#[allow(clippy::too_many_lines)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    renew_diag::install(&CONSOLE);
    let mut args = std::env::args().skip(1);
    let out_path = args.next().unwrap_or_else(|| "showcase.png".to_owned());
    let mode = args.next().unwrap_or_else(|| "day".to_owned());
    let night = mode == "night";
    let with_post = mode == "post";
    let with_views = mode == "views";

    let device = Device::new(&DeviceDesc {
        app_name: "showcase",
        validation: Validation::IfAvailable,
    })?;
    let mut target = device.create_offscreen_target(Extent {
        width: WIDTH,
        height: HEIGHT,
    })?;
    let mut renderer = Renderer::new(
        &device,
        &RendererDesc {
            output_format: target.surface_format(),
            ..RendererDesc::default()
        },
    )?;

    // Resources.
    let ground_mesh = renderer.create_mesh(&plane(40.0, 40.0))?;
    let sphere_mesh = renderer.create_mesh(&sphere(0.55, 32, 48))?;
    let big_sphere = renderer.create_mesh(&sphere(0.9, 32, 48))?;
    let cube_mesh = renderer.create_mesh_with(
        &cube(0.7),
        &MeshOptions {
            smooth_outline_normals: true,
            ..MeshOptions::default()
        },
    )?;
    let joint_count = 6;
    let cylinder_mesh = renderer.create_mesh(&skinned_cylinder(0.35, 3.2, 32, 24, joint_count))?;

    let checker_pixels = checker(256, 8, [200, 200, 200, 255], [120, 124, 130, 255]);
    let checker_texture = renderer.create_texture(&TextureDesc::srgb(256, 256, &checker_pixels))?;
    let stripes = checker(64, 4, [235, 120, 60, 255], [250, 230, 200, 255]);
    let stripe_texture = renderer.create_texture(&TextureDesc::srgb(64, 64, &stripes))?;
    let glow_pixels = glow(64);
    let glow_texture = renderer.create_texture(&TextureDesc::srgb(64, 64, &glow_pixels))?;
    // A leaf-like cutout: opaque discs on a clear ground.
    let mut cutout_pixels = Vec::new();
    for y in 0..64_u32 {
        for x in 0..64_u32 {
            let dx = (x % 16) as f32 - 7.5;
            let dy = (y % 16) as f32 - 7.5;
            let inside = dx * dx + dy * dy < 36.0;
            cutout_pixels.extend_from_slice(&[60, 170, 70, if inside { 255 } else { 0 }]);
        }
    }
    let cutout_texture = renderer.create_texture(&TextureDesc::srgb(64, 64, &cutout_pixels))?;
    // A tangent-space bump pattern.
    let mut bump_pixels = Vec::new();
    for y in 0..128_u32 {
        for x in 0..128_u32 {
            let u = x as f32 / 128.0 * core::f32::consts::TAU * 8.0;
            let v = y as f32 / 128.0 * core::f32::consts::TAU * 8.0;
            let normal = Vec3::new(-u.cos() * 0.6, -v.cos() * 0.6, 1.0).normalize();
            bump_pixels.extend_from_slice(&[
                ((normal.x * 0.5 + 0.5) * 255.0) as u8,
                ((normal.y * 0.5 + 0.5) * 255.0) as u8,
                ((normal.z * 0.5 + 0.5) * 255.0) as u8,
                255,
            ]);
        }
    }
    let bump_texture = renderer.create_texture(&TextureDesc::linear(128, 128, &bump_pixels))?;
    let cutout = renderer.create_material(&Material {
        base_color_texture: Some(cutout_texture),
        alpha: AlphaMode::Mask { cutoff: 0.5 },
        double_sided: true,
        roughness: 0.7,
        sway: Some(renew_render::Sway {
            amplitude: 0.45,
            direction: [1.0, 0.2],
            weight: renew_render::SwayWeight::Height {
                base: -1.2,
                top: 1.2,
            },
            ..renew_render::Sway::default()
        }),
        ..Material::default()
    })?;
    let bumpy = renderer.create_material(&Material {
        normal_texture: Some(bump_texture),
        ..Material::pbr([0.85, 0.85, 0.9, 1.0], 1.0, 0.3)
    })?;

    let ground = renderer.create_material(&Material {
        base_color_texture: Some(checker_texture),
        roughness: 0.85,
        ..Material::default()
    })?;
    let cylinder_material = renderer.create_material(&Material {
        base_color_texture: Some(stripe_texture),
        roughness: 0.55,
        ..Material::default()
    })?;
    let toon_sphere = renderer.create_material(&Material {
        outline: Some(Outline {
            width: 0.03,
            ..Outline::default()
        }),
        ..Material::toon(
            [0.95, 0.35, 0.25, 1.0],
            ToonParams {
                rim_strength: 0.6,
                rim_color: [1.0, 0.9, 0.7],
                specular_strength: 1.0,
                specular_size: 0.25,
                shadow_tint: [0.45, 0.4, 0.75],
                ..ToonParams::bands(2)
            },
        )
    })?;
    let toon_cube = renderer.create_material(&Material {
        flat_shading: true,
        outline: Some(Outline {
            width: 0.04,
            color: OutlineColor::Darken {
                factor: 0.3,
                saturation: 1.3,
            },
            ..Outline::default()
        }),
        ..Material::toon([0.25, 0.7, 0.9, 1.0], ToonParams::bands(3))
    })?;
    let glass = renderer.create_material(&Material {
        alpha: AlphaMode::Blend,
        roughness: 0.1,
        ..Material::pbr([0.5, 0.9, 0.7, 0.4], 0.0, 0.1)
    })?;
    let emissive = renderer.create_material(&Material {
        emissive: [1.0, 0.55, 0.15],
        emissive_strength: 6.0,
        ..Material::pbr([0.1, 0.1, 0.1, 1.0], 0.0, 0.6)
    })?;

    let mut frame = Frame::new();
    frame.time = 0.45;
    let eye = Vec3::new(0.0, 3.6, 13.0);
    let view = Mat4::look_at(eye, Vec3::new(0.0, 1.7, 0.0), Vec3::Y);
    let projection = Mat4::perspective(0.9, WIDTH as f32 / HEIGHT as f32, 0.1, 300.0);
    frame.views.push(View::new(view, projection));

    let sun_direction = Vec3::new(0.42, -0.36, 0.83).normalize();
    frame.sun = Some(DirectionalLight {
        direction: sun_direction,
        color: if night {
            [0.55, 0.65, 1.0]
        } else {
            [1.0, 0.95, 0.86]
        },
        illuminance: if night { 0.25 } else { 2.1 },
        shadows: Some(SunShadows {
            distance: 60.0,
            tint: if night {
                [0.0, 0.0, 0.0]
            } else {
                [0.05, 0.07, 0.16]
            },
            ..SunShadows::default()
        }),
    });
    frame.environment.ambient = if night {
        Ambient::Constant([0.015, 0.02, 0.04])
    } else {
        Ambient::Trilight {
            sky: [0.20, 0.27, 0.42],
            equator: [0.13, 0.14, 0.16],
            ground: [0.07, 0.06, 0.05],
        }
    };
    frame.environment.sky = if night {
        Sky::Gradient {
            zenith: [0.005, 0.008, 0.02],
            horizon: [0.03, 0.04, 0.08],
            ground: [0.01, 0.01, 0.012],
            horizon_sharpness: 3.0,
            sun_disc: Some(SunDisc {
                angular_radius: 0.03,
                intensity: 30.0,
                glow: 0.2,
            }),
        }
    } else {
        Sky::default()
    };
    frame.environment.fog = Fog {
        mode: FogMode::Exponential,
        color: if night {
            [0.02, 0.03, 0.06]
        } else {
            [0.62, 0.72, 0.86]
        },
        start: 6.0,
        density: 0.012,
        max_opacity: 0.9,
        height: Some(HeightFog {
            base: 0.0,
            falloff: 0.6,
            density: 0.02,
        }),
        sun_scatter: 0.4,
        affect_sky: true,
        ..Fog::default()
    };

    frame.draw(ground_mesh, ground, Mat4::IDENTITY);

    // Two rows of spheres: roughness sweeps left to right; the back row is metal.
    for row in 0..2 {
        for column in 0..7 {
            let roughness = 0.05 + column as f32 / 6.0 * 0.9;
            let metallic = row as f32;
            let color = if row == 0 {
                [0.8, 0.12, 0.1, 1.0]
            } else {
                [0.95, 0.78, 0.45, 1.0]
            };
            let material = renderer.create_material(&Material::pbr(color, metallic, roughness))?;
            let position = Vec3::new(-5.4 + column as f32 * 1.8, 0.55, -1.2 - row as f32 * 2.0);
            frame.draw(sphere_mesh, material, Mat4::from_translation(position));
        }
    }

    // Cel-shaded objects with outlines.
    frame.draw(
        big_sphere,
        toon_sphere,
        Mat4::from_translation(Vec3::new(3.4, 0.9, 2.6)),
    );
    frame.draw(
        cube_mesh,
        toon_cube,
        Mat4::from_trs(
            Vec3::new(5.6, 0.72, 1.4),
            Quat::from_rotation_y(0.6),
            Vec3::new(1.0, 1.0, 1.0),
        ),
    );
    // A mirrored copy of the outlined cube and of the toon sphere: negative scale on one axis.
    frame.draw(
        cube_mesh,
        toon_cube,
        Mat4::from_trs(
            Vec3::new(7.6, 0.72, 2.6),
            Quat::from_rotation_y(0.6),
            Vec3::new(-1.0, 1.0, 1.0),
        ),
    );
    frame.draw(
        big_sphere,
        toon_sphere,
        Mat4::from_translation(Vec3::new(7.2, 0.9, 5.0))
            * Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0)),
    );

    // Instanced cubes: one mesh and material, tinted per instance.
    for index in 0..12 {
        let angle = index as f32 / 12.0 * core::f32::consts::TAU;
        let tint = hue(index as f32 / 12.0);
        let draw = frame.draw(
            cube_mesh,
            renderer.default_material(),
            Mat4::from_trs(
                Vec3::new(angle.cos() * 9.5, 0.25, -6.0 + angle.sin() * 3.0),
                Quat::from_rotation_y(angle),
                Vec3::new(0.35, 0.35, 0.35),
            ),
        );
        draw.color = [tint[0], tint[1], tint[2], 1.0];
    }

    // The skinned cylinder bends along its length.
    let mut palette = Vec::new();
    let mut joint_world = Mat4::IDENTITY;
    let segment = 3.2 / (joint_count - 1) as f32;
    for joint in 0..joint_count {
        if joint > 0 {
            joint_world = joint_world
                * Mat4::from_translation(Vec3::new(0.0, segment, 0.0))
                * Mat4::from_quat(Quat::from_axis_angle(Vec3::Z, -0.3));
        }
        let bind = Mat4::from_translation(Vec3::new(0.0, segment * joint as f32, 0.0));
        let inverse_bind = bind.inverse().ok_or("bind matrix")?;
        palette.push(joint_world * inverse_bind);
    }
    frame.draw_skinned(
        cylinder_mesh,
        cylinder_material,
        Mat4::from_translation(Vec3::new(-4.2, 0.0, 2.8)),
        &palette,
    );
    // The same cylinder mirrored: it bends the other way and still shows its outside.
    frame.draw_skinned(
        cylinder_mesh,
        cylinder_material,
        Mat4::from_translation(Vec3::new(-7.4, 0.0, 2.8))
            * Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)),
        &palette,
    );

    // A cutout panel standing on the ground, and a normal-mapped metal sphere.
    let panel_mesh = renderer.create_mesh(&plane(1.2, 2.0))?;
    frame.draw(
        panel_mesh,
        cutout,
        Mat4::from_trs(
            Vec3::new(1.4, 1.2, 4.6),
            Quat::from_axis_angle(Vec3::X, core::f32::consts::FRAC_PI_2),
            Vec3::new(1.0, 1.0, 1.0),
        ),
    );
    frame.draw(
        big_sphere,
        bumpy,
        Mat4::from_translation(Vec3::new(-0.9, 0.9, 1.3)),
    );

    // A sphere faded to 55% through ordered dither: no sorting, still casts.
    let faded = renderer.create_material(&Material {
        alpha: AlphaMode::Dithered,
        ..Material::pbr([0.95, 0.75, 0.2, 1.0], 0.0, 0.5)
    })?;
    frame
        .draw(
            sphere_mesh,
            faded,
            Mat4::from_translation(Vec3::new(2.4, 0.55, 5.4)),
        )
        .color = [1.0, 1.0, 1.0, 0.55];

    // A blended sphere and an emissive one.
    frame.draw(
        big_sphere,
        glass,
        Mat4::from_translation(Vec3::new(0.2, 0.9, 3.4)),
    );
    frame.draw(
        sphere_mesh,
        emissive,
        Mat4::from_translation(Vec3::new(-1.8, 0.55, 4.2)),
    );

    // A hundred coloured point lights over the ground.
    for index in 0..100 {
        let column = (index % 20) as f32;
        let row = (index / 20) as f32;
        let position = Vec3::new(
            -14.25 + column * 1.5,
            0.45,
            -12.0 + row * 2.4 - (column % 2.0) * 0.8,
        );
        let color = hue((index as f32 * 0.137) % 1.0);
        frame.lights.push(Light::Point(PointLight {
            position,
            color,
            intensity: if night { 3.0 } else { 2.5 },
            range: 3.0,
            shadows: None,
            layers: u32::MAX,
        }));
        frame.billboards.push(Billboard {
            position,
            size: [0.35, 0.35],
            color: [color[0] * 3.0, color[1] * 3.0, color[2] * 3.0, 1.0],
            texture: Some(glow_texture),
            blend: BillboardBlend::Additive,
            ..Billboard::default()
        });
    }
    // A shadowed spot light and a shadowed point light.
    frame.lights.push(Light::Spot(SpotLight {
        position: Vec3::new(2.0, 5.0, 5.5),
        direction: Vec3::new(0.25, -1.0, -0.55),
        color: [1.0, 0.85, 0.6],
        intensity: if night { 90.0 } else { 14.0 },
        range: 14.0,
        inner_angle: 0.3,
        outer_angle: 0.5,
        shadows: Some(LocalShadows::default()),
        layers: u32::MAX,
    }));
    frame.lights.push(Light::Point(PointLight {
        position: Vec3::new(-3.0, 1.4, 4.4),
        color: [0.4, 0.8, 1.0],
        intensity: if night { 12.0 } else { 3.0 },
        range: 7.0,
        shadows: Some(LocalShadows::default()),
        layers: u32::MAX,
    }));

    if mode == "sky" {
        // A panorama: a warm band at the horizon under a deep blue dome,
        // with one bright patch, as single floats.
        let (width, height) = (256_u32, 128_u32);
        let mut panorama = Vec::with_capacity((width * height * 16) as usize);
        for y in 0..height {
            for x in 0..width {
                let elevation = 1.0 - y as f32 / height as f32 * 2.0;
                let band = (1.0 - elevation.abs()).powi(6);
                let dx = (x as f32 / width as f32 - 0.5) * 8.0;
                let dy = (elevation - 0.35) * 6.0;
                let patch = (-(dx * dx + dy * dy)).exp() * 12.0;
                let up = elevation.max(0.0);
                let color = [
                    0.1 + band * 1.2 + patch,
                    0.2 + band * 0.7 + patch * 0.8 + up * 0.1,
                    0.5 + band * 0.3 + patch * 0.5 + up * 0.4,
                    1.0_f32,
                ];
                for channel in color {
                    panorama.extend_from_slice(&channel.to_le_bytes());
                }
            }
        }
        let panorama_desc = TextureDesc {
            width,
            height,
            format: renew_render::TextureFormat::Rgba32Float,
            mips: renew_render::Mips::Generate,
            pixels: &panorama,
        };
        let texture = renderer.create_texture(&panorama_desc)?;
        frame.environment.sky = Sky::Equirect {
            texture,
            intensity: 1.0,
            rotation_y: 0.0,
        };
        // The sky lights the scene: its ambient term is projected from the same pixels.
        frame.environment.ambient =
            Ambient::from_panorama(&panorama_desc, 1.0, 0.0).ok_or("panorama size")?;
        frame.environment.fog.mode = FogMode::Off;
        frame.environment.fog.height = None;
        frame.views[0].view =
            Mat4::look_at(Vec3::new(0.0, 2.2, 9.0), Vec3::new(0.0, 2.4, 0.0), Vec3::Y);
    }
    if mode == "cube" {
        // A cube sky with one flat colour per face, mirrored in the metal spheres.
        let faces: [[u8; 4]; 6] = [
            [220, 60, 60, 255],
            [60, 200, 200, 255],
            [90, 140, 250, 255],
            [70, 60, 50, 255],
            [80, 210, 90, 255],
            [220, 80, 220, 255],
        ];
        let bytes: Vec<Vec<u8>> = faces.iter().map(|color| color.repeat(16)).collect();
        let cube_desc = renew_render::CubeTextureDesc {
            size: 4,
            format: renew_render::TextureFormat::Rgba8Srgb,
            mips: renew_render::Mips::None,
            faces: [
                &bytes[0], &bytes[1], &bytes[2], &bytes[3], &bytes[4], &bytes[5],
            ],
        };
        let texture = renderer.create_cube_texture(&cube_desc)?;
        frame.environment.ambient = Ambient::from_cube(&cube_desc, 1.0, 0.0).ok_or("cube size")?;
        frame.environment.sky = Sky::Cube {
            texture,
            intensity: 1.0,
            rotation_y: 0.0,
        };
        frame.environment.fog.mode = FogMode::Off;
        frame.environment.fog.height = None;
        frame.views[0].view =
            Mat4::look_at(Vec3::new(0.0, 2.2, 9.0), Vec3::new(0.0, 2.6, 0.0), Vec3::Y);
    }
    if mode == "stress" {
        // Ten thousand tinted cubes over sixteen materials and five hundred lights.
        let mut materials = Vec::new();
        for index in 0..16 {
            let tint = hue(index as f32 / 16.0);
            materials.push(renderer.create_material(&Material::pbr(
                [tint[0], tint[1], tint[2], 1.0],
                (index % 2) as f32,
                0.2 + (index % 5) as f32 * 0.15,
            ))?);
        }
        for index in 0..10_000 {
            let (column, row) = ((index % 100) as f32, (index / 100) as f32);
            frame.draw(
                cube_mesh,
                materials[index % 16],
                Mat4::from_trs(
                    Vec3::new(column * 0.8 - 40.0, 0.2, -row * 0.8),
                    Quat::from_rotation_y(column * 0.1),
                    Vec3::new(0.3, 0.3, 0.3),
                ),
            );
        }
        for index in 0..400 {
            let (column, row) = ((index % 20) as f32, (index / 20) as f32);
            frame.lights.push(Light::Point(PointLight {
                position: Vec3::new(column * 4.0 - 38.0, 0.8, -row * 4.0),
                color: hue((index as f32 * 0.61) % 1.0),
                intensity: 3.0,
                range: 4.0,
                ..PointLight::default()
            }));
        }
        frame.views[0].view = Mat4::look_at(
            Vec3::new(0.0, 14.0, 16.0),
            Vec3::new(0.0, 0.0, -30.0),
            Vec3::Y,
        );
    }
    if mode == "shadows" {
        // Nothing but the sun: rows of pillars out to the shadow distance.
        frame.lights.clear();
        frame.billboards.clear();
        frame.environment.fog.mode = FogMode::Off;
        frame.environment.fog.height = None;
        for index in 0..240 {
            let (column, row) = ((index % 12) as f32, (index / 12) as f32);
            frame.draw(
                cube_mesh,
                renderer.default_material(),
                Mat4::from_trs(
                    Vec3::new(column * 4.0 - 22.0, 1.4, 4.0 - row * 4.0),
                    Quat::from_rotation_y(row * 0.3),
                    Vec3::new(0.5, 2.0, 0.5),
                ),
            );
        }
        if let Some(sun) = frame.sun.as_mut() {
            sun.direction = Vec3::new(0.5, -0.7, -0.45).normalize();
            sun.illuminance = 2.4;
            if let Some(shadows) = sun.shadows.as_mut() {
                shadows.distance = 90.0;
                shadows.tint = [0.0, 0.0, 0.0];
            }
        }
        frame.views[0].view = Mat4::look_at(
            Vec3::new(2.0, 2.2, 14.0),
            Vec3::new(-2.0, 1.2, -20.0),
            Vec3::Y,
        );
    }
    if mode == "lightcount" {
        frame.views[0].debug_view = renew_render::DebugView::LightCount;
    }
    if mode == "cascades" {
        frame.views[0].debug_view = renew_render::DebugView::Cascades;
    }
    if mode == "mirror" {
        // A reflection camera: the world mirrored about the plane x = 0 before the view,
        // as a planar mirror or a water surface would use.
        frame.views[0].view *= Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0));
    }
    if mode == "sun" {
        // Look up towards the sun: the disc, its glow and the gradient around it.
        let eye = Vec3::new(0.0, 2.0, 13.0);
        frame.views[0].view =
            Mat4::look_at(eye, eye - sun_direction * 10.0 - Vec3::Y * 1.2, Vec3::Y);
        frame.environment.fog.affect_sky = false;
    }
    if mode == "close" {
        frame.views[0].view =
            Mat4::look_at(Vec3::new(6.2, 1.5, 6.2), Vec3::new(4.3, 0.75, 2.0), Vec3::Y);
    }
    if with_post {
        let mut post = renew_post::PostSettings::default();
        post.bloom.enabled = true;
        post.ambient_occlusion.enabled = true;
        post.vignette.enabled = true;
        post.fxaa.enabled = true;
        frame.post = Some(post);
        frame.dt = 1.0 / 60.0;
        frame.views[0].prepass = true;
    }
    let mut backdrop = Backdrop::new(&device, &renderer)?;
    if with_views {
        // A camera above the scene renders into a texture shown on a cube.
        let monitor = renderer.create_render_target(384, 384)?;
        let monitor_texture = renderer
            .render_target_texture(monitor)
            .ok_or("render target texture")?;
        let screen = renderer.create_material(&Material {
            base_color_texture: Some(monitor_texture),
            ..Material::unlit([1.0, 1.0, 1.0, 1.0])
        })?;
        frame
            .draw(
                cube_mesh,
                screen,
                Mat4::from_trs(
                    Vec3::new(-7.2, 1.5, 2.0),
                    Quat::from_rotation_y(-0.5),
                    Vec3::new(2.0, 2.0, 2.0),
                ),
            )
            .layers = 2;
        let mut above = View::new(
            Mat4::look_at(Vec3::new(0.0, 16.0, 0.5), Vec3::new(0.0, 0.0, 0.0), Vec3::Y),
            Mat4::orthographic(-9.0, 9.0, -9.0, 9.0, 0.5, 40.0),
        );
        above.target = ViewTarget::Texture(monitor);
        above.layers = 1;
        frame.views.push(above);
        // A second camera on the output, in a corner, after a prepass.
        let mut corner = View::new(
            Mat4::look_at(Vec3::new(11.0, 2.5, 4.0), Vec3::new(0.0, 1.0, 0.0), Vec3::Y),
            Mat4::perspective(0.8, 16.0 / 9.0, 0.1, 200.0),
        );
        corner.viewport = [0.66, 0.04, 0.32, 0.32];
        corner.order = 1;
        corner.prepass = true;
        frame.views.push(corner);
    }

    // Debug shapes.
    frame.debug.axes(
        Mat4::from_translation(Vec3::new(0.0, 0.01, 6.0)),
        1.0,
        DebugDepth::Tested,
    );
    frame.debug.wire_sphere(
        Vec3::new(3.4, 0.9, 2.6),
        1.25,
        [1.0, 1.0, 0.2, 1.0],
        DebugDepth::Tested,
    );
    frame.debug.wire_box(
        Mat4::from_translation(Vec3::new(-4.2, 1.6, 2.2)),
        Vec3::new(1.6, 1.6, 1.2),
        [0.2, 1.0, 0.4, 1.0],
        DebugDepth::Tested,
    );
    frame.debug.cone(
        Vec3::new(2.0, 5.0, 5.5),
        Vec3::new(0.25, -1.0, -0.55),
        1.2,
        0.5,
        [1.0, 0.8, 0.4, 1.0],
        DebugDepth::Tested,
    );
    frame.debug.set_line_width(3.0);
    frame.debug.arrow(
        Vec3::new(6.5, 3.0, 0.0),
        Vec3::new(6.5, 3.0, 0.0) + sun_direction * 1.5,
        0.4,
        [1.0, 0.9, 0.3, 1.0],
        DebugDepth::Overlay,
    );

    // Two frames: the second proves a steady frame reuses everything.
    let mut none: [&mut dyn RenderExtension; 0] = [];
    let mut one: [&mut dyn RenderExtension; 1] = [&mut backdrop];
    let extensions: &mut [&mut dyn RenderExtension] = if with_views { &mut one } else { &mut none };
    renderer.render_offscreen(&mut target, &frame, extensions)?;
    let stats = renderer.render_offscreen(&mut target, &frame, extensions)?;
    println!("{stats:#?}");
    if mode == "stress" {
        #[allow(
            clippy::disallowed_methods,
            reason = "an example timing its own frames"
        )]
        let started = std::time::Instant::now();
        let frames = 30;
        for _ in 0..frames {
            renderer.render_offscreen(&mut target, &frame, extensions)?;
        }
        println!(
            "{:.2} ms per frame (CPU compose + submit + offscreen wait), averaged over {frames}",
            started.elapsed().as_secs_f64() * 1000.0 / f64::from(frames)
        );
    }

    let mut pixels = vec![0_u8; target.byte_len()];
    target.read_back_into(&mut pixels);
    let png = renew_png::encode(WIDTH, HEIGHT, &pixels)?;
    #[allow(
        clippy::disallowed_methods,
        reason = "an example program writing its own picture"
    )]
    std::fs::write(&out_path, png)?;
    println!("wrote {out_path}");
    let report = device.validation_report();
    println!("validation: {report:?}");
    Ok(())
}
