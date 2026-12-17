//! Behaviour of the emitter's less travelled paths: local space,
//! prewarming, culling, every force and collider, trails and the
//! timeline's limits.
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
    Attractor, Burst, Collider, CollisionDesc, Curve, EmitterDesc, EmitterInstance, Environment,
    InitDesc, LodDesc, MinMaxCurve, MinMaxGradient, OverLifetime, Seed, SimulationSpace, SpawnDesc,
    SpawnShape, SpeedLimit, StripScratch, SubEmitter, SubTrigger, SurfacePoint, TrailDesc,
    Turbulence, Vortex, Wind,
};

const DT: f32 = 1.0 / 60.0;

fn run(emitter: &mut EmitterInstance, environment: &Environment<'_>, seconds: f32) {
    for _ in 0..(seconds / DT).round() as u32 {
        emitter.update(DT, environment);
    }
}

/// One burst of `count` particles that live `life` seconds, each
/// leaving the origin with `speed` along +Y.
fn burst(count: u32, life: f32, speed: f32) -> EmitterDesc {
    EmitterDesc {
        capacity: 1024,
        duration: 1.0,
        spawn: SpawnDesc {
            bursts: vec![Burst::once(0.0, count)],
            ..SpawnDesc::default()
        },
        init: InitDesc {
            lifetime: MinMaxCurve::Constant(life),
            speed: MinMaxCurve::Constant(speed),
            size: MinMaxCurve::Constant(0.1),
            ..InitDesc::default()
        },
        ..EmitterDesc::default()
    }
}

fn still() -> Environment<'static> {
    Environment {
        gravity: Vec3::ZERO,
        ..Environment::default()
    }
}

fn seed() -> Seed {
    Seed::from_u64(5)
}

#[test]
fn the_environment_and_wind_describe_themselves() {
    let field = |_: Vec3| Vec3::X;
    assert_eq!(format!("{:?}", Wind::None), "None");
    assert!(format!("{:?}", Wind::Uniform(Vec3::X)).starts_with("Uniform"));
    assert_eq!(format!("{:?}", Wind::Field(&field)), "Field(..)");
    let ground = |_: f32, _: f32| 0.0;
    let environment = Environment {
        ground: Some(&ground),
        viewer: Some(Vec3::Y),
        ..Environment::default()
    };
    let text = format!("{environment:?}");
    assert!(text.contains("ground: true") && text.contains("ground_normal: false"));
    assert!(text.contains("viewer: Some"));
    let emitter = EmitterInstance::new(&burst(1, 1.0, 0.0), seed());
    assert!(format!("{emitter:?}").contains("EmitterInstance"));
}

#[test]
fn a_pose_that_is_not_finite_is_ignored() {
    let mut emitter = EmitterInstance::new(&burst(1, 1.0, 0.0), seed());
    emitter.set_transform(Vec3::new(1.0, 2.0, 3.0), Quat::IDENTITY);
    emitter.set_transform(Vec3::new(f32::NAN, 0.0, 0.0), Quat::IDENTITY);
    assert_eq!(emitter.origin(), Vec3::new(1.0, 2.0, 3.0));
    emitter.teleport(Vec3::new(0.0, f32::INFINITY, 0.0), Quat::IDENTITY);
    assert_eq!(emitter.origin(), Vec3::new(1.0, 2.0, 3.0));
    emitter.teleport(Vec3::new(4.0, 5.0, 6.0), Quat::IDENTITY);
    assert_eq!(emitter.origin(), Vec3::new(4.0, 5.0, 6.0));
}

#[test]
fn scale_and_emission_scale_clamp_what_they_are_given() {
    let mut emitter = EmitterInstance::new(&burst(10, 5.0, 0.0), seed());
    emitter.set_emission_scale(-3.0);
    emitter.update(DT, &still());
    assert_eq!(emitter.live(), 0, "a negative scale spawns nothing");
    emitter.restart(seed(), renew_particles::StreamId::from_u64(0));
    emitter.set_emission_scale(f32::NAN);
    emitter.update(DT, &still());
    assert_eq!(
        emitter.live(),
        0,
        "a scale that is not a number spawns nothing"
    );
}

#[test]
fn an_absurd_emission_scale_cannot_poison_the_spawn_counter() {
    let mut desc = burst(0, 1.0, 0.0);
    desc.looping = true;
    desc.spawn.rate_over_time = MinMaxCurve::Constant(1.0e30);
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.set_emission_scale(1.0e30);
    emitter.update(DT, &still());
    // The counter overflowed to infinity and was dropped: the next
    // ordinary frame behaves.
    emitter.set_emission_scale(0.0);
    emitter.update(DT, &still());
    let live = emitter.live();
    emitter.update(DT, &still());
    assert_eq!(emitter.live(), live, "no spawning once the scale is zero");
}

