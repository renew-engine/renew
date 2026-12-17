//! Renders every library effect at four moments into a contact sheet,
//! offscreen, and writes it as PNGs for a person to look at.
//!
//! The assertions are deliberately loose — each cell must have drawn
//! *something* over its background — because the point of the sheet is
//! the picture. It is written beside the build output, never into the
//! repository.
#![cfg(feature = "render")]
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::chunks_exact_to_as_chunks,
    reason = "image arithmetic over small pixel coordinates, and scenes set up in full where they are drawn"
)]

use renew_math::{Quat, Vec3};
use renew_particles::{
    AtlasDesc, Effect, EffectInstance, EffectRenderer, Environment, PackLimits, Ribbon, RibbonDesc,
    RibbonFacing, RibbonStyle, SceneDepth, Seed, ViewParams, Wind, library,
};
use renew_rhi::{
    Attachment, ClearValue, Color, Device, DeviceDesc, DeviceError, Extent, Item, LoadOp, Pass,
    RenderDesc, StoreOp, TargetFormat, Validation,
};

const CELL_W: u32 = 320;
const CELL_H: u32 = 240;
const STEPS: usize = 4;
const DT: f32 = 1.0 / 60.0;

fn crc32(bytes: &[u8], mut crc: u32) -> u32 {
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    crc
}

