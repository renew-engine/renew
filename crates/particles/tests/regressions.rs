//! Regression tests: each guards a defect that once shipped in the
//! effects system, written as the scenario that exposed it.
#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::chunks_exact_to_as_chunks,
    reason = "test arithmetic over small counts, and scenarios written out in full"
)]

use renew_math::{Quat, Vec3};
use renew_particles::value::over;
use renew_particles::{
    Burst, Collider, CollisionDesc, Curve, DrawDesc, Effect, EffectError, EffectInstance,
    EffectLimits, EffectPlayer, EffectRibbon, EmitterDesc, EmitterInstance, Environment, Flipbook,
    ForcesDesc, InitDesc, MinMaxCurve, OverLifetime, PackLimits, Packer, PlayMode, Ribbon,
    RibbonDesc, RibbonStyle, Seed, SimulationSpace, SortMode, SpawnDesc, SpawnShape, SubEmitter,
    SubTrigger, TrailDesc, ViewParams, Wind, library,
};

const DT: f32 = 1.0 / 60.0;

fn view_from(eye: Vec3) -> ViewParams {
    ViewParams::look_at(eye, Vec3::ZERO, 1.0, 0.1, 500.0, [640.0, 480.0])
}

fn segments(view: &ViewParams, player: &EffectPlayer) -> u32 {
    let mut packer = Packer::new(&PackLimits::default());
    packer.begin(view);
    packer.add_player(player);
    packer.ribbon_segments(0).1
}

fn still() -> Environment<'static> {
    Environment {
        gravity: Vec3::ZERO,
        ..Environment::default()
    }
}

#[test]
fn trails_that_outlive_their_particles_are_drawn_and_keep_the_effect_alive() {
    // One particle of half a second, its trail lasting two.
    let effect = Effect {
        emitters: vec![EmitterDesc {
            spawn: SpawnDesc {
                bursts: vec![Burst::once(0.0, 1)],
                ..SpawnDesc::default()
            },
            init: InitDesc {
                lifetime: MinMaxCurve::Constant(0.5),
                speed: MinMaxCurve::Constant(5.0),
                ..InitDesc::default()
            },
            trail: Some(TrailDesc {
                max_points: 32,
                lifetime: 2.0,
                min_vertex_distance: 0.05,
                die_with_particle: false,
                ..TrailDesc::default()
            }),
            ..EmitterDesc::default()
        }],
        ..Effect::default()
    };
    let mut player = EffectPlayer::new(Seed::from_u64(1));
    let id = player.register(&effect);
    player.spawn(id, Vec3::ZERO, Quat::IDENTITY, PlayMode::OneShot);
    let view = view_from(Vec3::new(0.0, 1.0, 10.0));
    let environment = Environment::default();
    let mut time = 0.0;
    let mut step_to = |player: &mut EffectPlayer, until: f32| {
        while time < until {
            player.update(DT, &environment);
            time += DT;
        }
    };
    step_to(&mut player, 0.3);
    assert!(
        segments(&view, &player) > 0,
        "drawn while the particle lives"
    );
    step_to(&mut player, 0.6);
    assert_eq!(player.live_particles(), 0, "the particle has died");
    assert!(
        segments(&view, &player) > 0,
        "the trail is drawn after its particle died"
    );
    step_to(&mut player, 1.1);
    assert_eq!(player.active(), 1, "the trail keeps its instance alive");
    assert!(segments(&view, &player) > 0);
    step_to(&mut player, 2.7);
    assert_eq!(player.active(), 0, "released once the trail has faded");

    // A particle climbing out of the top of the view: its trail is
    // still on screen and must not be culled with its head.
    let effect = Effect {
        emitters: vec![EmitterDesc {
            spawn: SpawnDesc {
                bursts: vec![Burst::once(0.0, 1)],
                ..SpawnDesc::default()
            },
            init: InitDesc {
                lifetime: MinMaxCurve::Constant(5.0),
                speed: MinMaxCurve::Constant(20.0),
                ..InitDesc::default()
            },
            forces: ForcesDesc {
                gravity_scale: MinMaxCurve::Constant(0.0),
                ..ForcesDesc::default()
            },
            trail: Some(TrailDesc {
                max_points: 128,
                lifetime: 5.0,
                min_vertex_distance: 0.5,
                ..TrailDesc::default()
            }),
            ..EmitterDesc::default()
        }],
        ..Effect::default()
    };
    let mut player = EffectPlayer::new(Seed::from_u64(2));
    let id = player.register(&effect);
    player.spawn(id, Vec3::ZERO, Quat::IDENTITY, PlayMode::OneShot);
    for _ in 0..72 {
        player.update(DT, &Environment::default());
    }
    let head = player
        .instances()
        .next()
        .map(|i| i.emitters()[0].positions()[0]);
    assert!(
        head.is_some_and(|p| p.y > 20.0),
        "the head is above the view"
    );
    assert!(
        segments(&view_from(Vec3::new(0.0, 0.0, 30.0)), &player) > 0,
        "the visible part of the trail is drawn"
    );
}

/// Fires `count` particles of radius 0.05 along +X at `speed` into a
/// wall `thickness` thick at x = 1, and counts those found past it.
fn through_wall(speed: f32, thickness: f32, dt: f32) -> usize {
    let desc = EmitterDesc {
        capacity: 400,
        shape: SpawnShape::Box {
            half_extents: [0.0, 1.0, 1.0],
            shell: false,
        },
        spawn: SpawnDesc {
            bursts: vec![Burst::once(0.0, 400)],
            ..SpawnDesc::default()
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(2.0),
            speed: MinMaxCurve::Constant(0.0),
            velocity: [speed, 0.0, 0.0],
            size: MinMaxCurve::Constant(0.1),
            ..InitDesc::default()
        },
        collision: Some(CollisionDesc {
            colliders: vec![Collider::Box {
                min: [1.0, -5.0, -5.0],
                max: [1.0 + thickness, 5.0, 5.0],
            }],
            ground: false,
            radius_scale: 0.5,
            ..CollisionDesc::default()
        }),
        ..EmitterDesc::default()
    };
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(3));
    let environment = still();
    for _ in 0..(1.0 / dt) as u32 {
        emitter.update(dt, &environment);
    }
    emitter
        .positions()
        .iter()
        .filter(|p| p.x > 1.0 + thickness)
        .count()
}