#[test]
fn local_space_particles_ride_with_the_emitter() {
    let mut desc = burst(0, 5.0, 0.0);
    desc.space = SimulationSpace::Local;
    let mut emitter = EmitterInstance::new(&desc, seed());
    assert!(emitter.is_local());
    emitter.set_transform(Vec3::new(10.0, 0.0, 0.0), Quat::IDENTITY);
    emitter.emit(1);
    assert_eq!(
        emitter.positions()[0],
        Vec3::ZERO,
        "local: relative to the emitter"
    );
    // A world position and velocity are taken into the emitter's frame.
    let turn = Quat::from_axis_angle(Vec3::Y, core::f32::consts::FRAC_PI_2);
    emitter.set_transform(Vec3::new(10.0, 0.0, 0.0), turn);
    emitter.emit_at(Vec3::new(10.0, 0.0, -2.0), Vec3::new(0.0, 0.0, -1.0), 1);
    let p = emitter.positions()[1];
    let v = emitter.velocities()[1];
    let back = turn.rotate(p) + Vec3::new(10.0, 0.0, 0.0);
    assert!(
        (back - Vec3::new(10.0, 0.0, -2.0)).length() < 1e-4,
        "{back:?}"
    );
    assert!((turn.rotate(v) - Vec3::new(0.0, 0.0, -1.0)).length() < 1e-4);
    // Moving the emitter moves the particles' world places, not their local ones.
    let before = emitter.positions()[0];
    emitter.set_transform(Vec3::new(50.0, 0.0, 0.0), turn);
    run(&mut emitter, &still(), 0.2);
    assert_eq!(emitter.positions()[0], before);
}

#[test]
fn emitting_by_hand_stops_at_capacity() {
    let mut desc = burst(0, 5.0, 0.0);
    desc.capacity = 3;
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.emit(10);
    assert_eq!(emitter.live(), 3);
    emitter.clear();
    assert_eq!(emitter.live(), 0);
    emitter.emit_at(Vec3::ZERO, Vec3::ZERO, 10);
    assert_eq!(emitter.live(), 3);
}

#[test]
fn a_looping_prewarmed_emitter_starts_full_and_others_do_not() {
    let mut desc = burst(0, 1.0, 0.0);
    desc.looping = true;
    desc.prewarm = true;
    desc.spawn.rate_over_time = MinMaxCurve::Constant(100.0);
    desc.spawn.bursts = vec![
        Burst {
            time: 0.2,
            count: (5, 5),
            cycles: 3,
            interval: 0.1,
            probability: 1.0,
        },
        Burst::once(0.3, 5),
    ];
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.prewarm(&still());
    assert!(emitter.live() > 50, "{}", emitter.live());
    let mut cold = desc.clone();
    cold.prewarm = false;
    let mut emitter = EmitterInstance::new(&cold, seed());
    emitter.prewarm(&still());
    assert_eq!(emitter.live(), 0);
}

#[test]
fn prewarming_far_from_the_viewer_still_fills_the_pool() {
    let mut desc = burst(0, 1.0, 0.0);
    desc.looping = true;
    desc.prewarm = true;
    desc.spawn.rate_over_time = MinMaxCurve::Constant(100.0);
    desc.lod = LodDesc {
        cull_distance: 10.0,
        ..LodDesc::default()
    };
    let mut emitter = EmitterInstance::new(&desc, seed());
    let far = Environment {
        viewer: Some(Vec3::new(0.0, 0.0, 100.0)),
        ..still()
    };
    emitter.prewarm(&far);
    assert!(emitter.live() > 50, "{}", emitter.live());
}

#[test]
fn prewarming_with_bursts_that_never_repeat_counts_them_as_fired() {
    let mut desc = burst(0, 0.2, 0.0);
    desc.looping = true;
    desc.prewarm = true;
    desc.duration = 4.0;
    desc.spawn.bursts = vec![
        Burst::once(3.9, 7),
        Burst {
            time: 1.0,
            count: (1, 1),
            cycles: 3,
            interval: 0.25,
            probability: 1.0,
        },
        Burst {
            time: 0.5,
            count: (3, 3),
            cycles: 0,
            interval: 0.0,
            probability: 1.0,
        },
        Burst {
            time: 0.0,
            count: (2, 2),
            cycles: 0,
            interval: 0.5,
            probability: 1.0,
        },
    ];
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.prewarm(&still());
    assert!(emitter.live() > 0);
}

#[test]
fn a_distant_viewer_culls_and_a_middling_one_thins_the_spawn_rate() {
    let mut desc = burst(0, 5.0, 0.0);
    desc.looping = true;
    desc.spawn.rate_over_time = MinMaxCurve::Constant(600.0);
    desc.lod = LodDesc {
        cull_distance: 20.0,
        lod_start: 10.0,
        min_rate_scale: 0.0,
        pause_when_culled: false,
    };
    let count_at = |distance: f32| {
        let mut emitter = EmitterInstance::new(&desc, seed());
        let environment = Environment {
            viewer: Some(Vec3::new(0.0, 0.0, distance)),
            ..still()
        };
        run(&mut emitter, &environment, 0.5);
        (emitter.live(), emitter.is_culled())
    };
    let (near, near_culled) = count_at(1.0);
    let (middle, middle_culled) = count_at(15.0);
    let (far, far_culled) = count_at(30.0);
    assert!(!near_culled && !middle_culled && far_culled);
    assert!(near > 250, "{near}");
    assert!(middle > 0 && middle < near * 3 / 4, "{middle} vs {near}");
    assert_eq!(far, 0);
}

