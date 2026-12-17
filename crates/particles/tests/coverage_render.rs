//! The two renderers' bookkeeping: what each packs, what a full frame
//! stream drops, how many views a frame takes, and the draws handed
//! out. Nothing is rasterised here; the contact sheet owns the picture.
#![cfg(feature = "render")]
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::chunks_exact_to_as_chunks,
    clippy::unwrap_used,
    clippy::panic,
    reason = "image arithmetic over small pixel coordinates, and helpers that build the scene a test then inspects"
)]

use renew_math::{Quat, Vec3};
use renew_particles::{
    AtlasDesc, EffectDrawer, EffectInstance, EffectPlayer, EffectRenderer, Environment, FrameDepth,
    PackLimits, PlayMode, Ribbon, RibbonDesc, RibbonPool, SceneDepth, Seed, ViewParams, library,
};
use renew_rhi::{
    Device, DeviceDesc, DeviceError, Extent, Format, ImageDesc, MeshDesc, TargetFormat, Validation,
};

const DT: f32 = 1.0 / 60.0;

fn device() -> Option<Device> {
    match Device::new(&DeviceDesc {
        app_name: "renew-particles-coverage",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => Some(device),
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            None
        }
        Err(error) => panic!("device: {error}"),
    }
}

fn view() -> ViewParams {
    ViewParams::look_at(
        Vec3::new(0.0, 1.5, 6.0),
        Vec3::new(0.0, 1.0, 0.0),
        0.8,
        0.1,
        200.0,
        [320.0, 240.0],
    )
}

/// Fire and debris, aged until both are drawing: quads, trails or
/// ribbons and mesh particles.
fn scene() -> (EffectInstance, EffectInstance, EffectPlayer) {
    let floor = |_: f32, _: f32| 0.0;
    let environment = Environment {
        ground: Some(&floor),
        ..Environment::default()
    };
    let mut fire = EffectInstance::new(&library::fire(), Seed::from_u64(5));
    fire.teleport(Vec3::new(-1.0, 0.0, 0.0), Quat::IDENTITY);
    let mut debris = EffectInstance::new(&library::debris(), Seed::from_u64(6));
    debris.teleport(Vec3::new(1.0, 0.0, 0.0), Quat::IDENTITY);
    let mut player = EffectPlayer::new(Seed::from_u64(7));
    let id = player.register(&library::sparks());
    let _ = player.spawn(
        id,
        Vec3::new(0.0, 0.5, 0.0),
        Quat::IDENTITY,
        PlayMode::OneShot,
    );
    for _ in 0..30 {
        fire.update(DT, &environment);
        debris.update(DT, &environment);
        player.update(DT, &environment);
    }
    (fire, debris, player)
}

fn ribbons() -> (Ribbon, RibbonPool) {
    let mut ribbon = Ribbon::new(&RibbonDesc::default());
    let mut pool = RibbonPool::new(&RibbonDesc::default(), 1);
    let handle = pool.acquire().unwrap();
    for i in 0..8 {
        let p = Vec3::new(i as f32 * 0.3, 0.2, 0.0);
        ribbon.push(p);
        pool.get_mut(handle).unwrap().push(p);
    }
    (ribbon, pool)
}

fn mesh(device: &Device) -> renew_rhi::Mesh {
    device
        .create_mesh(&MeshDesc::new(
            &library::chunk_vertices(),
            renew_rhi::builtin::MESH_STRIDE,
            &library::chunk_indices(),
        ))
        .unwrap()
}

#[test]
fn the_pass_renderer_packs_everything_it_is_given() {
    let Some(device) = device() else { return };
    let pixels = library::atlas();
    // An authored (display-encoded), nearest-filtered atlas.
    let atlas = AtlasDesc {
        srgb: true,
        linear: false,
        ..AtlasDesc::new(
            Extent {
                width: library::ATLAS_SIZE,
                height: library::ATLAS_SIZE,
            },
            &pixels,
        )
    };
    let mut renderer = EffectRenderer::new(
        &device,
        TargetFormat::Rgba8Srgb,
        SceneDepth::Test,
        &PackLimits::default(),
        &[atlas],
        vec![mesh(&device)],
    )
    .unwrap();
    assert!(format!("{renderer:?}").contains("EffectRenderer"));
    let (fire, debris, player) = scene();
    let (ribbon, pool) = ribbons();
    renderer.begin(&view());
    renderer.add_emitter(&fire.emitters()[0]);
    assert!(renderer.stats().particles > 0);
    let before = renderer.stats().particles;
    renderer.add_player(&player);
    renderer.add_instance(&debris);
    renderer.add_ribbon(&ribbon);
    renderer.add_ribbon_pool(&pool);
    let stats = renderer.stats();
    assert!(stats.particles > before);
    assert!(stats.ribbon_segments >= 12, "{stats:?}");
    assert_eq!(stats.dropped, 0);
    let mut items = 0;
    renderer.for_each_item(|_| items += 1);
    assert!(items >= 3, "quads, ribbons and meshes each draw: {items}");
}