/// A valid PNG with stored (uncompressed) deflate blocks: enough to
/// look at a picture without an encoder dependency.
fn png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity(rgba.len() + height as usize);
    for row in rgba.chunks_exact(width as usize * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut zlib = vec![0x78, 0x01];
    let mut blocks = raw.chunks(65_535).peekable();
    while let Some(block) = blocks.next() {
        zlib.push(u8::from(blocks.peek().is_none()));
        let len = block.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    zlib.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut chunk = |kind: &[u8; 4], data: &[u8]| {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(data, crc32(kind, 0xFFFF_FFFF)) ^ 0xFFFF_FFFF;
        out.extend_from_slice(&crc.to_be_bytes());
    };
    let mut header = Vec::new();
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    chunk(b"IHDR", &header);
    chunk(b"IDAT", &zlib);
    chunk(b"IEND", &[]);
    out
}

struct Row {
    name: &'static str,
    effect: Effect,
    /// A standalone ribbon laid along the path, for rows about ribbons.
    ribbon: Option<RibbonDesc>,
    times: [f32; STEPS],
    eye: Vec3,
    target: Vec3,
    /// Where the instance is at a time, and how it is turned.
    path: fn(f32) -> (Vec3, Quat),
}

fn still(_: f32) -> (Vec3, Quat) {
    (Vec3::ZERO, Quat::IDENTITY)
}

fn rows() -> Vec<Row> {
    let front = (Vec3::new(0.0, 1.5, 6.0), Vec3::new(0.0, 1.2, 0.0));
    let row = |name, effect, times| Row {
        name,
        effect,
        ribbon: None,
        times,
        eye: front.0,
        target: front.1,
        path: still,
    };
    vec![
        row("smoke puff", library::smoke_puff(), [0.1, 0.5, 1.2, 2.2]),
        row("dust kick-up", library::dust_kick(), [0.08, 0.25, 0.6, 1.0]),
        row("sparks", library::sparks(), [0.05, 0.25, 0.6, 1.0]),
        row("fire", library::fire(), [0.1, 0.5, 1.0, 1.5]),
        Row {
            eye: Vec3::new(0.0, 1.6, 0.0),
            target: Vec3::new(0.0, 1.8, -4.0),
            ..row("snowfall", library::snowfall(), [0.1, 0.6, 1.2, 1.8])
        },
        Row {
            eye: Vec3::new(0.0, 1.6, 4.0),
            target: Vec3::new(0.0, 1.0, -2.0),
            ..row("rain", library::rain(), [0.1, 0.6, 1.2, 1.8])
        },
        row("confetti", library::confetti(), [0.15, 0.6, 1.4, 2.6]),
        Row {
            // The jet runs along the instance's +Y: lay it along +X.
            path: |_| {
                (
                    Vec3::new(-1.5, 1.2, 0.0),
                    Quat::from_axis_angle(Vec3::Z, -core::f32::consts::FRAC_PI_2),
                )
            },
            eye: Vec3::new(0.0, 1.4, 4.0),
            ..row(
                "exhaust flame",
                library::exhaust_flame(),
                [0.1, 0.4, 0.8, 1.2],
            )
        },
        row(
            "water splash",
            library::water_splash(),
            [0.08, 0.35, 0.8, 1.3],
        ),
        Row {
            path: |t| {
                (
                    Vec3::new(-4.0 + 3.2 * t, 0.0, (t * 1.6).sin() * 1.6),
                    Quat::IDENTITY,
                )
            },
            eye: Vec3::new(0.0, 4.0, 7.0),
            target: Vec3::new(0.0, 0.3, 0.0),
            ..row("tyre smoke", library::tyre_smoke(), [0.4, 1.0, 1.8, 2.6])
        },
        row("debris", library::debris(), [0.1, 0.35, 0.7, 1.2]),
        Row {
            eye: Vec3::new(0.0, 5.0, 17.0),
            target: Vec3::new(0.0, 6.5, 0.0),
            ..row("fireworks", library::fireworks(), [0.6, 1.25, 1.6, 2.3])
        },
        row("orientations", orientations(), [0.3, 0.8, 1.3, 1.8]),
        Row {
            // Pooled skid marks: the loop below lays two wheels' worth
            // along this path, lifts them off the ground for a stretch,
            // and repaints them part-way.
            path: |t| {
                (
                    Vec3::new(4.5 - 3.4 * t, 0.0, (t * 1.9).sin() * 1.4),
                    Quat::IDENTITY,
                )
            },
            eye: Vec3::new(0.0, 5.0, 6.0),
            target: Vec3::new(0.0, 0.0, 0.0),
            ..row("skid marks", Effect::default(), [0.6, 1.2, 1.9, 2.6])
        },
        Row {
            ribbon: Some(library::light_streak()),
            path: |t| {
                (
                    Vec3::new(
                        (t * 7.0).cos() * 1.8,
                        1.3 + (t * 7.0).sin() * 0.9,
                        (t * 3.0).sin() * 0.6,
                    ),
                    Quat::IDENTITY,
                )
            },
            ..row("light streak", Effect::default(), [0.2, 0.45, 0.7, 0.95])
        },
    ]
}

/// Drawing modes no library effect happens to use, side by side:
/// upright cards that turn about the vertical, quads facing a fixed
/// direction and spinning in their own plane, and a stream whose
/// particles are joined into one ribbon.
fn orientations() -> Effect {
    use renew_particles::value::{color, gradient_two, over};
    use renew_particles::{
        BlendMode, Burst, Curve, DrawDesc, EmitterDesc, ForcesDesc, InitDesc, MinMaxCurve,
        OverLifetime, RenderMode, SimulationSpace, SpawnDesc, SpawnShape, TrailDesc,
    };
    let still = |tile, mode, offset: [f32; 3], spin: f32| EmitterDesc {
        capacity: 16,
        duration: 0.1,
        spawn: SpawnDesc {
            bursts: vec![Burst::once(0.0, 5)],
            ..SpawnDesc::default()
        },
        shape: SpawnShape::Line { length: 1.6 },
        shape_offset: offset,
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(10.0),
            speed: MinMaxCurve::Constant(0.0),
            size: MinMaxCurve::Between(0.5, 0.8),
            angular_velocity: MinMaxCurve::Constant(spin),
            color: color([0.9, 0.95, 1.0, 1.0]),
            ..InitDesc::default()
        },
        render: DrawDesc {
            mode,
            tile,
            ..DrawDesc::default()
        },
        ..EmitterDesc::default()
    };
    Effect {
        name: "orientations".into(),
        emitters: vec![
            still(
                library::TILE_FLAKE,
                RenderMode::Vertical,
                [2.4, 0.5, 0.0],
                0.0,
            ),
            still(
                library::TILE_SQUARE,
                RenderMode::WorldAligned {
                    normal: [0.5, 0.3, 1.0],
                },
                [0.0, 1.6, 0.0],
                1.5,
            ),
            EmitterDesc {
                name: "stream".into(),
                capacity: 128,
                duration: 1.0,
                looping: true,
                space: SimulationSpace::Local,
                spawn: SpawnDesc {
                    rate_over_time: MinMaxCurve::Constant(40.0),
                    ..SpawnDesc::default()
                },
                shape: SpawnShape::Cone {
                    angle: 0.03,
                    radius: 0.0,
                    length: 0.0,
                },
                shape_offset: [-2.4, 0.1, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Constant(1.4),
                    speed: MinMaxCurve::Constant(6.5),
                    size: MinMaxCurve::Constant(0.12),
                    velocity: [-1.2, 0.0, 0.0],
                    ..InitDesc::default()
                },
                over_life: OverLifetime {
                    size: Some(over(Curve::linear(0.0, 1.0, 1.0, 2.5))),
                    ..OverLifetime::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(1.0),
                    ..ForcesDesc::default()
                },
                trail: Some(TrailDesc {
                    connect: true,
                    width: 1.0,
                    inherit_color: false,
                    style: renew_particles::RibbonStyle {
                        color_over_age: gradient_two([0.5, 0.75, 1.0, 0.9], [0.8, 0.9, 1.0, 0.0]),
                        tile: library::TILE_STRIP,
                        blend: BlendMode::Alpha,
                        smoothing: 2,
                        ..renew_particles::RibbonStyle::default()
                    },
                    ..TrailDesc::default()
                }),
                render: DrawDesc {
                    mode: RenderMode::None,
                    ..DrawDesc::default()
                },
                ..EmitterDesc::default()
            },
        ],
        ribbons: Vec::new(),
    }
}