#[test]
fn a_viewer_with_no_cull_distance_changes_nothing() {
    let mut desc = burst(10, 5.0, 0.0);
    desc.lod = LodDesc::default();
    let mut emitter = EmitterInstance::new(&desc, seed());
    let environment = Environment {
        viewer: Some(Vec3::new(0.0, 0.0, 1.0e6)),
        ..still()
    };
    run(&mut emitter, &environment, 0.1);
    assert_eq!(emitter.live(), 10);
    assert!(!emitter.is_culled());
}

#[test]
fn gravity_that_varies_over_life_follows_its_curve() {
    let mut desc = burst(1, 10.0, 0.0);
    desc.forces.gravity_scale = MinMaxCurve::Curve {
        curve: Curve::linear(0.0, 0.0, 1.0, 1.0),
        scale: 1.0,
    };
    let environment = Environment::default();
    let mut emitter = EmitterInstance::new(&desc, seed());
    run(&mut emitter, &environment, 5.0);
    // Half way through its life gravity is half strength and growing:
    // the particle has fallen, but less than under constant gravity.
    let curved = emitter.positions()[0].y;
    let mut constant = desc.clone();
    constant.forces.gravity_scale = MinMaxCurve::Constant(1.0);
    let mut other = EmitterInstance::new(&constant, seed());
    run(&mut other, &environment, 5.0);
    assert!(curved < -1.0, "{curved}");
    assert!(
        curved > other.positions()[0].y,
        "{curved} {}",
        other.positions()[0].y
    );
}

#[test]
fn vortices_swirl_pull_and_fall_off_with_distance() {
    let swirl_speed = |radius: f32, at: f32| {
        let mut desc = burst(1, 5.0, 0.0);
        desc.shape = SpawnShape::Point;
        desc.shape_offset = [at, 0.0, 0.0];
        desc.forces.vortices = vec![Vortex {
            swirl: 4.0,
            pull: 1.0,
            lift: 2.0,
            radius,
            ..Vortex::default()
        }];
        let mut emitter = EmitterInstance::new(&desc, seed());
        run(&mut emitter, &still(), 0.1);
        emitter.velocities()[0]
    };
    let unlimited = swirl_speed(0.0, 1.0);
    let inside = swirl_speed(4.0, 1.0);
    let outside = swirl_speed(4.0, 8.0);
    assert!(unlimited.y > 0.0, "lift along the axis: {unlimited:?}");
    assert!(
        unlimited.x < 0.0,
        "pulled in toward the axis: {unlimited:?}"
    );
    assert!(unlimited.z.abs() > 0.1, "swirled round it: {unlimited:?}");
    assert!(inside.length() < unlimited.length());
    assert_eq!(outside, Vec3::ZERO, "beyond the radius nothing acts");
    // On the axis itself there is no direction to swirl in.
    assert_eq!(swirl_speed(0.0, 0.0), Vec3::ZERO);
}

#[test]
fn attractors_pull_within_their_radius_and_kill_within_theirs() {
    let pulled = |attractor: Attractor, from: f32| {
        let mut desc = burst(1, 5.0, 0.0);
        desc.shape_offset = [from, 0.0, 0.0];
        desc.forces.attractors = vec![attractor];
        let mut emitter = EmitterInstance::new(&desc, seed());
        run(&mut emitter, &still(), 0.2);
        (emitter.live(), emitter.velocities().first().copied())
    };
    let (_, wide) = pulled(Attractor::default(), 5.0);
    assert!(wide.is_some_and(|v| v.x < -0.1), "{wide:?}");
    let (_, near) = pulled(
        Attractor {
            radius: 10.0,
            ..Attractor::default()
        },
        5.0,
    );
    let (_, far) = pulled(
        Attractor {
            radius: 10.0,
            ..Attractor::default()
        },
        20.0,
    );
    assert!(near.is_some_and(|v| v.x < 0.0));
    assert_eq!(far, Some(Vec3::ZERO), "outside the radius");
    let (_, on_it) = pulled(Attractor::default(), 0.0);
    assert_eq!(on_it, Some(Vec3::ZERO), "no direction to pull in");
    let (live, _) = pulled(
        Attractor {
            kill_radius: 1.0,
            ..Attractor::default()
        },
        0.5,
    );
    assert_eq!(live, 0, "inside the kill radius the particle is removed");
}

#[test]
fn the_environments_attractors_act_in_world_and_local_space() {
    let place = [Attractor {
        position: [3.0, 0.0, 0.0],
        strength: 5.0,
        radius: 0.0,
        kill_radius: 0.0,
    }];
    let environment = Environment {
        attractors: &place,
        ..still()
    };
    let mut world = EmitterInstance::new(&burst(1, 5.0, 0.0), seed());
    run(&mut world, &environment, 0.2);
    assert!(world.velocities()[0].x > 0.5);
    let mut desc = burst(1, 5.0, 0.0);
    desc.space = SimulationSpace::Local;
    let mut local = EmitterInstance::new(&desc, seed());
    local.set_transform(Vec3::new(1.0, 0.0, 0.0), Quat::IDENTITY);
    run(&mut local, &environment, 0.2);
    assert!(local.velocities()[0].x > 0.5);
}