#[test]
fn fast_particles_do_not_pass_through_thin_solids() {
    for dt in [1.0 / 60.0, 1.0 / 30.0] {
        for speed in [10.0, 20.0, 40.0] {
            for thickness in [0.1, 0.4] {
                assert_eq!(
                    through_wall(speed, thickness, dt),
                    0,
                    "{speed} m/s through {thickness} m at dt {dt}"
                );
            }
        }
    }
    // A sphere: particles aimed at a ball of 0.25 m.
    let desc = EmitterDesc {
        capacity: 200,
        spawn: SpawnDesc {
            bursts: vec![Burst::once(0.0, 200)],
            ..SpawnDesc::default()
        },
        shape: SpawnShape::Box {
            half_extents: [0.0, 0.1, 0.1],
            shell: false,
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(2.0),
            speed: MinMaxCurve::Constant(0.0),
            velocity: [40.0, 0.0, 0.0],
            size: MinMaxCurve::Constant(0.1),
            ..InitDesc::default()
        },
        collision: Some(CollisionDesc {
            colliders: vec![Collider::Sphere {
                center: [2.0, 0.0, 0.0],
                radius: 0.25,
            }],
            ground: false,
            radius_scale: 0.5,
            ..CollisionDesc::default()
        }),
        ..EmitterDesc::default()
    };
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(4));
    for _ in 0..60 {
        emitter.update(DT, &still());
    }
    let past = emitter.positions().iter().filter(|p| p.x > 2.0).count();
    assert_eq!(past, 0, "{past} particles passed through the sphere");
}

/// A particle dropped a metre onto flat ground, with a sub-emitter that
/// spawns one long-lived child per collision; answers the number of
/// collisions charged over ten seconds, and whether the parent lives.
fn hits_while_resting(gravity_scale: f32, acceleration: [f32; 3], loss: f32) -> (u32, bool) {
    let effect = Effect {
        emitters: vec![
            EmitterDesc {
                spawn: SpawnDesc {
                    bursts: vec![Burst::once(0.0, 1)],
                    ..SpawnDesc::default()
                },
                init: InitDesc {
                    lifetime: MinMaxCurve::Constant(100.0),
                    speed: MinMaxCurve::Constant(0.0),
                    size: MinMaxCurve::Constant(0.1),
                    ..InitDesc::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(gravity_scale),
                    acceleration,
                    ..ForcesDesc::default()
                },
                collision: Some(CollisionDesc {
                    lifetime_loss: loss,
                    ..CollisionDesc::default()
                }),
                sub_emitters: vec![SubEmitter {
                    trigger: SubTrigger::Collision,
                    emitter: 1,
                    count: 1,
                    ..SubEmitter::default()
                }],
                ..EmitterDesc::default()
            },
            EmitterDesc {
                capacity: 4096,
                spawn: SpawnDesc {
                    rate_over_time: MinMaxCurve::Constant(0.0),
                    ..SpawnDesc::default()
                },
                init: InitDesc {
                    lifetime: MinMaxCurve::Constant(1000.0),
                    speed: MinMaxCurve::Constant(0.0),
                    ..InitDesc::default()
                },
                forces: ForcesDesc {
                    gravity_scale: MinMaxCurve::Constant(0.0),
                    ..ForcesDesc::default()
                },
                ..EmitterDesc::default()
            },
        ],
        ..Effect::default()
    };
    let mut instance = EffectInstance::new(&effect, Seed::from_u64(5));
    instance.teleport(Vec3::new(0.0, 1.0, 0.0), Quat::IDENTITY);
    let ground = |_: f32, _: f32| 0.0;
    let environment = Environment {
        ground: Some(&ground),
        ..Environment::default()
    };
    for _ in 0..600 {
        instance.update(DT, &environment);
    }
    (
        instance.emitters()[1].live(),
        instance.emitters()[0].live() == 1,
    )
}

#[test]
fn a_heavy_particle_lying_on_the_ground_is_not_charged_hits() {
    for scale in [1.0, 1.6, 2.0, 3.0] {
        let (hits, _) = hits_while_resting(scale, [0.0; 3], 0.0);
        assert!(hits <= 8, "gravity scale {scale}: {hits} hits");
    }
    let (hits, _) = hits_while_resting(1.0, [0.0, -10.0, 0.0], 0.0);
    assert!(hits <= 8, "downward acceleration: {hits} hits");
    let (_, alive) = hits_while_resting(2.0, [0.0; 3], 0.01);
    assert!(alive, "lying still does not burn lifetime");

    // Friction while resting does not depend on the frame rate.
    let slide = |dt: f32| {
        let desc = EmitterDesc {
            init: InitDesc {
                lifetime: MinMaxCurve::Constant(10.0),
                speed: MinMaxCurve::Constant(0.0),
                size: MinMaxCurve::Constant(0.2),
                ..InitDesc::default()
            },
            spawn: SpawnDesc {
                rate_over_time: MinMaxCurve::Constant(0.0),
                ..SpawnDesc::default()
            },
            collision: Some(CollisionDesc::default()),
            ..EmitterDesc::default()
        };
        let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(6));
        let ground = |_: f32, _: f32| 0.0;
        let environment = Environment {
            ground: Some(&ground),
            ..Environment::default()
        };
        emitter.update(0.0, &environment);
        emitter.emit_at(Vec3::new(0.0, 0.0, 0.0), Vec3::new(2.0, 0.0, 0.0), 1);
        for _ in 0..(0.2 / dt).round() as u32 {
            emitter.update(dt, &environment);
        }
        emitter.velocities()[0].x
    };
    let (fast, slow) = (slide(1.0 / 60.0), slide(1.0 / 30.0));
    assert!(
        (fast - slow).abs() < 0.15 * fast.max(slow) + 1.0e-3,
        "sliding speed after 0.2 s: {fast} at 60 Hz, {slow} at 30 Hz"
    );
}

