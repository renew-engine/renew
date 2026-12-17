//! The effects system end to end, without a device: spawning rules,
//! forces and collision, sub-emitters, replay, pooling, and the cost of
//! a large pool.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::chunks_exact_to_as_chunks,
    reason = "test arithmetic over small counts, and scenarios written out in full"
)]

use renew_math::{Quat, Vec3};
use renew_particles::value::{color, gradient_two, over};
use renew_particles::{
    Burst, Collider, CollisionDesc, Curve, Effect, EffectInstance, EffectPlayer, EmitterDesc,
    EmitterInstance, Environment, ForcesDesc, InitDesc, OverLifetime, PackLimits, Packer, PlayMode,
    Seed, SimulationSpace, SortMode, SpawnDesc, SpawnShape, StopMode, SubEmitter, SubTrigger,
    Turbulence, ViewParams, Wind, library,
};
use renew_particles::{MinMaxCurve, MinMaxGradient};

const DT: f32 = 1.0 / 60.0;

fn steady(rate: f32, lifetime: f32) -> EmitterDesc {
    EmitterDesc {
        capacity: 4096,
        duration: 1.0,
        looping: true,
        spawn: SpawnDesc {
            rate_over_time: MinMaxCurve::Constant(rate),
            ..SpawnDesc::default()
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(lifetime),
            speed: MinMaxCurve::Constant(0.0),
            ..InitDesc::default()
        },
        ..EmitterDesc::default()
    }
}

fn run(emitter: &mut EmitterInstance, seconds: f32) {
    let environment = Environment::default();
    for _ in 0..(seconds / DT).round() as u32 {
        emitter.update(DT, &environment);
    }
}

#[test]
fn rate_over_time_spawns_the_rate_and_a_one_shot_stops_at_its_duration() {
    let mut looping = EmitterInstance::new(&steady(100.0, 100.0), Seed::from_u64(1));
    run(&mut looping, 2.0);
    assert!(
        (199..=201).contains(&looping.live()),
        "live = {}",
        looping.live()
    );

    let mut once = EmitterInstance::new(
        &EmitterDesc {
            looping: false,
            duration: 0.5,
            ..steady(100.0, 100.0)
        },
        Seed::from_u64(1),
    );
    run(&mut once, 2.0);
    assert!((49..=51).contains(&once.live()), "live = {}", once.live());
    assert!(!once.is_emitting());
}

#[test]
fn bursts_repeat_by_cycles_and_intervals_and_start_delay_holds_them_back() {
    let desc = EmitterDesc {
        start_delay: 0.5,
        duration: 2.0,
        spawn: SpawnDesc {
            bursts: vec![Burst {
                time: 0.1,
                count: (5, 5),
                cycles: 3,
                interval: 0.2,
                probability: 1.0,
            }],
            ..SpawnDesc::default()
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(100.0),
            ..InitDesc::default()
        },
        ..EmitterDesc::default()
    };
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(2));
    run(&mut emitter, 0.55);
    assert_eq!(
        emitter.live(),
        0,
        "nothing before the delay and the first burst time"
    );
    run(&mut emitter, 0.1);
    assert_eq!(emitter.live(), 5, "the first batch");
    run(&mut emitter, 2.0);
    assert_eq!(emitter.live(), 15, "three batches and no more");
}

#[test]
fn rate_over_distance_follows_the_emitter_and_spreads_along_its_path() {
    let desc = EmitterDesc {
        spawn: SpawnDesc {
            rate_over_distance: 2.0,
            ..SpawnDesc::default()
        },
        ..steady(0.0, 100.0)
    };
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(3));
    let environment = Environment::default();
    emitter.teleport(Vec3::ZERO, Quat::IDENTITY);
    emitter.update(DT, &environment);
    for step in 1..=10 {
        // One metre per step: far faster than the frame rate resolves.
        emitter.set_transform(Vec3::new(step as f32, 0.0, 0.0), Quat::IDENTITY);
        emitter.update(DT, &environment);
    }
    assert_eq!(emitter.live(), 20, "two per metre over ten metres");
    let mut xs: Vec<f32> = emitter.positions().iter().map(|p| p.x).collect();
    xs.sort_by(f32::total_cmp);
    let widest_gap = xs
        .windows(2)
        .map(|pair| pair[1] - pair[0])
        .fold(0.0, f32::max);
    assert!(
        widest_gap < 0.75,
        "particles bunched at frame positions: gap {widest_gap}"
    );
}