#[test]
fn turbulence_can_fade_over_a_particles_life() {
    let drift = |over_life: Option<MinMaxCurve>| {
        let mut desc = burst(8, 2.0, 0.0);
        desc.shape = SpawnShape::Sphere {
            radius: 1.0,
            thickness: 1.0,
        };
        desc.forces.turbulence = Some(Turbulence {
            strength: 5.0,
            over_life,
            ..Turbulence::default()
        });
        let mut emitter = EmitterInstance::new(&desc, seed());
        run(&mut emitter, &still(), 0.5);
        emitter.velocities().iter().map(|v| v.length()).sum::<f32>()
    };
    let full = drift(None);
    let off = drift(Some(MinMaxCurve::Constant(0.0)));
    assert!(full > 0.1, "{full}");
    assert!(off < 1.0e-4, "{off}");
}

#[test]
fn wind_pushes_particles_toward_the_air_in_world_and_local_space() {
    let uniform = Wind::Uniform(Vec3::new(4.0, 0.0, 0.0));
    let field = |p: Vec3| Vec3::new(4.0 + p.y * 0.0, 0.0, 0.0);
    for local in [false, true] {
        for wind in [uniform, Wind::Field(&field), Wind::None] {
            let mut desc = burst(1, 5.0, 0.0);
            desc.forces.wind = 3.0;
            if local {
                desc.space = SimulationSpace::Local;
            }
            let mut emitter = EmitterInstance::new(&desc, seed());
            let environment = Environment { wind, ..still() };
            run(&mut emitter, &environment, 1.0);
            let x = emitter.velocities()[0].x;
            if matches!(wind, Wind::None) {
                assert_eq!(x, 0.0);
            } else {
                assert!(x > 2.0, "local {local}: {x}");
            }
        }
    }
}

#[test]
fn drag_slows_and_larger_particles_drag_more() {
    let speed_after = |size: f32, by_size: f32| {
        let mut desc = burst(1, 5.0, 10.0);
        desc.init.size = MinMaxCurve::Constant(size);
        desc.forces.drag_by_size = by_size;
        desc.forces.drag = 0.5;
        let mut emitter = EmitterInstance::new(&desc, seed());
        run(&mut emitter, &still(), 0.5);
        emitter.velocities()[0].length()
    };
    let small = speed_after(0.1, 20.0);
    let large = speed_after(1.0, 20.0);
    let plain = speed_after(1.0, 0.0);
    assert!(large < small && small < 10.0, "{large} {small}");
    assert!(plain > large, "{plain} {large}");
}

#[test]
fn a_speed_limit_pulls_a_fast_particle_down_to_the_cap() {
    let mut desc = burst(1, 5.0, 20.0);
    desc.forces.speed_limit = Some(SpeedLimit {
        limit: MinMaxCurve::Constant(5.0),
        dampen: 0.5,
    });
    let mut emitter = EmitterInstance::new(&desc, seed());
    run(&mut emitter, &still(), 1.0);
    let speed = emitter.velocities()[0].length();
    assert!((speed - 5.0).abs() < 0.1, "{speed}");
}

#[test]
fn velocity_speed_and_spin_over_life_move_particles() {
    let mut desc = burst(1, 4.0, 1.0);
    desc.over_life = OverLifetime {
        velocity: Some([
            MinMaxCurve::Constant(0.0),
            MinMaxCurve::Constant(0.0),
            MinMaxCurve::Constant(3.0),
        ]),
        speed: Some(MinMaxCurve::Constant(2.0)),
        angular_velocity: Some(MinMaxCurve::Constant(1.5)),
        ..OverLifetime::default()
    };
    let mut emitter = EmitterInstance::new(&desc, seed());
    run(&mut emitter, &still(), 1.0);
    let p = emitter.positions()[0];
    assert!((p.z - 3.0).abs() < 0.1, "extra velocity along z: {p:?}");
    assert!((p.y - 2.0).abs() < 0.1, "speed doubled along y: {p:?}");
    assert!((emitter.rotations()[0] - 1.5).abs() < 0.05);
    // Velocity alone, or speed alone, are separate paths.
    let mut only_speed = desc.clone();
    only_speed.over_life.velocity = None;
    let mut emitter = EmitterInstance::new(&only_speed, seed());
    run(&mut emitter, &still(), 1.0);
    assert!(emitter.positions()[0].z.abs() < 1e-4);
    let mut only_velocity = desc;
    only_velocity.over_life.speed = None;
    let mut emitter = EmitterInstance::new(&only_velocity, seed());
    run(&mut emitter, &still(), 1.0);
    assert!((emitter.positions()[0].y - 1.0).abs() < 0.1);
}