#[test]
fn one_long_frame_neither_fills_the_pool_with_the_dead_nor_empties_it() {
    let desc = EmitterDesc {
        capacity: 150,
        duration: 1.0,
        looping: true,
        spawn: SpawnDesc {
            rate_over_time: MinMaxCurve::Constant(100.0),
            ..SpawnDesc::default()
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(1.0),
            speed: MinMaxCurve::Constant(0.0),
            ..InitDesc::default()
        },
        ..EmitterDesc::default()
    };
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(7));
    let environment = Environment::default();
    for _ in 0..120 {
        emitter.update(DT, &environment);
    }
    emitter.update(3.0, &environment);
    let alive = emitter
        .ages()
        .iter()
        .zip(emitter.inverse_lifetimes())
        .filter(|(age, inv)| **age * **inv < 1.0)
        .count();
    assert_eq!(alive, emitter.live() as usize, "no particle is born dead");
    assert!(
        (90..=110).contains(&emitter.live()),
        "live after the stall: {}",
        emitter.live()
    );
    emitter.update(DT, &environment);
    assert!(
        (90..=110).contains(&emitter.live()),
        "live a frame later: {}",
        emitter.live()
    );

    // A one-shot that ends mid-step spawns nothing after its end.
    let mut one_shot = EmitterInstance::new(
        &EmitterDesc {
            looping: false,
            capacity: 4096,
            ..desc
        },
        Seed::from_u64(8),
    );
    one_shot.update(0.75, &environment);
    one_shot.update(0.75, &environment);
    let youngest = one_shot
        .ages()
        .iter()
        .copied()
        .fold(f32::INFINITY, f32::min);
    assert!(youngest > 0.45, "youngest is {youngest} s old");
}

#[test]
fn a_loaded_effect_cannot_make_an_instance_allocate_without_bound() {
    let ribbon = EffectRibbon {
        desc: RibbonDesc {
            max_points: 65_536,
            ..RibbonDesc::default()
        },
        offset: [0.0; 3],
    };
    let wide = Effect {
        ribbons: vec![ribbon.clone(); 8],
        ..Effect::default()
    };
    assert!(matches!(
        Effect::from_bytes(&wide.to_bytes()),
        Err(EffectError::TooLarge { .. })
    ));
    let many = Effect {
        ribbons: vec![
            EffectRibbon {
                desc: RibbonDesc {
                    max_points: 64,
                    ..RibbonDesc::default()
                },
                offset: [0.0; 3],
            };
            1000
        ],
        ..Effect::default()
    };
    assert!(matches!(
        Effect::from_bytes(&many.to_bytes()),
        Err(EffectError::TooLarge { .. })
    ));
    let big_pool = Effect {
        emitters: vec![EmitterDesc {
            capacity: 1 << 22,
            ..EmitterDesc::default()
        }],
        ..Effect::default()
    };
    assert!(matches!(
        Effect::from_bytes(&big_pool.to_bytes()),
        Err(EffectError::TooLarge { .. })
    ));
    // A caller can raise the ceilings deliberately.
    let generous = EffectLimits {
        ribbons: 2000,
        instance_bytes: 1 << 30,
        ..EffectLimits::default()
    };
    assert!(Effect::from_bytes_with(&many.to_bytes(), &generous).is_ok());
    // Every library effect stays within the defaults.
    for (name, effect) in library::all() {
        assert!(
            effect.instance_bytes() <= EffectLimits::default().instance_bytes,
            "{name}"
        );
    }
}

#[test]
fn hostile_numbers_neither_panic_nor_poison_an_effect() {
    // A swirl with a singular axis: particles born on it get 0/0 wind.
    let swirl = |p: Vec3| {
        let r2 = p.x * p.x + p.z * p.z;
        Vec3::new(-p.z / r2, 0.0, p.x / r2)
    };
    let effect = Effect {
        emitters: vec![EmitterDesc {
            forces: ForcesDesc {
                wind: 1.0,
                ..ForcesDesc::default()
            },
            ..EmitterDesc::default()
        }],
        ..Effect::default()
    };
    let mut instance = EffectInstance::new(&effect, Seed::from_u64(9));
    let environment = Environment {
        wind: Wind::Field(&swirl),
        ..Environment::default()
    };
    let view = view_from(Vec3::new(0.0, 1.0, 10.0));
    for _ in 0..30 {
        instance.update(DT, &environment);
        let mut packer = Packer::new(&PackLimits::default());
        packer.begin(&view);
        packer.add_instance(&instance);
    }
    for emitter in instance.emitters() {
        assert!(emitter.positions().iter().all(|p| p.is_finite()));
    }

    // A pose that is not finite is ignored.
    let mut instance = EffectInstance::new(&library::sparks(), Seed::from_u64(10));
    instance.set_transform(Vec3::new(f32::NAN, 0.0, 0.0), Quat::IDENTITY);
    instance.teleport(Vec3::ZERO, Quat::new(f32::NAN, 0.0, 0.0, 1.0));
    for dt in [DT, f32::NAN, f32::INFINITY, -1.0, 0.0, 1.0e30, DT] {
        instance.update(dt, &Environment::default());
        let mut packer = Packer::new(&PackLimits::default());
        packer.begin(&view);
        packer.add_instance(&instance);
    }
    assert!(instance.position().is_finite());
    for emitter in instance.emitters() {
        assert!(emitter.positions().iter().all(|p| p.is_finite()));
    }

    // NaN everywhere the caller can reach.
    let mut emitter = EmitterInstance::new(&EmitterDesc::default(), Seed::from_u64(11));
    emitter.set_emission_scale(f32::NAN);
    emitter.set_scale(f32::INFINITY);
    emitter.set_tint([f32::NAN; 4]);
    emitter.emit_at(Vec3::splat(f32::NAN), Vec3::splat(f32::INFINITY), u32::MAX);
    let poisoned = Environment {
        gravity: Vec3::splat(f32::NAN),
        viewer: Some(Vec3::splat(f32::NAN)),
        ..Environment::default()
    };
    for _ in 0..10 {
        emitter.update(DT, &poisoned);
    }
    assert!(emitter.bounds().is_none() || emitter.positions().iter().all(|p| p.is_finite()));

    // Absurd turbulence, built in code, does not overflow the lattice.
    let mut fire = library::fire();
    for emitter in &mut fire.emitters {
        if let Some(turbulence) = &mut emitter.forces.turbulence {
            turbulence.frequency = 1.0e30;
        }
    }
    let mut instance = EffectInstance::new(&fire, Seed::from_u64(12));
    for _ in 0..10 {
        instance.update(DT, &Environment::default());
    }
    // ... and read from a file it is refused.
    assert_eq!(
        Effect::from_bytes(&fire.to_bytes()),
        Err(EffectError::OutOfRange)
    );

    // A curve whose tangents overflow cannot come back from a file.
    let effect = Effect {
        emitters: vec![EmitterDesc {
            over_life: OverLifetime {
                size: Some(over(Curve::from_points(&[(0.0, 3.0e38), (1.0, -3.0e38)]))),
                ..OverLifetime::default()
            },
            ..EmitterDesc::default()
        }],
        ..Effect::default()
    };
    assert!(Effect::from_bytes(&effect.to_bytes()).is_err());
}

