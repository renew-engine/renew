//! What the packer writes for a view: draw order, buffer limits, culling
//! and where records are dropped; plus the ribbon pool's hand-out rules
//! and the effect player's and instance's controls.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::float_cmp,
    clippy::chunks_exact_to_as_chunks,
    clippy::many_single_char_names,
    clippy::assertions_on_constants,
    reason = "test arithmetic over small counts, and scenarios written out in full"
)]

use renew_math::{Quat, Vec3};
use renew_particles::{
    BILLBOARD_STRIDE, Burst, DrawDesc, Effect, EffectInstance, EffectPlayer, EmitterDesc,
    EmitterInstance, Environment, InitDesc, MESH_STRIDE, MinMaxCurve, PackLimits, Packer, PlayMode,
    RIBBON_STRIDE, RenderMode, Ribbon, RibbonDesc, RibbonPool, RibbonStyle, Seed, SimulationSpace,
    SortMode, SpawnDesc, StopMode, TrailDesc, ViewParams,
};

const DT: f32 = 1.0 / 60.0;

fn seed() -> Seed {
    Seed::from_u64(3)
}

fn still() -> Environment<'static> {
    Environment {
        gravity: Vec3::ZERO,
        ..Environment::default()
    }
}

fn view() -> ViewParams {
    ViewParams::look_at(
        Vec3::new(0.0, 0.0, 20.0),
        Vec3::ZERO,
        1.0,
        0.1,
        500.0,
        [640.0, 480.0],
    )
}

fn base(draw: DrawDesc) -> EmitterDesc {
    EmitterDesc {
        capacity: 256,
        looping: true,
        duration: 10.0,
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(10.0),
            speed: MinMaxCurve::Constant(0.0),
            ..InitDesc::default()
        },
        render: draw,
        ..EmitterDesc::default()
    }
}

/// The x of each billboard record in the buffer, in draw order.
fn xs(packer: &Packer) -> Vec<f32> {
    let (bytes, count) = packer.billboards(0);
    assert_eq!(bytes.len(), count as usize * BILLBOARD_STRIDE);
    bytes
        .chunks_exact(BILLBOARD_STRIDE)
        .map(|record| f32::from_ne_bytes([record[0], record[1], record[2], record[3]]))
        .collect()
}

/// Particles at x = 0, 1, 2 (and z = 0, 5, 10: nearer the camera has
/// the larger z), spawned a step apart so they differ in age: x = 0 is
/// the oldest.
fn three(sort: SortMode, local: bool) -> EmitterInstance {
    let mut desc = base(DrawDesc {
        sort,
        ..DrawDesc::default()
    });
    if local {
        desc.space = SimulationSpace::Local;
    }
    let mut emitter = EmitterInstance::new(&desc, seed());
    for (x, z) in [(0.0, 0.0), (1.0, 5.0), (2.0, 10.0)] {
        emitter.emit_at(Vec3::new(x, 0.0, z), Vec3::ZERO, 1);
        for _ in 0..5 {
            emitter.update(DT, &still());
        }
    }
    emitter
}

fn pack(emitter: &EmitterInstance) -> Vec<f32> {
    let mut packer = Packer::new(&PackLimits::default());
    packer.begin(&view());
    packer.add_emitter(emitter);
    xs(&packer)
}

#[test]
fn particles_are_drawn_in_the_order_the_sort_mode_asks_for() {
    // Farthest first: the camera looks down -z from z = 20, so x = 0
    // (z = 0) is farthest.
    assert_eq!(pack(&three(SortMode::ByDistance, false)), [0.0, 1.0, 2.0]);
    // Oldest first, youngest first.
    assert_eq!(pack(&three(SortMode::OldestFirst, false)), [0.0, 1.0, 2.0]);
    assert_eq!(
        pack(&three(SortMode::YoungestFirst, false)),
        [2.0, 1.0, 0.0]
    );
    // Unsorted keeps the pool's order.
    assert_eq!(pack(&three(SortMode::None, false)), [0.0, 1.0, 2.0]);
}