#[test]
fn a_prewarmed_looping_emitter_starts_full() {
    let effect = Effect {
        emitters: vec![EmitterDesc {
            prewarm: true,
            ..steady(50.0, 0.5)
        }],
        ..Effect::default()
    };
    let mut instance = EffectInstance::new(&effect, Seed::from_u64(4));
    instance.update(DT, &Environment::default());
    assert!(
        instance.live_particles() >= 20,
        "live = {}",
        instance.live_particles()
    );
}

#[test]
fn the_same_seed_replays_the_same_particles_and_another_seed_does_not() {
    let play = |seed: u64| {
        let mut instance = EffectInstance::new(&library::fire(), Seed::from_u64(seed));
        let wind = |p: Vec3| Vec3::new(p.y * 0.3, 0.0, 0.1);
        let ground = |_: f32, _: f32| 0.0;
        let environment = Environment {
            wind: Wind::Field(&wind),
            ground: Some(&ground),
            ..Environment::default()
        };
        for _ in 0..120 {
            instance.update(DT, &environment);
        }
        instance
            .emitters()
            .iter()
            .flat_map(|emitter| {
                emitter
                    .positions()
                    .iter()
                    .map(|p| [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()])
            })
            .collect::<Vec<_>>()
    };
    let first = play(7);
    assert!(first.len() > 50);
    assert_eq!(
        first,
        play(7),
        "a replay must reproduce every position bit for bit"
    );
    assert_ne!(
        first,
        play(8),
        "a different seed must give a different picture"
    );
}

#[test]
fn particles_bounce_off_planes_spheres_boxes_and_the_ground() {
    let falling = |collision: CollisionDesc| EmitterDesc {
        spawn: SpawnDesc {
            bursts: vec![Burst::once(0.0, 64)],
            ..SpawnDesc::default()
        },
        shape: SpawnShape::Box {
            half_extents: [2.0, 0.0, 2.0],
            shell: false,
        },
        shape_offset: [0.0, 3.0, 0.0],
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(100.0),
            speed: MinMaxCurve::Constant(0.0),
            size: MinMaxCurve::Constant(0.1),
            ..InitDesc::default()
        },
        forces: ForcesDesc {
            gravity_scale: MinMaxCurve::Constant(1.0),
            ..ForcesDesc::default()
        },
        collision: Some(collision),
        ..EmitterDesc::default()
    };
    // A floor plane, a ball and a box sitting on it.
    let solids = CollisionDesc {
        colliders: vec![
            Collider::Plane {
                normal: [0.0, 1.0, 0.0],
                offset: 0.0,
            },
            Collider::Sphere {
                center: [1.0, 0.5, 0.0],
                radius: 0.6,
            },
            Collider::Box {
                min: [-1.5, 0.0, -0.5],
                max: [-0.5, 1.0, 0.5],
            },
        ],
        bounce: 0.5,
        ..CollisionDesc::default()
    };
    let mut emitter = EmitterInstance::new(&falling(solids), Seed::from_u64(5));
    let environment = Environment::default();
    let mut rose = false;
    for _ in 0..240 {
        emitter.update(DT, &environment);
        rose |= emitter.velocities().iter().any(|v| v.y > 1.0);
        for p in emitter.positions() {
            assert!(p.y > -0.01, "fell through the floor: {p:?}");
            let in_ball = (*p - Vec3::new(1.0, 0.5, 0.0)).length() < 0.6;
            let in_box = p.x > -1.45 && p.x < -0.55 && p.y < 0.95 && p.z.abs() < 0.45;
            assert!(!in_ball && !in_box, "inside a solid: {p:?}");
        }
    }
    assert!(rose, "nothing bounced");

    // The ground callback, with a kill on contact.
    let ground = |x: f32, _: f32| 0.25 * x;
    let slope = Environment {
        ground: Some(&ground),
        ..Environment::default()
    };
    let mut dying = EmitterInstance::new(
        &falling(CollisionDesc {
            kill: true,
            ..CollisionDesc::default()
        }),
        Seed::from_u64(6),
    );
    for _ in 0..240 {
        dying.update(DT, &slope);
    }
    assert_eq!(
        dying.live(),
        0,
        "every particle should have died on the slope"
    );
}