#[test]
fn a_cross_faded_play_once_flipbook_holds_its_last_frame() {
    let grid_of = |flipbook: Flipbook| {
        let desc = EmitterDesc {
            spawn: SpawnDesc {
                bursts: vec![Burst::once(0.0, 1)],
                ..SpawnDesc::default()
            },
            render: DrawDesc {
                flipbook: Some(flipbook),
                ..DrawDesc::default()
            },
            ..EmitterDesc::default()
        };
        let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(13));
        emitter.update(DT, &Environment::default());
        let mut packer = Packer::new(&PackLimits::default());
        packer.begin(&view_from(Vec3::new(0.0, 1.0, 10.0)));
        packer.add_emitter(&emitter);
        let (bytes, count) = packer.billboards(0);
        assert_eq!(count, 1);
        f32::from_ne_bytes([bytes[92], bytes[93], bytes[94], bytes[95]])
    };
    let once = Flipbook {
        columns: 4,
        rows: 2,
        frames: 8,
        cycles: 1.0,
        fps: 0.0,
        random_start: false,
        blend: true,
    };
    assert!(grid_of(once) < 8192.0, "a play-once sheet does not wrap");
    assert!(
        grid_of(Flipbook {
            cycles: 2.0,
            ..once
        }) >= 8192.0,
        "a repeating sheet wraps"
    );
}

#[test]
fn prewarm_runs_in_the_callers_world() {
    let ground = |_: f32, _: f32| 0.0;
    let environment = Environment {
        ground: Some(&ground),
        ..Environment::default()
    };
    let mut rain = EffectInstance::new(&library::rain(), Seed::from_u64(14));
    rain.teleport(Vec3::new(0.0, 0.0, 0.0), Quat::IDENTITY);
    rain.update(DT, &environment);
    let streaks = &rain.emitters()[0];
    assert!(streaks.live() > 100, "prewarmed: {}", streaks.live());
    let lowest = streaks
        .positions()
        .iter()
        .map(|p| p.y)
        .fold(f32::INFINITY, f32::min);
    assert!(lowest > -0.5, "a streak below the ground at {lowest}");
}

#[test]
fn ribbon_smoothing_stays_behind_the_head_and_does_not_twist() {
    let desc = RibbonDesc {
        max_points: 32,
        lifetime: 100.0,
        min_vertex_distance: 1.0,
        style: RibbonStyle {
            smoothing: 3,
            ..RibbonStyle::default()
        },
        ..RibbonDesc::default()
    };
    let mut ribbon = Ribbon::new(&desc);
    let mut rows = Vec::new();
    for step in 0..600 {
        let head = Vec3::new(step as f32 * 0.01, 0.0, 0.0);
        ribbon.push(head);
        ribbon.update(DT);
        rows.clear();
        ribbon.tessellate(Vec3::new(0.0, 5.0, 10.0), &mut rows);
        for row in &rows {
            assert!(row.position.x <= head.x + 1.0e-4, "a row ahead of the head");
        }
        for pair in rows.windows(2) {
            if !pair[1].first {
                assert!(pair[0].side.dot(pair[1].side) >= 0.0, "a twisted quad");
            }
        }
    }
}

#[test]
fn burst_timeline_edges_fire_every_batch() {
    let count_after = |desc: &EmitterDesc, steps: &[f32]| {
        let mut emitter = EmitterInstance::new(desc, Seed::from_u64(15));
        for &dt in steps {
            emitter.update(dt, &still());
        }
        emitter.live()
    };
    let base = EmitterDesc {
        capacity: 100_000,
        spawn: SpawnDesc {
            rate_over_time: MinMaxCurve::Constant(0.0),
            ..SpawnDesc::default()
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(1000.0),
            speed: MinMaxCurve::Constant(0.0),
            ..InitDesc::default()
        },
        ..EmitterDesc::default()
    };
    // A burst at the very end of a one-shot.
    let at_end = EmitterDesc {
        duration: 1.0,
        spawn: SpawnDesc {
            bursts: vec![Burst::once(1.0, 1)],
            ..base.spawn.clone()
        },
        ..base.clone()
    };
    assert_eq!(count_after(&at_end, &[0.5, 0.6]), 1);
    // A fast loop crossed in one long step.
    let fast_loop = EmitterDesc {
        duration: 0.1,
        looping: true,
        spawn: SpawnDesc {
            bursts: vec![Burst::once(0.0, 1)],
            ..base.spawn.clone()
        },
        ..base.clone()
    };
    assert_eq!(count_after(&fast_loop, &[0.0, 2.05]), 21);
    // A burst every millisecond, stepped at 10 Hz.
    let dense = EmitterDesc {
        duration: 1.0,
        spawn: SpawnDesc {
            bursts: vec![Burst {
                time: 0.0,
                count: (1, 1),
                cycles: 0,
                interval: 0.001,
                probability: 1.0,
            }],
            ..base.spawn.clone()
        },
        ..base
    };
    let fired = count_after(&dense, &[0.1; 11]);
    assert!((999..=1001).contains(&fired), "{fired} of 1000 batches");
}

#[test]
fn a_local_wrap_volume_is_centred_on_the_shape() {
    let desc = |space| EmitterDesc {
        space,
        capacity: 200,
        shape: SpawnShape::Box {
            half_extents: [1.0, 1.0, 1.0],
            shell: false,
        },
        shape_offset: [0.0, 10.0, 0.0],
        wrap_volume: Some([1.0, 1.0, 1.0]),
        spawn: SpawnDesc {
            rate_over_time: MinMaxCurve::Constant(100.0),
            ..SpawnDesc::default()
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(5.0),
            speed: MinMaxCurve::Constant(3.0),
            ..InitDesc::default()
        },
        ..EmitterDesc::default()
    };
    for space in [SimulationSpace::World, SimulationSpace::Local] {
        let mut emitter = EmitterInstance::new(&desc(space), Seed::from_u64(16));
        for _ in 0..60 {
            emitter.update(DT, &Environment::default());
        }
        for p in emitter.positions() {
            assert!((8.99..=11.01).contains(&p.y), "{space:?}: y = {}", p.y);
        }
    }
}