#[test]
fn a_local_space_pool_is_sorted_and_written_in_the_world() {
    let mut desc = base(DrawDesc {
        sort: SortMode::ByDistance,
        ..DrawDesc::default()
    });
    desc.space = SimulationSpace::Local;
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.set_transform(
        Vec3::new(10.0, 0.0, 0.0),
        Quat::from_axis_angle(Vec3::Y, core::f32::consts::FRAC_PI_2),
    );
    emitter.emit_at(Vec3::new(10.0, 0.0, 5.0), Vec3::ZERO, 1);
    emitter.emit_at(Vec3::new(10.0, 0.0, -5.0), Vec3::ZERO, 1);
    emitter.update(DT, &still());
    let mut packer = Packer::new(&PackLimits::default());
    packer.begin(&view());
    packer.add_emitter(&emitter);
    let (bytes, count) = packer.billboards(0);
    assert_eq!(count, 2);
    let z = |record: &[u8]| f32::from_ne_bytes([record[8], record[9], record[10], record[11]]);
    let zs: Vec<f32> = bytes.chunks_exact(BILLBOARD_STRIDE).map(z).collect();
    assert!(zs[0] < zs[1], "farthest (most negative z) first: {zs:?}");
    assert!((zs[0] + 5.0).abs() < 1e-3 && (zs[1] - 5.0).abs() < 1e-3);
}

#[test]
fn stretched_and_flipbook_particles_are_packed_with_their_motion() {
    let mut desc = base(DrawDesc {
        mode: RenderMode::Stretched {
            speed_scale: 0.5,
            length_scale: 1.0,
        },
        flipbook: Some(renew_particles::Flipbook {
            columns: 2,
            rows: 2,
            frames: 4,
            cycles: 2.0,
            fps: 1.0,
            random_start: true,
            blend: true,
        }),
        ..DrawDesc::default()
    });
    desc.space = SimulationSpace::Local;
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.emit_at(Vec3::ZERO, Vec3::new(0.0, 4.0, 0.0), 1);
    emitter.emit_at(Vec3::new(1.0, 0.0, 0.0), Vec3::ZERO, 1);
    emitter.update(DT, &still());
    let mut packer = Packer::new(&PackLimits::default());
    packer.begin(&view());
    packer.add_emitter(&emitter);
    let (bytes, count) = packer.billboards(0);
    assert_eq!(count, 2);
    assert_eq!(bytes.len(), 2 * BILLBOARD_STRIDE);
    assert!(
        bytes
            .chunks_exact(4)
            .all(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]).is_finite())
    );
}

#[test]
fn what_does_not_fit_a_buffer_is_counted_as_dropped() {
    let limits = PackLimits {
        billboards: 2,
        ..PackLimits::default()
    };
    let mut packer = Packer::new(&limits);
    packer.begin(&view());
    packer.add_emitter(&three(SortMode::ByDistance, false));
    assert_eq!(packer.stats().particles, 2);
    assert_eq!(packer.stats().dropped, 1);
    // The nearest survive: the farthest is the one lost.
    assert_eq!(xs(&packer), [1.0, 2.0]);
    // A layer nobody allocated drops the lot.
    let off_layer = {
        let mut desc = base(DrawDesc {
            layer: 7,
            ..DrawDesc::default()
        });
        desc.init.size = MinMaxCurve::Constant(0.1);
        let mut emitter = EmitterInstance::new(&desc, seed());
        emitter.emit(3);
        emitter.update(DT, &still());
        emitter
    };
    let mut packer = Packer::new(&PackLimits::default());
    packer.begin(&view());
    packer.add_emitter(&off_layer);
    assert_eq!(packer.stats().dropped, 3);
    assert_eq!(packer.billboards(7), (&[][..], 0));
    assert_eq!(packer.ribbon_segments(9), (&[][..], 0));
    assert_eq!(packer.mesh_instances(9), (&[][..], 0));
}