#[test]
fn sub_emitters_fire_on_birth_death_and_collision() {
    let child = |name: &str| EmitterDesc {
        name: name.into(),
        capacity: 512,
        duration: 0.01,
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(100.0),
            speed: MinMaxCurve::Constant(0.0),
            ..InitDesc::default()
        },
        ..EmitterDesc::default()
    };
    let link = |trigger, emitter, count| SubEmitter {
        trigger,
        emitter,
        count,
        probability: 1.0,
        inherit_velocity: 0.0,
        inherit_color: false,
    };
    let effect = Effect {
        name: "family".into(),
        emitters: vec![
            EmitterDesc {
                spawn: SpawnDesc {
                    bursts: vec![Burst::once(0.0, 10)],
                    ..SpawnDesc::default()
                },
                shape_offset: [0.0, 1.0, 0.0],
                init: InitDesc {
                    lifetime: MinMaxCurve::Constant(5.0),
                    speed: MinMaxCurve::Constant(0.0),
                    size: MinMaxCurve::Constant(0.01),
                    ..InitDesc::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(1.0),
                    ..ForcesDesc::default()
                },
                collision: Some(CollisionDesc {
                    bounce: 0.0,
                    dampen: 1.0,
                    ..CollisionDesc::default()
                }),
                sub_emitters: vec![
                    link(SubTrigger::Birth, 1, 1),
                    link(SubTrigger::Collision, 2, 2),
                    link(SubTrigger::Death, 3, 3),
                ],
                ..EmitterDesc::default()
            },
            child("born"),
            child("hit"),
            child("died"),
        ],
        ribbons: Vec::new(),
    };
    let mut instance = EffectInstance::new(&effect, Seed::from_u64(9));
    let ground = |_: f32, _: f32| 0.0;
    let environment = Environment {
        ground: Some(&ground),
        ..Environment::default()
    };
    for _ in 0..(6.0 / DT) as u32 {
        instance.update(DT, &environment);
    }
    let live: Vec<u32> = instance
        .emitters()
        .iter()
        .map(EmitterInstance::live)
        .collect();
    assert_eq!(
        live,
        vec![0, 10, 20, 30],
        "parents gone; one per birth, two per hit, three per death"
    );
    // Children appear where their parents were: hits and deaths on the ground.
    assert!(
        instance.emitters()[2]
            .positions()
            .iter()
            .all(|p| p.y.abs() < 0.05)
    );
}

#[test]
fn forces_do_what_they_say() {
    let one = |forces: ForcesDesc, over_life: OverLifetime| {
        let desc = EmitterDesc {
            spawn: SpawnDesc {
                bursts: vec![Burst::once(0.0, 32)],
                ..SpawnDesc::default()
            },
            shape: SpawnShape::Sphere {
                radius: 1.0,
                thickness: 0.0,
            },
            init: InitDesc {
                lifetime: MinMaxCurve::Constant(10.0),
                speed: MinMaxCurve::Constant(2.0),
                ..InitDesc::default()
            },
            forces,
            over_life,
            ..EmitterDesc::default()
        };
        let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(11));
        run(&mut emitter, 2.0);
        emitter
    };
    let mean_radius = |emitter: &EmitterInstance| {
        emitter.positions().iter().map(|p| p.length()).sum::<f32>() / emitter.live() as f32
    };
    let free = one(ForcesDesc::default(), OverLifetime::default());
    assert!(
        (mean_radius(&free) - 5.0).abs() < 0.1,
        "free flight: {}",
        mean_radius(&free)
    );

    let dragged = one(
        ForcesDesc {
            drag: 3.0,
            ..ForcesDesc::default()
        },
        OverLifetime::default(),
    );
    assert!(
        mean_radius(&dragged) < 2.0,
        "drag: {}",
        mean_radius(&dragged)
    );

    let limited = one(
        ForcesDesc {
            speed_limit: Some(renew_particles::SpeedLimit {
                limit: MinMaxCurve::Constant(0.5),
                dampen: 1.0,
            }),
            ..ForcesDesc::default()
        },
        OverLifetime::default(),
    );
    assert!(
        limited.velocities().iter().all(|v| v.length() < 0.51),
        "speed limit"
    );

    let pulled = one(
        ForcesDesc {
            attractors: vec![renew_particles::Attractor {
                strength: 6.0,
                kill_radius: 0.2,
                ..renew_particles::Attractor::default()
            }],
            ..ForcesDesc::default()
        },
        OverLifetime::default(),
    );
    assert!(
        pulled.live() < 32 || mean_radius(&pulled) < 4.0,
        "attractor"
    );

    let swirled = one(
        ForcesDesc {
            turbulence: Some(Turbulence {
                strength: 5.0,
                ..Turbulence::default()
            }),
            ..ForcesDesc::default()
        },
        OverLifetime::default(),
    );
    let moved = swirled
        .positions()
        .iter()
        .zip(free.positions())
        .map(|(a, b)| (*a - *b).length())
        .sum::<f32>();
    assert!(
        moved > 5.0,
        "turbulence moved particles by only {moved} in total"
    );

    let shrunk = one(
        ForcesDesc::default(),
        OverLifetime {
            size: Some(over(Curve::linear(0.0, 1.0, 1.0, 0.0))),
            alpha: Some(over(Curve::linear(0.0, 1.0, 1.0, 0.0))),
            ..OverLifetime::default()
        },
    );
    // Two of ten seconds lived: 80 % of size and alpha left.
    assert!(shrunk.sizes().iter().all(|s| (s[0] - 0.08).abs() < 0.002));
    assert!(shrunk.colors().iter().all(|c| (c[3] - 0.8).abs() < 0.02));
}