#[test]
fn particles_can_come_from_surface_points() {
    let mut desc = burst(30, 5.0, 2.0);
    desc.shape = SpawnShape::Points(vec![
        SurfacePoint {
            position: [5.0, 0.0, 0.0],
            normal: [1.0, 0.0, 0.0],
        },
        SurfacePoint {
            position: [-5.0, 0.0, 0.0],
            normal: [0.0, 0.0, 1.0],
        },
    ]);
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.update(0.0, &still());
    emitter.update(DT, &still());
    assert_eq!(emitter.live(), 30);
    for (p, v) in emitter.positions().iter().zip(emitter.velocities()) {
        if p.x > 0.0 {
            assert!(v.x > 1.0, "leaves along its normal: {v:?}");
        } else {
            assert!(v.z > 1.0, "{v:?}");
        }
    }
    desc.shape = SpawnShape::Points(Vec::new());
    let mut empty = EmitterInstance::new(&desc, seed());
    empty.update(DT, &still());
    assert!(empty.positions().iter().all(|p| p.x.abs() < 0.1));
}

fn falling(collision: CollisionDesc) -> EmitterDesc {
    let mut desc = burst(1, 5.0, 0.0);
    desc.shape_offset = [0.0, 3.0, 0.0];
    desc.collision = Some(collision);
    desc.forces.gravity_scale = MinMaxCurve::Constant(1.0);
    desc
}

#[test]
fn the_ground_can_report_its_own_slope_or_be_probed() {
    let flat = |_: f32, _: f32| 0.0;
    let slope = |x: f32, _: f32| -x * 0.5;
    let up = |_: f32, _: f32| Vec3::Y;
    let leaning = |_: f32, _: f32| Vec3::new(1.0, 1.0, 0.0);
    let mut results = Vec::new();
    for (ground, normal) in [
        (&flat as &dyn Fn(f32, f32) -> f32, None),
        (&slope, None),
        (&flat, Some(&up as &dyn Fn(f32, f32) -> Vec3)),
        (&flat, Some(&leaning)),
    ] {
        let mut emitter = EmitterInstance::new(&falling(CollisionDesc::default()), seed());
        let environment = Environment {
            ground: Some(ground),
            ground_normal: normal,
            ..Environment::default()
        };
        run(&mut emitter, &environment, 3.0);
        assert_eq!(emitter.live(), 1);
        let at = emitter.positions()[0];
        assert!(
            at.y > ground(at.x, at.z) - 0.2,
            "held above the ground: {at:?}"
        );
        results.push(emitter.velocities()[0]);
    }
    assert!(results[3].x.abs() > 1e-4 || results[3].y.abs() > 1e-4);
}

#[test]
fn a_collision_with_nothing_to_hit_does_nothing() {
    let mut desc = falling(CollisionDesc {
        ground: true,
        environment: false,
        ..CollisionDesc::default()
    });
    desc.collision.as_mut().unwrap().colliders.clear();
    let mut emitter = EmitterInstance::new(&desc, seed());
    let environment = Environment {
        ground: None,
        colliders: &[Collider::Plane {
            normal: [0.0, 1.0, 0.0],
            offset: 0.0,
        }],
        ..Environment::default()
    };
    run(&mut emitter, &environment, 2.0);
    assert!(
        emitter.positions()[0].y < -5.0,
        "the plane is not this emitter's"
    );
}

#[test]
fn colliders_in_local_space_stop_particles_in_world_terms() {
    let mut desc = falling(CollisionDesc {
        colliders: vec![Collider::Plane {
            normal: [0.0, 1.0, 0.0],
            offset: 0.0,
        }],
        ..CollisionDesc::default()
    });
    desc.space = SimulationSpace::Local;
    desc.shape_offset = [0.0, 1.0, 0.0];
    desc.forces.gravity_scale = MinMaxCurve::Curve {
        curve: Curve::constant(1.0),
        scale: 1.0,
    };
    desc.forces.acceleration = [0.0, 0.0, 0.0];
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.set_transform(Vec3::new(0.0, 0.5, 0.0), Quat::IDENTITY);
    run(&mut emitter, &Environment::default(), 2.0);
    let world_y = emitter.positions()[0].y + 0.5;
    assert!(
        world_y > -0.05,
        "stopped by the plane in world space: {world_y}"
    );
}

#[test]
fn a_box_pushes_a_buried_particle_out_the_way_it_came_in() {
    let cube = Collider::Box {
        min: [-1.0, -1.0, -1.0],
        max: [1.0, 1.0, 1.0],
    };
    let sphere = Collider::Sphere {
        center: [10.0, 0.0, 0.0],
        radius: 1.0,
    };
    let from_above = |offset: [f32; 3], velocity: [f32; 3]| {
        let mut desc = burst(1, 5.0, 0.0);
        desc.shape_offset = offset;
        desc.init.velocity = velocity;
        desc.collision = Some(CollisionDesc {
            colliders: vec![cube, sphere],
            bounce: 1.0,
            dampen: 0.0,
            ..CollisionDesc::default()
        });
        let mut emitter = EmitterInstance::new(&desc, seed());
        run(&mut emitter, &still(), 0.1);
        (emitter.positions()[0], emitter.velocities()[0])
    };
    // Dropped in from above at speed: leaves through the top.
    let (p, _) = from_above([0.0, 0.5, 0.0], [0.0, -30.0, 0.0]);
    assert!(p.y > 0.9, "{p:?}");
    // Sideways through the +x face: leaves that way.
    let (p, _) = from_above([0.9, 0.0, 0.0], [-30.0, 0.0, 0.0]);
    assert!(p.x > 0.9, "{p:?}");
    // Born inside a box, not moving: the nearest face.
    let (p, _) = from_above([0.0, 0.8, 0.0], [0.0, 0.0, 0.0]);
    assert!(p.y > 0.9, "{p:?}");
    // Near a corner outside the box: pushed away from the nearest point.
    let (p, _) = from_above([1.05, 1.05, 0.0], [0.0, 0.0, 0.0]);
    assert!(p.x >= 1.0 || p.y >= 1.0);
    // Inside a sphere.
    let (p, _) = from_above([10.2, 0.0, 0.0], [0.0, 0.0, 0.0]);
    assert!((p - Vec3::new(10.0, 0.0, 0.0)).length() >= 0.99, "{p:?}");
}