#[test]
fn mesh_particles_fill_their_own_buffer_and_overflow_is_counted() {
    let mut desc = base(DrawDesc {
        mode: RenderMode::Mesh { mesh: 0 },
        ..DrawDesc::default()
    });
    desc.space = SimulationSpace::Local;
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.emit(5);
    emitter.update(DT, &still());
    let limits = PackLimits {
        meshes: 1,
        mesh_instances: 3,
        ..PackLimits::default()
    };
    let mut packer = Packer::new(&limits);
    packer.begin(&view());
    packer.add_emitter(&emitter);
    let (bytes, count) = packer.mesh_instances(0);
    assert_eq!((count, bytes.len()), (3, 3 * MESH_STRIDE));
    assert_eq!(packer.stats().dropped, 2);
    // A mesh nobody allocated drops the lot.
    let mut other = base(DrawDesc {
        mode: RenderMode::Mesh { mesh: 4 },
        ..DrawDesc::default()
    });
    other.capacity = 8;
    let mut emitter = EmitterInstance::new(&other, seed());
    emitter.emit(2);
    emitter.update(DT, &still());
    let mut packer = Packer::new(&limits);
    packer.begin(&view());
    packer.add_emitter(&emitter);
    assert_eq!(packer.stats().dropped, 2);
    // Particles with no mode draw nothing and are not dropped.
    let mut none = base(DrawDesc {
        mode: RenderMode::None,
        ..DrawDesc::default()
    });
    none.capacity = 8;
    let mut emitter = EmitterInstance::new(&none, seed());
    emitter.emit(2);
    emitter.update(DT, &still());
    let mut packer = Packer::new(&limits);
    packer.begin(&view());
    packer.add_emitter(&emitter);
    assert_eq!(packer.stats(), renew_particles::PackStats::default());
}

fn strip_desc(layer: u32) -> RibbonDesc {
    RibbonDesc {
        max_points: 16,
        lifetime: 5.0,
        min_vertex_distance: 0.5,
        width: 1.0,
        style: RibbonStyle {
            layer,
            uv: renew_particles::RibbonUv::Tile { length: 2.0 },
            ..RibbonStyle::default()
        },
        ..RibbonDesc::default()
    }
}

fn laid(desc: &RibbonDesc, points: u32) -> Ribbon {
    let mut ribbon = Ribbon::new(desc);
    for i in 0..points {
        ribbon.push(Vec3::new(i as f32, 0.0, 0.0));
    }
    ribbon
}

#[test]
fn ribbon_segments_are_packed_per_layer_and_overflow_is_counted() {
    let limits = PackLimits {
        layers: 2,
        ribbon_segments: 3,
        ..PackLimits::default()
    };
    let mut packer = Packer::new(&limits);
    packer.begin(&view());
    packer.add_ribbon(&Ribbon::new(&strip_desc(0)));
    assert_eq!(
        packer.stats().ribbon_segments,
        0,
        "an empty ribbon writes nothing"
    );
    packer.add_ribbon(&laid(&strip_desc(0), 6));
    assert_eq!(packer.stats().ribbon_segments, 3);
    assert_eq!(packer.stats().dropped, 2);
    let (bytes, count) = packer.ribbon_segments(0);
    assert_eq!((count, bytes.len()), (3, 3 * RIBBON_STRIDE));
    // A layer that does not exist drops its segments.
    packer.add_ribbon(&laid(&strip_desc(5), 3));
    assert!(
        packer.stats().dropped > 2,
        "a missing layer drops its segments"
    );
    assert_eq!(packer.stats().ribbon_segments, 3);
    // A pool packs each of its ribbons.
    let mut pool = RibbonPool::new(&strip_desc(1), 2);
    let a = pool.acquire().unwrap();
    for i in 0..3 {
        pool.get_mut(a).unwrap().push(Vec3::new(i as f32, 1.0, 0.0));
    }
    packer.add_ribbon_pool(&pool);
    assert_eq!(packer.ribbon_segments(1).1, 2);
}

#[test]
fn trails_are_packed_with_their_emitter() {
    let mut desc = base(DrawDesc::default());
    desc.init.speed = MinMaxCurve::Constant(3.0);
    desc.trail = Some(TrailDesc {
        min_vertex_distance: 0.05,
        ..TrailDesc::default()
    });
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.emit(2);
    for _ in 0..30 {
        emitter.update(DT, &still());
    }
    let mut packer = Packer::new(&PackLimits::default());
    packer.begin(&view());
    packer.add_emitter(&emitter);
    assert!(packer.stats().ribbon_segments > 4);
    assert_eq!(packer.stats().particles, 2);
}