fn ground() -> Ribbon {
    let mut ribbon = Ribbon::new(&RibbonDesc {
        max_points: 4,
        lifetime: 1.0e9,
        min_vertex_distance: 0.0,
        width: 60.0,
        style: RibbonStyle {
            color_over_length: renew_particles::value::gradient_solid([0.09, 0.1, 0.12, 1.0]),
            tile: library::TILE_SQUARE,
            facing: RibbonFacing::Fixed([0.0, 1.0, 0.0]),
            ..RibbonStyle::default()
        },
        ..RibbonDesc::default()
    });
    ribbon.push(Vec3::new(-30.0, 0.0, 0.0));
    ribbon.push(Vec3::new(30.0, 0.0, 0.0));
    ribbon
}

#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "a test writing its picture beside the build output is not the crate touching the filesystem"
)]
fn the_library_renders_to_a_contact_sheet() -> Result<(), Box<dyn std::error::Error>> {
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-particles-contact-sheet",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => device,
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    let extent = Extent {
        width: CELL_W,
        height: CELL_H,
    };
    let mut target = device.create_offscreen_target(extent)?;
    let atlas = library::atlas();
    let mut renderer = EffectRenderer::new(
        &device,
        TargetFormat::Rgba8Srgb,
        SceneDepth::None,
        &PackLimits::default(),
        &[AtlasDesc::new(
            Extent {
                width: library::ATLAS_SIZE,
                height: library::ATLAS_SIZE,
            },
            &atlas,
        )],
        vec![device.create_mesh(&renew_rhi::MeshDesc::new(
            &library::chunk_vertices(),
            renew_rhi::builtin::MESH_STRIDE,
            &library::chunk_indices(),
        ))?],
    )?;

    let rows = rows();
    let sheet_w = CELL_W as usize * STEPS;
    let sheet_h = CELL_H as usize * rows.len();
    let mut sheet = vec![0u8; sheet_w * sheet_h * 4];
    let mut cell = vec![0u8; target.byte_len()];
    let ground = ground();
    let floor = |_: f32, _: f32| 0.0;
    let environment = Environment {
        ground: Some(&floor),
        wind: Wind::Uniform(Vec3::new(0.5, 0.0, 0.15)),
        ..Environment::default()
    };
    let background = Color::new(0.012, 0.016, 0.03, 1.0);

    for (row_index, row) in rows.iter().enumerate() {
        let mut instance = EffectInstance::new(&row.effect, Seed::from_u64(20_261_214));
        let mut ribbon = row.ribbon.as_ref().map(Ribbon::new);
        // The skid row: a dark mark per wheel from one pool, and a thin
        // glowing core over each from another.
        let skidding = row.name == "skid marks";
        let mut marks = renew_particles::RibbonPool::new(&library::skid_mark(), 2);
        let mut cores = renew_particles::RibbonPool::new(
            &RibbonDesc {
                width: 0.1,
                offset: 0.02,
                style: RibbonStyle {
                    color_over_length: renew_particles::value::gradient_two(
                        [0.2, 0.9, 1.0, 1.0],
                        [0.1, 0.3, 1.0, 0.0],
                    ),
                    blend: renew_particles::BlendMode::Additive,
                    core_width: 0.5,
                    core_gain: 2.0,
                    facing: RibbonFacing::Fixed([0.0, 1.0, 0.0]),
                    tile: library::TILE_STRIP,
                    smoothing: 2,
                    ..RibbonStyle::default()
                },
                lifetime: 1.2,
                ..library::skid_mark()
            },
            2,
        );
        let wheels: Vec<_> = (0..2)
            .filter_map(|_| Some((marks.acquire()?, cores.acquire()?)))
            .collect();
        let (start, turn) = (row.path)(0.0);
        instance.teleport(start, turn);
        let mut time = 0.0f32;
        for (step, &until) in row.times.iter().enumerate() {
            while time < until {
                time += DT;
                let (position, rotation) = (row.path)(time);
                instance.set_transform(position, rotation);
                instance.update(DT, &environment);
                if let Some(ribbon) = &mut ribbon {
                    ribbon.push(position);
                    ribbon.update(DT);
                }
                if skidding {
                    // Off the ground between 1.3 s and 1.6 s; on a
                    // paler surface after 2.0 s, pressed harder.
                    let airborne = (1.3..1.6).contains(&time);
                    let (paint, pressure) = if time > 2.0 {
                        ([6.0, 5.0, 4.0, 0.8], 1.6)
                    } else {
                        ([1.0; 4], 1.0)
                    };
                    for (side, (mark, core)) in [-0.45f32, 0.45].into_iter().zip(&wheels) {
                        let wheel = position + Vec3::new(0.0, 0.0, side);
                        for (pool, handle) in [(&mut marks, *mark), (&mut cores, *core)] {
                            if let Some(strip) = pool.get_mut(handle) {
                                if airborne {
                                    strip.break_strip();
                                } else {
                                    strip.push_with(wheel, Vec3::Y, paint, pressure);
                                }
                            }
                        }
                    }
                    marks.update(DT);
                    cores.update(DT);
                }
            }
            let view = ViewParams::look_at(
                row.eye,
                row.target,
                0.8,
                0.1,
                200.0,
                [CELL_W as f32, CELL_H as f32],
            );
            renderer.begin(&view);
            renderer.add_ribbon(&ground);
            renderer.add_instance(&instance);
            if let Some(ribbon) = &ribbon {
                renderer.add_ribbon(ribbon);
            }
            if skidding {
                renderer.add_ribbon_pool(&marks);
                renderer.add_ribbon_pool(&cores);
            }
            let mut items: Vec<Item<'_>> = Vec::new();
            renderer.for_each_item(|item| items.push(item));
            let color = [Attachment::new(
                LoadOp::Clear(ClearValue::Color(background)),
                StoreOp::Store,
            )];
            let pass = Pass::new(&color, &items);
            target.render(&RenderDesc::new(&[pass]))?;
            target.read_back_into(&mut cell);

            // Something other than the ground and the sky was drawn.
            let stats = renderer.stats();
            eprintln!(
                "{:>14} t={until:<5} particles={:<5} ribbon segments={:<4} dropped={}",
                row.name, stats.particles, stats.ribbon_segments, stats.dropped
            );
            assert!(
                stats.particles + stats.ribbon_segments > 1,
                "{} drew nothing at {until}",
                row.name
            );
            assert_eq!(stats.dropped, 0, "{} overflowed the packer", row.name);

            for y in 0..CELL_H as usize {
                let from = y * CELL_W as usize * 4;
                let to = ((row_index * CELL_H as usize + y) * sheet_w + step * CELL_W as usize) * 4;
                sheet[to..to + CELL_W as usize * 4]
                    .copy_from_slice(&cell[from..from + CELL_W as usize * 4]);
            }
        }
    }

    let report = device.validation_report();
    assert_eq!(
        report.errors, 0,
        "validation errors: {:?}",
        report.first_messages
    );

    let directory = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join("vfx");
    std::fs::create_dir_all(&directory)?;
    // Whole sheet, then halves that are easier to look at closely.
    std::fs::write(
        directory.join("contact_sheet.png"),
        png(sheet_w as u32, sheet_h as u32, &sheet),
    )?;
    let rows_per_part = 4;
    for (part, chunk) in sheet
        .chunks(sheet_w * 4 * CELL_H as usize * rows_per_part)
        .enumerate()
    {
        let height = chunk.len() / (sheet_w * 4);
        std::fs::write(
            directory.join(format!("contact_sheet_{part}.png")),
            png(sheet_w as u32, height as u32, chunk),
        )?;
    }
    eprintln!("contact sheet written to {}", directory.display());
    Ok(())
}