#[test]
fn a_full_buffer_keeps_the_nearest_particles() {
    let desc = EmitterDesc {
        capacity: 100,
        shape: SpawnShape::Line { length: 9.8 },
        spawn: SpawnDesc {
            bursts: vec![Burst::once(0.0, 100)],
            ..SpawnDesc::default()
        },
        init: InitDesc {
            speed: MinMaxCurve::Constant(0.0),
            lifetime: MinMaxCurve::Constant(10.0),
            ..InitDesc::default()
        },
        render: DrawDesc {
            sort: SortMode::ByDistance,
            ..DrawDesc::default()
        },
        ..EmitterDesc::default()
    };
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(17));
    emitter.teleport(
        Vec3::new(0.0, 0.0, 0.0),
        Quat::from_rotation_arc(Vec3::Y, Vec3::Z),
    );
    emitter.update(0.0, &still());
    let eye = Vec3::new(0.0, 0.0, 40.0);
    let mut packer = Packer::new(&PackLimits {
        billboards: 10,
        ..PackLimits::default()
    });
    packer.begin(&ViewParams::look_at(
        eye,
        Vec3::ZERO,
        1.0,
        0.1,
        500.0,
        [640.0, 480.0],
    ));
    packer.add_emitter(&emitter);
    let (bytes, count) = packer.billboards(0);
    assert_eq!(count, 10);
    let mut kept: Vec<f32> = bytes
        .chunks_exact(96)
        .map(|record| f32::from_ne_bytes([record[8], record[9], record[10], record[11]]))
        .collect();
    kept.sort_by(f32::total_cmp);
    let mut all: Vec<f32> = emitter.positions().iter().map(|p| p.z).collect();
    all.sort_by(f32::total_cmp);
    assert_eq!(kept, all[90..], "the ten nearest the camera are kept");
}

#[test]
fn a_killed_particle_is_retired_in_the_update_that_killed_it() {
    let desc = EmitterDesc {
        spawn: SpawnDesc {
            bursts: vec![Burst::once(0.0, 1)],
            ..SpawnDesc::default()
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(f32::INFINITY),
            speed: MinMaxCurve::Constant(0.0),
            velocity: [0.0, -5.0, 0.0],
            ..InitDesc::default()
        },
        collision: Some(CollisionDesc {
            kill: true,
            ..CollisionDesc::default()
        }),
        ..EmitterDesc::default()
    };
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(18));
    emitter.teleport(Vec3::new(0.0, 0.5, 0.0), Quat::IDENTITY);
    let ground = |_: f32, _: f32| 0.0;
    let environment = Environment {
        ground: Some(&ground),
        ..Environment::default()
    };
    emitter.update(0.0, &environment);
    assert_eq!(emitter.live(), 1);
    let mut updates = 0;
    while emitter.live() > 0 && updates < 120 {
        let before = emitter.positions()[0].y;
        emitter.update(DT, &environment);
        updates += 1;
        if emitter.live() > 0 {
            assert!(emitter.positions()[0].y > 0.0 || before > 0.0);
        }
    }
    assert_eq!(emitter.live(), 0, "an endless life still ends on a kill");
    assert!(updates < 20, "retired on impact, after {updates} updates");
}

#[test]
fn a_tiled_ribbon_laid_for_tens_of_kilometres_keeps_its_precision() {
    let desc = RibbonDesc {
        max_points: 16,
        lifetime: 1000.0,
        min_vertex_distance: 1.0,
        style: RibbonStyle {
            uv: renew_particles::RibbonUv::Tile { length: 2.0 },
            ..RibbonStyle::default()
        },
        ..RibbonDesc::default()
    };
    let mut ribbon = Ribbon::new(&desc);
    for step in 0..50_000 {
        ribbon.push(Vec3::new(step as f32 * 1.0, 0.0, 0.0));
    }
    let mut rows = Vec::new();
    ribbon.tessellate(Vec3::new(0.0, 5.0, 10.0), &mut rows);
    assert!(rows.len() > 2, "{} rows", rows.len());
    for pair in rows.windows(2) {
        let dv = (pair[1].v - pair[0].v).abs();
        assert!(dv < 0.75, "texture coordinate jumped by {dv}");
    }
    assert!(rows.iter().all(|row| row.v.abs() < 1.0e4));
}

#[test]
fn a_ribbon_tail_retires_smoothly_by_count_and_by_age() {
    for (max_points, lifetime) in [(6, 1000.0), (64, 0.5)] {
        let desc = RibbonDesc {
            max_points,
            lifetime,
            min_vertex_distance: 1.0,
            ..RibbonDesc::default()
        };
        let mut ribbon = Ribbon::new(&desc);
        let mut rows = Vec::new();
        let mut tail: Option<f32> = None;
        for step in 0..400 {
            // Ten centimetres a frame: 6 m/s at 60 Hz.
            ribbon.push(Vec3::new(step as f32 * 0.1, 0.0, 0.0));
            ribbon.update(DT);
            rows.clear();
            ribbon.tessellate(Vec3::new(0.0, 5.0, 10.0), &mut rows);
            let Some(end) = rows.last().map(|row| row.position.x) else {
                continue;
            };
            if let Some(before) = tail
                && step > 120
            {
                assert!(
                    (end - before).abs() < 0.25,
                    "the tail jumped {} m at step {step} ({max_points} points, {lifetime} s)",
                    end - before
                );
            }
            tail = Some(end);
        }
    }
}

#[test]
fn caller_sized_storage_is_bounded() {
    let huge = PackLimits {
        layers: u32::MAX,
        billboards: u32::MAX,
        ribbon_segments: u32::MAX,
        meshes: u32::MAX,
        mesh_instances: u32::MAX,
    }
    .bounded();
    assert!(huge.layers <= 64 && huge.billboards <= 1 << 22 && huge.meshes <= 256);
    let ribbon = Ribbon::new(&RibbonDesc {
        max_points: u32::MAX,
        min_vertex_distance: f32::NAN,
        ..RibbonDesc::default()
    });
    assert!(ribbon.desc().max_points <= renew_particles::MAX_RIBBON_POINTS);
    // An emitter's capacity is capped the same way (at MAX_CAPACITY);
    // not built here, as even the cap is a large pool.
}

// ---- Second review round ----

/// A looping, prewarmed emitter of 100 particles a second living four
/// seconds, culled beyond 50 m.
fn ambient(pause_when_culled: bool) -> EmitterDesc {
    EmitterDesc {
        capacity: 1000,
        duration: 5.0,
        looping: true,
        prewarm: true,
        spawn: SpawnDesc {
            rate_over_time: MinMaxCurve::Constant(100.0),
            ..SpawnDesc::default()
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(4.0),
            speed: MinMaxCurve::Constant(0.0),
            ..InitDesc::default()
        },
        forces: ForcesDesc {
            gravity_scale: MinMaxCurve::Constant(0.0),
            ..ForcesDesc::default()
        },
        lod: renew_particles::LodDesc {
            cull_distance: 50.0,
            pause_when_culled,
            ..renew_particles::LodDesc::default()
        },
        ..EmitterDesc::default()
    }
}