#[test]
fn emitters_out_of_view_or_empty_are_skipped() {
    let mut desc = base(DrawDesc::default());
    desc.shape_offset = [1000.0, 0.0, 0.0];
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.emit(2);
    emitter.update(DT, &still());
    let mut packer = Packer::new(&PackLimits::default());
    packer.begin(&view());
    packer.add_emitter(&emitter);
    assert_eq!(packer.stats().emitters_culled, 1);
    assert_eq!(packer.stats().particles, 0);
    let empty = EmitterInstance::new(&base(DrawDesc::default()), seed());
    packer.add_emitter(&empty);
    assert_eq!(packer.stats().emitters_culled, 1);
}

fn spray(at: Vec3, count: u32) -> Effect {
    let mut desc = base(DrawDesc::default());
    desc.looping = false;
    desc.duration = 5.0;
    desc.spawn = SpawnDesc {
        bursts: vec![Burst::once(0.0, count)],
        ..SpawnDesc::default()
    };
    desc.shape_offset = [at.x, at.y, at.z];
    Effect {
        name: "spray".to_owned(),
        emitters: vec![desc],
        ribbons: vec![renew_particles::EffectRibbon {
            desc: strip_desc(0),
            offset: [0.0, 0.5, 0.0],
        }],
    }
}

#[test]
fn a_player_whose_buffer_fills_keeps_the_nearest_instances_whole() {
    let mut player = EffectPlayer::new(seed());
    let far_id = player.register(&spray(Vec3::new(-3.0, 0.0, 0.0), 6));
    let near_id = player.register(&spray(Vec3::new(3.0, 0.0, 0.0), 6));
    let far = player
        .spawn(
            far_id,
            Vec3::new(0.0, 0.0, -50.0),
            Quat::IDENTITY,
            PlayMode::OneShot,
        )
        .unwrap();
    let near = player
        .spawn(
            near_id,
            Vec3::new(0.0, 0.0, 10.0),
            Quat::IDENTITY,
            PlayMode::OneShot,
        )
        .unwrap();
    for _ in 0..3 {
        player.update(DT, &still());
    }
    assert_eq!(player.active(), 2);
    assert_eq!(player.live_particles(), 12);
    let limits = PackLimits {
        billboards: 8,
        ..PackLimits::default()
    };
    let mut packer = Packer::new(&limits);
    packer.begin(&view());
    packer.add_player(&player);
    let stats = packer.stats();
    assert_eq!(stats.particles, 8);
    assert_eq!(stats.dropped, 4);
    // The near instance (x = 3) is whole and drawn after the far one.
    let positions = xs(&packer);
    assert_eq!(
        positions.iter().filter(|x| (**x - 3.0).abs() < 0.1).count(),
        6
    );
    assert_eq!(
        positions.iter().filter(|x| (**x + 3.0).abs() < 0.1).count(),
        2
    );
    let last = positions.last().copied().unwrap();
    assert!(
        (last - 3.0).abs() < 0.1,
        "nearer is drawn later: {positions:?}"
    );
    // With room for everything the player packs in one go.
    let mut roomy = Packer::new(&PackLimits::default());
    roomy.begin(&view());
    roomy.add_player(&player);
    assert_eq!(roomy.stats().dropped, 0);
    assert_eq!(roomy.stats().particles, 12);
    assert!(player.get(far).is_some() && player.get(near).is_some());
}