#[test]
fn a_local_emitter_carries_its_particles_and_a_world_one_leaves_them() {
    let build = |space| {
        let mut emitter = EmitterInstance::new(
            &EmitterDesc {
                space,
                ..steady(60.0, 100.0)
            },
            Seed::from_u64(12),
        );
        let environment = Environment::default();
        emitter.teleport(Vec3::ZERO, Quat::IDENTITY);
        for step in 0..60 {
            emitter.set_transform(Vec3::new(step as f32 * 0.1, 0.0, 0.0), Quat::IDENTITY);
            emitter.update(DT, &environment);
        }
        emitter
    };
    let local = build(SimulationSpace::Local);
    assert!(
        local.positions().iter().all(|p| p.length() < 1e-4),
        "local particles stay at the emitter"
    );
    let bounds = local.bounds().expect("alive");
    assert!(
        (bounds.center().x - 5.9).abs() < 0.2,
        "the bounds are in world space"
    );
    let world = build(SimulationSpace::World);
    let spread = world.positions().iter().map(|p| p.x).fold(0.0, f32::max)
        - world
            .positions()
            .iter()
            .map(|p| p.x)
            .fold(f32::MAX, f32::min);
    assert!(spread > 5.0, "world particles are left along the path");
}

#[test]
fn a_player_reuses_instances_and_releases_finished_one_shots() {
    let mut player = EffectPlayer::new(Seed::from_u64(13));
    let sparks = player.register(&library::sparks());
    let fire = player.register(&library::fire());
    let environment = Environment::default();
    let a = player
        .spawn(sparks, Vec3::ZERO, Quat::IDENTITY, PlayMode::OneShot)
        .expect("registered");
    let looping = player
        .spawn(fire, Vec3::X, Quat::IDENTITY, PlayMode::Loop)
        .expect("registered");
    for _ in 0..30 {
        player.update(DT, &environment);
    }
    assert_eq!(player.active(), 2);
    assert!(player.live_particles() > 40);
    for _ in 0..300 {
        player.update(DT, &environment);
    }
    assert!(player.get(a).is_none(), "the one-shot released itself");
    assert!(
        player.get(looping).is_some(),
        "the loop plays until stopped"
    );
    assert!(player.stop(looping, StopMode::Emitting));
    for _ in 0..400 {
        player.update(DT, &environment);
    }
    assert_eq!(player.active(), 0);
    // An aimed spawn throws its particles where it was aimed.
    let aimed = player
        .spawn_along(
            sparks,
            Vec3::ZERO,
            Vec3::new(3.0, 0.0, 0.0),
            PlayMode::OneShot,
        )
        .expect("registered");
    player.update(DT, &environment);
    let streaks = &player.get(aimed).expect("alive").emitters()[0];
    let mean_x = streaks.velocities().iter().map(|v| v.x).sum::<f32>() / streaks.live() as f32;
    assert!(mean_x > 2.0, "aimed along +x, mean velocity x = {mean_x}");
    assert!(player.release(aimed));
    // The slot is reused, and the old handle stays dead.
    let b = player
        .spawn(sparks, Vec3::ZERO, Quat::IDENTITY, PlayMode::OneShot)
        .expect("registered");
    assert!(player.get(a).is_none());
    assert!(player.get(b).is_some());
}