#[test]
fn a_prewarmed_emitter_spawned_out_of_range_is_full_when_the_viewer_arrives() {
    for pause in [true, false] {
        let mut emitter = EmitterInstance::new(&ambient(pause), Seed::from_u64(30));
        let far = Environment {
            viewer: Some(Vec3::new(100.0, 0.0, 0.0)),
            ..still()
        };
        for _ in 0..60 {
            emitter.update(DT, &far);
        }
        let near = Environment {
            viewer: Some(Vec3::new(10.0, 0.0, 0.0)),
            ..still()
        };
        emitter.update(DT, &near);
        assert!(
            emitter.live() >= 350,
            "pause_when_culled {pause}: {} live on arrival",
            emitter.live()
        );
    }
}

#[test]
fn prewarm_work_does_not_grow_with_the_cycle_length() {
    let desc = EmitterDesc {
        duration: 400.0,
        ..ambient(false)
    };
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(31));
    emitter.update(DT, &still());
    assert!(
        emitter.clock() < 20.0,
        "prewarm simulated {} s of a 400 s cycle for 4 s particles",
        emitter.clock()
    );
    assert!(
        (350..=450).contains(&emitter.live()),
        "steady state after prewarm: {}",
        emitter.live()
    );
}

/// Children dispatched by a parent of capacity 16 (100 a second, 0.1 s
/// lives, one child per death) over the given updates.
fn children_after(updates: &[f32]) -> u32 {
    let effect = Effect {
        emitters: vec![
            EmitterDesc {
                capacity: 16,
                looping: true,
                spawn: SpawnDesc {
                    rate_over_time: MinMaxCurve::Constant(100.0),
                    ..SpawnDesc::default()
                },
                init: InitDesc {
                    lifetime: MinMaxCurve::Constant(0.1),
                    speed: MinMaxCurve::Constant(0.0),
                    ..InitDesc::default()
                },
                sub_emitters: vec![SubEmitter {
                    trigger: SubTrigger::Death,
                    emitter: 1,
                    count: 1,
                    ..SubEmitter::default()
                }],
                ..EmitterDesc::default()
            },
            EmitterDesc {
                capacity: 4096,
                spawn: SpawnDesc {
                    rate_over_time: MinMaxCurve::Constant(0.0),
                    ..SpawnDesc::default()
                },
                init: InitDesc {
                    lifetime: MinMaxCurve::Constant(1000.0),
                    speed: MinMaxCurve::Constant(0.0),
                    ..InitDesc::default()
                },
                ..EmitterDesc::default()
            },
        ],
        ..Effect::default()
    };
    let mut instance = EffectInstance::new(&effect, Seed::from_u64(32));
    for &dt in updates {
        instance.update(dt, &still());
    }
    instance.emitters()[1].live()
}

#[test]
fn sub_emitter_triggers_survive_a_long_frame() {
    let steady = children_after(&[DT; 60]);
    let hitch = children_after(&[DT, 59.0 / 60.0]);
    assert!(steady >= 80, "{steady} children at 60 Hz");
    assert!(
        hitch * 10 >= steady * 9,
        "{hitch} children across a one-second hitch, {steady} at 60 Hz"
    );
}

/// Whether a particle thrown at `speed` against a tall wall (with
/// `kill`) survives two seconds, stepped at `dt`.
fn survives_wall(gravity_scale: f32, speed: f32, dt: f32) -> bool {
    let desc = EmitterDesc {
        spawn: SpawnDesc {
            rate_over_time: MinMaxCurve::Constant(0.0),
            ..SpawnDesc::default()
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(100.0),
            speed: MinMaxCurve::Constant(0.0),
            size: MinMaxCurve::Constant(0.1),
            ..InitDesc::default()
        },
        forces: ForcesDesc {
            gravity_scale: MinMaxCurve::Constant(gravity_scale),
            ..ForcesDesc::default()
        },
        collision: Some(CollisionDesc {
            colliders: vec![Collider::Box {
                min: [1.0, -100.0, -5.0],
                max: [2.0, 100.0, 5.0],
            }],
            ground: false,
            kill: true,
            ..CollisionDesc::default()
        }),
        ..EmitterDesc::default()
    };
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(33));
    let environment = Environment::default();
    emitter.update(0.0, &environment);
    emitter.emit_at(Vec3::new(0.7, 0.0, 0.0), Vec3::new(speed, 0.0, 0.0), 1);
    for _ in 0..(2.0 / dt).round() as u32 {
        emitter.update(dt, &environment);
    }
    emitter.live() == 1
}

#[test]
fn a_slow_hit_on_a_wall_is_a_hit_however_heavy_the_particle() {
    for (scale, dt) in [(1.0, 1.0 / 30.0), (3.0, 1.0 / 30.0), (1.0, 0.1)] {
        for speed in [0.8, 1.2] {
            assert!(
                !survives_wall(scale, speed, dt),
                "gravity scale {scale}, step {dt}: a {speed} m/s hit on a wall was not a hit"
            );
        }
    }
}

#[test]
fn a_ball_starting_against_a_thin_solid_does_not_pass_through_it() {
    let past = |speed: f32, collider: Collider, start: f32, beyond: f32| {
        let desc = EmitterDesc {
            capacity: 400,
            shape: SpawnShape::Box {
                half_extents: [0.0, 0.05, 0.05],
                shell: false,
            },
            spawn: SpawnDesc {
                bursts: vec![Burst::once(0.0, 400)],
                ..SpawnDesc::default()
            },
            init: InitDesc {
                lifetime: MinMaxCurve::Constant(2.0),
                speed: MinMaxCurve::Constant(0.0),
                velocity: [speed, 0.0, 0.0],
                size: MinMaxCurve::Constant(0.1),
                ..InitDesc::default()
            },
            collision: Some(CollisionDesc {
                colliders: vec![collider],
                ground: false,
                radius_scale: 0.5,
                ..CollisionDesc::default()
            }),
            ..EmitterDesc::default()
        };
        let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(34));
        emitter.teleport(Vec3::new(start, 0.0, 0.0), Quat::IDENTITY);
        for _ in 0..60 {
            emitter.update(DT, &still());
        }
        emitter.positions().iter().filter(|p| p.x > beyond).count()
    };
    let wall = Collider::Box {
        min: [1.0, -5.0, -5.0],
        max: [1.1, 5.0, 5.0],
    };
    let ball = Collider::Sphere {
        center: [1.3, 0.0, 0.0],
        radius: 0.25,
    };
    for speed in [5.0, 10.0, 20.0, 40.0] {
        assert_eq!(past(speed, wall, 0.98, 1.1), 0, "wall at {speed} m/s");
        assert_eq!(past(speed, ball, 1.02, 1.3), 0, "sphere at {speed} m/s");
    }
}