#[test]
fn a_player_hands_out_slots_and_refuses_stale_handles() {
    let mut player = EffectPlayer::new(seed());
    let id = player.register(&spray(Vec3::ZERO, 2));
    player.reserve(id, 2);
    assert_eq!(player.active(), 0);
    let a = player
        .spawn(id, Vec3::ZERO, Quat::IDENTITY, PlayMode::Loop)
        .unwrap();
    assert_eq!(player.active(), 1);
    assert!(player.get_mut(a).is_some());
    assert!(player.stop(a, StopMode::Clear));
    assert!(player.release(a));
    assert!(player.get(a).is_none(), "the handle is stale once released");
    assert!(!player.release(a));
    assert!(!player.stop(a, StopMode::Emitting));
    assert!(player.get_mut(a).is_none());
    // The slot is reused by the next spawn, under a new generation.
    let b = player
        .spawn(id, Vec3::ZERO, Quat::IDENTITY, PlayMode::OneShot)
        .unwrap();
    assert_ne!(a, b);
    assert!(player.get(a).is_none());
    // Spawns that cannot be honoured.
    assert!(
        player
            .spawn(
                id,
                Vec3::new(f32::NAN, 0.0, 0.0),
                Quat::IDENTITY,
                PlayMode::OneShot
            )
            .is_none()
    );
    let other = EffectPlayer::new(seed()).register(&spray(Vec3::ZERO, 1));
    let mut empty = EffectPlayer::new(seed());
    assert!(
        empty
            .spawn(other, Vec3::ZERO, Quat::IDENTITY, PlayMode::OneShot)
            .is_none()
    );
    empty.reserve(other, 3);
    assert_eq!(empty.active(), 0);
    // A rotation that is not finite is replaced by none.
    let c = player
        .spawn(
            id,
            Vec3::ZERO,
            Quat::new(f32::NAN, 0.0, 0.0, 1.0),
            PlayMode::OneShot,
        )
        .unwrap();
    assert!(player.get(c).is_some());
    // Aimed spawns.
    let d = player
        .spawn_along(id, Vec3::ZERO, Vec3::X, PlayMode::OneShot)
        .unwrap();
    let e = player
        .spawn_along(id, Vec3::ZERO, Vec3::ZERO, PlayMode::OneShot)
        .unwrap();
    assert!(player.get(d).is_some() && player.get(e).is_some());
    assert_eq!(player.instances().count() as u32, player.active());
}

#[test]
fn a_finished_instance_frees_its_slot() {
    let mut player = EffectPlayer::new(seed());
    let mut effect = spray(Vec3::ZERO, 3);
    effect.emitters[0].duration = 0.1;
    effect.emitters[0].init.lifetime = MinMaxCurve::Constant(0.1);
    effect.ribbons.clear();
    let id = player.register(&effect);
    let handle = player
        .spawn(id, Vec3::ZERO, Quat::IDENTITY, PlayMode::OneShot)
        .unwrap();
    for _ in 0..60 {
        player.update(DT, &still());
    }
    assert_eq!(player.active(), 0);
    assert!(player.get(handle).is_none());
}

#[test]
fn an_instance_can_be_paused_rewound_scaled_and_restarted() {
    let mut effect = spray(Vec3::ZERO, 4);
    effect.emitters[0].looping = false;
    let mut instance = EffectInstance::new(&effect, seed());
    assert!(instance.is_playing());
    instance.pause();
    instance.update(0.5, &still());
    assert_eq!(instance.time(), 0.0, "a paused instance does not advance");
    instance.play();
    instance.set_time_scale(2.0);
    instance.update(0.5, &still());
    assert!((instance.time() - 1.0).abs() < 1e-3);
    instance.set_time_scale(f32::NAN);
    instance.update(0.5, &still());
    assert!(
        (instance.time() - 1.5).abs() < 1e-3,
        "a bad scale reads as one"
    );
    instance.set_time_scale(-1.0);
    let before = instance.time();
    instance.update(0.5, &still());
    assert_eq!(instance.time(), before, "negative time scale freezes it");
    instance.set_time_scale(1.0);
    instance.set_emission_scale(0.0);
    instance.set_tint([0.0, 1.0, 0.0, 1.0]);
    instance.set_scale(2.0);
    instance.set_scale(f32::NAN);
    // Stopping, then playing again, begins the timeline anew.
    instance.stop(StopMode::Emitting);
    assert!(!instance.is_playing());
    instance.play();
    assert!(instance.is_playing());
    assert_eq!(instance.time(), 0.0);
    assert!(instance.emitter_mut(0).is_some());
    assert!(instance.emitter_mut(9).is_none());
    instance.teleport(Vec3::new(5.0, 0.0, 0.0), Quat::IDENTITY);
    assert_eq!(instance.position(), Vec3::new(5.0, 0.0, 0.0));
    instance.set_transform(Vec3::new(f32::NAN, 0.0, 0.0), Quat::IDENTITY);
    instance.teleport(Vec3::new(f32::NAN, 0.0, 0.0), Quat::IDENTITY);
    assert_eq!(instance.position(), Vec3::new(5.0, 0.0, 0.0));
    instance.restart(Seed::from_u64(9));
    assert_eq!(instance.time(), 0.0);
    assert!(instance.bounds().is_none() || instance.live_particles() > 0);
}