#[test]
fn the_packer_sorts_back_to_front_and_culls_by_distance() {
    let mut desc = steady(200.0, 100.0);
    desc.shape = SpawnShape::Box {
        half_extents: [0.5, 0.5, 5.0],
        shell: false,
    };
    desc.render.sort = SortMode::ByDistance;
    desc.init.color = color([1.0; 4]);
    desc.lod.cull_distance = 50.0;
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(14));
    run(&mut emitter, 1.0);
    let view = ViewParams::look_at(
        Vec3::new(0.0, 0.0, 20.0),
        Vec3::ZERO,
        1.0,
        0.1,
        100.0,
        [640.0, 480.0],
    );
    let mut packer = Packer::new(&PackLimits::default());
    packer.begin(&view);
    packer.add_emitter(&emitter);
    let (bytes, count) = packer.billboards(0);
    assert_eq!(count, emitter.live());
    let depth_of =
        |record: &[u8]| f32::from_ne_bytes([record[8], record[9], record[10], record[11]]);
    let zs: Vec<f32> = bytes
        .chunks_exact(renew_particles::BILLBOARD_STRIDE)
        .map(depth_of)
        .collect();
    assert!(
        zs.windows(2).all(|pair| pair[0] <= pair[1] + 1e-6),
        "not back to front"
    );

    // Beyond the cull distance the emitter is neither spawned nor packed.
    let far = Environment {
        viewer: Some(Vec3::new(0.0, 0.0, 500.0)),
        ..Environment::default()
    };
    let before = emitter.live();
    emitter.update(DT, &far);
    assert!(emitter.is_culled());
    assert_eq!(emitter.live(), before, "a culled emitter spawns nothing");
    packer.begin(&view);
    packer.add_emitter(&emitter);
    assert_eq!(packer.billboards(0).1, 0);
    assert_eq!(packer.stats().emitters_culled, 1);
}

/// The budget: fifty thousand live particles under gravity, drag,
/// turbulence and over-lifetime curves, simulated and packed sorted.
/// Run with `--release -- --ignored --nocapture` to read the timings.
#[test]
#[ignore = "a timing printout, meaningful only in release"]
#[allow(
    clippy::disallowed_methods,
    clippy::print_stderr,
    reason = "a test timing itself is not the crate reading a clock"
)]
fn fifty_thousand_particles_fit_the_budget() {
    let desc = EmitterDesc {
        capacity: 50_000,
        duration: 1.0,
        looping: true,
        spawn: SpawnDesc {
            rate_over_time: MinMaxCurve::Constant(25_000.0),
            ..SpawnDesc::default()
        },
        shape: SpawnShape::Sphere {
            radius: 3.0,
            thickness: 1.0,
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Between(1.9, 2.1),
            speed: MinMaxCurve::Between(0.5, 2.0),
            size: MinMaxCurve::Between(0.05, 0.1),
            angular_velocity: MinMaxCurve::Between(-2.0, 2.0),
            ..InitDesc::default()
        },
        over_life: OverLifetime {
            color: Some(MinMaxGradient::Gradient(gradient_two(
                [1.0; 4],
                [1.0, 0.2, 0.1, 0.0],
            ))),
            size: Some(over(Curve::linear(0.0, 1.0, 1.0, 2.0))),
            ..OverLifetime::default()
        },
        forces: ForcesDesc {
            gravity_scale: MinMaxCurve::Constant(0.2),
            drag: 0.5,
            turbulence: Some(Turbulence::default()),
            ..ForcesDesc::default()
        },
        render: renew_particles::DrawDesc {
            sort: SortMode::ByDistance,
            ..renew_particles::DrawDesc::default()
        },
        ..EmitterDesc::default()
    };
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(15));
    let environment = Environment::default();
    for _ in 0..180 {
        emitter.update(DT, &environment);
    }
    let view = ViewParams::look_at(
        Vec3::new(0.0, 0.0, 12.0),
        Vec3::ZERO,
        1.0,
        0.1,
        100.0,
        [1280.0, 720.0],
    );
    let mut packer = Packer::new(&PackLimits::default());
    // Mean and best frame: the best is the cost of the work, the mean
    // includes whatever else the machine was doing.
    let frames = 120u32;
    let mut simulate = (0.0f64, f64::MAX);
    let mut pack = (0.0f64, f64::MAX);
    for _ in 0..frames {
        let start = std::time::Instant::now();
        emitter.update(DT, &environment);
        let took = start.elapsed().as_secs_f64() * 1000.0;
        simulate = (simulate.0 + took / f64::from(frames), simulate.1.min(took));
        let start = std::time::Instant::now();
        packer.begin(&view);
        packer.add_emitter(&emitter);
        let took = start.elapsed().as_secs_f64() * 1000.0;
        pack = (pack.0 + took / f64::from(frames), pack.1.min(took));
    }
    eprintln!(
        "{} live particles: simulate {:.2} ms mean / {:.2} ms best, sort + pack {:.2} ms mean / {:.2} ms best",
        emitter.live(),
        simulate.0,
        simulate.1,
        pack.0,
        pack.1
    );
    assert!(emitter.live() > 45_000);
    assert_eq!(packer.billboards(0).1, emitter.live());
}