/// One smoke puff cut through by a wall, three ways: no depth at all,
/// tested against the pass's depth, and sampled softly from a depth
/// image. The picture is the evidence; the assertions hold the two
/// facts a picture cannot be trusted to show at a glance.
#[test]
#[allow(
    clippy::disallowed_methods,
    clippy::too_many_lines,
    reason = "a test writing its picture beside the build output is not the crate touching the filesystem"
)]
fn soft_particles_fade_where_tested_ones_cut() -> Result<(), Box<dyn std::error::Error>> {
    use renew_rhi::{
        DepthState, MeshDesc, PipelineDesc, RenderImageDesc, RenderImageKind, builtin,
    };
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-particles-soft",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => device,
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    let extent = Extent {
        width: CELL_W,
        height: CELL_H,
    };
    let Ok(depth_image) =
        device.create_render_image(&RenderImageDesc::new(RenderImageKind::Depth, extent))
    else {
        eprintln!("SKIP: this adapter's depth format cannot be sampled");
        return Ok(());
    };
    let mut target = device.create_offscreen_target(extent)?;
    let atlas = library::atlas();
    let atlases = [AtlasDesc::new(
        Extent {
            width: library::ATLAS_SIZE,
            height: library::ATLAS_SIZE,
        },
        &atlas,
    )];
    let limits = PackLimits::default();
    let format = TargetFormat::Rgba8Srgb;
    let mut plain = EffectRenderer::new(
        &device,
        format,
        SceneDepth::None,
        &limits,
        &atlases,
        Vec::new(),
    )?;
    let mut tested = EffectRenderer::new(
        &device,
        format,
        SceneDepth::Test,
        &limits,
        &atlases,
        Vec::new(),
    )?;
    let mut soft = EffectRenderer::new(
        &device,
        format,
        SceneDepth::Soft(&depth_image),
        &limits,
        &atlases,
        Vec::new(),
    )?;

    // A big, long-lived puff around the origin.
    let mut effect = library::smoke_puff();
    effect.emitters[0].init.size = renew_particles::MinMaxCurve::Between(1.0, 1.6);
    effect.emitters[0].render.soft_distance = 0.8;
    let mut instance = EffectInstance::new(&effect, Seed::from_u64(3));
    instance.teleport(Vec3::new(0.0, 1.2, 0.0), Quat::IDENTITY);
    let environment = Environment::default();
    for _ in 0..40 {
        instance.update(DT, &environment);
    }
    let eye = Vec3::new(0.0, 1.5, 6.0);
    let view = ViewParams::look_at(
        eye,
        Vec3::new(0.0, 1.2, 0.0),
        0.8,
        0.1,
        200.0,
        [CELL_W as f32, CELL_H as f32],
    );

    // A wall facing the camera through the middle of the puff, covering
    // the left of the picture: a clip-space quad at the puff's depth.
    let centre = view
        .view_projection
        .transform(Vec3::new(0.0, 1.2, 0.0).extend(1.0));
    let wall_depth = centre.z / centre.w;
    let mut vertices = Vec::new();
    for (x, y) in [(-1.0f32, -1.0f32), (0.1, -1.0), (0.1, 1.0), (-1.0, 1.0)] {
        let record = [
            x, y, wall_depth, // position
            0.05, 0.12, 0.08, 1.0, // colour
            0.0, 0.0, // uv
            0.0, 0.0, 1.0, // normal
            1.0, 0.0, 0.0, 1.0, // tangent
        ];
        for value in record {
            vertices.extend_from_slice(&value.to_ne_bytes());
        }
    }
    let wall = device.create_mesh(&MeshDesc::new(
        &vertices,
        builtin::MESH_STRIDE,
        &[0, 1, 2, 0, 2, 3],
    ))?;
    let wall_flat = device.create_pipeline(&PipelineDesc::mesh(
        builtin::MESH,
        format,
        builtin::MESH_LAYOUT,
    ))?;
    let wall_solid = device.create_pipeline(
        &PipelineDesc::mesh(builtin::MESH, format, builtin::MESH_LAYOUT)
            .depth_state(DepthState::read_write()),
    )?;
    let wall_caster = device.create_pipeline(
        &PipelineDesc::depth_mesh(builtin::MESH_VS_SPV, builtin::MESH_LAYOUT)
            .depth_state(DepthState::read_write()),
    )?;

    let color = [Attachment::new(
        LoadOp::Clear(ClearValue::Color(Color::new(0.012, 0.016, 0.03, 1.0))),
        StoreOp::Store,
    )];
    let depth_clear = Attachment::new(LoadOp::Clear(ClearValue::Depth(0.0)), StoreOp::Discard);
    let depth_store = Attachment::new(LoadOp::Clear(ClearValue::Depth(0.0)), StoreOp::Store);
    let mut cells: Vec<Vec<u8>> = Vec::new();
    for mode in 0..3 {
        let renderer = match mode {
            0 => &mut plain,
            1 => &mut tested,
            _ => &mut soft,
        };
        renderer.begin(&view);
        renderer.add_instance(&instance);
        let wall_pipeline = if mode == 1 { &wall_solid } else { &wall_flat };
        let mut items: Vec<Item<'_>> = vec![Item::new(wall_pipeline).mesh(&wall)];
        renderer.for_each_item(|item| items.push(item));
        let casting = [Item::new(&wall_caster).mesh(&wall)];
        match mode {
            0 => target.render(&RenderDesc::new(&[Pass::new(&color, &items)]))?,
            1 => target.render(&RenderDesc::new(&[
                Pass::new(&color, &items).depth(depth_clear)
            ]))?,
            _ => target.render(&RenderDesc::new(&[
                Pass::render_to(&depth_image, depth_store, &casting),
                Pass::new(&color, &items),
            ]))?,
        }
        let mut pixels = vec![0u8; target.byte_len()];
        target.read_back_into(&mut pixels);
        cells.push(pixels);
    }
    let report = device.validation_report();
    assert_eq!(
        report.errors, 0,
        "validation errors: {:?}",
        report.first_messages
    );

    // Brightness summed over a column band well inside the wall: with
    // no depth the smoke covers the wall; tested and soft both keep the
    // half of the puff behind it hidden, so they are darker there.
    let band = |pixels: &[u8]| -> u64 {
        let mut sum = 0u64;
        for y in 0..CELL_H as usize {
            for x in 60..120usize {
                sum += u64::from(pixels[(y * CELL_W as usize + x) * 4]);
            }
        }
        sum
    };
    let (none, hard, faded) = (band(&cells[0]), band(&cells[1]), band(&cells[2]));
    eprintln!("wall band brightness: no depth {none}, tested {hard}, soft {faded}");
    assert!(hard < none, "the depth test hid nothing");
    assert!(
        faded <= hard,
        "soft particles must fade at least what the test cuts"
    );
    assert!(faded < none, "the sampled depth hid nothing");

    let mut sheet = vec![0u8; CELL_W as usize * 3 * CELL_H as usize * 4];
    for (index, cell) in cells.iter().enumerate() {
        for y in 0..CELL_H as usize {
            let from = y * CELL_W as usize * 4;
            let to = (y * CELL_W as usize * 3 + index * CELL_W as usize) * 4;
            sheet[to..to + CELL_W as usize * 4]
                .copy_from_slice(&cell[from..from + CELL_W as usize * 4]);
        }
    }
    let directory = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join("vfx");
    std::fs::create_dir_all(&directory)?;
    std::fs::write(directory.join("soft.png"), png(CELL_W * 3, CELL_H, &sheet))?;
    Ok(())
}