#[test]
fn a_looping_instance_wraps_its_timeline() {
    let mut effect = spray(Vec3::ZERO, 2);
    effect.emitters[0].duration = 0.2;
    effect.emitters[0].init.lifetime = MinMaxCurve::Constant(0.05);
    effect.ribbons.clear();
    let mut instance = EffectInstance::new(&effect, seed());
    instance.set_looping(true);
    for _ in 0..60 {
        instance.update(DT, &still());
    }
    assert!(instance.is_playing());
    assert!(instance.time() < 0.25, "{}", instance.time());
    assert!(instance.is_alive());
    // A one-shot with a ribbon stops laying it when the timeline ends.
    let mut shot = spray(Vec3::ZERO, 2);
    shot.emitters[0].duration = 0.1;
    let mut instance = EffectInstance::new(&shot, seed());
    for _ in 0..30 {
        instance.update(DT, &still());
    }
    assert!(!instance.is_playing());
    // Dropping an emitterless effect never ends.
    let mut nothing = EffectInstance::new(&Effect::default(), seed());
    nothing.update(DT, &still());
    assert!(nothing.is_playing());
}

#[test]
fn a_ribbon_pool_recycles_fading_ribbons_and_refuses_stale_handles() {
    let mut pool = RibbonPool::new(&strip_desc(0), 2);
    let a = pool.acquire().unwrap();
    let b = pool.acquire().unwrap();
    assert!(pool.acquire().is_none(), "both are held");
    for i in 0..4 {
        pool.get_mut(a).unwrap().push(Vec3::new(i as f32, 0.0, 0.0));
    }
    pool.get_mut(b).unwrap().push(Vec3::ZERO);
    assert!(pool.release(a));
    assert!(pool.release(b));
    assert!(!pool.release(a), "already released");
    assert!(pool.get_mut(a).is_none());
    assert_eq!(pool.in_use(), 2);
    // With nothing free, the fading ribbon with the fewest points goes.
    let c = pool.acquire().unwrap();
    assert!(pool.get_mut(c).is_some());
    assert!(
        pool.get_mut(b).is_none(),
        "b was the smaller, so b was recycled"
    );
    assert!(pool.get_mut(a).is_none());
    // A handle from a bigger pool names no slot here.
    let mut bigger = RibbonPool::new(&strip_desc(0), 5);
    let foreign = (0..5).map(|_| bigger.acquire().unwrap()).last().unwrap();
    assert!(!pool.release(foreign));
    assert!(pool.get_mut(foreign).is_none());
    // Faded ribbons free themselves.
    pool.release(c);
    for _ in 0..20 {
        pool.update(1.0);
    }
    assert_eq!(pool.in_use(), 0);
    assert_eq!(pool.ribbons().count(), 0);
    assert!(!pool.release(c), "a freed slot cannot be released again");
}

#[test]
fn a_ribbons_age_follows_its_lifetime() {
    let mut ribbon = Ribbon::new(&strip_desc(0));
    ribbon.push(Vec3::ZERO);
    ribbon.update(2.5);
    let point = *ribbon.points().next().unwrap();
    assert!((ribbon.age_of(&point) - 0.5).abs() < 1e-5);
    ribbon.update(100.0);
    assert!(ribbon.is_empty() || ribbon.age_of(&point) == 1.0);
    // A normal that is not finite is read as zero, and a pushed point
    // that is not finite is ignored.
    let mut ribbon = Ribbon::new(&strip_desc(0));
    ribbon.push_with(
        Vec3::ZERO,
        Vec3::new(f32::NAN, 0.0, 0.0),
        [f32::NAN; 4],
        f32::NAN,
    );
    let held = ribbon.len();
    ribbon.push_with(Vec3::new(f32::NAN, 0.0, 0.0), Vec3::ZERO, [1.0; 4], 1.0);
    assert_eq!(ribbon.len(), held);
    let point = ribbon.points().next().unwrap();
    assert_eq!(point.normal, Vec3::ZERO);
    assert_eq!(point.color, [1.0; 4]);
    assert_eq!(point.width, 1.0);
}