/// Descriptions at their edges — nothing to spawn into, no time to
/// spawn in, zero-sized shapes, zero lifetimes, ribbons with no room —
/// simulate, pack and tessellate without panicking or producing
/// non-finite positions.
#[test]
fn degenerate_descriptions_are_survivable() {
    use renew_particles::{
        EffectRibbon, Ribbon, RibbonDesc, SubEmitter as Link, TrailDesc, Vortex, value::fade_in_out,
    };
    let shapes = [
        SpawnShape::Point,
        SpawnShape::Sphere {
            radius: 0.0,
            thickness: 0.0,
        },
        SpawnShape::Cone {
            angle: 0.0,
            radius: 0.0,
            length: 0.0,
        },
        SpawnShape::Box {
            half_extents: [0.0; 3],
            shell: true,
        },
        SpawnShape::Circle {
            radius: 0.0,
            thickness: 0.0,
            arc: 0.0,
        },
        SpawnShape::Line { length: 0.0 },
        SpawnShape::Points(Vec::new()),
    ];
    let mut emitters: Vec<EmitterDesc> = shapes
        .into_iter()
        .map(|shape| EmitterDesc {
            capacity: 8,
            duration: 0.0,
            looping: true,
            shape,
            spawn: SpawnDesc {
                rate_over_time: MinMaxCurve::Constant(1000.0),
                rate_over_distance: 5.0,
                bursts: vec![Burst {
                    time: 0.0,
                    count: (9, 3),
                    cycles: 0,
                    interval: 0.0,
                    probability: 0.5,
                }],
            },
            init: InitDesc {
                lifetime: MinMaxCurve::Constant(0.0),
                speed: MinMaxCurve::Between(-1.0, 1.0),
                size: MinMaxCurve::Constant(0.0),
                spread: 10.0,
                randomize_direction: 2.0,
                ..InitDesc::default()
            },
            over_life: OverLifetime {
                alpha: Some(over(fade_in_out(0.0, 0.0))),
                ..OverLifetime::default()
            },
            forces: ForcesDesc {
                radial: 1.0,
                orbital: 1.0,
                orbital_axis: [0.0; 3],
                vortices: vec![Vortex {
                    axis: [0.0; 3],
                    ..Vortex::default()
                }],
                attractors: vec![renew_particles::Attractor::default()],
                turbulence: Some(Turbulence {
                    octaves: 0,
                    frequency: 0.0,
                    ..Turbulence::default()
                }),
                drag_by_size: 1.0,
                wind: 1.0,
                speed_limit: Some(renew_particles::SpeedLimit {
                    limit: MinMaxCurve::Constant(0.0),
                    dampen: 2.0,
                }),
                ..ForcesDesc::default()
            },
            collision: Some(CollisionDesc {
                colliders: vec![Collider::Plane {
                    normal: [0.0; 3],
                    offset: 0.0,
                }],
                ..CollisionDesc::default()
            }),
            sub_emitters: vec![Link {
                trigger: SubTrigger::Death,
                emitter: 99,
                ..Link::default()
            }],
            trail: Some(TrailDesc {
                max_points: 0,
                lifetime: 0.0,
                min_vertex_distance: 0.0,
                ..TrailDesc::default()
            }),
            ..EmitterDesc::default()
        })
        .collect();
    // And a few that live long enough to exercise every pass.
    for emitter in emitters.clone() {
        emitters.push(EmitterDesc {
            capacity: 64,
            duration: 0.5,
            init: InitDesc {
                lifetime: MinMaxCurve::Constant(0.3),
                ..emitter.init.clone()
            },
            ..emitter
        });
    }
    emitters.push(EmitterDesc {
        capacity: 0,
        ..steady(100.0, 1.0)
    });
    let effect = Effect {
        name: String::new(),
        emitters,
        ribbons: vec![EffectRibbon {
            desc: RibbonDesc {
                max_points: 0,
                lifetime: 0.0,
                min_vertex_distance: 0.0,
                width: 0.0,
                ..RibbonDesc::default()
            },
            offset: [0.0; 3],
        }],
    };
    let mut instance = EffectInstance::new(&effect, Seed::from_u64(21));
    let ground = |_: f32, _: f32| 0.0;
    let environment = Environment {
        ground: Some(&ground),
        wind: Wind::Uniform(Vec3::X),
        viewer: Some(Vec3::ZERO),
        ..Environment::default()
    };
    let view = ViewParams::look_at(
        Vec3::new(0.0, 1.0, 5.0),
        Vec3::ZERO,
        1.0,
        0.1,
        50.0,
        [64.0, 64.0],
    );
    let mut packer = Packer::new(&PackLimits::default());
    for step in 0..90 {
        instance.set_transform(Vec3::new(step as f32 * 0.01, 0.0, 0.0), Quat::IDENTITY);
        // Zero and odd step lengths included.
        instance.update(if step % 7 == 0 { 0.0 } else { DT }, &environment);
        packer.begin(&view);
        packer.add_instance(&instance);
        for emitter in instance.emitters() {
            assert!(emitter.live() <= emitter.desc().capacity);
            for p in emitter.positions() {
                assert!(
                    p.x.is_finite() && p.y.is_finite() && p.z.is_finite(),
                    "{p:?}"
                );
            }
        }
    }
    // A standalone ribbon pushed without moving, broken, and pushed again.
    let mut ribbon = Ribbon::new(&RibbonDesc {
        max_points: 1,
        ..RibbonDesc::default()
    });
    for _ in 0..5 {
        ribbon.push(Vec3::ZERO);
        ribbon.break_strip();
        ribbon.update(0.0);
    }
    let mut rows = Vec::new();
    ribbon.tessellate(Vec3::ZERO, &mut rows);
    assert!(rows.iter().all(|row| row.side.x.is_finite()));
    // And an effect that survived all that still round-trips.
    assert_eq!(Effect::from_bytes(&effect.to_bytes()).as_ref(), Ok(&effect));
}