fn drawer(device: &Device, limits: &PackLimits, soft: bool) -> EffectDrawer {
    let pixels = library::atlas();
    let atlas = AtlasDesc {
        srgb: true,
        linear: false,
        ..AtlasDesc::new(
            Extent {
                width: library::ATLAS_SIZE,
                height: library::ATLAS_SIZE,
            },
            &pixels,
        )
    };
    let extent = Extent {
        width: 320,
        height: 240,
    };
    let depth = device
        .create_image(&ImageDesc::render_target(Format::Depth32Float, extent))
        .unwrap();
    let mode = if soft {
        FrameDepth::Soft(Format::Depth32Float, &depth)
    } else {
        FrameDepth::None
    };
    EffectDrawer::new(
        device,
        Format::Rgba8Unorm,
        mode,
        limits,
        &[atlas],
        vec![mesh(device)],
    )
    .unwrap()
}

fn count_draws(drawer: &EffectDrawer) -> (u32, u32, u32) {
    let (mut quads_and_ribbons, mut meshes, mut writes) = (0, 0, 0);
    drawer.for_each_draw(|_| quads_and_ribbons += 1);
    drawer.for_each_mesh_draw(|_| meshes += 1);
    drawer.for_each_write(|_| writes += 1);
    (quads_and_ribbons, meshes, writes)
}

#[test]
fn the_frame_renderer_hands_out_draws_and_writes_for_what_it_packed() {
    let Some(device) = device() else { return };
    let mut drawer = drawer(&device, &PackLimits::default(), true);
    assert!(format!("{drawer:?}").contains("EffectDrawer"));
    let (fire, debris, player) = scene();
    let (ribbon, pool) = ribbons();
    drawer.begin_frame();
    drawer.begin(&view());
    drawer.flush();
    assert_eq!(
        count_draws(&drawer),
        (0, 0, 1),
        "an empty view draws nothing"
    );
    drawer.begin(&view());
    drawer.add_emitter(&fire.emitters()[0]);
    drawer.add_instance(&debris);
    drawer.add_player(&player);
    drawer.add_ribbon(&ribbon);
    drawer.add_ribbon_pool(&pool);
    drawer.flush();
    let (draws, meshes, writes) = count_draws(&drawer);
    assert!(draws >= 2, "quads and ribbons: {draws}");
    assert_eq!(meshes, 1);
    assert!(writes >= 4, "views, ribbons, quads, meshes: {writes}");
    assert_eq!(drawer.stats().dropped, 0);
    // A new frame forgets the old.
    drawer.begin_frame();
    assert_eq!(count_draws(&drawer), (0, 0, 0));
}

#[test]
fn a_frame_stream_that_is_full_drops_what_does_not_fit_and_later_views_get_the_rest() {
    let Some(device) = device() else { return };
    let limits = PackLimits {
        billboards: 4,
        ribbon_segments: 2,
        mesh_instances: 2,
        ..PackLimits::default()
    };
    let mut drawer = drawer(&device, &limits, false);
    let (fire, debris, _) = scene();
    let (ribbon, _) = ribbons();
    drawer.begin_frame();
    for _ in 0..2 {
        drawer.begin(&view());
        drawer.add_instance(&fire);
        drawer.add_instance(&debris);
        drawer.add_ribbon(&ribbon);
        drawer.flush();
    }
    let dropped = drawer.stats().dropped;
    assert!(dropped > 0, "{dropped}");
    // The second view found every stream full and drew nothing of its own.
    let (draws, meshes, _) = count_draws(&drawer);
    assert_eq!((draws, meshes), (0, 0));
}

#[test]
fn a_frame_takes_sixteen_views_and_drops_the_rest() {
    let Some(device) = device() else { return };
    let mut drawer = drawer(&device, &PackLimits::default(), false);
    let (fire, _, _) = scene();
    drawer.begin_frame();
    for index in 0..17 {
        drawer.begin(&view());
        drawer.add_instance(&fire);
        let packed = drawer.stats().particles;
        drawer.flush();
        let (draws, _, _) = count_draws(&drawer);
        if index < 16 {
            assert!(draws > 0, "view {index} draws");
        } else {
            assert_eq!(draws, 0, "the seventeenth view draws nothing");
            assert!(
                drawer.stats().dropped >= packed,
                "and its records are counted as dropped"
            );
        }
    }
}