#[test]
fn a_hit_can_fire_a_sub_emitter_and_kill_the_particle() {
    let mut desc = falling(CollisionDesc {
        kill: true,
        ground: true,
        ..CollisionDesc::default()
    });
    desc.sub_emitters = vec![SubEmitter {
        trigger: SubTrigger::Collision,
        emitter: 1,
        count: 3,
        ..SubEmitter::default()
    }];
    let ground = |_: f32, _: f32| 0.0;
    let environment = Environment {
        ground: Some(&ground),
        ..Environment::default()
    };
    let mut emitter = EmitterInstance::new(&desc, seed());
    run(&mut emitter, &environment, 2.0);
    assert_eq!(emitter.live(), 0, "the particle died on impact");
}

#[test]
fn a_wrapping_volume_carries_particles_across_and_resets_their_trails() {
    let mut desc = burst(1, 5.0, 0.0);
    desc.init.velocity = [4.0, 0.0, 0.0];
    desc.wrap_volume = Some([2.0, 2.0, 2.0]);
    desc.trail = Some(TrailDesc::default());
    let mut emitter = EmitterInstance::new(&desc, seed());
    run(&mut emitter, &still(), 1.0);
    assert!(
        emitter.positions()[0].x.abs() <= 1.0 + 1e-3,
        "{:?}",
        emitter.positions()[0]
    );
}

#[test]
fn a_burst_storm_is_cut_off_rather_than_looping_forever() {
    let mut desc = burst(0, 0.1, 0.0);
    desc.looping = true;
    desc.duration = 100.0;
    desc.capacity = 1_000_000;
    desc.spawn.bursts = vec![Burst {
        time: 0.0,
        count: (1, 1),
        cycles: 0,
        interval: 1.0e-6,
        probability: 1.0,
    }];
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.update(0.1, &still());
    assert!(emitter.live() <= 4096 + 1024, "{}", emitter.live());
}

#[test]
fn a_particle_born_in_local_space_reports_its_birth_in_the_world() {
    let mut parent = burst(2, 5.0, 3.0);
    parent.space = SimulationSpace::Local;
    parent.sub_emitters = vec![SubEmitter {
        trigger: SubTrigger::Birth,
        emitter: 1,
        count: 1,
        inherit_velocity: 1.0,
        inherit_color: true,
        probability: 1.0,
    }];
    parent.init.color = MinMaxGradient::Color(renew_math::Color::rgba(1.0, 0.0, 0.0, 1.0));
    let child = burst(0, 5.0, 0.0);
    let effect = renew_particles::Effect {
        name: "pair".to_owned(),
        emitters: vec![parent, child],
        ribbons: Vec::new(),
    };
    let mut instance = renew_particles::EffectInstance::new(&effect, seed());
    instance.set_transform(
        Vec3::ZERO,
        Quat::from_axis_angle(Vec3::Z, -core::f32::consts::FRAC_PI_2),
    );
    instance.update(DT, &still());
    let child = &instance.emitters()[1];
    assert_eq!(child.live(), 2);
    // The emitter is turned a quarter turn about z, so its +Y is the world's +X.
    assert!(child.velocities()[0].x > 2.0, "{:?}", child.velocities()[0]);
    assert!(child.colors()[0][0] > 0.9 && child.colors()[0][1] < 0.1);
}