/// The same effects through the general frame path: mesh chunks in a
/// depth-writing pass, then ribbons and quads in a pass that tests
/// against that depth read-only and samples it for the soft fade —
/// the shape a scene renderer's opaque and transparent phases have.
#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "a test writing its picture beside the build output is not the crate touching the filesystem"
)]
fn the_general_frame_path_draws_effects_against_scene_depth()
-> Result<(), Box<dyn std::error::Error>> {
    use renew_particles::{EffectDrawer, FrameDepth};
    use renew_rhi::{
        ColorTarget, DepthTarget, DrawList, Format, Frame, FramePass, ImageDesc, Target,
    };
    let device = match Device::new(&DeviceDesc {
        app_name: "renew-particles-frame-path",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => device,
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            return Ok(());
        }
        Err(error) => return Err(error.into()),
    };
    let extent = Extent {
        width: CELL_W * 2,
        height: CELL_H * 2,
    };
    let mut target = device.create_offscreen_target(extent)?;
    let depth = device.create_image(&ImageDesc::render_target(Format::Depth32Float, extent))?;
    let atlas = library::atlas();
    let mut drawer = EffectDrawer::new(
        &device,
        target.surface_format(),
        // Built knowing only the depth format, as a host is before its
        // first frame; the image arrives below.
        FrameDepth::Test(Format::Depth32Float),
        &PackLimits::default(),
        &[AtlasDesc::new(
            Extent {
                width: library::ATLAS_SIZE,
                height: library::ATLAS_SIZE,
            },
            &atlas,
        )],
        vec![device.create_mesh(&renew_rhi::MeshDesc::new(
            &library::chunk_vertices(),
            renew_rhi::builtin::MESH_STRIDE,
            &library::chunk_indices(),
        ))?],
    )?;

    drawer.set_scene_depth(&device, &depth)?;

    let floor = |_: f32, _: f32| 0.0;
    let environment = Environment {
        ground: Some(&floor),
        ..Environment::default()
    };
    let mut fire = EffectInstance::new(&library::fire(), Seed::from_u64(5));
    fire.teleport(Vec3::new(-1.4, 0.0, 0.0), Quat::IDENTITY);
    let mut debris = EffectInstance::new(&library::debris(), Seed::from_u64(6));
    debris.teleport(Vec3::new(1.2, 0.0, 0.0), Quat::IDENTITY);
    for _ in 0..42 {
        fire.update(DT, &environment);
        debris.update(DT, &environment);
    }
    let ground = ground();
    let view = ViewParams::look_at(
        Vec3::new(0.0, 1.6, 6.0),
        Vec3::new(0.0, 1.0, 0.0),
        0.8,
        0.1,
        200.0,
        [extent.width as f32, extent.height as f32],
    );

    // A second view of the same moment, from above, in the right half
    // of the target: two views share the frame's streams.
    let half = [extent.width as f32 * 0.5, extent.height as f32];
    let full = [extent.width as f32, extent.height as f32];
    // Each view's projection takes the half's aspect, while scene depth
    // is sampled over the whole target.
    let split = |eye: Vec3, target: Vec3| ViewParams {
        target_size: full,
        ..ViewParams::look_at(eye, target, 0.8, 0.1, 200.0, half)
    };
    let front = split(view.camera_position, Vec3::new(0.0, 1.0, 0.0));
    let above = split(Vec3::new(0.0, 9.0, 0.5), Vec3::ZERO);
    let viewports = [
        renew_rhi::Viewport::new(0.0, 0.0, half[0], half[1]),
        renew_rhi::Viewport::new(half[0], 0.0, half[0], half[1]),
    ];

    let mut pixels = vec![0u8; target.byte_len()];
    // Twice: the second frame reuses every stream and bind group.
    for _ in 0..2 {
        drawer.begin_frame();
        let mut solid = DrawList::new();
        let mut blended = DrawList::new();
        for (camera, viewport) in [front, above].iter().zip(viewports) {
            drawer.begin(camera);
            drawer.add_ribbon(&ground);
            drawer.add_instance(&fire);
            drawer.add_instance(&debris);
            drawer.flush();
            let stats = drawer.stats();
            assert!(stats.particles > 50 && stats.dropped == 0, "{stats:?}");
            drawer.for_each_mesh_draw(|draw| solid.push(draw.viewport(viewport)));
            drawer.for_each_draw(|draw| blended.push(draw.viewport(viewport)));
        }
        assert_eq!(solid.len(), 2, "one mesh batch per view");
        assert_eq!(
            blended.len(),
            4,
            "the layer's ribbons and its quads, per view"
        );
        let mut writes = Vec::new();
        drawer.for_each_write(|write| writes.push(write));
        let passes = [
            FramePass::new(&[ColorTarget::clear(
                Target::Surface,
                Color::new(0.012, 0.016, 0.03, 1.0),
            )])
            .depth(DepthTarget::clear(&depth, 0.0))
            .draws(&solid),
            FramePass::new(&[ColorTarget::load(Target::Surface)])
                .depth(DepthTarget::read_only(&depth))
                .draws(&blended),
        ];
        target.render_frame(&Frame {
            writes: &writes,
            passes: &passes,
        })?;
        target.read_back_into(&mut pixels);
    }
    let report = device.validation_report();
    assert_eq!(
        report.errors, 0,
        "validation errors: {:?}",
        report.first_messages
    );
    // Flames are the only strongly red-over-blue thing in the picture.
    let fiery = pixels
        .chunks_exact(4)
        .filter(|pixel| pixel[0] > 200 && pixel[2] < 140)
        .count();
    assert!(fiery > 200, "no fire in the picture: {fiery} fiery pixels");
    // And in both halves: the second view's draws read their own bytes.
    let width = extent.width as usize;
    let fiery_right = pixels
        .chunks_exact(4)
        .enumerate()
        .filter(|(index, pixel)| index % width >= width / 2 && pixel[0] > 200 && pixel[2] < 140)
        .count();
    assert!(
        fiery_right > 20 && fiery_right < fiery,
        "views: {fiery_right} of {fiery} on the right"
    );

    let directory = std::env::var_os("CARGO_TARGET_DIR")
        .map_or_else(std::env::temp_dir, std::path::PathBuf::from)
        .join("vfx");
    std::fs::create_dir_all(&directory)?;
    std::fs::write(
        directory.join("frame_path.png"),
        png(extent.width, extent.height, &pixels),
    )?;
    Ok(())
}