#[test]
fn size_and_colour_follow_speed() {
    let desc = EmitterDesc {
        spawn: SpawnDesc {
            bursts: vec![Burst::once(0.0, 8)],
            ..SpawnDesc::default()
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(10.0),
            speed: MinMaxCurve::Constant(2.0),
            size: MinMaxCurve::Constant(0.1),
            ..InitDesc::default()
        },
        by_speed: Some(renew_particles::BySpeed {
            range: (0.0, 4.0),
            color: Some(gradient_two([1.0; 4], [1.0, 1.0, 1.0, 0.0])),
            size: Some(Curve::linear(0.0, 1.0, 1.0, 3.0)),
        }),
        ..EmitterDesc::default()
    };
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(31));
    run(&mut emitter, 0.5);
    assert_eq!(emitter.live(), 8);
    // Halfway through the speed range: twice the size, half the alpha.
    assert!(
        emitter.sizes().iter().all(|s| (s[0] - 0.2).abs() < 0.005),
        "{:?}",
        emitter.sizes()
    );
    assert!(emitter.colors().iter().all(|c| (c[3] - 0.5).abs() < 0.02));
}

#[test]
fn a_trail_can_outlive_its_particle_or_die_with_it() {
    use renew_particles::{StripScratch, TrailDesc};
    let rows_after = |die_with_particle: bool, seconds: f32| {
        let desc = EmitterDesc {
            spawn: SpawnDesc {
                bursts: vec![Burst::once(0.0, 4)],
                ..SpawnDesc::default()
            },
            init: InitDesc {
                lifetime: MinMaxCurve::Constant(0.3),
                speed: MinMaxCurve::Constant(5.0),
                spread: 1.0,
                ..InitDesc::default()
            },
            trail: Some(TrailDesc {
                max_points: 16,
                lifetime: 1.0,
                min_vertex_distance: 0.05,
                die_with_particle,
                ..TrailDesc::default()
            }),
            ..EmitterDesc::default()
        };
        let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(32));
        run(&mut emitter, seconds);
        let mut rows = Vec::new();
        emitter.tessellate_trails(
            Vec3::new(0.0, 0.0, 10.0),
            &mut StripScratch::default(),
            &mut rows,
        );
        (emitter.live(), rows.len())
    };
    let (live, rows) = rows_after(true, 0.2);
    assert!(
        live == 4 && rows >= 8,
        "while alive every particle drags a trail: {rows} rows"
    );
    assert_eq!(rows_after(true, 0.5), (0, 0), "gone with the particles");
    let (live, rows) = rows_after(false, 0.5);
    assert!(
        live == 0 && rows >= 8,
        "left behind after the particles: {rows} rows"
    );
    assert_eq!(
        rows_after(false, 2.0),
        (0, 0),
        "and faded out after the trail's own lifetime"
    );
}