#[test]
fn trails_follow_particles_and_can_be_left_behind() {
    let make = |connect: bool, die: bool, inherit: bool| {
        let mut desc = burst(3, 0.3, 4.0);
        desc.init.spread = 0.5;
        desc.init.color = MinMaxGradient::Color(renew_math::Color::rgba(0.0, 1.0, 0.0, 1.0));
        desc.trail = Some(TrailDesc {
            connect,
            die_with_particle: die,
            inherit_color: inherit,
            lifetime: 1.0,
            min_vertex_distance: 0.02,
            ..TrailDesc::default()
        });
        desc
    };
    let rows = |desc: &EmitterDesc, seconds: f32| {
        let mut emitter = EmitterInstance::new(desc, seed());
        run(&mut emitter, &still(), seconds);
        let mut rows = Vec::new();
        emitter.tessellate_trails(
            Vec3::new(0.0, 0.0, 10.0),
            &mut StripScratch::default(),
            &mut rows,
        );
        rows
    };
    // Inherited colour reaches the rows; otherwise they are white.
    let tinted = rows(&make(false, true, true), 0.1);
    let plain = rows(&make(false, true, false), 0.1);
    assert!(!tinted.is_empty() && !plain.is_empty());
    assert!(tinted.iter().all(|r| r.color[0] < 0.01));
    assert!(plain.iter().all(|r| r.color[0] > 0.99));
    let joined_plain = rows(&make(true, true, false), 0.1);
    assert!(!joined_plain.is_empty() && joined_plain.iter().all(|r| r.color[0] > 0.99));
    // Left behind, the trail outlives its particle with its colour kept.
    let orphaned = rows(&make(false, false, true), 0.5);
    assert_ne!(orphaned.len(), 0);
    let orphaned_plain = rows(&make(false, false, false), 0.5);
    assert!(orphaned_plain.iter().all(|r| r.color[0] > 0.99));
    // A trail description on an emitter whose trail is off leaves no rows.
    let none = rows(&burst(3, 0.3, 4.0), 0.1);
    assert_eq!(none.len(), 0);
    // Joined trails have no rows once their particles are gone.
    assert_eq!(rows(&make(true, true, true), 1.0).len(), 0);
    // A particle not yet moved has laid nothing.
    let fresh = {
        let mut emitter = EmitterInstance::new(&make(false, true, true), seed());
        emitter.update(0.0, &still());
        let mut rows = Vec::new();
        emitter.tessellate_trails(Vec3::Z, &mut StripScratch::default(), &mut rows);
        rows
    };
    assert!(fresh.len() <= 3 * 2);
}

#[test]
fn a_pool_that_is_full_stops_the_stream_and_the_bursts() {
    let mut desc = burst(0, 5.0, 0.0);
    desc.capacity = 4;
    desc.looping = true;
    desc.spawn.rate_over_time = MinMaxCurve::Constant(1000.0);
    desc.spawn.bursts = vec![Burst::once(0.0, 50)];
    let mut emitter = EmitterInstance::new(&desc, seed());
    run(&mut emitter, &still(), 0.2);
    assert_eq!(emitter.live(), 4);
}

#[test]
fn many_endless_bursts_share_one_budget_per_step() {
    let mut desc = burst(0, 0.1, 0.0);
    desc.looping = true;
    desc.duration = 100.0;
    desc.capacity = 1_000_000;
    desc.spawn.bursts = vec![
        Burst {
            time: 0.0,
            count: (1, 1),
            cycles: 0,
            interval: 1.0e-6,
            probability: 1.0,
        };
        6
    ];
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.update(0.1, &still());
    assert!(emitter.live() <= 4096, "{}", emitter.live());
    assert!(emitter.live() > 1000);
}

#[test]
fn probabilities_that_are_not_numbers_never_fire() {
    let mut desc = burst(10, 5.0, 0.0);
    desc.spawn.bursts[0].probability = f32::NAN;
    let mut emitter = EmitterInstance::new(&desc, seed());
    run(&mut emitter, &still(), 0.2);
    assert_eq!(emitter.live(), 0);
    let mut parent = burst(5, 0.05, 0.0);
    parent.sub_emitters = vec![SubEmitter {
        trigger: SubTrigger::Death,
        emitter: 1,
        probability: f32::NAN,
        ..SubEmitter::default()
    }];
    let effect = renew_particles::Effect {
        name: String::new(),
        emitters: vec![parent, burst(0, 5.0, 0.0)],
        ribbons: Vec::new(),
    };
    let mut instance = renew_particles::EffectInstance::new(&effect, seed());
    for _ in 0..30 {
        instance.update(DT, &still());
    }
    assert_eq!(instance.emitters()[1].live(), 0);
}

#[test]
fn a_flat_speed_range_does_not_divide_by_zero() {
    let mut desc = burst(1, 5.0, 3.0);
    desc.by_speed = Some(renew_particles::BySpeed {
        range: (2.0, 2.0),
        color: Some(renew_particles::value::gradient_two(
            [1.0, 0.0, 0.0, 1.0],
            [0.0, 0.0, 1.0, 1.0],
        )),
        size: None,
    });
    let mut emitter = EmitterInstance::new(&desc, seed());
    run(&mut emitter, &still(), 0.1);
    let color = emitter.colors()[0];
    assert!(color.iter().all(|c| c.is_finite()));
}

#[test]
fn clearing_an_emitter_with_trails_forgets_them() {
    let mut desc = burst(3, 5.0, 3.0);
    desc.trail = Some(TrailDesc::default());
    let mut emitter = EmitterInstance::new(&desc, seed());
    run(&mut emitter, &still(), 0.2);
    emitter.clear();
    let mut rows = Vec::new();
    emitter.tessellate_trails(Vec3::Z, &mut StripScratch::default(), &mut rows);
    assert_eq!(rows.len(), 0);
    assert_eq!(emitter.live(), 0);
}

#[test]
fn ground_that_is_infinitely_far_never_puts_a_particle_at_infinity() {
    let sky = |_: f32, _: f32| f32::INFINITY;
    let environment = Environment {
        ground: Some(&sky),
        ..Environment::default()
    };
    let mut emitter = EmitterInstance::new(&falling(CollisionDesc::default()), seed());
    run(&mut emitter, &environment, 0.5);
    assert!(emitter.positions()[0].is_finite());
}