/// Library effect bytes with one deterministic edit: a bit flip or an
/// aligned four-byte overwrite.
fn mutants(bytes: &[u8], count: usize, mut state: u64) -> Vec<Vec<u8>> {
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    (0..count)
        .map(|_| {
            let mut copy = bytes.to_vec();
            let at = 8 + (next() as usize) % (bytes.len() - 8);
            if next() % 2 == 0 {
                copy[at] ^= 1 << (next() % 8);
            } else {
                let at = (at & !3).min(bytes.len() - 4).max(8);
                let pick = [1.0e-20f32, 1.0e-7, 0.5, 0.500_01, 1.0, 999_999.0, -1.0];
                let value = pick[(next() as usize) % pick.len()];
                copy[at..at + 4].copy_from_slice(&value.to_le_bytes());
            }
            copy
        })
        .collect()
}

#[test]
fn whatever_loads_saves_to_bytes_that_load() {
    use renew_curve::Key;
    // Steep but honest curves built in code: a linear jump over 1e-5 of
    // life, and smooth keys a hair apart.
    let jump = Curve::from_keys(vec![
        Key::linear(0.0, 0.0),
        Key::linear(0.5, 0.0),
        Key::linear(0.500_01, 20.0),
        Key::linear(1.0, 20.0),
    ]);
    let close = Curve::from_keys(vec![
        Key::new(0.0, 1.0),
        Key::new(0.3, 1.0),
        Key::new(0.300_000_1, 5.0),
        Key::new(1.0, 5.0),
    ]);
    for curve in [jump, close] {
        let effect = Effect {
            emitters: vec![EmitterDesc {
                over_life: OverLifetime {
                    size: Some(over(curve)),
                    ..OverLifetime::default()
                },
                ..EmitterDesc::default()
            }],
            ..Effect::default()
        };
        assert_eq!(effect.validate(&EffectLimits::default()), Ok(()));
        let back = Effect::from_bytes(&effect.to_bytes());
        assert_eq!(
            back.as_ref(),
            Ok(&effect),
            "a steep curve does not load back"
        );
    }
    // Damaged library files: every one that loads re-saves loadable.
    let mut accepted = 0;
    for (index, (name, effect)) in library::all().into_iter().enumerate() {
        for bytes in mutants(&effect.to_bytes(), 1500, 0x9E37_79B9 + index as u64) {
            let Ok(loaded) = Effect::from_bytes(&bytes) else {
                continue;
            };
            accepted += 1;
            let again = Effect::from_bytes(&loaded.to_bytes());
            assert!(
                again.is_ok(),
                "{name}: a mutant loads but its re-save is refused: {again:?}"
            );
            assert_eq!(loaded.validate(&EffectLimits::default()), Ok(()));
        }
    }
    assert!(accepted > 1000, "only {accepted} mutants loaded");
}

#[test]
fn a_full_particle_trail_retires_its_tail_smoothly() {
    let desc = EmitterDesc {
        spawn: SpawnDesc {
            bursts: vec![Burst::once(0.0, 1)],
            ..SpawnDesc::default()
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(100.0),
            speed: MinMaxCurve::Constant(0.0),
            velocity: [6.0, 0.0, 0.0],
            ..InitDesc::default()
        },
        forces: ForcesDesc {
            gravity_scale: MinMaxCurve::Constant(0.0),
            ..ForcesDesc::default()
        },
        trail: Some(TrailDesc {
            max_points: 6,
            lifetime: 1000.0,
            min_vertex_distance: 1.0,
            ..TrailDesc::default()
        }),
        ..EmitterDesc::default()
    };
    let mut emitter = EmitterInstance::new(&desc, Seed::from_u64(35));
    let mut scratch = renew_particles::StripScratch::default();
    let mut rows = Vec::new();
    let mut tail: Option<f32> = None;
    for step in 0..400 {
        emitter.update(DT, &still());
        rows.clear();
        emitter.tessellate_trails(Vec3::new(0.0, 5.0, 10.0), &mut scratch, &mut rows);
        let Some(end) = rows.last().map(|row| row.position.x) else {
            continue;
        };
        if let Some(before) = tail
            && step > 120
        {
            assert!(
                (end - before).abs() < 0.25,
                "the trail's tail jumped {} m at step {step}",
                end - before
            );
        }
        tail = Some(end);
    }
}

#[test]
fn a_full_buffer_keeps_the_nearest_instances() {
    let effect = Effect {
        emitters: vec![EmitterDesc {
            capacity: 100,
            spawn: SpawnDesc {
                bursts: vec![Burst::once(0.0, 100)],
                ..SpawnDesc::default()
            },
            init: InitDesc {
                lifetime: MinMaxCurve::Constant(10.0),
                speed: MinMaxCurve::Constant(0.0),
                ..InitDesc::default()
            },
            forces: ForcesDesc {
                gravity_scale: MinMaxCurve::Constant(0.0),
                ..ForcesDesc::default()
            },
            ..EmitterDesc::default()
        }],
        ..Effect::default()
    };
    let mut player = EffectPlayer::new(Seed::from_u64(36));
    let id = player.register(&effect);
    player.spawn(
        id,
        Vec3::new(0.0, 0.0, -30.0),
        Quat::IDENTITY,
        PlayMode::OneShot,
    );
    player.spawn(id, Vec3::ZERO, Quat::IDENTITY, PlayMode::OneShot);
    player.spawn(
        id,
        Vec3::new(0.0, 0.0, -60.0),
        Quat::IDENTITY,
        PlayMode::OneShot,
    );
    player.update(DT, &still());
    let mut packer = Packer::new(&PackLimits {
        billboards: 150,
        ..PackLimits::default()
    });
    packer.begin(&view_from(Vec3::new(0.0, 0.0, 40.0)));
    packer.add_player(&player);
    let (bytes, count) = packer.billboards(0);
    assert_eq!(count, 150);
    let depths: Vec<f32> = bytes
        .chunks_exact(96)
        .map(|record| f32::from_ne_bytes([record[8], record[9], record[10], record[11]]))
        .collect();
    let near = depths.iter().filter(|z| **z > -1.0).count();
    let middle = depths
        .iter()
        .filter(|z| (-31.0..-29.0).contains(*z))
        .count();
    assert_eq!(near, 100, "the nearest instance is packed whole");
    assert_eq!(middle, 50, "the next nearest takes what is left");
    assert!(
        depths[..50].iter().all(|z| *z < -29.0) && depths[50..].iter().all(|z| *z > -1.0),
        "instances still draw far to near"
    );
    assert_eq!(packer.stats().dropped, 150);
}