#[test]
fn each_blend_mode_writes_its_own_code() {
    let code = |blend: renew_particles::BlendMode| {
        let mut emitter = EmitterInstance::new(
            &base(DrawDesc {
                blend,
                ..DrawDesc::default()
            }),
            seed(),
        );
        emitter.emit(1);
        emitter.update(DT, &still());
        let mut packer = Packer::new(&PackLimits::default());
        packer.begin(&view());
        packer.add_emitter(&emitter);
        let (bytes, _) = packer.billboards(0);
        let floats: Vec<f32> = bytes
            .chunks_exact(4)
            .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
            .collect();
        // The last four floats are blend, lit, soft distance and the flipbook grid.
        floats[floats.len() - 4]
    };
    assert_eq!(code(renew_particles::BlendMode::Alpha), 0.0);
    assert_eq!(code(renew_particles::BlendMode::Additive), 1.0);
    assert_eq!(code(renew_particles::BlendMode::Premultiplied), 2.0);
}

fn floats_of(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|b| f32::from_ne_bytes([b[0], b[1], b[2], b[3]]))
        .collect()
}

#[test]
fn the_view_block_carries_the_camera_the_texel_size_and_the_soft_flag() {
    let view = view();
    let plain = floats_of(&view.block(false));
    let soft = floats_of(&view.block(true));
    // Camera position is the fourth vector after the matrix.
    let position = &plain[16 + 12..16 + 15];
    assert_eq!(position, [0.0, 0.0, 20.0]);
    let sizes = &plain[16 + 20..16 + 24];
    assert!((sizes[0] - 1.0 / 640.0).abs() < 1e-9 && (sizes[1] - 1.0 / 480.0).abs() < 1e-9);
    assert_eq!(sizes[2], 0.0);
    assert_eq!(soft[16 + 22], 1.0);
    let mut packer = Packer::new(&PackLimits::default());
    packer.begin(&view);
    assert_eq!(packer.view().camera_position, view.camera_position);
}

#[test]
fn flat_and_world_aligned_quads_say_how_they_are_oriented() {
    let orientation = |mode: RenderMode, local: bool| {
        let mut desc = base(DrawDesc {
            mode,
            ..DrawDesc::default()
        });
        if local {
            desc.space = SimulationSpace::Local;
        }
        let mut emitter = EmitterInstance::new(&desc, seed());
        emitter.emit(1);
        emitter.update(DT, &still());
        let mut packer = Packer::new(&PackLimits::default());
        packer.begin(&view());
        packer.add_emitter(&emitter);
        let record = floats_of(packer.billboards(0).0);
        (record[7], [record[12], record[13], record[14]])
    };
    assert_eq!(orientation(RenderMode::Billboard, false).0, 0.0);
    assert_eq!(orientation(RenderMode::Vertical, false).0, 2.0);
    assert_eq!(
        orientation(RenderMode::Horizontal, false),
        (3.0, [0.0, 1.0, 0.0])
    );
    let (code, axis) = orientation(
        RenderMode::WorldAligned {
            normal: [0.0, 0.0, 2.0],
        },
        false,
    );
    assert_eq!((code, axis), (3.0, [0.0, 0.0, 1.0]));
    // An axis of no length falls back to up.
    let (_, axis) = orientation(RenderMode::WorldAligned { normal: [0.0; 3] }, false);
    assert_eq!(axis, [0.0, 1.0, 0.0]);
    // A local emitter's axis is turned with the emitter.
    let (_, axis) = orientation(
        RenderMode::WorldAligned {
            normal: [0.0, 1.0, 0.0],
        },
        true,
    );
    assert_eq!(axis, [0.0, 1.0, 0.0]);
}

#[test]
fn local_space_mesh_particles_are_written_in_the_world() {
    let mut desc = base(DrawDesc {
        mode: RenderMode::Mesh { mesh: 0 },
        ..DrawDesc::default()
    });
    desc.space = SimulationSpace::Local;
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.set_transform(Vec3::new(4.0, 0.0, 0.0), Quat::IDENTITY);
    emitter.emit(1);
    emitter.update(DT, &still());
    let limits = PackLimits {
        meshes: 1,
        ..PackLimits::default()
    };
    let mut packer = Packer::new(&limits);
    packer.begin(&view());
    packer.add_emitter(&emitter);
    let record = floats_of(packer.mesh_instances(0).0);
    assert!((record[0] - 4.0).abs() < 1e-4, "{record:?}");
}