#[test]
fn connected_trails_run_one_ribbon_through_the_particles_by_age() {
    use renew_particles::{StripScratch, TrailDesc};
    let desc = EmitterDesc {
        trail: Some(TrailDesc {
            connect: true,
            width: 2.0,
            ..TrailDesc::default()
        }),
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(100.0),
            speed: MinMaxCurve::Constant(0.0),
            size: MinMaxCurve::Constant(0.5),
            ..InitDesc::default()
        },
        ..steady(30.0, 100.0)
    };
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(33));
    let environment = Environment::default();
    emitter.teleport(Vec3::ZERO, Quat::IDENTITY);
    for step in 0..60 {
        emitter.set_transform(Vec3::new(step as f32 * 0.2, 0.0, 0.0), Quat::IDENTITY);
        emitter.update(DT, &environment);
    }
    let mut rows = Vec::new();
    emitter.tessellate_trails(
        Vec3::new(0.0, 0.0, 10.0),
        &mut StripScratch::default(),
        &mut rows,
    );
    assert_eq!(rows.len() as u32, emitter.live(), "one row per particle");
    assert_eq!(rows.iter().filter(|row| row.first).count(), 1, "one strip");
    // Youngest first: the emitter moved along +x, so the ribbon runs back along -x.
    assert!(
        rows.windows(2)
            .all(|pair| pair[0].position.x >= pair[1].position.x)
    );
    // Width is the trail's width times each particle's size, halved per side.
    assert!(rows.iter().all(|row| (row.half_width - 0.5).abs() < 1e-4));
}

#[test]
fn an_instance_scales_runs_at_its_own_pace_and_a_player_packs_far_to_near() {
    let effect = Effect {
        emitters: vec![EmitterDesc {
            shape: SpawnShape::Sphere {
                radius: 1.0,
                thickness: 0.0,
            },
            init: InitDesc {
                lifetime: MinMaxCurve::Constant(100.0),
                speed: MinMaxCurve::Constant(0.0),
                size: MinMaxCurve::Constant(0.1),
                ..InitDesc::default()
            },
            ..steady(60.0, 100.0)
        }],
        ..Effect::default()
    };
    let environment = Environment::default();
    let mut big = EffectInstance::new(&effect, Seed::from_u64(41));
    big.set_scale(3.0);
    big.set_time_scale(2.0);
    for _ in 0..30 {
        big.update(DT, &environment);
    }
    let emitter = &big.emitters()[0];
    // Half a second of wall time at double speed is a second of effect.
    assert!(
        (59..=61).contains(&emitter.live()),
        "live = {}",
        emitter.live()
    );
    assert!(
        emitter
            .positions()
            .iter()
            .all(|p| (p.length() - 3.0).abs() < 1e-3)
    );
    assert!(emitter.sizes().iter().all(|s| (s[0] - 0.3).abs() < 1e-5));

    // Three one-shots at different depths: the farthest is packed first.
    let mut player = EffectPlayer::new(Seed::from_u64(42));
    let id = player.register(&library::smoke_puff());
    for z in [0.0, -8.0, -4.0] {
        player.spawn(
            id,
            Vec3::new(0.0, 0.0, z),
            Quat::IDENTITY,
            PlayMode::OneShot,
        );
    }
    player.update(DT, &environment);
    let view = ViewParams::look_at(
        Vec3::new(0.0, 1.0, 10.0),
        Vec3::ZERO,
        1.0,
        0.1,
        100.0,
        [640.0, 480.0],
    );
    let mut packer = Packer::new(&PackLimits::default());
    packer.begin(&view);
    packer.add_player(&player);
    let (bytes, count) = packer.billboards(0);
    assert_eq!(count, player.live_particles());
    let zs: Vec<f32> = bytes
        .chunks_exact(renew_particles::BILLBOARD_STRIDE)
        .map(|record| f32::from_ne_bytes([record[8], record[9], record[10], record[11]]))
        .collect();
    let (first, last) = (zs[0], zs[zs.len() - 1]);
    assert!(
        first < -6.0 && last > -2.0,
        "packed from z = {first} to z = {last}"
    );
}