#[test]
fn hostile_calls_on_ribbons_samplers_and_the_player_stay_total() {
    // A single NaN push does not kill a ribbon.
    let mut ribbon = Ribbon::new(&RibbonDesc {
        max_points: 32,
        lifetime: 10.0,
        min_vertex_distance: 0.5,
        ..RibbonDesc::default()
    });
    let mut rows = Vec::new();
    for step in 0..120 {
        let x = step as f32 * 0.1;
        if step == 10 {
            ribbon.push(Vec3::new(f32::NAN, 0.0, 0.0));
            ribbon.push_with(
                Vec3::new(x, 0.0, 0.0),
                Vec3::ZERO,
                [f32::NAN; 4],
                f32::INFINITY,
            );
        }
        ribbon.push(Vec3::new(x, 0.0, 0.0));
        ribbon.update(DT);
    }
    ribbon.tessellate(Vec3::new(0.0, 5.0, 10.0), &mut rows);
    assert!(rows.len() > 10, "{} rows after a NaN push", rows.len());
    assert!(rows.iter().all(|row| row.position.is_finite()
        && row.side.is_finite()
        && row.color.iter().all(|c| c.is_finite())));
    // A sampler asked for absurd resolution stays bounded.
    let mut calls = 0usize;
    let curve = renew_particles::value::sampled(usize::MAX, |t| {
        calls += 1;
        t
    });
    assert!(calls <= 1 << 16, "{calls} samples");
    assert!((curve.sample(0.5) - 0.5).abs() < 1.0e-3);
    // A pooled spawn with a broken rotation plays where it was asked to.
    let mut player = EffectPlayer::new(Seed::from_u64(37));
    let id = player.register(&library::smoke_puff());
    let first = player.spawn(
        id,
        Vec3::new(100.0, 0.0, 0.0),
        Quat::IDENTITY,
        PlayMode::OneShot,
    );
    assert!(first.is_some());
    for _ in 0..600 {
        player.update(DT, &Environment::default());
    }
    assert_eq!(player.active(), 0, "the first puff has finished");
    let broken = Quat::new(f32::NAN, 0.0, 0.0, 1.0);
    let second = player.spawn(id, Vec3::ZERO, broken, PlayMode::OneShot);
    let position = second
        .and_then(|h| player.get(h))
        .map(EffectInstance::position);
    assert_eq!(position, Some(Vec3::ZERO));
    assert!(
        player
            .spawn(
                id,
                Vec3::new(f32::NAN, 0.0, 0.0),
                Quat::IDENTITY,
                PlayMode::OneShot
            )
            .is_none(),
        "an effect cannot be placed at NaN"
    );
}

#[test]
fn an_effects_bounds_cover_its_ribbons() {
    let mut instance = EffectInstance::new(&library::tyre_smoke(), Seed::from_u64(38));
    instance.teleport(Vec3::ZERO, Quat::IDENTITY);
    for step in 0..120 {
        instance.set_transform(Vec3::new(step as f32 * 0.2, 0.0, 0.0), Quat::IDENTITY);
        instance.update(DT, &Environment::default());
    }
    instance.stop(renew_particles::StopMode::Emitting);
    for _ in 0..300 {
        instance.update(DT, &Environment::default());
    }
    assert_eq!(instance.live_particles(), 0);
    let ribbon = &instance.ribbons()[0];
    assert!(!ribbon.is_empty(), "the skid mark is still there");
    let bounds = instance.bounds();
    assert!(bounds.is_some(), "a visible ribbon has bounds");
    let bounds = bounds.unwrap_or(renew_math::Aabb3::new(Vec3::ZERO, Vec3::ZERO));
    for point in ribbon.points() {
        let p = point.position;
        assert!(
            p.x >= bounds.min.x
                && p.x <= bounds.max.x
                && p.z >= bounds.min.z
                && p.z <= bounds.max.z,
            "{p:?} outside {bounds:?}"
        );
    }
}

#[test]
fn a_file_cannot_ask_for_unbounded_work_per_step() {
    let limits = EffectLimits::default();
    let refused = |desc: EmitterDesc| {
        let effect = Effect {
            emitters: vec![desc],
            ..Effect::default()
        };
        matches!(
            Effect::from_bytes(&effect.to_bytes()),
            Err(EffectError::TooLarge { .. })
        )
    };
    let many = limits.colliders as usize + 1;
    assert!(refused(EmitterDesc {
        collision: Some(CollisionDesc {
            colliders: vec![
                Collider::Sphere {
                    center: [0.0; 3],
                    radius: 1.0
                };
                many
            ],
            ..CollisionDesc::default()
        }),
        ..EmitterDesc::default()
    }));
    assert!(refused(EmitterDesc {
        forces: ForcesDesc {
            vortices: vec![renew_particles::Vortex::default(); limits.vortices as usize + 1],
            ..ForcesDesc::default()
        },
        ..EmitterDesc::default()
    }));
    assert!(refused(EmitterDesc {
        forces: ForcesDesc {
            attractors: vec![renew_particles::Attractor::default(); limits.attractors as usize + 1],
            ..ForcesDesc::default()
        },
        ..EmitterDesc::default()
    }));
    assert!(refused(EmitterDesc {
        spawn: SpawnDesc {
            bursts: vec![Burst::once(0.0, 1); limits.bursts as usize + 1],
            ..SpawnDesc::default()
        },
        ..EmitterDesc::default()
    }));
    assert!(refused(EmitterDesc {
        sub_emitters: vec![SubEmitter::default(); limits.sub_emitters as usize + 1],
        ..EmitterDesc::default()
    }));
}