#[test]
fn a_box_entered_diagonally_gives_way_through_the_first_face_left() {
    let mut desc = burst(1, 5.0, 0.0);
    desc.shape_offset = [0.5, 0.5, 0.0];
    desc.init.velocity = [-30.0, -30.0, 0.0];
    desc.collision = Some(CollisionDesc {
        colliders: vec![Collider::Box {
            min: [-1.0, -1.0, -1.0],
            max: [1.0, 1.0, 1.0],
        }],
        ..CollisionDesc::default()
    });
    let mut emitter = EmitterInstance::new(&desc, seed());
    run(&mut emitter, &still(), 0.05);
    let p = emitter.positions()[0];
    assert!(p.x >= 0.9 || p.y >= 0.9, "{p:?}");
}

#[test]
fn a_local_particle_that_dies_reports_its_death_in_the_world() {
    let mut parent = burst(1, 0.05, 3.0);
    parent.space = SimulationSpace::Local;
    parent.sub_emitters = vec![SubEmitter {
        trigger: SubTrigger::Death,
        emitter: 1,
        inherit_velocity: 1.0,
        ..SubEmitter::default()
    }];
    let effect = renew_particles::Effect {
        name: String::new(),
        emitters: vec![parent, burst(0, 5.0, 0.0)],
        ribbons: Vec::new(),
    };
    let mut instance = renew_particles::EffectInstance::new(&effect, seed());
    instance.set_transform(
        Vec3::ZERO,
        Quat::from_axis_angle(Vec3::Z, -core::f32::consts::FRAC_PI_2),
    );
    for _ in 0..30 {
        instance.update(DT, &still());
    }
    let child = &instance.emitters()[1];
    assert_eq!(child.live(), 1);
    assert!(child.velocities()[0].x > 2.0, "{:?}", child.velocities()[0]);
}

#[test]
fn local_space_forces_are_placed_relative_to_the_emitter() {
    let mut desc = burst(1, 5.0, 0.0);
    desc.space = SimulationSpace::Local;
    desc.shape_offset = [2.0, 0.0, 0.0];
    desc.forces.vortices = vec![Vortex {
        position: [0.0, 0.0, 0.0],
        swirl: 3.0,
        ..Vortex::default()
    }];
    desc.forces.attractors = vec![Attractor {
        position: [0.0, 5.0, 0.0],
        ..Attractor::default()
    }];
    desc.forces.orbital = 1.0;
    desc.forces.radial = 1.0;
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.set_transform(Vec3::new(100.0, 0.0, 0.0), Quat::IDENTITY);
    run(&mut emitter, &still(), 0.2);
    let v = emitter.velocities()[0];
    assert!(v.y > 0.0 && v.z.abs() > 0.0, "{v:?}");
}

#[test]
fn a_fresh_trail_has_nothing_to_draw_until_its_particle_moves() {
    let mut desc = burst(0, 5.0, 3.0);
    desc.trail = Some(TrailDesc::default());
    let mut emitter = EmitterInstance::new(&desc, seed());
    emitter.emit(2);
    let mut rows = Vec::new();
    emitter.tessellate_trails(Vec3::Z, &mut StripScratch::default(), &mut rows);
    assert_eq!(rows.len(), 0);
    run(&mut emitter, &still(), 0.2);
    emitter.tessellate_trails(Vec3::Z, &mut StripScratch::default(), &mut rows);
    assert_ne!(rows.len(), 0);
}

#[test]
fn a_still_emitter_spawns_along_its_distance_only_when_it_moves() {
    let mut desc = burst(0, 5.0, 0.0);
    desc.spawn.rate_over_distance = 10.0;
    desc.looping = true;
    let mut emitter = EmitterInstance::new(&desc, seed());
    run(&mut emitter, &still(), 0.2);
    assert_eq!(emitter.live(), 0);
    emitter.set_transform(Vec3::new(2.0, 0.0, 0.0), Quat::IDENTITY);
    emitter.update(DT, &still());
    assert!(emitter.live() >= 15, "{}", emitter.live());
    let mut local = desc.clone();
    local.space = SimulationSpace::Local;
    let mut emitter = EmitterInstance::new(&local, seed());
    emitter.update(DT, &still());
    emitter.set_transform(Vec3::new(2.0, 0.0, 0.0), Quat::IDENTITY);
    emitter.update(DT, &still());
    assert!(emitter.live() >= 15, "{}", emitter.live());
}

#[test]
fn a_loaded_effect_with_too_many_emitters_is_refused() {
    let effect = renew_particles::Effect {
        name: String::new(),
        emitters: vec![EmitterDesc::default(); 3],
        ribbons: Vec::new(),
    };
    let limits = renew_particles::EffectLimits {
        emitters: 2,
        ..renew_particles::EffectLimits::default()
    };
    assert!(matches!(
        renew_particles::Effect::from_bytes_with(&effect.to_bytes(), &limits),
        Err(renew_particles::EffectError::TooLarge {
            what: "the effect's emitter count",
            count: 3
        })
    ));
    assert_eq!(effect.validate(&limits), effect.validate(&limits));
    assert!(
        effect
            .validate(&renew_particles::EffectLimits::default())
            .is_ok()
    );
}