#[test]
fn a_fixed_facing_ribbon_lies_across_its_path_in_its_own_plane() {
    let mut desc = strip_desc(0);
    desc.style.facing = renew_particles::RibbonFacing::Fixed([0.0, 1.0, 0.0]);
    let mut ribbon = laid(&desc, 5);
    let mut rows = Vec::new();
    ribbon.tessellate(Vec3::new(0.0, 10.0, 0.0), &mut rows);
    // Laid against a surface, the strip lies in that surface instead.
    ribbon.break_strip();
    for i in 0..4 {
        ribbon.push_with(Vec3::new(i as f32, 0.0, 3.0), Vec3::Z, [1.0; 4], 1.0);
    }
    let mut against = Vec::new();
    ribbon.tessellate(Vec3::new(0.0, 10.0, 0.0), &mut against);
    assert!(
        against
            .iter()
            .any(|row| row.side.z.abs() < 1e-3 && row.side.length() > 0.1)
    );
    assert!(rows.len() >= 5);
    for row in &rows {
        assert!(
            row.side.y.abs() < 1e-4,
            "stays in the plane: {:?}",
            row.side
        );
        assert!(row.side.length() > 0.1);
    }
}

#[test]
fn a_flat_colour_gradient_is_that_colour_everywhere() {
    let gradient = renew_particles::value::gradient_solid([0.25, 0.5, 0.75, 1.0]);
    for t in [0.0, 0.4, 1.0] {
        let c = gradient.sample_rgba(t);
        assert!((c[0] - 0.25).abs() < 1e-6 && (c[2] - 0.75).abs() < 1e-6);
    }
}

#[test]
fn the_atlas_is_opaque_white_with_coverage_in_alpha() {
    let atlas = renew_particles::library::atlas();
    let size = renew_particles::library::ATLAS_SIZE as usize;
    assert_eq!(atlas.len(), size * size * 4);
    assert!(atlas.chunks_exact(4).all(|p| p[..3] == [255, 255, 255]));
    let alpha = |x: usize, y: usize| atlas[(y * size + x) * 4 + 3];
    // The glow's centre is solid and its corner is clear.
    assert!(alpha(64, 64) > 240);
    assert_eq!(alpha(0, 0), 0);
    // The solid square fills its cell; the flame rows have some coverage.
    assert!(alpha(64, 128 + 64) > 240);
    assert!((256..512).any(|y| (0..size).any(|x| alpha(x, y) > 128)));
}

#[test]
fn a_flipped_rotation_and_a_separate_height_are_honoured() {
    let mut desc = base(DrawDesc::default());
    desc.init.rotation = MinMaxCurve::Constant(1.0);
    desc.init.angular_velocity = MinMaxCurve::Constant(2.0);
    desc.init.flip_rotation = 1.0;
    desc.init.size = MinMaxCurve::Constant(0.5);
    desc.init.size_y = Some(MinMaxCurve::Constant(2.0));
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.emit(1);
    assert_eq!(emitter.rotations()[0], -1.0);
    assert_eq!(emitter.sizes()[0], [0.5, 2.0]);
    emitter.update(0.1, &still());
    assert!(emitter.rotations()[0] < -1.1, "it spins the other way too");
}

#[test]
fn mesh_particles_in_world_space_are_written_where_they_are() {
    let desc = base(DrawDesc {
        mode: RenderMode::Mesh { mesh: 0 },
        ..DrawDesc::default()
    });
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.emit_at(Vec3::new(2.0, 1.0, 0.0), Vec3::ZERO, 1);
    emitter.update(DT, &still());
    let limits = PackLimits {
        meshes: 1,
        ..PackLimits::default()
    };
    let mut packer = Packer::new(&limits);
    packer.begin(&view());
    packer.add_emitter(&emitter);
    let record = floats_of(packer.mesh_instances(0).0);
    assert!((record[0] - 2.0).abs() < 1e-4 && (record[1] - 1.0).abs() < 1e-4);
}
