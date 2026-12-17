//! Tests on a hand-built three-joint arm: shoulder at the origin, elbow one
//! metre along +X, wrist one metre further.

use renew_fixed::{Angle, Fixed, Quat, Vec2, Vec3};

use crate::*;

fn fx(n: i32, d: i32) -> Fixed {
    Fixed::from_ratio(n, d)
}

fn v3(x: i32, y: i32, z: i32) -> Vec3 {
    Vec3::from_ints(x, y, z)
}

fn close(a: Vec3, b: Vec3, tolerance: Fixed) -> bool {
    (a - b).abs().max_component() <= tolerance
}

fn rot_z(degrees: i32) -> Quat {
    Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(degrees))
}

const SHOULDER: usize = 0;
const ELBOW: usize = 1;
const WRIST: usize = 2;

fn arm() -> Skeleton {
    let mut b = SkeletonBuilder::new();
    let shoulder = b.joint("shoulder", None, Trs::IDENTITY).unwrap();
    let elbow = b
        .joint("elbow", Some(shoulder), Trs::from_translation(v3(1, 0, 0)))
        .unwrap();
    let wrist = b
        .joint("wrist", Some(elbow), Trs::from_translation(v3(1, 0, 0)))
        .unwrap();
    b.socket("grip", wrist, Trs::from_translation(v3(0, 0, 1)))
        .unwrap();
    b.build().unwrap()
}

/// Elbow bends 0 → 45 → 90 degrees about Z over one second.
fn bend() -> Clip {
    let mut b = ClipBuilder::new("bend", 3);
    b.rotation(
        ELBOW,
        Interpolation::Linear,
        &[Fixed::ZERO, Fixed::HALF, Fixed::ONE],
        &[rot_z(0), rot_z(45), rot_z(90)],
    )
    .unwrap();
    b.event(fx(1, 4), "quarter", Fixed::ONE);
    b.event(fx(3, 4), "three-quarters", Fixed::TWO);
    b.curve(
        "grip",
        Interpolation::Linear,
        &[Fixed::ZERO, Fixed::ONE],
        &[Fixed::ZERO, Fixed::from_int(10)],
    )
    .unwrap();
    b.build().unwrap()
}

fn wrist_at(skeleton: &Skeleton, pose: &Pose) -> Vec3 {
    let mut model = ModelPose::new(skeleton.joint_count());
    model.compute(skeleton, pose);
    model.position(WRIST)
}

fn expected_wrist(degrees: i32) -> Vec3 {
    let (s, c) = Angle::from_degrees(degrees).sin_cos();
    Vec3::new(Fixed::ONE + c, s, Fixed::ZERO)
}

#[test]
fn skeleton_lookup_and_rest_palette() {
    let s = arm();
    assert_eq!(s.find("elbow"), Some(ELBOW));
    assert_eq!(s.find("nothing"), None);
    assert_eq!(s.parent(WRIST), Some(ELBOW));
    assert_eq!(s.parent(SHOULDER), None);
    assert!(s.is_descendant(WRIST, SHOULDER));
    assert!(!s.is_descendant(SHOULDER, WRIST));
    assert_eq!(s.children(SHOULDER).collect::<Vec<_>>(), vec![ELBOW]);

    let pose = Pose::from_rest(&s);
    let mut model = ModelPose::new(3);
    model.compute(&s, &pose);
    assert_eq!(model.position(WRIST), v3(2, 0, 0));
    // At rest every skinning matrix is the identity.
    let mut palette = [[0.0f32; 16]; 3];
    model.palette(&s, &mut palette);
    let identity = Affine3::IDENTITY.to_cols_f32();
    let bits = |m: &[f32; 16]| m.map(f32::to_bits);
    assert!(palette.iter().all(|m| bits(m) == bits(&identity)));
    // A rigid part parented to the wrist sits two metres out.
    assert_eq!(model.matrix_f32(WRIST)[12].to_bits(), 2.0f32.to_bits());
    let grip = model.socket(&s, 0).unwrap();
    assert_eq!(grip.translation, v3(2, 0, 1));
}

#[test]
fn sampling_at_and_between_keys() {
    let s = arm();
    let clip = bend();
    let tolerance = fx(1, 2000);
    let mut pose = Pose::from_rest(&s);
    let mut cursor = ClipCursor::new(&clip);
    for (time, degrees) in [(fx(0, 1), 0), (fx(1, 2), 45), (fx(1, 1), 90)] {
        clip.sample(time, &mut cursor, &mut pose);
        assert!(close(
            wrist_at(&s, &pose),
            expected_wrist(degrees),
            tolerance
        ));
    }
    // Halfway between two keys 45 degrees apart is 22.5 degrees from each.
    clip.sample_at(fx(1, 4), &mut pose);
    let (sin, cos) = Angle::from_turn_ratio(1, 16).sin_cos();
    let expected = Vec3::new(Fixed::ONE + cos, sin, Fixed::ZERO);
    assert!(close(wrist_at(&s, &pose), expected, tolerance));
    // The cursor and the stateless path agree, forwards and backwards.
    let mut other = Pose::from_rest(&s);
    for step in [1, 3, 7, 9, 2, 10, 0] {
        let t = fx(step, 10);
        clip.sample(t, &mut cursor, &mut pose);
        clip.sample_at(t, &mut other);
        assert_eq!(pose, other);
    }
    assert_eq!(clip.sample_curve(0, fx(1, 2)), Fixed::from_int(5));
}

#[test]
fn loop_modes_wrap_time() {
    let d = Fixed::ONE;
    assert_eq!(LoopMode::Loop.wrap(fx(5, 4), d), fx(1, 4));
    assert_eq!(LoopMode::Loop.wrap(fx(-1, 4), d), fx(3, 4));
    assert_eq!(LoopMode::Clamp.wrap(fx(5, 4), d), d);
    assert_eq!(LoopMode::PingPong.wrap(fx(5, 4), d), fx(3, 4));
    // A looped sample equals the sample one period earlier.
    let (s, clip) = (arm(), bend());
    let (mut a, mut b) = (Pose::from_rest(&s), Pose::from_rest(&s));
    clip.sample_at(LoopMode::Loop.wrap(fx(13, 10), clip.duration()), &mut a);
    clip.sample_at(fx(3, 10), &mut b);
    assert_eq!(a, b);
}

#[test]
fn events_fire_once_in_half_open_ranges() {
    let clip = bend();
    let mut out = Vec::new();
    clip.events_between(Fixed::ZERO, fx(1, 4), false, &mut out);
    assert_eq!(out, vec![0]);
    out.clear();
    clip.events_between(fx(1, 4), fx(1, 2), false, &mut out);
    assert_eq!(out, Vec::<usize>::new());
    clip.events_between(fx(1, 4), Fixed::ONE, true, &mut out);
    assert_eq!(out, vec![0, 1]);
}

#[test]
fn blending_two_poses() {
    let s = arm();
    let mut a = Pose::from_rest(&s);
    let mut b = Pose::from_rest(&s);
    a.joints_mut()[ELBOW].rotation = rot_z(0);
    b.joints_mut()[ELBOW].rotation = rot_z(60);
    b.joints_mut()[SHOULDER].translation = v3(0, 2, 0);
    let mut out = Pose::new(3);
    blend(&mut out, &a, &b, Fixed::HALF);
    assert_eq!(out.joints()[SHOULDER].translation, v3(0, 1, 0));
    let expected = expected_wrist(30) + v3(0, 1, 0);
    assert!(close(wrist_at(&s, &out), expected, fx(1, 2000)));
    // Ends are exact.
    blend(&mut out, &a, &b, Fixed::ZERO);
    assert_eq!(out, a);
    blend(&mut out, &a, &b, Fixed::ONE);
    assert_eq!(out, b);
    // A mask confines the blend to the elbow.
    let mut mask = JointMask::none(&s);
    mask.set(ELBOW, Fixed::ONE);
    out.copy_from(&a);
    blend_in_place(&mut out, &b, Fixed::ONE, Some(&mask));
    assert_eq!(out.joints()[SHOULDER].translation, Vec3::ZERO);
    assert_eq!(out.joints()[ELBOW].rotation, b.joints()[ELBOW].rotation);
    // Weighted three-way blend of translations is the weighted mean.
    let mut c = Pose::from_rest(&s);
    c.joints_mut()[SHOULDER].translation = v3(4, 0, 0);
    blend_weighted(
        &mut out,
        &[(&a, Fixed::ONE), (&b, Fixed::ONE), (&c, Fixed::TWO)],
    );
    assert!(close(
        out.joints()[SHOULDER].translation,
        Vec3::new(Fixed::TWO, Fixed::HALF, Fixed::ZERO),
        fx(1, 10_000)
    ));
}

#[test]
fn additive_round_trip() {
    let s = arm();
    let clip = bend();
    let reference = Pose::from_rest(&s);
    let additive = clip.to_additive(&reference);
    assert!(additive.is_additive());
    let mut delta = Pose::new(3);
    additive.sample_at(fx(1, 2), &mut delta);
    let mut out = Pose::from_rest(&s);
    add(&mut out, &delta, Fixed::ONE, None);
    assert!(close(wrist_at(&s, &out), expected_wrist(45), fx(1, 2000)));
    // difference() is the inverse of add().
    let mut full = Pose::from_rest(&s);
    clip.sample_at(fx(1, 2), &mut full);
    let mut diff = Pose::new(3);
    difference(&mut diff, &full, &reference);
    let mut again = Pose::from_rest(&s);
    add(&mut again, &diff, Fixed::ONE, None);
    assert!(close(wrist_at(&s, &again), expected_wrist(45), fx(1, 2000)));
}

#[test]
fn encoding_round_trips_and_rejects_damage() {
    let clip = bend();
    let bytes = clip.encode();
    let decoded = Clip::decode(&bytes).unwrap();
    assert_eq!(decoded, clip);
    assert_eq!(decoded.digest(), clip.digest());
    // Every truncation and every single-byte corruption is refused.
    for len in 0..bytes.len() {
        assert!(Clip::decode(&bytes[..len]).is_err());
    }
    for i in 0..bytes.len() {
        let mut damaged = bytes.clone();
        damaged[i] ^= 0x41;
        assert!(Clip::decode(&damaged).is_err(), "byte {i}");
    }
    // Quantising makes the encoding smaller and keeps the pose close.
    let small = clip.quantised(12).encode();
    assert!(small.len() < bytes.len());
}

#[test]
fn reduction_drops_redundant_keys() {
    let mut b = ClipBuilder::new("line", 3);
    let times: Vec<Fixed> = (0..=10).map(|i| fx(i, 10)).collect();
    let values: Vec<Vec3> = (0..=10)
        .map(|i| Vec3::new(fx(i, 10), Fixed::ZERO, Fixed::ZERO))
        .collect();
    b.translation(SHOULDER, Interpolation::Linear, &times, &values)
        .unwrap();
    b.scale(ELBOW, Interpolation::Linear, &times, &[Vec3::ONE; 11])
        .unwrap();
    let clip = b.build().unwrap();
    let reduced = clip.reduced(&Tolerance::default());
    assert_eq!(clip.key_count(), 22);
    assert_eq!(reduced.key_count(), 3);
    let (mut a, mut c) = (Pose::new(3), Pose::new(3));
    clip.sample_at(fx(37, 100), &mut a);
    reduced.sample_at(fx(37, 100), &mut c);
    assert!(close(
        a.joints()[SHOULDER].translation,
        c.joints()[SHOULDER].translation,
        fx(1, 5000)
    ));
}

#[test]
fn cubic_spline_passes_through_keys_with_tangents() {
    // One scalar-like translation track: 0 at t=0 to 1 at t=1 with zero
    // tangents is a smoothstep.
    let mut b = ClipBuilder::new("ease", 3);
    let zero = Vec3::ZERO;
    b.translation(
        SHOULDER,
        Interpolation::CubicSpline,
        &[Fixed::ZERO, Fixed::ONE],
        &[zero, zero, zero, zero, v3(1, 0, 0), zero],
    )
    .unwrap();
    let clip = b.build().unwrap();
    let mut pose = Pose::new(3);
    clip.sample_at(Fixed::HALF, &mut pose);
    assert_eq!(pose.joints()[SHOULDER].translation.x, Fixed::HALF);
    clip.sample_at(fx(1, 4), &mut pose);
    // smoothstep(0.25) = 0.15625
    assert!((pose.joints()[SHOULDER].translation.x - fx(5, 32)).abs() <= fx(1, 10_000));
}

#[test]
fn root_motion_counts_loops() {
    // The root walks one metre along +Z per one-second cycle.
    let mut b = ClipBuilder::new("walk", 3);
    b.translation(
        SHOULDER,
        Interpolation::Linear,
        &[Fixed::ZERO, Fixed::ONE],
        &[v3(0, 1, 0), v3(0, 1, 1)],
    )
    .unwrap();
    let clip = b.build().unwrap();
    let config = RootMotion::planar(SHOULDER);
    let delta = clip.root_motion(&config, fx(1, 2), fx(11, 4), LoopMode::Loop);
    assert!(close(
        delta.translation,
        Vec3::new(Fixed::ZERO, Fixed::ZERO, fx(9, 4)),
        fx(1, 10_000)
    ));
    // Stripping leaves height in the pose and removes travel.
    let mut pose = Pose::new(3);
    clip.sample_at(fx(1, 2), &mut pose);
    config.strip(&mut pose);
    assert_eq!(pose.joints()[SHOULDER].translation, v3(0, 1, 0));
}

#[test]
fn blend_spaces_give_full_weight_at_samples() {
    let line = BlendSpace1D::new(&[Fixed::ZERO, Fixed::ONE, Fixed::from_int(3)]).unwrap();
    let mut w = [Fixed::ZERO; 3];
    line.weights(Fixed::TWO, &mut w);
    assert_eq!(w, [Fixed::ZERO, Fixed::HALF, Fixed::HALF]);
    line.weights(Fixed::from_int(9), &mut w);
    assert_eq!(w, [Fixed::ZERO, Fixed::ZERO, Fixed::ONE]);

    // Idle at the origin, walk and run forwards, strafes left and right.
    let points = [
        Vec2::ZERO,
        Vec2::from_ints(0, 1),
        Vec2::from_ints(0, 3),
        Vec2::from_ints(1, 0),
        Vec2::from_ints(-1, 0),
    ];
    let space = BlendSpace2D::new(&points, BlendSpace2DMode::Directional).unwrap();
    let mut w = [Fixed::ZERO; 5];
    for (i, p) in points.iter().enumerate() {
        space.weights(*p, &mut w);
        assert_eq!(w[i], Fixed::ONE, "sample {i}");
    }
    // Forwards at speed 2 is half walk, half run, and no strafe.
    space.weights(Vec2::from_ints(0, 2), &mut w);
    assert!((w[1] - Fixed::HALF).abs() <= fx(1, 100));
    assert!((w[2] - Fixed::HALF).abs() <= fx(1, 100));
    assert_eq!(w[3], Fixed::ZERO);
    let total: Fixed = w.iter().copied().sum();
    assert!((total - Fixed::ONE).abs() <= fx(1, 1000));
}

#[test]
fn sync_track_aligns_markers() {
    // Feet land at 10% and 60% of the cycle.
    let track = SyncTrack::new(&[fx(1, 10), fx(6, 10)]).unwrap();
    assert_eq!(track.to_sync(fx(1, 10)), Fixed::ZERO);
    assert!((track.to_sync(fx(6, 10)) - Fixed::HALF).abs() <= fx(1, 10_000));
    for i in 0..20 {
        let t = fx(i, 20);
        let back = track.from_sync(track.to_sync(t));
        assert!((back - t).abs() <= fx(1, 5000), "t = {i}/20");
    }
}

#[test]
fn inertialisation_starts_at_the_old_pose_and_decays() {
    let s = arm();
    let mut from = Pose::from_rest(&s);
    from.joints_mut()[ELBOW].rotation = rot_z(40);
    from.joints_mut()[SHOULDER].translation = v3(0, 1, 0);
    let to = Pose::from_rest(&s);
    let mut inertia = Inertializer::new(3);
    let dt = fx(1, 60);
    inertia.start(&from, &from, dt, &to, fx(1, 2));
    let mut out = to.clone();
    inertia.apply(&mut out, Fixed::from_bits(1));
    assert!(close(wrist_at(&s, &out), wrist_at(&s, &from), fx(1, 500)));
    let mut previous = out.joints()[SHOULDER].translation.y;
    for _ in 0..40 {
        out.copy_from(&to);
        inertia.apply(&mut out, dt);
        let y = out.joints()[SHOULDER].translation.y;
        assert!(y <= previous);
        previous = y;
    }
    assert!(!inertia.active());
    out.copy_from(&to);
    inertia.apply(&mut out, dt);
    assert_eq!(out, to);
}

/// Idle (rest pose) and the bend clip; a trigger starts the bend with a
/// half-second fade, and the bend returns to idle when it ends.
fn arm_graph(clips: &[Clip]) -> (Graph, ParamId, StateId, StateId) {
    let mut b = GraphBuilder::new();
    let go = b.trigger("go");
    let machine = b.machine();
    let idle = b
        .state(machine, StateDesc::new("idle", Motion::Empty))
        .unwrap();
    let bend = b
        .state(machine, StateDesc::new("bend", Motion::Clip(0)))
        .unwrap();
    b.transition(
        machine,
        idle,
        bend,
        TransitionDesc::when(&[Condition::Trigger(go)], Fixed::HALF),
    )
    .unwrap();
    b.transition(
        machine,
        bend,
        idle,
        TransitionDesc::at_exit(Fixed::ONE, fx(1, 4)),
    )
    .unwrap();
    b.layer(LayerDesc {
        name: "base".to_owned(),
        machine,
        mask: None,
        weight: Fixed::ONE,
        mode: LayerMode::Override,
    });
    (b.build(clips).unwrap(), go, idle, bend)
}

#[test]
fn state_machine_transition_timing() {
    let s = arm();
    let clips = [bend()];
    let (graph, go, idle, bend_state) = arm_graph(&clips);
    let mut animator = Animator::new(&graph);
    let mut scratch = EvalScratch::new();
    let mut pose = Pose::new(3);
    let dt = fx(1, 8);

    // Nothing happens until the trigger is set.
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.current_state(&graph, 0), Some(idle));
    animator.set_trigger(go);
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.current_state(&graph, 0), Some(bend_state));
    assert!(animator.in_transition(&graph, 0));
    assert!(animator.transition_started(&graph, 0));
    assert!(!animator.flag(go), "the trigger is consumed");

    // Two ticks in: a quarter second of a half-second fade, the bend a
    // quarter of the way through (22.5 degrees), blended half with rest.
    let mut fired = Vec::new();
    for _ in 0..2 {
        fired.extend_from_slice(animator.update(&graph, &clips, dt));
    }
    assert_eq!(fired.len(), 1);
    assert_eq!(clips[0].events()[fired[0].event as usize].name, "quarter");
    // It fired while the fade was a quarter done: smoothstep(0.25).
    assert_eq!(fired[0].weight, fx(5, 32));
    animator.evaluate(&graph, &clips, &s, &mut pose, &mut scratch);
    let (sin, cos) = Angle::from_turn_ratio(1, 32).sin_cos();
    let expected = Vec3::new(Fixed::ONE + cos, sin, Fixed::ZERO);
    assert!(close(wrist_at(&s, &pose), expected, fx(1, 1000)));

    // The fade ends exactly half a second after it began.
    animator.update(&graph, &clips, dt);
    assert!(animator.in_transition(&graph, 0));
    animator.update(&graph, &clips, dt);
    assert!(!animator.in_transition(&graph, 0));

    // The bend reaches its end eight ticks after it started and hands
    // back to idle on that tick.
    for _ in 0..3 {
        animator.update(&graph, &clips, dt);
        assert_eq!(animator.current_state(&graph, 0), Some(bend_state));
    }
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.current_state(&graph, 0), Some(idle));
}

#[test]
fn animator_digest_is_reproducible_and_snapshots_restore() {
    let clips = [bend()];
    let (graph, go, _, _) = arm_graph(&clips);
    let run = |snapshot_at: Option<usize>| {
        let mut animator = Animator::new(&graph);
        let mut digests = Vec::new();
        let mut saved = Vec::new();
        for tick in 0..40 {
            if tick % 13 == 2 {
                animator.set_trigger(go);
            }
            animator.update(&graph, &clips, fx(1, 30));
            digests.push(animator.digest());
            if snapshot_at == Some(tick) {
                animator.snapshot(&mut saved);
            }
        }
        (digests, saved)
    };
    let (first, saved) = run(Some(9));
    let (second, _) = run(None);
    assert_eq!(first, second);
    assert!(first.windows(2).any(|w| w[0] != w[1]));

    // Restoring tick 9 and replaying gives the same digests from there.
    let mut animator = Animator::new(&graph);
    animator.restore(&graph, &saved).unwrap();
    assert_eq!(animator.digest(), first[9]);
    for (tick, expected) in first.iter().enumerate().skip(10) {
        if tick % 13 == 2 {
            animator.set_trigger(go);
        }
        animator.update(&graph, &clips, fx(1, 30));
        assert_eq!(animator.digest(), *expected);
    }
    assert!(animator.restore(&graph, &saved[..saved.len() - 8]).is_err());
}

#[test]
fn blend_space_state_keeps_clips_in_phase() {
    // A one-second and a half-second cycle, blended evenly: the pair
    // advances at the weighted period of 0.75 seconds per cycle.
    let cycle = |name: &str, seconds: Fixed| {
        let mut b = ClipBuilder::new(name, 3);
        b.rotation(
            ELBOW,
            Interpolation::Linear,
            &[Fixed::ZERO, seconds],
            &[rot_z(0), rot_z(90)],
        )
        .unwrap();
        b.build().unwrap()
    };
    let clips = [cycle("walk", Fixed::ONE), cycle("run", Fixed::HALF)];
    let mut b = GraphBuilder::new();
    let speed = b.number("speed", Fixed::HALF);
    let machine = b.machine();
    b.state(
        machine,
        StateDesc::new(
            "move",
            Motion::Blend1D {
                param: speed,
                space: BlendSpace1D::new(&[Fixed::ZERO, Fixed::ONE]).unwrap(),
                clips: vec![0, 1],
                sync: Vec::new(),
            },
        ),
    )
    .unwrap();
    b.layer(LayerDesc {
        name: "base".to_owned(),
        machine,
        mask: None,
        weight: Fixed::ONE,
        mode: LayerMode::Override,
    });
    let graph = b.build(&clips).unwrap();
    let mut animator = Animator::new(&graph);
    for _ in 0..3 {
        animator.update(&graph, &clips, fx(1, 8));
    }
    // 0.375 s of a 0.75 s cycle.
    assert!((animator.state_time(&graph, 0) - Fixed::HALF).abs() <= fx(1, 1000));
    // Both clips are halfway through, so the elbow is at 45 degrees.
    let s = arm();
    let mut pose = Pose::new(3);
    animator.evaluate(&graph, &clips, &s, &mut pose, &mut EvalScratch::new());
    assert!(close(wrist_at(&s, &pose), expected_wrist(45), fx(1, 500)));
}

fn model_of(skeleton: &Skeleton, pose: &Pose) -> ModelPose {
    let mut model = ModelPose::new(skeleton.joint_count());
    model.compute(skeleton, pose);
    model
}

#[test]
fn two_bone_ik_reaches_and_respects_the_pole() {
    let s = arm();
    let tolerance = fx(1, 200);
    let target = v3(1, 1, 0);
    for side in [1, -1] {
        let mut pose = Pose::from_rest(&s);
        let mut model = model_of(&s, &pose);
        let ik = TwoBoneIk {
            pole: Some(v3(0, 0, 5 * side)),
            ..TwoBoneIk::new(SHOULDER, ELBOW, WRIST, target)
        };
        assert!(two_bone_ik(&s, &mut pose, &mut model, &ik));
        assert!(close(model.position(WRIST), target, tolerance));
        // The elbow is on the pole's side, and the bones kept their length.
        let elbow = model.position(ELBOW);
        assert!(elbow.z * Fixed::from_int(side) > Fixed::HALF);
        assert!((elbow.length() - Fixed::ONE).abs() <= tolerance);
        assert!(((model.position(WRIST) - elbow).length() - Fixed::ONE).abs() <= tolerance);
        // The model pose handed back matches the local pose.
        assert!(close(
            wrist_at(&s, &pose),
            model.position(WRIST),
            fx(1, 10_000)
        ));
    }
    // Out of reach: the arm straightens towards the target and says so.
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    let far = TwoBoneIk::new(SHOULDER, ELBOW, WRIST, v3(0, 5, 0));
    assert!(!two_bone_ik(&s, &mut pose, &mut model, &far));
    assert!(close(model.position(WRIST), v3(0, 2, 0), tolerance));
    // A soft limit stops short of full extension near the end of reach.
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    let soft = TwoBoneIk {
        soft: fx(1, 10),
        ..TwoBoneIk::new(
            SHOULDER,
            ELBOW,
            WRIST,
            Vec3::new(Fixed::ZERO, fx(199, 100), Fixed::ZERO),
        )
    };
    two_bone_ik(&s, &mut pose, &mut model, &soft);
    let reach = model.position(WRIST).length();
    assert!(reach < fx(197, 100) && reach > fx(18, 10));
    // Half weight lands between the animated and solved poses.
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    let half = TwoBoneIk {
        weight: Fixed::HALF,
        ..TwoBoneIk::new(SHOULDER, ELBOW, WRIST, v3(0, 2, 0))
    };
    two_bone_ik(&s, &mut pose, &mut model, &half);
    let (sin, cos) = Angle::from_degrees(45).sin_cos();
    assert!(close(
        model.position(WRIST),
        Vec3::new(cos * Fixed::TWO, sin * Fixed::TWO, Fixed::ZERO),
        tolerance
    ));
}

#[test]
fn chain_solvers_and_aim() {
    let s = arm();
    let target = Vec3::new(Fixed::HALF, fx(3, 2), Fixed::ZERO);
    let chain = [SHOULDER, ELBOW, WRIST];
    let mut scratch = ChainScratch::new();
    let tolerance = fx(1, 100);

    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    assert!(fabrik(
        &s,
        &mut pose,
        &mut model,
        &chain,
        target,
        16,
        tolerance,
        &mut scratch
    ));
    assert!(close(model.position(WRIST), target, fx(1, 50)));

    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    assert!(ccd(
        &s,
        &mut pose,
        &mut model,
        &chain,
        target,
        32,
        tolerance,
        &mut scratch
    ));
    assert!(close(model.position(WRIST), target, fx(1, 50)));
    assert!(((model.position(ELBOW)).length() - Fixed::ONE).abs() <= fx(1, 200));

    // Aim the hand's +X axis at a point, shared along the arm; the effector
    // itself takes whatever error the joints above it leave.
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    let joints = [
        AimJoint {
            joint: SHOULDER,
            weight: Fixed::HALF,
            max_angle: Angle::HALF,
        },
        AimJoint {
            joint: ELBOW,
            weight: Fixed::HALF,
            max_angle: Angle::HALF,
        },
        AimJoint {
            joint: WRIST,
            weight: Fixed::ONE,
            max_angle: Angle::HALF,
        },
    ];
    aim_chain(
        &s,
        &mut pose,
        &mut model,
        &joints,
        WRIST,
        Vec3::X,
        v3(0, 50, 0),
        Fixed::ONE,
    );
    let pointing = model.joint(WRIST).apply_vector(Vec3::X);
    let wanted = (v3(0, 50, 0) - model.position(WRIST)).normalize().unwrap();
    assert!(close(pointing, wanted, fx(1, 100)));
    // An angle limit holds a joint back.
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    let limited = [AimJoint {
        joint: SHOULDER,
        weight: Fixed::ONE,
        max_angle: Angle::from_degrees(30),
    }];
    aim_chain(
        &s,
        &mut pose,
        &mut model,
        &limited,
        WRIST,
        Vec3::X,
        v3(0, 50, 0),
        Fixed::ONE,
    );
    assert!(close(
        model.position(WRIST),
        expected_wrist(0).component_mul(Vec3::ZERO) + {
            let (sin, cos) = Angle::from_degrees(30).sin_cos();
            Vec3::new(cos * Fixed::TWO, sin * Fixed::TWO, Fixed::ZERO)
        },
        fx(1, 100)
    ));
}

#[test]
fn foot_placement_moves_pelvis_and_ankle() {
    let mut b = SkeletonBuilder::new();
    let pelvis = b
        .joint("pelvis", None, Trs::from_translation(v3(0, 2, 0)))
        .unwrap();
    let hip = b.joint("hip", Some(pelvis), Trs::IDENTITY).unwrap();
    let knee = b
        .joint(
            "knee",
            Some(hip),
            Trs::from_translation(Vec3::new(Fixed::ZERO, -Fixed::ONE, fx(1, 5))),
        )
        .unwrap();
    let ankle = b
        .joint(
            "ankle",
            Some(knee),
            Trs::from_translation(Vec3::new(Fixed::ZERO, -Fixed::ONE, fx(-1, 5))),
        )
        .unwrap();
    let s = b.build().unwrap();
    let config = FootPlacementConfig {
        pelvis,
        max_pelvis_drop: Fixed::HALF,
        max_pelvis_raise: Fixed::ZERO,
        max_ankle_angle: Angle::from_degrees(30),
        pelvis_speed: Fixed::ONE,
        foot_speed: Fixed::TWO,
    };
    let foot = |height: Fixed| Foot {
        hip,
        knee,
        ankle,
        ground_height: height,
        ground_normal: Vec3::Y,
        pole: None,
    };
    let dt = fx(1, 60);

    // A step up: the pelvis stays, the leg bends, the ankle rises.
    let mut placer = FootPlacement::new(config, 1);
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    placer.solve(
        &s,
        &mut pose,
        &mut model,
        &[foot(fx(3, 10))],
        Fixed::ONE,
        dt,
    );
    assert_eq!(placer.pelvis_offset(), Fixed::ZERO);
    assert!((model.position(ankle).y - fx(3, 10)).abs() <= fx(1, 100));

    // A step down: the pelvis drops with it.
    placer.reset();
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    placer.solve(
        &s,
        &mut pose,
        &mut model,
        &[foot(fx(-1, 5))],
        Fixed::ONE,
        dt,
    );
    assert_eq!(placer.pelvis_offset(), fx(-1, 5));
    assert!((model.position(pelvis).y - fx(9, 5)).abs() <= fx(1, 1000));
    assert!((model.position(ankle).y - fx(-1, 5)).abs() <= fx(1, 100));
    // The next tick's target is approached at the configured speed.
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    placer.solve(
        &s,
        &mut pose,
        &mut model,
        &[foot(Fixed::ZERO)],
        Fixed::ONE,
        dt,
    );
    assert_eq!(placer.pelvis_offset(), fx(-1, 5) + dt);
}

#[test]
fn spring_bones_lag_and_are_deterministic() {
    let s = arm();
    let run = || {
        let mut chain = SpringChain::new(vec![SpringBone {
            joint: ELBOW,
            tip_offset: v3(1, 0, 0),
            stiffness: Fixed::from_int(60),
            damping: Fixed::from_int(6),
            gravity: v3(0, -10, 0),
            max_angle: Angle::from_degrees(60),
        }]);
        let mut digests = Vec::new();
        let mut lowest = Fixed::ZERO;
        for tick in 0..60 {
            let mut pose = Pose::from_rest(&s);
            let mut model = model_of(&s, &pose);
            let world = renew_fixed::Transform3::from_translation(v3(0, tick.min(10), 0));
            chain.update(&s, &mut pose, &mut model, world, fx(1, 60));
            lowest = lowest.min(model.position(WRIST).y);
            digests.push(chain.digest() ^ pose.digest());
        }
        (digests, lowest)
    };
    let (a, lowest) = run();
    let (b, _) = run();
    assert_eq!(a, b);
    // Gravity and the upward jolt both drag the forearm's tip down.
    assert!(lowest < fx(-1, 10));
    assert!(lowest >= -Angle::from_degrees(60).sin() - fx(1, 100));
}

#[test]
fn physics_round_trip() {
    let s = arm();
    let mut posed = Pose::from_rest(&s);
    posed.joints_mut()[SHOULDER].translation = v3(0, 1, 0);
    posed.joints_mut()[SHOULDER].rotation = rot_z(20);
    posed.joints_mut()[ELBOW].rotation = rot_z(45);
    posed.joints_mut()[WRIST].rotation = rot_z(-10);
    let model = model_of(&s, &posed);
    // Bodies exist for the shoulder and wrist only.
    let world = renew_fixed::Transform3::new(
        v3(3, 0, -2),
        Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(70)),
    );
    let bodies: Vec<BodySample> = [SHOULDER, WRIST]
        .iter()
        .map(|j| BodySample {
            joint: *j,
            world: world * model.rigid(*j),
        })
        .collect();
    let mut targets = [Quat::IDENTITY; 2];
    drive_targets(&s, &posed, &[SHOULDER, WRIST], &mut targets);
    assert_eq!(targets[0], posed.joints()[SHOULDER].rotation);
    assert!(targets[1].angle_to(rot_z(35)).to_radians().abs() <= fx(1, 500));

    // Reading the bodies back onto a pose whose elbow is as animated
    // reproduces the wrist.
    let mut adopted = Pose::from_rest(&s);
    adopted.joints_mut()[ELBOW].rotation = rot_z(45);
    let mut scratch = ModelPose::new(3);
    adopt_bodies(
        &s,
        &mut adopted,
        world.inverse(),
        &bodies,
        false,
        &mut scratch,
    );
    assert!(close(
        scratch.position(WRIST),
        model.position(WRIST),
        fx(1, 200)
    ));
    assert!(close(
        scratch.joint(WRIST).apply_vector(Vec3::X),
        model.joint(WRIST).apply_vector(Vec3::X),
        fx(1, 200)
    ));

    let mut mask = JointMask::none(&s);
    mask.set(ELBOW, Fixed::ONE);
    let rest = Pose::from_rest(&s);
    let mut out = Pose::new(3);
    blend_physical(&mut out, &rest, &posed, &mask);
    assert_eq!(out.joints()[ELBOW], posed.joints()[ELBOW]);
    assert_eq!(out.joints()[SHOULDER], rest.joints()[SHOULDER]);
}

#[test]
fn retargeting_compensates_for_rest_pose_and_size() {
    let source = arm();
    // Twice the size, and the shoulder's local axes rolled a quarter turn
    // about the bone: the same stance, described differently.
    let mut b = SkeletonBuilder::new();
    let roll = Quat::from_axis_angle(Vec3::X, Angle::from_degrees(90));
    let shoulder = b
        .joint("shoulder", None, Trs::new(v3(0, 4, 0), roll, Vec3::ONE))
        .unwrap();
    let elbow = b
        .joint("elbow", Some(shoulder), Trs::from_translation(v3(2, 0, 0)))
        .unwrap();
    b.joint("wrist", Some(elbow), Trs::from_translation(v3(2, 0, 0)))
        .unwrap();
    b.joint("extra", Some(elbow), Trs::from_translation(v3(0, 1, 0)))
        .unwrap();
    let target = b.build().unwrap();

    let mut retargeter = Retargeter::by_name(&source, &target);
    let mut pose = Pose::from_rest(&source);
    pose.joints_mut()[ELBOW].rotation = rot_z(90);
    let mut out = Pose::new(4);
    retargeter.retarget(&source, &target, &pose, &mut out);
    let model = model_of(&target, &out);
    assert!(close(model.position(2), v3(2, 6, 0), fx(1, 200)));
}

#[test]
fn mirroring_swaps_sides() {
    let mut b = SkeletonBuilder::new();
    let hips = b.joint("hips", None, Trs::IDENTITY).unwrap();
    let arm_l = b
        .joint("arm_l", Some(hips), Trs::from_translation(v3(1, 0, 0)))
        .unwrap();
    let arm_r = b
        .joint("arm_r", Some(hips), Trs::from_translation(v3(-1, 0, 0)))
        .unwrap();
    let hand_l = b
        .joint("hand_l", Some(arm_l), Trs::from_translation(v3(1, 0, 0)))
        .unwrap();
    let hand_r = b
        .joint("hand_r", Some(arm_r), Trs::from_translation(v3(-1, 0, 0)))
        .unwrap();
    let s = b.build().unwrap();
    let mut map = MirrorMap::by_marker(&s, "_l", "_r");
    assert_eq!(map.partner(arm_l), arm_r);
    let mut pose = Pose::from_rest(&s);
    pose.joints_mut()[arm_l].rotation = rot_z(90);
    assert!(close(
        model_of(&s, &pose).position(hand_l),
        v3(1, 1, 0),
        fx(1, 1000)
    ));
    let mut out = Pose::new(5);
    map.mirror(&s, &pose, &mut out);
    let model = model_of(&s, &out);
    assert!(close(model.position(hand_r), v3(-1, 1, 0), fx(1, 500)));
    assert!(close(model.position(hand_l), v3(2, 0, 0), fx(1, 500)));
    // Mirroring twice is the identity.
    let mut back = Pose::new(5);
    map.mirror(&s, &out, &mut back);
    assert!(close(
        model_of(&s, &back).position(hand_l),
        v3(1, 1, 0),
        fx(1, 500)
    ));
}

/// Shoulder turns 0 → 90 degrees about Z over one second while the root
/// travels one metre along +Z.
fn raise() -> Clip {
    let mut b = ClipBuilder::new("raise", 3);
    b.rotation(
        SHOULDER,
        Interpolation::Linear,
        &[Fixed::ZERO, Fixed::ONE],
        &[rot_z(0), rot_z(90)],
    )
    .unwrap();
    b.translation(
        SHOULDER,
        Interpolation::Linear,
        &[Fixed::ZERO, Fixed::ONE],
        &[v3(0, 0, 0), v3(0, 0, 1)],
    )
    .unwrap();
    b.build().unwrap()
}

fn base_layer(machine: MachineId) -> LayerDesc {
    LayerDesc {
        name: "base".to_owned(),
        machine,
        mask: None,
        weight: Fixed::ONE,
        mode: LayerMode::Override,
    }
}

#[test]
fn transitions_interrupt_only_when_allowed() {
    let clips = [bend(), raise()];
    let build = |interruption: Interruption| {
        let mut b = GraphBuilder::new();
        let go = b.trigger("go");
        let up = b.flag("up", false);
        let stop = b.trigger("stop");
        let m = b.machine();
        let idle = b.state(m, StateDesc::new("idle", Motion::Empty)).unwrap();
        let bend = b.state(m, StateDesc::new("bend", Motion::Clip(0))).unwrap();
        let raise = b
            .state(m, StateDesc::new("raise", Motion::Clip(1)))
            .unwrap();
        let slow = TransitionDesc {
            interruption,
            ..TransitionDesc::when(&[Condition::Trigger(go)], Fixed::ONE)
        };
        b.transition(m, idle, bend, slow).unwrap();
        b.transition(
            m,
            idle,
            raise,
            TransitionDesc::when(&[Condition::IsTrue(up)], Fixed::HALF),
        )
        .unwrap();
        b.any_transition(
            m,
            idle,
            TransitionDesc::when(&[Condition::Trigger(stop)], Fixed::ZERO),
        )
        .unwrap();
        b.layer(base_layer(m));
        (b.build(&clips).unwrap(), go, up, stop, [idle, bend, raise])
    };
    let dt = fx(1, 8);
    let s = arm();

    // Source interruption: a later transition out of idle cuts in.
    let (graph, go, up, stop, [idle, bend, raise]) = build(Interruption::Source);
    let mut animator = Animator::new(&graph);
    animator.set_trigger(go);
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.current_state(&graph, 0), Some(bend));
    animator.update(&graph, &clips, dt);
    animator.set_flag(up, true);
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.current_state(&graph, 0), Some(raise));
    assert!(animator.in_transition(&graph, 0));
    // The pose is still a valid blend of all three states.
    let mut pose = Pose::new(3);
    animator.evaluate(&graph, &clips, &s, &mut pose, &mut EvalScratch::new());
    assert!((wrist_at(&s, &pose).length() - Fixed::TWO).abs() <= fx(1, 4));
    for _ in 0..4 {
        animator.update(&graph, &clips, dt);
    }
    assert!(!animator.in_transition(&graph, 0));
    // An any-state transition with no fade switches at once.
    animator.set_flag(up, false);
    animator.set_trigger(stop);
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.current_state(&graph, 0), Some(idle));
    assert!(!animator.in_transition(&graph, 0));

    // No interruption: the flag is ignored until the fade has finished,
    // and bend has no transition of its own to raise.
    let (graph, go, up, _, [_, bend, _]) = build(Interruption::None);
    let mut animator = Animator::new(&graph);
    animator.set_trigger(go);
    animator.update(&graph, &clips, dt);
    animator.set_flag(up, true);
    for _ in 0..12 {
        animator.update(&graph, &clips, dt);
        assert_eq!(animator.current_state(&graph, 0), Some(bend));
    }
}

#[test]
fn nested_machines_layers_curves_and_root_motion() {
    let hold = {
        let mut b = ClipBuilder::new("hold", 3);
        b.rotation(ELBOW, Interpolation::Step, &[Fixed::ZERO], &[rot_z(-30)])
            .unwrap();
        b.build().unwrap()
    };
    let clips = [bend(), raise(), hold];
    let s = arm();
    let mut b = GraphBuilder::new();
    let speed = b.number("speed", Fixed::ZERO);
    let outer = b.machine();
    let inner = b.machine();
    let upper = b.machine();
    b.state(outer, StateDesc::new("move", Motion::Machine(inner)))
        .unwrap();
    let slow = b
        .state(inner, StateDesc::new("slow", Motion::Clip(0)))
        .unwrap();
    let fast = b
        .state(inner, StateDesc::new("fast", Motion::Clip(1)))
        .unwrap();
    b.transition(
        inner,
        slow,
        fast,
        TransitionDesc::when(&[Condition::Greater(speed, Fixed::HALF)], Fixed::ZERO),
    )
    .unwrap();
    b.state(upper, StateDesc::new("hold", Motion::Clip(2)))
        .unwrap();
    b.layer(base_layer(outer));
    b.layer(LayerDesc {
        name: "arm".to_owned(),
        machine: upper,
        mask: Some(JointMask::subtree(&s, ELBOW, Fixed::ONE)),
        weight: Fixed::ONE,
        mode: LayerMode::Override,
    });
    b.root_motion(RootMotion::planar(SHOULDER));
    let graph = b.build(&clips).unwrap();
    // A machine may be used in one place only.
    let mut twice = GraphBuilder::new();
    let m = twice.machine();
    twice.state(m, StateDesc::new("a", Motion::Empty)).unwrap();
    twice.layer(base_layer(m));
    twice.layer(base_layer(m));
    assert!(twice.build(&clips).is_err());

    let mut animator = Animator::new(&graph);
    let dt = fx(1, 8);
    for _ in 0..4 {
        animator.update(&graph, &clips, dt);
    }
    assert_eq!(animator.machine_state(inner), Some(slow));
    // Half a second into the bend: its curve runs 0 → 10 over the clip.
    assert_eq!(
        animator.curve(&graph, &clips, 0, "grip"),
        Fixed::from_int(5)
    );
    assert_eq!(animator.curve(&graph, &clips, 0, "missing"), Fixed::ZERO);
    // The upper layer owns the elbow.
    let mut pose = Pose::new(3);
    let mut scratch = EvalScratch::new();
    animator.evaluate(&graph, &clips, &s, &mut pose, &mut scratch);
    assert_eq!(pose.joints()[ELBOW].rotation, rot_z(-30));
    animator.set_layer_weight(1, Fixed::ZERO);
    animator.evaluate(&graph, &clips, &s, &mut pose, &mut scratch);
    assert!(close(wrist_at(&s, &pose), expected_wrist(45), fx(1, 1000)));

    // The nested machine switches; its clip moves the root, which comes
    // out as root motion and not in the pose.
    animator.set_number(speed, Fixed::ONE);
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.machine_state(inner), Some(fast));
    animator.update(&graph, &clips, dt);
    let travel = animator.root_motion().translation;
    assert!(close(
        travel,
        Vec3::new(Fixed::ZERO, Fixed::ZERO, dt),
        fx(1, 5000)
    ));
    animator.evaluate(&graph, &clips, &s, &mut pose, &mut scratch);
    assert_eq!(pose.joints()[SHOULDER].translation, Vec3::ZERO);
}

#[test]
fn clip_player_loops_and_fires_events() {
    let clip = bend();
    let mut player = ClipPlayer::new(LoopMode::Loop);
    let mut fired = Vec::new();
    for _ in 0..6 {
        player.advance(&clip, fx(1, 4), &mut fired);
    }
    // 1.5 s of a 1 s loop with events at 0.25 and 0.75.
    assert_eq!(fired, vec![0, 1, 0]);
    assert_eq!(player.clip_time(&clip), Fixed::HALF);
    assert!(!player.finished(&clip));
    let s = arm();
    let mut pose = Pose::from_rest(&s);
    player.sample(&clip, &mut pose);
    assert!(close(wrist_at(&s, &pose), expected_wrist(45), fx(1, 2000)));
    let mut once = ClipPlayer::new(LoopMode::Clamp);
    once.speed = Fixed::TWO;
    once.advance(&clip, Fixed::ONE, &mut fired);
    assert!(once.finished(&clip));
}

#[test]
fn small_scale_hierarchy_still_skins() {
    // A centimetre-authored rig: 0.01 scale at the root, offsets in the
    // hundreds below it.
    let mut b = SkeletonBuilder::new();
    let root = b
        .joint(
            "root",
            None,
            Trs::new(Vec3::ZERO, Quat::IDENTITY, Vec3::splat(fx(1, 100))),
        )
        .unwrap();
    let a = b
        .joint("a", Some(root), Trs::from_translation(v3(100, 0, 0)))
        .unwrap();
    let tip = b
        .joint("tip", Some(a), Trs::from_translation(v3(0, 50, 0)))
        .unwrap();
    let s = b.build().unwrap();
    let mut pose = Pose::from_rest(&s);
    let model = model_of(&s, &pose);
    assert!(close(
        model.position(tip),
        Vec3::new(Fixed::ONE, Fixed::HALF, Fixed::ZERO),
        fx(1, 1000)
    ));
    let mut palette = [[0.0f32; 16]; 3];
    model.palette(&s, &mut palette);
    let identity = Affine3::IDENTITY.to_cols_f32();
    for matrix in &palette {
        for (got, want) in matrix.iter().zip(&identity) {
            let error = Fixed::from_f32(*got) - Fixed::from_f32(*want);
            assert!(error.abs() <= fx(1, 400));
        }
    }
    // A vertex bound to the tip follows it when the middle joint turns.
    pose.joints_mut()[a].rotation = rot_z(90);
    let model = model_of(&s, &pose);
    let skin = *model.joint(tip) * *s.inverse_bind(tip);
    let vertex = skin.apply(Vec3::new(Fixed::ONE, Fixed::HALF, Fixed::ZERO));
    assert!(close(
        vertex,
        Vec3::new(Fixed::HALF, Fixed::ZERO, Fixed::ZERO),
        fx(1, 200)
    ));
    // The wide inverse round-trips a matrix with a tiny determinant.
    let m = *model.joint(tip);
    let product = m * m.inverse().unwrap();
    assert!(close(product.linear.cols[0], Vec3::X, fx(1, 400)));
    assert!(close(product.translation, Vec3::ZERO, fx(1, 400)));
}

#[test]
fn time_warp_moves_keys_and_events() {
    let quarter = fx(1, 4);
    let warp = TimeWarp::new(&[
        (Fixed::ZERO, Fixed::ZERO),
        (Fixed::HALF, quarter),
        (Fixed::ONE, Fixed::ONE),
    ])
    .unwrap();
    assert_eq!(warp.apply(Fixed::HALF), quarter);
    assert_eq!(warp.inverse(quarter), Fixed::HALF);
    assert!(TimeWarp::new(&[(Fixed::ZERO, Fixed::ZERO), (Fixed::ONE, Fixed::HALF)]).is_err());

    let s = arm();
    let clip = bend();
    let warped = clip.warped(&warp);
    assert_eq!(warped.duration(), clip.duration());
    // The 45-degree key sat at clip phase 0.5, which playback now reaches
    // at two thirds.
    let mut pose = Pose::from_rest(&s);
    warped.sample_at(fx(2, 3), &mut pose);
    assert!(close(wrist_at(&s, &pose), expected_wrist(45), fx(1, 500)));
    // The event at clip time 0.25 now fires at playback time 0.5.
    assert_eq!(warped.events()[0].time, Fixed::HALF);
}

#[test]
fn sync_tracks_keep_footfalls_together() {
    // A one-second walk and a half-second run whose left and right
    // footfalls sit at different points of their cycles.
    let gait = |name: &str, seconds: Fixed, left: Fixed, right: Fixed| {
        let mut b = ClipBuilder::new(name, 3);
        b.rotation(
            ELBOW,
            Interpolation::Linear,
            &[Fixed::ZERO, seconds],
            &[rot_z(0), rot_z(40)],
        )
        .unwrap();
        b.event(left * seconds, "left", Fixed::ZERO);
        b.event(right * seconds, "right", Fixed::ZERO);
        b.build().unwrap()
    };
    let clips = [
        gait("walk", Fixed::ONE, fx(1, 20), fx(11, 20)),
        gait("run", Fixed::HALF, fx(1, 5), fx(7, 10)),
    ];
    let tracks: Vec<Option<SyncTrack>> = clips
        .iter()
        .map(|c| Some(SyncTrack::from_events(c, &["left", "right"]).unwrap()))
        .collect();
    let mut b = GraphBuilder::new();
    let speed = b.number("speed", fx(2, 5));
    let m = b.machine();
    b.state(
        m,
        StateDesc::new(
            "move",
            Motion::Blend1D {
                param: speed,
                space: BlendSpace1D::new(&[Fixed::ZERO, Fixed::ONE]).unwrap(),
                clips: vec![0, 1],
                sync: tracks,
            },
        ),
    )
    .unwrap();
    b.layer(base_layer(m));
    let graph = b.build(&clips).unwrap();
    let mut animator = Animator::new(&graph);
    // Footfalls of the same foot fire on the same tick in both clips.
    let mut footfalls = 0;
    for _ in 0..400 {
        let fired = animator.update(&graph, &clips, fx(1, 120));
        for foot in 0..2u32 {
            let walk = fired.iter().any(|e| e.clip == 0 && e.event == foot);
            let run = fired.iter().any(|e| e.clip == 1 && e.event == foot);
            assert_eq!(walk, run);
            footfalls += usize::from(walk);
        }
    }
    assert!(footfalls >= 6);
}

#[test]
fn rotated_rest_pose_binds_to_identity() {
    // Rest rotations at every level: the derived inverse binds must undo
    // them, so the rest palette is the identity and a posed vertex lands
    // where the joint carries it.
    let mut b = SkeletonBuilder::new();
    let turn = Quat::from_axis_angle(
        Vec3::new(fx(3, 5), fx(4, 5), Fixed::ZERO),
        Angle::from_degrees(50),
    );
    let root = b
        .joint("root", None, Trs::new(v3(0, 1, 0), turn, Vec3::ONE))
        .unwrap();
    let mid = b
        .joint(
            "mid",
            Some(root),
            Trs::new(v3(1, 0, 0), rot_z(35), Vec3::splat(Fixed::TWO)),
        )
        .unwrap();
    let s = b.build().unwrap();
    let mut pose = Pose::from_rest(&s);
    let model = model_of(&s, &pose);
    let tolerance = fx(1, 2000);
    for joint in [root, mid] {
        let skin = *model.joint(joint) * *s.inverse_bind(joint);
        assert!(close(skin.linear.cols[0], Vec3::X, tolerance));
        assert!(close(skin.linear.cols[1], Vec3::Y, tolerance));
        assert!(close(skin.linear.cols[2], Vec3::Z, tolerance));
        assert!(close(skin.translation, Vec3::ZERO, tolerance));
    }
    // Move the root: a vertex bound to the child moves by the same amount.
    pose.joints_mut()[root].translation = v3(5, 1, 0);
    let moved = model_of(&s, &pose);
    let vertex = v3(2, 3, 4);
    let skinned = (*moved.joint(mid) * *s.inverse_bind(mid)).apply(vertex);
    assert!(close(skinned, vertex + v3(5, 0, 0), fx(1, 500)));
    assert!(close(
        moved.joint(mid).rotation().rotate(Vec3::X),
        math_rotate(turn, rot_z(35)),
        fx(1, 500)
    ));
}

fn math_rotate(a: Quat, b: Quat) -> Vec3 {
    (a * b).rotate(Vec3::X)
}

#[test]
fn trimming_and_resampling_preserve_the_motion() {
    let s = arm();
    let clip = bend();
    // The middle half of the bend: 22.5 → 67.5 degrees over half a second.
    let part = clip.trimmed(fx(1, 4), fx(3, 4));
    assert_eq!(part.duration(), Fixed::HALF);
    let mut pose = Pose::from_rest(&s);
    let (sin, cos) = Angle::from_turn_ratio(1, 16).sin_cos();
    part.sample_at(Fixed::ZERO, &mut pose);
    assert!(close(
        wrist_at(&s, &pose),
        Vec3::new(Fixed::ONE + cos, sin, Fixed::ZERO),
        fx(1, 1000)
    ));
    part.sample_at(fx(1, 4), &mut pose);
    assert!(close(wrist_at(&s, &pose), expected_wrist(45), fx(1, 1000)));
    // Events inside the range move with it; the curve is cut the same way.
    assert_eq!(part.events().len(), 2);
    assert_eq!(part.events()[0].time, Fixed::ZERO);
    assert_eq!(part.sample_curve(0, Fixed::ZERO), fx(5, 2));

    // A spline resampled densely matches the spline, and reduces again.
    let mut b = ClipBuilder::new("ease", 3);
    let zero = Vec3::ZERO;
    b.translation(
        SHOULDER,
        Interpolation::CubicSpline,
        &[Fixed::ZERO, Fixed::ONE],
        &[zero, zero, zero, zero, v3(1, 0, 0), zero],
    )
    .unwrap();
    let spline = b.build().unwrap();
    let baked = spline.resampled(Fixed::from_int(64)).unwrap();
    let (mut a, mut c) = (Pose::new(3), Pose::new(3));
    for i in 0..=20 {
        spline.sample_at(fx(i, 20), &mut a);
        baked.sample_at(fx(i, 20), &mut c);
        let error = a.joints()[SHOULDER].translation.x - c.joints()[SHOULDER].translation.x;
        assert!(error.abs() <= fx(1, 2000));
    }
    assert!(baked.reduced(&Tolerance::default()).key_count() < baked.key_count());
    // Cutting a spline keeps its shape: the cut's first key carries the slope.
    let half = spline.trimmed(Fixed::HALF, Fixed::ONE);
    spline.sample_at(fx(3, 4), &mut a);
    half.sample_at(fx(1, 4), &mut c);
    let error = a.joints()[SHOULDER].translation.x - c.joints()[SHOULDER].translation.x;
    assert!(error.abs() <= fx(1, 5000));
}

#[test]
fn skeleton_encoding_round_trips_and_rejects_damage() {
    let s = arm();
    let bytes = s.encode();
    let decoded = Skeleton::decode(&bytes).unwrap();
    assert_eq!(decoded, s);
    assert_eq!(decoded.digest(), s.digest());
    assert_eq!(decoded.find("wrist"), Some(WRIST));
    for len in 0..bytes.len() {
        assert!(Skeleton::decode(&bytes[..len]).is_err());
    }
    for i in 0..bytes.len() {
        let mut damaged = bytes.clone();
        damaged[i] ^= 0x41;
        assert!(Skeleton::decode(&damaged).is_err(), "byte {i}");
    }
}

#[test]
fn inertial_filter_hides_a_switch() {
    let s = arm();
    let mut filter = InertialFilter::new(3);
    let dt = fx(1, 60);
    let mut bent = Pose::from_rest(&s);
    bent.joints_mut()[ELBOW].rotation = rot_z(60);
    let rest = Pose::from_rest(&s);
    let mut out = Pose::new(3);
    for _ in 0..3 {
        out.copy_from(&bent);
        filter.filter(&mut out, None, dt);
        assert_eq!(out, bent);
    }
    // The source switches to the rest pose; the output barely moves on
    // that tick and then settles without ever stepping more than a little.
    let mut previous = wrist_at(&s, &out);
    let mut switch = Some(fx(1, 4));
    for _ in 0..20 {
        out.copy_from(&rest);
        filter.filter(&mut out, switch.take(), dt);
        let now = wrist_at(&s, &out);
        assert!((now - previous).length() <= fx(1, 6));
        previous = now;
    }
    assert!(!filter.active());
    assert_eq!(out, rest);

    // The compact palette carries the same numbers as the full one.
    let model = model_of(&s, &bent);
    let (mut full, mut compact) = ([[0.0f32; 16]; 3], [[0.0f32; 12]; 3]);
    model.palette(&s, &mut full);
    model.palette_3x4(&s, &mut compact);
    assert_eq!(compact[WRIST][3].to_bits(), full[WRIST][12].to_bits());
    assert_eq!(compact[WRIST][4].to_bits(), full[WRIST][1].to_bits());
    let (lo, hi) = model.bounds().unwrap();
    assert_eq!(lo, Vec3::ZERO);
    assert!(hi.x > Fixed::ONE && hi.y > Fixed::HALF);
}

#[test]
fn scrubbed_and_directly_weighted_states() {
    let clips = [bend(), raise()];
    let s = arm();
    let mut b = GraphBuilder::new();
    let draw = b.number("draw", Fixed::ZERO);
    let bend_weight = b.number("bend", Fixed::ONE);
    let raise_weight = b.number("raise", Fixed::ZERO);
    let m = b.machine();
    b.state(
        m,
        StateDesc::new(
            "scrub",
            Motion::Scrub {
                clip: 0,
                param: draw,
            },
        )
        .once(),
    )
    .unwrap();
    let mix = b.machine();
    b.state(
        mix,
        StateDesc::new(
            "mix",
            Motion::BlendDirect {
                params: vec![bend_weight, raise_weight],
                clips: vec![0, 1],
                sync: Vec::new(),
            },
        ),
    )
    .unwrap();
    b.layer(base_layer(m));
    b.layer(LayerDesc {
        name: "mix".to_owned(),
        machine: mix,
        mask: None,
        weight: Fixed::ZERO,
        mode: LayerMode::Override,
    });
    let graph = b.build(&clips).unwrap();
    let mut animator = Animator::new(&graph);
    let mut scratch = EvalScratch::new();
    let mut pose = Pose::new(3);
    let dt = fx(1, 60);

    // The clock does not move a scrubbed state; the parameter does, and
    // events fire as it sweeps past them — but not for the jump on entry.
    animator.set_number(draw, Fixed::HALF);
    assert_eq!(animator.update(&graph, &clips, dt), &[]);
    animator.update(&graph, &clips, dt);
    animator.evaluate(&graph, &clips, &s, &mut pose, &mut scratch);
    assert!(close(wrist_at(&s, &pose), expected_wrist(45), fx(1, 1000)));
    animator.set_number(draw, Fixed::ONE);
    let fired = animator.update(&graph, &clips, dt);
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].event, 1);

    // Direct weights: only the bend at first, then an even mix.
    animator.set_layer_weight(1, Fixed::ONE);
    animator.set_number(raise_weight, Fixed::ONE);
    let mut mixer = Animator::new(&graph);
    mixer.set_layer_weight(1, Fixed::ONE);
    mixer.set_number(raise_weight, Fixed::ONE);
    for _ in 0..30 {
        mixer.update(&graph, &clips, dt);
    }
    // Both clips are a second long and half played: the mix is half of
    // each clip's 45 degrees at the elbow and at the shoulder.
    mixer.evaluate(&graph, &clips, &s, &mut pose, &mut scratch);
    let half = Angle::from_turn_ratio(1, 16);
    assert!(
        pose.joints()[ELBOW]
            .rotation
            .angle_to(Quat::from_axis_angle(Vec3::Z, half))
            .to_radians()
            .abs()
            <= fx(1, 200)
    );
    assert!(
        pose.joints()[SHOULDER]
            .rotation
            .angle_to(Quat::from_axis_angle(Vec3::Z, half))
            .to_radians()
            .abs()
            <= fx(1, 200)
    );
}

#[test]
fn feathered_masks_and_mirrored_clips() {
    let s = arm();
    let mut mask = JointMask::none(&s);
    mask.set_subtree_feathered(&s, SHOULDER, 2);
    assert_eq!(mask.weight(SHOULDER), fx(1, 3));
    assert_eq!(mask.weight(WRIST), Fixed::ONE);
    assert!(mask.weight(ELBOW) > mask.weight(SHOULDER) && mask.weight(ELBOW) < Fixed::ONE);

    // A left arm raising becomes the right arm raising.
    let mut b = SkeletonBuilder::new();
    let hips = b.joint("hips", None, Trs::IDENTITY).unwrap();
    let arm_l = b
        .joint("arm_l", Some(hips), Trs::from_translation(v3(1, 0, 0)))
        .unwrap();
    let arm_r = b
        .joint("arm_r", Some(hips), Trs::from_translation(v3(-1, 0, 0)))
        .unwrap();
    let hand_l = b
        .joint("hand_l", Some(arm_l), Trs::from_translation(v3(1, 0, 0)))
        .unwrap();
    let hand_r = b
        .joint("hand_r", Some(arm_r), Trs::from_translation(v3(-1, 0, 0)))
        .unwrap();
    let body = b.build().unwrap();
    let mut cb = ClipBuilder::new("raise_left", 5);
    cb.rotation(
        arm_l,
        Interpolation::Linear,
        &[Fixed::ZERO, Fixed::ONE],
        &[rot_z(0), rot_z(90)],
    )
    .unwrap();
    cb.event(Fixed::HALF, "whoosh", Fixed::ZERO);
    let left = cb.build().unwrap();
    let mut map = MirrorMap::by_marker(&body, "_l", "_r");
    let right = map
        .mirror_clip(&body, &left, Fixed::from_int(30))
        .unwrap()
        .reduced(&Tolerance::default());
    // Only the right arm is animated now, with few keys, and the event stays.
    assert_eq!(right.channel_count(), 1);
    assert!(right.key_count() <= 8);
    assert_eq!(right.events().len(), 1);
    let mut pose = Pose::from_rest(&body);
    right.sample_at(Fixed::ONE, &mut pose);
    let model = model_of(&body, &pose);
    assert!(close(model.position(hand_r), v3(-1, 1, 0), fx(1, 500)));
    assert!(close(model.position(hand_l), v3(2, 0, 0), fx(1, 500)));
}

#[test]
fn model_space_edits_for_procedural_animation() {
    let s = arm();
    let mut pose = Pose::from_rest(&s);
    // The shoulder's own axes are rolled, yet a model-space turn about Z
    // still swings the arm up in the model's XY plane.
    pose.joints_mut()[SHOULDER].rotation = Quat::from_axis_angle(Vec3::X, Angle::from_degrees(70));
    rotate_in_model(&s, &mut pose, ELBOW, rot_z(90));
    assert!(close(wrist_at(&s, &pose), v3(1, 1, 0), fx(1, 1000)));
    translate_in_model(&s, &mut pose, ELBOW, v3(0, 0, 2));
    assert!(close(wrist_at(&s, &pose), v3(1, 1, 2), fx(1, 1000)));
    set_model_rotation(&s, &mut pose, ELBOW, Quat::IDENTITY);
    assert!(close(wrist_at(&s, &pose), v3(2, 0, 2), fx(1, 1000)));

    let before = model_of(&s, &Pose::from_rest(&s));
    let after = model_of(&s, &pose);
    let mut velocity = [Vec3::ZERO; 3];
    after.velocities(&before, Fixed::HALF, &mut velocity);
    assert!(close(velocity[WRIST], v3(0, 0, 4), fx(1, 500)));
}

#[test]
fn chains_and_state_time() {
    let s = arm();
    let mut chain = Vec::new();
    assert!(s.chain(SHOULDER, WRIST, &mut chain));
    assert_eq!(chain, vec![SHOULDER, ELBOW, WRIST]);
    assert!(!s.chain(WRIST, SHOULDER, &mut chain));
    assert_eq!(chain, Vec::<usize>::new());

    let clips = [bend()];
    let (graph, go, _, _) = arm_graph(&clips);
    let mut animator = Animator::new(&graph);
    animator.set_trigger(go);
    animator.update(&graph, &clips, fx(1, 8));
    // Jumping past the first event does not fire it; the next one fires.
    animator.set_state_time(&graph, 0, Fixed::HALF);
    let mut fired = Vec::new();
    for _ in 0..3 {
        fired.extend_from_slice(animator.update(&graph, &clips, fx(1, 8)));
    }
    assert_eq!(fired.len(), 1);
    assert_eq!(fired[0].event, 1);
    assert_eq!(animator.state_time(&graph, 0), fx(7, 8));
}

#[test]
fn cached_evaluation_gives_the_same_pose() {
    let s = arm();
    let clips = [bend(), raise()];
    let (graph, go, _, _) = arm_graph(&clips);
    let mut animator = Animator::new(&graph);
    let mut scratch = EvalScratch::new();
    let mut cache = EvalCache::new();
    let (mut plain, mut cached) = (Pose::new(3), Pose::new(3));
    for tick in 0..60 {
        if tick % 17 == 3 {
            animator.set_trigger(go);
        }
        animator.update(&graph, &clips, fx(1, 24));
        animator.evaluate(&graph, &clips, &s, &mut plain, &mut scratch);
        animator.evaluate_cached(&graph, &clips, &s, &mut cached, &mut scratch, &mut cache);
        assert_eq!(plain, cached, "tick {tick}");
    }
}

#[test]
fn synchronised_transition_keeps_two_states_in_phase() {
    // Walk and run as separate states, each with a footfall halfway
    // through its cycle.
    let gait = |name: &str, seconds: Fixed| {
        let mut b = ClipBuilder::new(name, 3);
        b.rotation(
            ELBOW,
            Interpolation::Linear,
            &[Fixed::ZERO, seconds],
            &[rot_z(0), rot_z(40)],
        )
        .unwrap();
        b.event(seconds * Fixed::HALF, "step", Fixed::ZERO);
        b.build().unwrap()
    };
    let clips = [gait("walk", Fixed::ONE), gait("run", Fixed::HALF)];
    let build = |sync: bool| {
        let mut b = GraphBuilder::new();
        let fast = b.flag("fast", false);
        let m = b.machine();
        let walk = b.state(m, StateDesc::new("walk", Motion::Clip(0))).unwrap();
        let run = b.state(m, StateDesc::new("run", Motion::Clip(1))).unwrap();
        let desc = TransitionDesc {
            sync,
            ..TransitionDesc::when(&[Condition::IsTrue(fast)], Fixed::ONE)
        };
        b.transition(m, walk, run, desc).unwrap();
        b.layer(base_layer(m));
        (b.build(&clips).unwrap(), fast)
    };
    let footfalls = |sync: bool| {
        let (graph, fast) = build(sync);
        let mut animator = Animator::new(&graph);
        let dt = fx(1, 64);
        for _ in 0..16 {
            animator.update(&graph, &clips, dt);
        }
        animator.set_flag(fast, true);
        animator.update(&graph, &clips, dt);
        let started = animator.state_time(&graph, 0);
        let (mut walk_tick, mut run_tick) = (None, None);
        for tick in 0..40 {
            for e in animator.update(&graph, &clips, dt) {
                let slot = if e.clip == 0 {
                    &mut walk_tick
                } else {
                    &mut run_tick
                };
                slot.get_or_insert(tick);
            }
        }
        (started, walk_tick, run_tick)
    };
    // In sync: the run starts where the walk is in its cycle, and the two
    // footfalls land on the same tick.
    let (started, walk, run) = footfalls(true);
    assert_eq!(started, fx(17, 64));
    assert!(walk.is_some());
    assert_eq!(walk, run);
    // Out of sync: the run starts from its beginning and steps on its own.
    let (started, walk, run) = footfalls(false);
    assert_eq!(started, Fixed::ZERO);
    assert_ne!(walk, run);
}

/// Recomputes the trailing checksum so that damage reaches the validation
/// behind it.
fn reseal(bytes: &mut [u8]) {
    let body = bytes.len() - 8;
    let mut h = crate::math::Fnv::new();
    h.bytes(&bytes[..body]);
    bytes[body..].copy_from_slice(&h.finish().to_le_bytes());
}

#[test]
fn decoders_survive_damage_behind_a_valid_checksum() {
    // A clip with every kind of content, so every decoder path is reached.
    let mut b = ClipBuilder::new("all", 3);
    let zero = Vec3::ZERO;
    b.translation(
        SHOULDER,
        Interpolation::CubicSpline,
        &[Fixed::ZERO, Fixed::ONE],
        &[zero, zero, zero, zero, v3(1, 0, 0), zero],
    )
    .unwrap();
    b.rotation(
        ELBOW,
        Interpolation::Linear,
        &[Fixed::ZERO, Fixed::HALF, Fixed::ONE],
        &[rot_z(0), rot_z(45), rot_z(90)],
    )
    .unwrap();
    b.scale(
        WRIST,
        Interpolation::Step,
        &[Fixed::ZERO, Fixed::HALF],
        &[Vec3::ONE, Vec3::ONE],
    )
    .unwrap();
    b.curve(
        "c",
        Interpolation::Linear,
        &[Fixed::ZERO, Fixed::ONE],
        &[Fixed::ZERO, Fixed::ONE],
    )
    .unwrap();
    b.event(Fixed::HALF, "e", Fixed::ONE);
    let clip = b.build().unwrap();
    let bytes = clip.encode();
    assert_eq!(Clip::decode(&bytes).unwrap(), clip);
    let s = arm();
    let mut pose = Pose::from_rest(&s);
    let mut accepted = 0;
    for i in 0..bytes.len() - 8 {
        for flip in [0x01u8, 0x80, 0xff] {
            let mut damaged = bytes.clone();
            damaged[i] ^= flip;
            reseal(&mut damaged);
            // Either refused, or a clip that can be used without incident.
            if let Ok(decoded) = Clip::decode(&damaged) {
                accepted += 1;
                for t in [Fixed::ZERO, fx(1, 3), Fixed::ONE, Fixed::from_int(9)] {
                    decoded.sample_at(t, &mut pose);
                    let _ = decoded.sample_curve(0, t);
                }
                let _ = decoded.encode();
            }
        }
    }
    // Plenty of damage only changes a value and is rightly accepted.
    assert!(accepted > 0);

    let skeleton_bytes = s.encode();
    for i in 0..skeleton_bytes.len() - 8 {
        for flip in [0x01u8, 0x80, 0xff] {
            let mut damaged = skeleton_bytes.clone();
            damaged[i] ^= flip;
            reseal(&mut damaged);
            if let Ok(decoded) = Skeleton::decode(&damaged) {
                let rest = Pose::from_rest(&decoded);
                let mut model = ModelPose::new(decoded.joint_count());
                model.compute(&decoded, &rest);
                let _ = decoded.encode();
            }
        }
    }
}

#[test]
#[expect(
    clippy::many_single_char_names,
    reason = "one letter per state keeps the script readable"
)]
fn graph_details_exit_times_speed_additive_and_play() {
    let s = arm();
    let additive_bend = bend().to_additive(&Pose::from_rest(&s));
    let clips = [bend(), raise(), additive_bend];
    let mut b = GraphBuilder::new();
    let speed = b.number("speed", Fixed::ONE);
    let again = b.trigger("again");
    let m = b.machine();
    let mut looping = StateDesc::new("a", Motion::Clip(0));
    looping.speed_param = Some(speed);
    let a = b.state(m, looping).unwrap();
    let once = b
        .state(m, StateDesc::new("b", Motion::Clip(1)).once())
        .unwrap();
    let mut bounce = StateDesc::new("c", Motion::Clip(0));
    bounce.loop_mode = LoopMode::PingPong;
    let c = b.state(m, bounce).unwrap();
    // Leave the loop halfway through any cycle, entering a quarter in.
    let mut leave = TransitionDesc::at_exit(Fixed::HALF, Fixed::ZERO);
    leave.offset = fx(1, 4);
    b.transition(m, a, once, leave).unwrap();
    b.transition(m, once, a, TransitionDesc::at_exit(Fixed::ONE, Fixed::ZERO))
        .unwrap();
    // Restart whatever is playing.
    let mut restart = TransitionDesc::when(&[Condition::Trigger(again)], Fixed::ZERO);
    restart.to_self = true;
    b.any_transition(m, c, restart).unwrap();
    let top = b.machine();
    b.state(top, StateDesc::new("lean", Motion::Clip(2)))
        .unwrap();
    b.layer(base_layer(m));
    b.layer(LayerDesc {
        name: "lean".to_owned(),
        machine: top,
        mask: None,
        weight: Fixed::ZERO,
        mode: LayerMode::Additive,
    });
    let graph = b.build(&clips).unwrap();
    let dt = fx(1, 8);
    let mut scratch = EvalScratch::new();
    let mut pose = Pose::new(3);

    // Exit time and offset.
    let mut animator = Animator::new(&graph);
    for _ in 0..3 {
        animator.update(&graph, &clips, dt);
        assert_eq!(animator.current_state(&graph, 0), Some(a));
    }
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.current_state(&graph, 0), Some(once));
    assert_eq!(animator.state_time(&graph, 0), fx(1, 4));
    for _ in 0..5 {
        animator.update(&graph, &clips, dt);
        assert_eq!(animator.current_state(&graph, 0), Some(once));
    }
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.current_state(&graph, 0), Some(a));

    // Backwards playback wraps the other way.
    let mut animator = Animator::new(&graph);
    animator.set_number(speed, -Fixed::ONE);
    let mut fired = 0;
    for _ in 0..3 {
        // The idle upper layer plays (and fires, at zero weight) too.
        let events = animator.update(&graph, &clips, dt);
        fired += events.iter().filter(|e| e.layer == 0).count();
    }
    assert_eq!(animator.state_time(&graph, 0), fx(-3, 8));
    assert_eq!(fired, 1);
    animator.evaluate(&graph, &clips, &s, &mut pose, &mut scratch);
    let (sin, cos) = Angle::from_turn_ratio(5, 32).sin_cos();
    assert!(close(
        wrist_at(&s, &pose),
        Vec3::new(Fixed::ONE + cos, sin, Fixed::ZERO),
        fx(1, 500)
    ));

    // A scripted cross-fade, then ping-pong: up and back passes each event twice.
    let mut animator = Animator::new(&graph);
    animator.play(&graph, 0, c, Fixed::ZERO);
    assert_eq!(animator.current_state(&graph, 0), Some(c));
    let mut fired = 0;
    for _ in 0..16 {
        // The idle upper layer plays (and fires, at zero weight) too.
        let events = animator.update(&graph, &clips, dt);
        fired += events.iter().filter(|e| e.layer == 0).count();
    }
    assert_eq!(fired, 4);
    for _ in 0..4 {
        animator.update(&graph, &clips, dt);
    }
    // Two and a half lengths in: halfway up again.
    animator.evaluate(&graph, &clips, &s, &mut pose, &mut scratch);
    assert!(close(wrist_at(&s, &pose), expected_wrist(45), fx(1, 500)));
    // The any-state transition restarts the state it is already in.
    animator.set_trigger(again);
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.current_state(&graph, 0), Some(c));
    assert_eq!(animator.state_time(&graph, 0), Fixed::ZERO);

    // An additive layer at half weight adds half of its clip's bend.
    let mut animator = Animator::new(&graph);
    animator.play(&graph, 0, c, Fixed::ZERO);
    animator.set_layer_weight(1, Fixed::HALF);
    for _ in 0..4 {
        animator.update(&graph, &clips, dt);
    }
    // Base: 45 degrees. Layer: 45 degrees more, at half weight.
    animator.evaluate(&graph, &clips, &s, &mut pose, &mut scratch);
    let (sin, cos) = Angle::from_turn_ratio(3, 16).sin_cos();
    assert!(close(
        wrist_at(&s, &pose),
        Vec3::new(Fixed::ONE + cos, sin, Fixed::ZERO),
        fx(1, 300)
    ));
}

#[test]
fn cartesian_blend_space_drive_velocity_and_ankle_tilt() {
    // Four corners of a unit square: equal shares at the centre.
    let corners = [
        Vec2::from_ints(0, 0),
        Vec2::from_ints(1, 0),
        Vec2::from_ints(0, 1),
        Vec2::from_ints(1, 1),
    ];
    let space = BlendSpace2D::new(&corners, BlendSpace2DMode::Cartesian).unwrap();
    let mut w = [Fixed::ZERO; 4];
    space.weights(Vec2::new(Fixed::HALF, Fixed::HALF), &mut w);
    assert!(w.iter().all(|x| (*x - fx(1, 4)).abs() <= fx(1, 1000)));
    space.weights(Vec2::from_ints(1, 0), &mut w);
    assert_eq!(w, [Fixed::ZERO, Fixed::ONE, Fixed::ZERO, Fixed::ZERO]);
    // Along an edge only that edge's two samples take part.
    space.weights(Vec2::new(fx(1, 4), Fixed::ZERO), &mut w);
    assert!((w[0] - fx(3, 4)).abs() <= fx(1, 1000) && w[2] == Fixed::ZERO);

    // The elbow turns 9 degrees in a tenth of a second.
    let s = arm();
    let before = Pose::from_rest(&s);
    let mut after = Pose::from_rest(&s);
    after.joints_mut()[ELBOW].rotation = rot_z(9);
    let mut velocity = [Vec3::ZERO; 1];
    drive_velocities(&s, &before, &after, fx(1, 10), &[ELBOW], &mut velocity);
    let expected = Angle::from_degrees(9).to_radians() * Fixed::from_int(10);
    assert!(close(
        velocity[0],
        Vec3::new(Fixed::ZERO, Fixed::ZERO, expected),
        fx(1, 100)
    ));

    // A foot on a 20-degree slope tilts to match it.
    let mut b = SkeletonBuilder::new();
    let pelvis = b
        .joint("pelvis", None, Trs::from_translation(v3(0, 2, 0)))
        .unwrap();
    let hip = b.joint("hip", Some(pelvis), Trs::IDENTITY).unwrap();
    let down = |z: Fixed| Trs::from_translation(Vec3::new(Fixed::ZERO, -Fixed::ONE, z));
    let knee = b.joint("knee", Some(hip), down(fx(1, 5))).unwrap();
    let ankle = b.joint("ankle", Some(knee), down(fx(-1, 5))).unwrap();
    let leg = b.build().unwrap();
    let normal = Quat::from_axis_angle(Vec3::X, Angle::from_degrees(20)).rotate(Vec3::Y);
    let config = FootPlacementConfig {
        pelvis,
        max_pelvis_drop: Fixed::HALF,
        max_pelvis_raise: Fixed::ZERO,
        max_ankle_angle: Angle::from_degrees(30),
        pelvis_speed: Fixed::ONE,
        foot_speed: Fixed::ONE,
    };
    let mut placer = FootPlacement::new(config, 1);
    let mut pose = Pose::from_rest(&leg);
    let mut model = model_of(&leg, &pose);
    let foot = Foot {
        hip,
        knee,
        ankle,
        ground_height: fx(1, 10),
        ground_normal: normal,
        pole: None,
    };
    placer.solve(&leg, &mut pose, &mut model, &[foot], Fixed::ONE, fx(1, 60));
    assert!(close(
        model.joint(ankle).apply_vector(Vec3::Y),
        normal,
        fx(1, 100)
    ));
    assert_eq!(placer.digest(), placer.clone().digest());
}

#[test]
fn single_pass_rotation_interpolation_matches_the_two_step_form() {
    use crate::math::{nlerp, nlerp_or_slerp, quat_dot};
    let threshold = fx(955, 1000);
    let axes = [Vec3::X, Vec3::Y, Vec3::new(fx(3, 5), Fixed::ZERO, fx(4, 5))];
    let mut near = 0;
    let mut far = 0;
    for (i, axis) in axes.iter().enumerate() {
        for step in 0..52 {
            let a = Quat::from_axis_angle(axes[(i + 1) % 3], Angle::from_degrees(step * 3));
            // Odd steps: a nearby key. Even steps: one far away.
            let b = if step % 2 == 1 {
                a * Quat::from_axis_angle(*axis, Angle::from_degrees(step % 20))
            } else {
                Quat::from_axis_angle(*axis, Angle::from_degrees(step * 7 - 90))
            };
            for k in 0..=8 {
                let t = fx(k, 8);
                let two_step = if quat_dot(a, b).abs() >= threshold {
                    near += 1;
                    nlerp(a, b, t)
                } else {
                    far += 1;
                    a.slerp(b, t)
                };
                assert_eq!(nlerp_or_slerp(a, b, t, threshold), two_step);
            }
        }
    }
    assert!(near > 0 && far > 0);
}

#[test]
fn local_matrix_kernels_agree_with_the_shared_product() {
    // The per-joint loops use this crate's own wide kernels for speed; the
    // results must stay bit-identical to the shared type's product.
    use crate::math::{affine_from_trs, affine_mul, affine_mul_trs};
    let scale = Vec3::new(fx(3, 2), fx(1, 100), Fixed::from_int(40));
    let mut previous = Affine3::IDENTITY;
    for step in 0..40 {
        let rotation = Quat::from_axis_angle(
            Vec3::new(fx(2, 3), fx(-1, 3), fx(2, 3)),
            Angle::from_degrees(step * 23),
        );
        let translation = Vec3::new(fx(step, 7), fx(-step * 3, 11), Fixed::from_int(step * 100));
        let local = Trs::new(
            translation,
            rotation,
            if step % 3 == 0 { scale } else { Vec3::ONE },
        );
        let matrix = affine_from_trs(&local);
        // Built from the quaternion directly (taken as unit): within a few
        // units in the last place of the shared constructor, which first
        // divides by the squared length; more where a column is scaled up.
        let shared = Affine3::from_scale_rotation_translation(
            local.scale,
            local.rotation,
            local.translation,
        );
        assert_eq!(matrix.translation, shared.translation);
        for (mine, theirs) in matrix.linear.cols.iter().zip(shared.linear.cols) {
            let slack = Fixed::from_bits(4) * (Fixed::ONE + theirs.abs().max_component());
            assert!(close(*mine, theirs, slack));
        }
        assert_eq!(affine_mul(&previous, &matrix), previous * matrix);
        assert_eq!(affine_mul_trs(&previous, &local), previous * matrix);
        previous = if step % 5 == 4 {
            matrix
        } else {
            previous * matrix
        };
    }
}

// ---- regression tests from the review -------------------------------------

/// A small deterministic generator for the tests that sweep configurations.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, bound: u32) -> i32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        i32::try_from((self.0 >> 33) % u64::from(bound)).unwrap()
    }
}

/// A clip that turns the elbow over `seconds`, with an event at its end.
fn timed_clip(seconds: Fixed) -> Clip {
    let mut b = ClipBuilder::new("timed", 3);
    b.rotation(
        ELBOW,
        Interpolation::Linear,
        &[Fixed::ZERO, seconds],
        &[rot_z(0), rot_z(60)],
    )
    .unwrap();
    b.event(seconds, "end", Fixed::ZERO);
    b.build().unwrap()
}

#[test]
fn a_state_with_an_exit_transition_always_leaves() {
    let interruptions = [
        Interruption::None,
        Interruption::Source,
        Interruption::Destination,
        Interruption::SourceThenDestination,
        Interruption::DestinationThenSource,
    ];
    let mut rng = Lcg(7);
    for case in 0..400 {
        let duration = fx(1 + rng.next(10), 10);
        let fade_in = fx(rng.next(7), 10);
        let fade_out = fx(rng.next(4), 10);
        let dt = fx(1, [30, 60, 120][usize::try_from(rng.next(3)).unwrap()]);
        let exit =
            [Fixed::HALF, fx(9, 10), Fixed::ONE, fx(3, 2)][usize::try_from(rng.next(4)).unwrap()];
        let once = rng.next(2) == 0;
        let gated = rng.next(2) == 0;
        let late = rng.next(150);
        let interruption = interruptions[usize::try_from(rng.next(5)).unwrap()];

        let clips = [timed_clip(duration)];
        let mut b = GraphBuilder::new();
        let go = b.trigger("go");
        let ready = b.flag("ready", false);
        let m = b.machine();
        let idle = b.state(m, StateDesc::new("idle", Motion::Empty)).unwrap();
        let mut action = StateDesc::new("action", Motion::Clip(0));
        if once {
            action = action.once();
        }
        let action = b.state(m, action).unwrap();
        let mut enter = TransitionDesc::when(&[Condition::Trigger(go)], fade_in);
        enter.interruption = interruption;
        b.transition(m, idle, action, enter).unwrap();
        let mut leave = TransitionDesc::at_exit(exit, fade_out);
        if gated {
            leave.conditions.push(Condition::IsTrue(ready));
        }
        b.transition(m, action, idle, leave).unwrap();
        b.layer(base_layer(m));
        let graph = b.build(&clips).unwrap();

        let mut animator = Animator::new(&graph);
        animator.set_trigger(go);
        animator.update(&graph, &clips, dt);
        assert_eq!(
            animator.current_state(&graph, 0),
            Some(action),
            "case {case}"
        );
        // Generous: the fade in, the wait for the flag, and three more
        // passes of the clip (a looping state leaves at its exit point).
        let seconds = fade_in + duration * Fixed::from_int(4) + Fixed::ONE;
        let budget = late + i32::try_from((seconds / dt).ceil_int()).unwrap();
        let mut left = false;
        let mut ends = animator.events().len();
        for tick in 0..budget {
            if tick == late {
                animator.set_flag(ready, true);
            }
            ends += animator.update(&graph, &clips, dt).len();
            if animator.current_state(&graph, 0) == Some(idle) {
                left = true;
                break;
            }
        }
        assert!(
            left,
            "case {case}: stuck (duration {duration:?}, fade {fade_in:?}, exit {exit:?}, once {once}, gated {gated}, late {late})"
        );
        // The event on the clip's last instant is not lost to the tick it
        // falls on, nor fired twice: a state that played once to its end
        // fired it exactly once.
        for _ in 0..40 {
            ends += animator.update(&graph, &clips, dt).len();
        }
        if once && exit >= Fixed::ONE {
            assert_eq!(ends, 1, "case {case}: end event fired {ends} times");
        }
    }
}

#[test]
fn graph_playback_rate_is_exact_at_any_speed() {
    let dt = fx(1, 60);
    let build = |seconds: i32, speed_default: Fixed| {
        let clips = vec![timed_clip(Fixed::from_int(seconds))];
        let mut b = GraphBuilder::new();
        let speed = b.number("speed", speed_default);
        let m = b.machine();
        let mut state = StateDesc::new("play", Motion::Clip(0));
        state.speed_param = Some(speed);
        b.state(m, state).unwrap();
        b.layer(base_layer(m));
        (b.build(&clips).unwrap(), clips)
    };
    // What the same number of ticks adds up to when time is simply summed.
    let exact = |ticks: i64, speed: Fixed| {
        let raw = i128::from(dt.to_bits()) * i128::from(speed.to_bits()) * i128::from(ticks);
        Fixed::from_bits(i64::try_from(raw >> 16).unwrap())
    };
    for (seconds, speed, ticks) in [
        (30, Fixed::ONE, 1500i64),
        (120, Fixed::ONE, 6000),
        (2400, Fixed::ONE, 6000),
        (2, fx(1, 100), 6000),
        (30, fx(1, 50), 6000),
        (30, fx(1, 100), 6000),
        (300, fx(1, 1000), 6000),
    ] {
        let (graph, clips) = build(seconds, speed);
        let mut animator = Animator::new(&graph);
        for _ in 0..ticks {
            animator.update(&graph, &clips, dt);
        }
        // Normalised time times the length is the time played.
        let played = animator.state_time(&graph, 0) * Fixed::from_int(seconds);
        let expected = exact(ticks, speed);
        let slack = expected * fx(1, 2000) + Fixed::from_int(seconds) * Fixed::from_bits(2);
        assert!(
            (played - expected).abs() <= slack,
            "{seconds} s at {speed:?}: played {played:?}, expected {expected:?}"
        );
    }
    // The end event of a 30 s clip arrives on the tick the clock reaches 30 s.
    let (graph, clips) = build(30, Fixed::ONE);
    let mut animator = Animator::new(&graph);
    let mut tick = 0;
    while animator.update(&graph, &clips, dt).is_empty() {
        tick += 1;
        assert!(tick < 4000);
    }
    assert_eq!(tick + 1, (Fixed::from_int(30) / dt).ceil_int());
    // The player keeps the remainder too: slow motion is not rounded per tick.
    let clip = timed_clip(Fixed::from_int(30));
    let mut player = ClipPlayer::new(LoopMode::Clamp);
    player.speed = fx(1, 100);
    let mut fired = Vec::new();
    for _ in 0..6000 {
        player.advance(&clip, dt, &mut fired);
    }
    let expected = exact(6000, fx(1, 100));
    assert!((player.time - expected).abs() <= Fixed::from_bits(2));
}

#[test]
fn foot_placement_accepts_any_limits() {
    let mut b = SkeletonBuilder::new();
    let pelvis = b
        .joint("pelvis", None, Trs::from_translation(v3(0, 2, 0)))
        .unwrap();
    let hip = b.joint("hip", Some(pelvis), Trs::IDENTITY).unwrap();
    let down = |z: Fixed| Trs::from_translation(Vec3::new(Fixed::ZERO, -Fixed::ONE, z));
    let knee = b.joint("knee", Some(hip), down(fx(1, 5))).unwrap();
    let ankle = b.joint("ankle", Some(knee), down(fx(-1, 5))).unwrap();
    let s = b.build().unwrap();
    let foot = Foot {
        hip,
        knee,
        ankle,
        ground_height: fx(-1, 5),
        ground_normal: Vec3::Y,
        pole: None,
    };
    let limits = [
        (fx(-3, 10), fx(1, 10)),
        (Fixed::MIN, Fixed::MAX),
        (Fixed::MAX, Fixed::MIN),
        (fx(1, 10), fx(-5, 10)),
    ];
    for (drop, raise) in limits {
        for dt in [fx(1, 60), Fixed::ZERO, -Fixed::ONE, Fixed::MAX] {
            let config = FootPlacementConfig {
                pelvis,
                max_pelvis_drop: drop,
                max_pelvis_raise: raise,
                max_ankle_angle: Angle::from_degrees(30),
                pelvis_speed: -Fixed::ONE,
                foot_speed: Fixed::MAX,
            };
            let mut placer = FootPlacement::new(config, 1);
            let mut pose = Pose::from_rest(&s);
            let mut model = model_of(&s, &pose);
            for _ in 0..3 {
                placer.solve(&s, &mut pose, &mut model, &[foot], Fixed::ONE, dt);
            }
        }
    }
    // A limit written as a signed offset means what its size says.
    let config = FootPlacementConfig {
        pelvis,
        max_pelvis_drop: fx(-3, 10),
        max_pelvis_raise: fx(1, 10),
        max_ankle_angle: Angle::from_degrees(30),
        pelvis_speed: Fixed::ONE,
        foot_speed: Fixed::ONE,
    };
    let mut placer = FootPlacement::new(config, 1);
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    placer.solve(&s, &mut pose, &mut model, &[foot], Fixed::ONE, fx(1, 60));
    assert_eq!(placer.pelvis_offset(), fx(-1, 5));
}

/// Events at 0.0, 0.5 and 1.0 of a one-second clip.
fn door() -> Clip {
    let mut b = ClipBuilder::new("door", 3);
    b.duration(Fixed::ONE);
    b.event(Fixed::ZERO, "closed", Fixed::ZERO);
    b.event(Fixed::HALF, "half", Fixed::ZERO);
    b.event(Fixed::ONE, "open", Fixed::ZERO);
    b.build().unwrap()
}

#[test]
fn events_fire_once_per_crossing_in_either_direction() {
    let clip = door();
    // Played backwards from the end: every event once, the start included.
    let mut player = ClipPlayer::new(LoopMode::Clamp);
    player.speed = -Fixed::ONE;
    player.seek(Fixed::ONE);
    let mut counts = [0; 3];
    let mut fired = Vec::new();
    for _ in 0..600 {
        fired.clear();
        player.advance(&clip, fx(1, 60), &mut fired);
        for e in &fired {
            counts[*e] += 1;
        }
    }
    assert_eq!(counts, [1, 1, 1]);

    // An event at 0.8, reversed over in steps that land on it: once.
    let mut b = ClipBuilder::new("mark", 3);
    b.duration(Fixed::ONE);
    b.event(fx(4, 5), "mark", Fixed::ZERO);
    let mark = b.build().unwrap();
    let mut player = ClipPlayer::new(LoopMode::Clamp);
    player.speed = -Fixed::ONE;
    player.seek(Fixed::ONE);
    fired.clear();
    for _ in 0..5 {
        player.advance(&mark, fx(1, 5), &mut fired);
    }
    assert_eq!(fired.len(), 1);

    // Stopping on an event and turning back does not fire it again.
    let mut player = ClipPlayer::new(LoopMode::Clamp);
    player.seek(fx(3, 5));
    fired.clear();
    player.advance(&mark, fx(1, 5), &mut fired);
    assert_eq!(fired.len(), 1);
    player.speed = -Fixed::ONE;
    player.advance(&mark, fx(1, 5), &mut fired);
    assert_eq!(fired.len(), 1);
    // Turning forwards again does cross it once more.
    player.speed = Fixed::ONE;
    player.advance(&mark, fx(1, 5), &mut fired);
    player.advance(&mark, fx(1, 5), &mut fired);
    assert_eq!(fired.len(), 2);

    // Ping-pong: events near both ends fire on every pass.
    let mut b = ClipBuilder::new("pass", 3);
    b.duration(Fixed::ONE);
    b.event(fx(1, 20), "near", Fixed::ZERO);
    b.event(Fixed::HALF, "middle", Fixed::ZERO);
    b.event(fx(19, 20), "far", Fixed::ZERO);
    let pass = b.build().unwrap();
    let mut player = ClipPlayer::new(LoopMode::PingPong);
    player.seek(fx(1, 10));
    let mut counts = [0; 3];
    for _ in 0..100 {
        fired.clear();
        player.advance(&pass, fx(1, 5), &mut fired);
        for e in &fired {
            counts[*e] += 1;
        }
    }
    // Twenty seconds is twenty passes of the clip: each event once a pass.
    assert_eq!(counts, [20, 20, 20]);
    // A span of two lengths passes every event twice, there and back.
    fired.clear();
    pass.events_over(
        Fixed::ZERO,
        Fixed::TWO,
        LoopMode::PingPong,
        false,
        &mut fired,
    );
    assert_eq!(fired, vec![0, 1, 2, 2, 1, 0]);
}

#[test]
fn a_nested_machine_advances_once_however_many_states_show_it() {
    let mut cb = ClipBuilder::new("loop", 3);
    cb.duration(Fixed::ONE);
    cb.event(Fixed::HALF, "beat", Fixed::ZERO);
    let clips = [cb.build().unwrap()];
    let mut b = GraphBuilder::new();
    let top = b.machine();
    let sub = b.machine();
    let x = b
        .state(top, StateDesc::new("x", Motion::Machine(sub)))
        .unwrap();
    let y = b.state(top, StateDesc::new("y", Motion::Empty)).unwrap();
    b.state(sub, StateDesc::new("loop", Motion::Clip(0)))
        .unwrap();
    b.layer(base_layer(top));
    let graph = b.build(&clips).unwrap();
    let dt = fx(1, 64);

    let mut animator = Animator::new(&graph);
    animator.play(&graph, 0, y, Fixed::from_int(10));
    for _ in 0..10 {
        animator.update(&graph, &clips, dt);
    }
    let before = animator.machine_state(sub);
    animator.play(&graph, 0, x, Fixed::from_int(10));
    // Re-entering while the old instance still fades does not restart it.
    assert_eq!(animator.machine_state(sub), before);
    let mut beats = 0;
    for _ in 0..256 {
        beats += animator.update(&graph, &clips, dt).len();
    }
    // Four seconds of a one-second loop: four beats, not eight.
    assert_eq!(beats, 4);
}

#[test]
fn retargeting_scales_travel_and_keeps_pelvis_motion() {
    let build = |size: Fixed| {
        let mut b = SkeletonBuilder::new();
        let root = b.joint("root", None, Trs::IDENTITY).unwrap();
        let up = |y: Fixed| Trs::from_translation(Vec3::new(Fixed::ZERO, y * size, Fixed::ZERO));
        let hips = b.joint("hips", Some(root), up(Fixed::ONE)).unwrap();
        b.joint("spine", Some(hips), up(Fixed::HALF)).unwrap();
        b.build().unwrap()
    };
    let source = build(Fixed::ONE);
    let target = build(Fixed::HALF);
    let mut retargeter = Retargeter::by_name(&source, &target);
    assert!((retargeter.height_ratio() - Fixed::HALF).abs() <= fx(1, 1000));
    let mut pose = Pose::from_rest(&source);
    pose.joints_mut()[0].translation = v3(0, 0, 2);
    pose.joints_mut()[1].translation = Vec3::new(Fixed::ZERO, fx(7, 10), Fixed::ZERO);
    let mut out = Pose::new(3);
    retargeter.retarget(&source, &target, &pose, &mut out);
    // The half-size character travels half as far and crouches half as deep.
    assert!(close(out.joints()[0].translation, v3(0, 0, 1), fx(1, 500)));
    assert!(close(
        out.joints()[1].translation,
        Vec3::new(Fixed::ZERO, fx(35, 100), Fixed::ZERO),
        fx(1, 500)
    ));
    // Skeletons and poses of the wrong size are tolerated, not indexed past.
    let bigger = arm();
    retargeter.retarget(&source, &bigger, &pose, &mut out);
    retargeter.retarget(&bigger, &target, &Pose::new(1), &mut out);
    let mut mirror = MirrorMap::by_marker(&bigger, "_l", "_r");
    mirror.mirror(&bigger, &Pose::new(1), &mut out);
    mirror.mirror(&source, &Pose::new(7), &mut out);
}

#[test]
fn an_empty_override_layer_passes_the_layer_below_through() {
    let s = arm();
    let pose_clip = |name: &str, degrees: i32| {
        let mut b = ClipBuilder::new(name, 3);
        b.rotation(
            ELBOW,
            Interpolation::Step,
            &[Fixed::ZERO],
            &[rot_z(degrees)],
        )
        .unwrap();
        b.build().unwrap()
    };
    let clips = [pose_clip("base", 90), pose_clip("wave", 30)];
    let mut b = GraphBuilder::new();
    let wave = b.flag("wave", false);
    let base = b.machine();
    b.state(base, StateDesc::new("hold", Motion::Clip(0)))
        .unwrap();
    let upper = b.machine();
    let nothing = b
        .state(upper, StateDesc::new("nothing", Motion::Empty))
        .unwrap();
    let waving = b
        .state(upper, StateDesc::new("wave", Motion::Clip(1)))
        .unwrap();
    b.transition(
        upper,
        nothing,
        waving,
        TransitionDesc {
            curve: FadeCurve::Linear,
            ..TransitionDesc::when(&[Condition::IsTrue(wave)], Fixed::ONE)
        },
    )
    .unwrap();
    b.layer(base_layer(base));
    b.layer(LayerDesc {
        name: "upper".to_owned(),
        machine: upper,
        mask: None,
        weight: Fixed::ONE,
        mode: LayerMode::Override,
    });
    let graph = b.build(&clips).unwrap();
    let mut animator = Animator::new(&graph);
    let mut scratch = EvalScratch::new();
    let mut pose = Pose::new(3);
    let dt = fx(1, 8);
    animator.update(&graph, &clips, dt);
    animator.evaluate(&graph, &clips, &s, &mut pose, &mut scratch);
    // The empty layer contributes nothing: the base pose shows.
    assert!(close(wrist_at(&s, &pose), expected_wrist(90), fx(1, 1000)));
    // Fading into the wave starts from the base pose, not the rest pose.
    animator.set_flag(wave, true);
    animator.update(&graph, &clips, dt);
    for _ in 0..4 {
        animator.update(&graph, &clips, dt);
    }
    animator.evaluate(&graph, &clips, &s, &mut pose, &mut scratch);
    assert!(close(wrist_at(&s, &pose), expected_wrist(60), fx(1, 200)));
    for _ in 0..5 {
        animator.update(&graph, &clips, dt);
    }
    animator.evaluate(&graph, &clips, &s, &mut pose, &mut scratch);
    assert!(close(wrist_at(&s, &pose), expected_wrist(30), fx(1, 1000)));
}

#[test]
fn blend_space_precision_does_not_depend_on_units() {
    // The same triangle authored a hundredth of a unit across and a
    // hundred units across gives the same weights.
    let shape = [(0, 0), (1, 0), (0, 1)];
    let query = (fx(4, 10), fx(3, 10));
    let mut reference = [Fixed::ZERO; 3];
    for (n, d) in [(1, 100), (1, 1), (100, 1), (1, 400)] {
        let unit = fx(n, d);
        let points: Vec<Vec2> = shape
            .iter()
            .map(|(x, y)| Vec2::new(unit * Fixed::from_int(*x), unit * Fixed::from_int(*y)))
            .collect();
        for mode in [BlendSpace2DMode::Cartesian, BlendSpace2DMode::Directional] {
            let space = BlendSpace2D::new(&points, mode).unwrap();
            let mut w = [Fixed::ZERO; 3];
            space.weights(Vec2::new(unit * query.0, unit * query.1), &mut w);
            let total: Fixed = w.iter().copied().sum();
            assert!((total - Fixed::ONE).abs() <= fx(1, 1000));
            if mode == BlendSpace2DMode::Cartesian {
                if (n, d) == (1, 100) {
                    // In exact arithmetic: 6/13, 4/13, 3/13.
                    assert!((w[0] - fx(6, 13)).abs() <= fx(1, 300));
                    assert!((w[1] - fx(4, 13)).abs() <= fx(1, 300));
                    assert!((w[2] - fx(3, 13)).abs() <= fx(1, 300));
                    reference = w;
                }
                for (got, want) in w.iter().zip(reference) {
                    assert!((*got - want).abs() <= fx(1, 100), "unit {n}/{d}");
                }
            }
        }
    }
    // Hostile parameters are answered, not divided by.
    let space = BlendSpace2D::new(
        &[Vec2::ZERO, Vec2::from_ints(0, 1), Vec2::from_ints(1, 0)],
        BlendSpace2DMode::Directional,
    )
    .unwrap();
    let mut w = [Fixed::ZERO; 3];
    for p in [
        Vec2::new(Fixed::MAX, Fixed::MIN),
        Vec2::new(Fixed::MIN, Fixed::MIN),
        Vec2::new(Fixed::EPSILON, Fixed::ZERO),
        Vec2::ZERO,
    ] {
        space.weights(p, &mut w);
        let total: Fixed = w.iter().copied().sum();
        assert!((total - Fixed::ONE).abs() <= fx(1, 100));
    }
    space.weights(Vec2::ZERO, &mut []);
}

#[test]
fn reduction_judges_rotation_keys_the_way_the_sampler_plays_them() {
    // A middle key at the chord's quarter point between keys 120 degrees
    // apart: the sampler goes round the arc there, so the key is needed.
    let (first, last) = (rot_z(0), rot_z(120));
    let chord = crate::math::nlerp(first, last, fx(1, 4));
    let mut b = ClipBuilder::new("far", 3);
    b.rotation(
        ELBOW,
        Interpolation::Linear,
        &[Fixed::ZERO, fx(1, 4), Fixed::ONE],
        &[first, chord, last],
    )
    .unwrap();
    let clip = b.build().unwrap();
    let reduced = clip.reduced(&Tolerance::default());
    assert_eq!(reduced.key_count(), 3);
    // Keys that do lie on the arc at constant speed reduce to its two ends.
    let times: Vec<Fixed> = (0..=30).map(|i| fx(i, 30)).collect();
    let keys: Vec<Quat> = (0..=30).map(|i| rot_z(i * 4)).collect();
    let mut b = ClipBuilder::new("arc", 3);
    b.rotation(ELBOW, Interpolation::Linear, &times, &keys)
        .unwrap();
    let arc = b.build().unwrap();
    let thin = arc.reduced(&Tolerance {
        rotation: fx(1, 2000),
        ..Tolerance::default()
    });
    assert!(thin.key_count() <= 3, "kept {}", thin.key_count());
    let s = arm();
    let (mut a, mut c) = (Pose::from_rest(&s), Pose::from_rest(&s));
    for i in 0..=20 {
        arc.sample_at(fx(i, 20), &mut a);
        thin.sample_at(fx(i, 20), &mut c);
        assert!(close(wrist_at(&s, &a), wrist_at(&s, &c), fx(1, 500)));
    }
}

#[test]
fn root_motion_counts_every_loop_and_uses_the_rest_frame() {
    let mut b = ClipBuilder::new("walk", 3);
    b.translation(
        SHOULDER,
        Interpolation::Linear,
        &[Fixed::ZERO, Fixed::ONE],
        &[v3(0, 0, 0), v3(0, 0, 1)],
    )
    .unwrap();
    let clip = b.build().unwrap();
    let config = RootMotion::planar(SHOULDER);
    // A thousand and a half loops in one span.
    let delta = clip.root_motion(&config, Fixed::ZERO, fx(2001, 2), LoopMode::Loop);
    assert!((delta.translation.z - fx(2001, 2)).abs() <= fx(1, 10));
    // No rotation channel: the root's rest yaw is the frame travel is in.
    let quarter = Quat::from_axis_angle(Vec3::Y, Angle::QUARTER);
    let turned = config.with_rest(Trs::from_rotation(quarter));
    let delta = clip.root_motion(&turned, Fixed::ZERO, Fixed::HALF, LoopMode::Clamp);
    let expected = quarter
        .conjugate()
        .rotate(Vec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::HALF));
    assert!(close(delta.translation, expected, fx(1, 1000)));
    // Hostile spans and a clip one raw unit long: answered, not overflowed.
    let mut b = ClipBuilder::new("tiny", 3);
    b.translation(
        SHOULDER,
        Interpolation::Linear,
        &[Fixed::ZERO, Fixed::EPSILON],
        &[v3(0, 0, 0), v3(0, 0, 1)],
    )
    .unwrap();
    let tiny = b.build().unwrap();
    for mode in [LoopMode::Clamp, LoopMode::Loop, LoopMode::PingPong] {
        for (from, to) in [
            (Fixed::MIN, Fixed::MAX),
            (Fixed::MAX, Fixed::MIN),
            (Fixed::ZERO, Fixed::MAX),
        ] {
            let _ = tiny.root_motion(&config, from, to, mode);
            let _ = clip.root_motion(&config, from, to, mode);
        }
    }
}

#[test]
fn decoders_refuse_counts_the_data_cannot_hold() {
    // A clip with no events ends in a zero event count; claim four million
    // and pad with four megabytes of zeros.
    let mut b = ClipBuilder::new("c", 3);
    b.duration(Fixed::ONE);
    let mut bytes = b.build().unwrap().encode();
    let body = bytes.len() - 8;
    bytes.truncate(body);
    let count_at = body - 4;
    bytes[count_at..].copy_from_slice(&4_194_304u32.to_le_bytes());
    bytes.resize(body + 4 * 1024 * 1024, 0);
    bytes.extend_from_slice(&[0; 8]);
    reseal(&mut bytes);
    // Refused by the count check itself, before anything is reserved: a
    // check against the raw byte count would pass it, reserve forty times
    // the input and fail later, at the end of the data.
    assert_eq!(
        Clip::decode(&bytes),
        Err(AnimError::Malformed("event count exceeds data"))
    );
    // The same claim for every other count in both formats, by brute
    // force: any four bytes set to a huge number.
    let clip_bytes = bend().encode();
    let skeleton_bytes = arm().encode();
    for source in [&clip_bytes, &skeleton_bytes] {
        for at in 0..source.len() - 12 {
            let mut damaged = source.clone();
            damaged[at..at + 4].copy_from_slice(&0x7fff_fff0u32.to_le_bytes());
            reseal(&mut damaged);
            let _ = Clip::decode(&damaged);
            let _ = Skeleton::decode(&damaged);
        }
    }
}

#[test]
fn two_bone_ik_stretches_through_twist_joints_and_small_limbs() {
    // Shoulder, elbow, a forearm twist joint, wrist: 0.3 + 0.15 + 0.15.
    let mut b = SkeletonBuilder::new();
    let along = |x: Fixed| Trs::from_translation(Vec3::new(x, Fixed::ZERO, Fixed::ZERO));
    let shoulder = b.joint("shoulder", None, Trs::IDENTITY).unwrap();
    let elbow = b.joint("elbow", Some(shoulder), along(fx(3, 10))).unwrap();
    let twist = b.joint("twist", Some(elbow), along(fx(15, 100))).unwrap();
    let wrist = b.joint("wrist", Some(twist), along(fx(15, 100))).unwrap();
    let s = b.build().unwrap();
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    let target = Vec3::new(fx(1, 2), fx(49, 100), Fixed::ZERO);
    let ik = TwoBoneIk {
        max_stretch: fx(13, 10),
        ..TwoBoneIk::new(shoulder, elbow, wrist, target)
    };
    assert!(two_bone_ik(&s, &mut pose, &mut model, &ik));
    assert!(close(model.position(wrist), target, fx(2, 1000)));
    // A limb that does not hang together is refused, not solved wrongly.
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    for (root, mid, tip) in [
        (elbow, shoulder, wrist),
        (shoulder, wrist, elbow),
        (shoulder, shoulder, wrist),
        (shoulder, elbow, elbow),
        (usize::MAX, elbow, wrist),
    ] {
        let bad = TwoBoneIk::new(root, mid, tip, target);
        assert!(!two_bone_ik(&s, &mut pose, &mut model, &bad));
    }
    assert_eq!(pose, Pose::from_rest(&s));

    // A one-centimetre limb reaches as well, in proportion, as a metre one.
    let mut b = SkeletonBuilder::new();
    let half = fx(5, 1000);
    let hip = b.joint("hip", None, Trs::IDENTITY).unwrap();
    let knee = b.joint("knee", Some(hip), along(half)).unwrap();
    let foot = b.joint("foot", Some(knee), along(half)).unwrap();
    let small = b.build().unwrap();
    let mut pose = Pose::from_rest(&small);
    let mut model = model_of(&small, &pose);
    let target = Vec3::new(fx(4, 1000), fx(5, 1000), Fixed::ZERO);
    assert!(two_bone_ik(
        &small,
        &mut pose,
        &mut model,
        &TwoBoneIk::new(hip, knee, foot, target)
    ));
    // Within 1.5 % of the limb's length.
    assert!((model.position(foot) - target).length() <= fx(15, 100_000));
}

#[test]
fn chain_solvers_fold_a_straight_chain_onto_its_own_line() {
    let mut b = SkeletonBuilder::new();
    let up = Trs::from_translation(Vec3::new(Fixed::ZERO, fx(1, 5), Fixed::ZERO));
    let mut chain = vec![b.joint("j0", None, Trs::IDENTITY).unwrap()];
    for i in 1..=5 {
        let parent = chain[i - 1];
        chain.push(b.joint(&format!("j{i}"), Some(parent), up).unwrap());
    }
    let s = b.build().unwrap();
    let tip = chain[5];
    let mut scratch = ChainScratch::new();
    let tolerance = fx(1, 100);
    for target in [Vec3::ZERO, Vec3::new(Fixed::ZERO, fx(1, 2), Fixed::ZERO)] {
        let mut pose = Pose::from_rest(&s);
        let mut model = model_of(&s, &pose);
        assert!(fabrik(
            &s,
            &mut pose,
            &mut model,
            &chain,
            target,
            48,
            tolerance,
            &mut scratch
        ));
        assert!((model.position(tip) - target).length() <= fx(2, 100));
        let mut pose = Pose::from_rest(&s);
        let mut model = model_of(&s, &pose);
        assert!(ccd(
            &s,
            &mut pose,
            &mut model,
            &chain,
            target,
            48,
            tolerance,
            &mut scratch
        ));
        assert!((model.position(tip) - target).length() <= fx(2, 100));
    }
    // An absurd pass count is bounded work.
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    let far = Vec3::new(Fixed::MAX, Fixed::MIN, Fixed::MAX);
    assert!(!fabrik(
        &s,
        &mut pose,
        &mut model,
        &chain,
        far,
        u32::MAX,
        -Fixed::ONE,
        &mut scratch
    ));
    assert!(!ccd(
        &s,
        &mut pose,
        &mut model,
        &chain,
        far,
        u32::MAX,
        -Fixed::ONE,
        &mut scratch
    ));
    let near = Vec3::new(fx(1, 3), fx(1, 3), Fixed::ZERO);
    ccd(
        &s,
        &mut pose,
        &mut model,
        &chain,
        near,
        u32::MAX,
        -Fixed::ONE,
        &mut scratch,
    );
    fabrik(
        &s,
        &mut pose,
        &mut model,
        &chain,
        near,
        u32::MAX,
        -Fixed::ONE,
        &mut scratch,
    );
}

#[test]
fn an_additive_applied_at_minus_one_is_taken_away() {
    let s = arm();
    let reference = Pose::from_rest(&s);
    let mut posed = Pose::from_rest(&s);
    posed.joints_mut()[ELBOW].rotation = rot_z(100);
    posed.joints_mut()[SHOULDER].rotation = Quat::from_axis_angle(Vec3::X, Angle::from_degrees(70));
    posed.joints_mut()[SHOULDER].translation = v3(1, 2, 3);
    let mut delta = Pose::new(3);
    difference(&mut delta, &posed, &reference);
    let mut out = reference.clone();
    add(&mut out, &delta, Fixed::ONE, None);
    add(&mut out, &delta, -Fixed::ONE, None);
    for (got, want) in out.joints().iter().zip(reference.joints()) {
        assert_eq!(got.translation, want.translation);
        assert!(got.rotation.angle_to(want.rotation).to_radians().abs() <= fx(1, 500));
    }
    // Twice the weight is twice the angle.
    let mut out = reference.clone();
    add(&mut out, &delta, Fixed::TWO, None);
    assert!(
        out.joints()[ELBOW]
            .rotation
            .angle_to(rot_z(200))
            .to_radians()
            .abs()
            <= fx(1, 300)
    );
}

#[test]
fn resampling_refuses_unbounded_work() {
    let mut b = ClipBuilder::new("long", 3);
    b.duration(Fixed::from_int(1_000_000_000));
    b.rotation(ELBOW, Interpolation::Linear, &[Fixed::ZERO], &[rot_z(10)])
        .unwrap();
    let long = b.build().unwrap();
    assert!(long.resampled(Fixed::from_int(30)).is_err());
    assert!(long.resampled(Fixed::MAX).is_err());
    let s = arm();
    let mut mirror = MirrorMap::by_marker(&s, "_l", "_r");
    assert!(mirror.mirror_clip(&s, &long, Fixed::from_int(30)).is_err());
    // Within the limit it still works, and the limit is the stated one.
    let ok = bend().resampled(Fixed::from_int(1000)).unwrap();
    assert!(ok.key_count() <= MAX_RESAMPLE_KEYS);
    assert_eq!(bend().resampled(-Fixed::ONE).unwrap(), bend());
}

#[test]
fn graph_bookkeeping_survives_rollback_scripts_and_shared_triggers() {
    let clips = [bend(), raise()];
    let mut b = GraphBuilder::new();
    let go = b.trigger("go");
    let lower = b.machine();
    let upper = b.machine();
    let mut states = Vec::new();
    for m in [lower, upper] {
        let idle = b.state(m, StateDesc::new("idle", Motion::Empty)).unwrap();
        let act = b.state(m, StateDesc::new("act", Motion::Clip(0))).unwrap();
        b.transition(
            m,
            idle,
            act,
            TransitionDesc::when(&[Condition::Trigger(go)], fx(1, 2)),
        )
        .unwrap();
        states.push((idle, act));
    }
    b.layer(base_layer(lower));
    b.layer(LayerDesc {
        name: "upper".to_owned(),
        machine: upper,
        mask: None,
        weight: Fixed::ONE,
        mode: LayerMode::Override,
    });
    b.root_motion(RootMotion::planar(SHOULDER));
    let graph = b.build(&clips).unwrap();
    let dt = fx(1, 8);

    // One trigger, two layers waiting on it: both go in the same update.
    let mut animator = Animator::new(&graph);
    animator.set_trigger(go);
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.current_state(&graph, 0), Some(states[0].1));
    assert_eq!(animator.current_state(&graph, 1), Some(states[1].1));
    assert!(!animator.flag(go));
    assert_eq!(animator.transition_source(&graph, 0), Some(states[0].0));
    animator.update(&graph, &clips, dt);
    assert_eq!(
        animator.transition_progress(&graph, 0),
        FadeCurve::Smooth.apply(fx(1, 4))
    );

    // A scripted switch is still reported after the next update.
    let mut animator = Animator::new(&graph);
    animator.update(&graph, &clips, dt);
    animator.play(&graph, 0, states[0].1, Fixed::ZERO);
    assert!(animator.transition_started(&graph, 0));
    animator.update(&graph, &clips, dt);
    assert!(animator.transition_started(&graph, 0));
    animator.update(&graph, &clips, dt);
    assert!(!animator.transition_started(&graph, 0));

    // Rolling back clears the outputs of the timeline that is left.
    let mut saved = Vec::new();
    animator.snapshot(&mut saved);
    // Play on until something fires and the root has moved.
    for _ in 0..8 {
        if !animator.update(&graph, &clips, dt).is_empty() {
            break;
        }
    }
    assert_ne!(animator.events(), &[]);
    animator.restore(&graph, &saved).unwrap();
    assert_eq!(animator.events(), &[]);
    assert_eq!(animator.root_motion(), renew_fixed::Transform3::IDENTITY);

    // Two parameters may not share a name.
    let mut twice = GraphBuilder::new();
    twice.number("speed", Fixed::ZERO);
    twice.flag("speed", false);
    let m = twice.machine();
    twice.state(m, StateDesc::new("a", Motion::Empty)).unwrap();
    twice.layer(base_layer(m));
    assert!(matches!(
        twice.build(&clips),
        Err(AnimError::DuplicateName(_))
    ));
}

#[test]
fn interrupting_a_fade_many_times_never_jumps() {
    // Eight poses a unit apart; a new two-second fade every third of a second.
    let clips: Vec<Clip> = (0..8)
        .map(|i| {
            let mut b = ClipBuilder::new("pose", 3);
            b.translation(
                SHOULDER,
                Interpolation::Step,
                &[Fixed::ZERO],
                &[v3(i, 0, 0)],
            )
            .unwrap();
            b.build().unwrap()
        })
        .collect();
    let mut b = GraphBuilder::new();
    let m = b.machine();
    let states: Vec<StateId> = (0..8)
        .map(|i| {
            b.state(m, StateDesc::new(&format!("s{i}"), Motion::Clip(i)))
                .unwrap()
        })
        .collect();
    b.layer(base_layer(m));
    let graph = b.build(&clips).unwrap();
    let s = arm();
    let mut animator = Animator::new(&graph);
    let mut scratch = EvalScratch::new();
    let (mut before, mut after) = (Pose::new(3), Pose::new(3));
    for state in &states[1..] {
        for _ in 0..20 {
            animator.update(&graph, &clips, fx(1, 60));
        }
        animator.evaluate(&graph, &clips, &s, &mut before, &mut scratch);
        animator.play(&graph, 0, *state, Fixed::TWO);
        animator.evaluate(&graph, &clips, &s, &mut after, &mut scratch);
        let jump = after.joints()[SHOULDER].translation.x - before.joints()[SHOULDER].translation.x;
        assert!(jump.abs() <= fx(1, 2000), "jump of {jump:?}");
    }
}

// ---- hostile input: every public module answers anything it is handed ------

/// The numbers a careless caller or a damaged file can produce.
const HOSTILE: [Fixed; 8] = [
    Fixed::ZERO,
    Fixed::EPSILON,
    Fixed::ONE,
    Fixed::MAX,
    Fixed::MIN,
    Fixed::from_int(-1),
    Fixed::from_bits(-1),
    Fixed::from_int(1_000_000),
];

#[test]
fn hostile_skeleton_and_pose_arguments() {
    let nan = f32::NAN;
    let inf = f32::INFINITY;
    let mut b = SkeletonBuilder::new();
    let root = b
        .joint_f32(
            "root",
            None,
            [nan, inf, -inf],
            [nan, nan, nan, nan],
            [0.0, nan, inf],
        )
        .unwrap();
    b.joint_f32(
        "child",
        Some(root),
        [1e30, -1e30, 0.0],
        [0.0, 0.0, 0.0, 0.0],
        [1.0; 3],
    )
    .unwrap();
    assert!(b.joint("child", Some(root), Trs::IDENTITY).is_err());
    assert!(b.joint("late", Some(usize::MAX), Trs::IDENTITY).is_err());
    assert!(b.inverse_bind_f32(usize::MAX, &[nan; 16]).is_err());
    b.inverse_bind_f32(root, &[nan; 16]).unwrap();
    assert!(b.socket("s", usize::MAX, Trs::IDENTITY).is_err());
    // A zero scale has no inverse: an error, or a skeleton, never a panic.
    let _ = b.build();

    let s = arm();
    for joint in [0, 2, 3, usize::MAX] {
        let _ = (
            s.name(joint),
            s.parent(joint),
            s.rest(joint),
            s.inverse_bind(joint),
        );
        let _ = s.children(joint).count();
        let _ = (
            s.is_descendant(joint, usize::MAX),
            s.is_descendant(usize::MAX, joint),
        );
        let mut chain = Vec::new();
        let _ = s.chain(joint, usize::MAX, &mut chain);
        let _ = s.chain(usize::MAX, joint, &mut chain);
        let _ = s.socket(joint);
        let mut mask = JointMask::none(&s);
        mask.set(joint, Fixed::MAX);
        mask.set_subtree(&s, joint, Fixed::MIN);
        mask.set_subtree_feathered(&s, joint, u32::MAX);
        mask.set_chain(&s, joint, usize::MAX, Fixed::ONE);
        mask.set_chain(&s, usize::MAX, joint, Fixed::ONE);
        mask.invert();
        let _ = mask.weight(joint);
    }
    // Poses and buffers of every wrong size.
    for len in [0, 1, 3, 7] {
        let pose = Pose::new(len);
        let mut model = ModelPose::new(len.max(1) - 1);
        model.compute(&s, &pose);
        model.update_from(&s, &pose, usize::MAX);
        model.update_range(&s, &pose, 5, 2);
        let mut palette = vec![[0.0f32; 16]; len];
        model.palette(&s, &mut palette);
        model.matrices_f32(&mut palette);
        let mut compact = vec![[0.0f32; 12]; len + 2];
        model.palette_3x4(&s, &mut compact);
        let _ = (
            model.position(usize::MAX),
            model.rigid(usize::MAX),
            model.bounds(),
        );
        let _ = (model.socket(&s, usize::MAX), model.socket_rigid(&s, 0));
        let mut velocity = vec![Vec3::ZERO; len + 1];
        for dt in HOSTILE {
            model.velocities(&ModelPose::new(2), dt, &mut velocity);
        }
        let mut other = Pose::new(1);
        other.reset_to_rest(&s);
        other.copy_from(&pose);
        other.resize(len);
    }
    // Hostile transforms multiply out without incident.
    let mut pose = Pose::from_rest(&s);
    for (i, v) in HOSTILE.iter().enumerate() {
        let joint = &mut pose.joints_mut()[i % 3];
        joint.translation = Vec3::new(*v, Fixed::MAX, Fixed::MIN);
        joint.scale = Vec3::new(Fixed::MAX, *v, Fixed::MIN);
        joint.rotation = Quat::new(*v, Fixed::MAX, Fixed::MIN, *v);
        let model = model_of(&s, &pose);
        let mut palette = [[0.0f32; 16]; 3];
        model.palette(&s, &mut palette);
        let _ = (model.rigid(2), model.joint(2).inverse(), pose.digest());
    }
}

#[test]
fn hostile_clip_arguments() {
    let nan = f32::NAN;
    let inf = f32::INFINITY;
    let mut b = ClipBuilder::new("hostile", 3);
    // Float arrays straight from a damaged file: refused or cleaned up.
    let _ = b.translation_f32(0, Interpolation::Linear, &[nan, inf, -inf, 1.0], &[nan; 12]);
    let _ = b.rotation_f32(1, Interpolation::CubicSpline, &[0.0, nan, 2.0], &[inf; 36]);
    let _ = b.scale_f32(2, Interpolation::Step, &[-1.0, -1.0, 1e30], &[0.0; 9]);
    let _ = b.curve_f32("c", Interpolation::Linear, &[1e30, nan], &[inf, -inf]);
    assert!(
        b.translation_f32(9, Interpolation::Linear, &[0.0], &[0.0; 3])
            .is_err()
    );
    assert!(b.rotation_f32(0, Interpolation::Linear, &[], &[]).is_err());
    assert!(
        b.rotation_f32(0, Interpolation::Linear, &[0.0], &[0.0; 3])
            .is_err()
    );
    b.event(Fixed::MIN, "early", Fixed::MAX);
    b.event(Fixed::MAX, "late", Fixed::MIN);
    let clip = b.build().unwrap();
    let mut negative = ClipBuilder::new("d", 3);
    negative.duration(Fixed::MIN);
    assert!(negative.build().is_err());

    let s = arm();
    let mut pose = Pose::from_rest(&s);
    let mut cursor = ClipCursor::new(&bend());
    let mut out = Vec::new();
    for clip in [&clip, &bend(), &door()] {
        for a in HOSTILE {
            clip.sample(a, &mut cursor, &mut pose);
            clip.sample_at(a, &mut Pose::new(1));
            let _ = clip.joint_transform(usize::MAX, a, Trs::IDENTITY);
            let _ = (clip.sample_curve(0, a), clip.sample_curve(usize::MAX, a));
            for b in HOSTILE {
                out.clear();
                clip.events_between(a, b, true, &mut out);
                for mode in [LoopMode::Clamp, LoopMode::Loop, LoopMode::PingPong] {
                    let _ = mode.wrap(a, b);
                    out.clear();
                    clip.events_over(a, b, mode, false, &mut out);
                    assert!(out.len() <= clip.events().len() * 4);
                    let mut player = ClipPlayer::new(mode);
                    player.speed = b;
                    player.seek(a);
                    for dt in HOSTILE {
                        out.clear();
                        player.advance(clip, dt, &mut out);
                        player.sample(clip, &mut pose);
                        let _ = (
                            player.clip_time(clip),
                            player.finished(clip),
                            player.digest(),
                        );
                    }
                }
            }
        }
        let _ = (clip.digest(), clip.encode());
    }
}

#[test]
fn hostile_clip_operations() {
    let s = arm();
    let config = RootMotion::planar(usize::MAX);
    let mut pose = Pose::from_rest(&s);
    config.strip(&mut pose);
    RootMotion::for_skeleton(&s, usize::MAX).strip(&mut pose);
    for clip in [bend(), door(), raise()] {
        for a in HOSTILE {
            let _ = clip.quantised(u32::MAX).quantised(0);
            let _ = clip.reduced(&Tolerance {
                translation: a,
                rotation: a,
                scale: a,
            });
            let _ = clip.to_additive(&Pose::new(0));
            let _ = clip.resampled(a);
            for b in HOSTILE {
                let _ = clip.trimmed(a, b);
                for mode in [LoopMode::Clamp, LoopMode::Loop, LoopMode::PingPong] {
                    let _ = clip.root_motion(&RootMotion::planar(0), a, b, mode);
                }
            }
        }
    }
    assert!(TimeWarp::new(&[]).is_err());
    assert!(TimeWarp::new(&[(Fixed::ZERO, Fixed::ZERO)]).is_err());
    assert!(
        TimeWarp::new(&[
            (Fixed::ZERO, Fixed::ZERO),
            (Fixed::ONE, Fixed::ONE),
            (Fixed::ONE, Fixed::ONE)
        ])
        .is_err()
    );
    let warp = TimeWarp::new(&[
        (Fixed::ZERO, Fixed::ZERO),
        (Fixed::EPSILON, fx(1, 2)),
        (Fixed::ONE, Fixed::ONE),
    ])
    .unwrap();
    assert!(SyncTrack::new(&[]).is_err());
    assert!(SyncTrack::new(&[Fixed::ONE]).is_err());
    assert!(SyncTrack::new(&[Fixed::HALF, Fixed::HALF]).is_err());
    assert!(SyncTrack::from_events(&door(), &["nothing"]).is_err());
    let track = SyncTrack::new(&[Fixed::ZERO, Fixed::EPSILON, fx(9, 10)]).unwrap();
    for a in HOSTILE {
        let _ = (warp.apply(a), warp.inverse(a), bend().warped(&warp));
        let _ = (track.to_sync(a), track.from_sync(a), track.segment_at(a));
        let _ = track.segment_length(usize::MAX);
    }
}

#[test]
fn hostile_blend_arguments() {
    let s = arm();
    let rest = Pose::from_rest(&s);
    let mut wild = Pose::from_rest(&s);
    wild.joints_mut()[1].rotation = Quat::new(Fixed::MAX, Fixed::MIN, Fixed::ZERO, Fixed::ZERO);
    wild.joints_mut()[2].scale = Vec3::ZERO;
    wild.joints_mut()[0].translation = Vec3::new(Fixed::MAX, Fixed::MIN, Fixed::MAX);
    let mask = JointMask::from_weights(vec![Fixed::MAX, Fixed::MIN]);
    for w in HOSTILE {
        for (a, b) in [(&rest, &wild), (&wild, &rest), (&wild, &wild)] {
            let mut out = Pose::new(2);
            blend(&mut out, a, b, w);
            blend_in_place(&mut out, b, w, Some(&mask));
            blend_weighted(
                &mut out,
                &[(a, w), (b, -w), (b, Fixed::MAX), (a, Fixed::MAX)],
            );
            add(&mut out, b, w, Some(&mask));
            difference(&mut out, a, b);
            let mut physical = Pose::new(5);
            blend_physical(&mut physical, a, b, &mask);
            let mut inertia = Inertializer::new(1);
            let mut filter = InertialFilter::new(0);
            for dt in HOSTILE {
                inertia.start(a, b, dt, &rest, w);
                let mut pose = rest.clone();
                inertia.apply(&mut pose, dt);
                inertia.apply(&mut pose, w);
                filter.filter(&mut pose, Some(w), dt);
                filter.filter(&mut pose, None, dt);
                let _ = (inertia.digest(), filter.digest());
            }
        }
        for curve in [
            FadeCurve::Linear,
            FadeCurve::Smooth,
            FadeCurve::EaseIn,
            FadeCurve::EaseOut,
        ] {
            let weight = curve.apply(w);
            assert!(weight >= Fixed::ZERO && weight <= Fixed::ONE);
            let mut fade = CrossFade::new(w, curve);
            for dt in HOSTILE {
                fade.advance(dt);
                let weight = fade.weight();
                assert!(weight >= Fixed::ZERO && weight <= Fixed::ONE);
            }
        }
        let line =
            BlendSpace1D::new(&[Fixed::MIN, Fixed::ZERO, Fixed::EPSILON, Fixed::MAX]).unwrap();
        let mut weights = [Fixed::ZERO; 4];
        line.weights(w, &mut weights);
        line.weights(w, &mut weights[..1]);
        let _ = line.bracket(w);
    }
    assert!(BlendSpace1D::new(&[]).is_err());
    assert!(BlendSpace1D::new(&[Fixed::ONE, Fixed::ONE]).is_err());
    assert!(BlendSpace2D::new(&[], BlendSpace2DMode::Cartesian).is_err());
    assert!(BlendSpace2D::new(&[Vec2::ZERO, Vec2::ZERO], BlendSpace2DMode::Directional).is_err());
    // Samples at the ends of the number line.
    for mode in [BlendSpace2DMode::Cartesian, BlendSpace2DMode::Directional] {
        let space = BlendSpace2D::new(
            &[
                Vec2::new(Fixed::MAX, Fixed::MIN),
                Vec2::new(Fixed::MIN, Fixed::MAX),
                Vec2::ZERO,
                Vec2::new(Fixed::EPSILON, Fixed::ZERO),
            ],
            mode,
        )
        .unwrap();
        let mut weights = [Fixed::ZERO; 4];
        for x in HOSTILE {
            for y in HOSTILE {
                space.weights(Vec2::new(x, y), &mut weights);
                assert!(
                    weights
                        .iter()
                        .all(|w| *w >= Fixed::ZERO && *w <= Fixed::ONE)
                );
            }
        }
    }
}

#[test]
#[expect(
    clippy::many_single_char_names,
    reason = "one letter per graph part keeps the script readable"
)]
fn hostile_graph_arguments() {
    let clips = [bend(), raise(), door()];
    let s = arm();
    let mut b = GraphBuilder::new();
    let speed = b.number("speed", Fixed::ONE);
    let x = b.number("x", Fixed::ZERO);
    let go = b.trigger("go");
    let m = b.machine();
    let sub = b.machine();
    let mut fast = StateDesc::new("clip", Motion::Clip(0));
    fast.speed_param = Some(speed);
    let a = b.state(m, fast).unwrap();
    let blend_state = b
        .state(
            m,
            StateDesc::new(
                "blend",
                Motion::Blend2D {
                    x,
                    y: speed,
                    space: BlendSpace2D::new(
                        &[Vec2::ZERO, Vec2::from_ints(0, 1), Vec2::from_ints(1, 0)],
                        BlendSpace2DMode::Directional,
                    )
                    .unwrap(),
                    clips: vec![0, 1, 2],
                    sync: Vec::new(),
                },
            ),
        )
        .unwrap();
    let scrub = b
        .state(
            m,
            StateDesc::new("scrub", Motion::Scrub { clip: 2, param: x }),
        )
        .unwrap();
    let nested = b
        .state(m, StateDesc::new("nested", Motion::Machine(sub)))
        .unwrap();
    let mut inner = StateDesc::new("inner", Motion::Clip(1));
    inner.speed = Fixed::MIN;
    b.state(sub, inner).unwrap();
    let all = [a, blend_state, scrub, nested];
    for (i, from) in all.iter().enumerate() {
        let mut t = TransitionDesc::when(&[Condition::Trigger(go)], fx(1, 3));
        t.interruption = Interruption::SourceThenDestination;
        t.sync = i % 2 == 0;
        t.exit_time = if i == 1 { Some(Fixed::MAX) } else { None };
        b.transition(m, *from, all[(i + 1) % 4], t).unwrap();
    }
    b.layer(base_layer(m));
    b.root_motion(RootMotion::planar(usize::MAX));
    let graph = b.build(&clips).unwrap();
    // Descriptions that cannot be built are refused.
    let mut bad = GraphBuilder::new();
    let bm = bad.machine();
    bad.state(bm, StateDesc::new("a", Motion::Clip(99)))
        .unwrap();
    bad.layer(base_layer(bm));
    assert!(bad.build(&clips).is_err());
    assert!(GraphBuilder::new().build(&clips).is_err());

    let mut animator = Animator::new(&graph);
    let mut scratch = EvalScratch::new();
    let mut cache = EvalCache::new();
    let mut pose = Pose::new(0);
    let mut saved = Vec::new();
    for (round, value) in HOSTILE.iter().enumerate() {
        animator.set_number(speed, *value);
        animator.set_number(x, HOSTILE[(round + 3) % 8]);
        animator.set_layer_weight(0, *value);
        animator.set_layer_weight(usize::MAX, *value);
        for dt in HOSTILE {
            animator.set_trigger(go);
            let fired = animator.update(&graph, &clips, dt).len();
            // Work is bounded whatever the step: at most a handful of
            // passes of each playing clip's events.
            assert!(fired <= 200, "{fired} events in one update");
            animator.evaluate(&graph, &clips, &s, &mut pose, &mut scratch);
            animator.evaluate_cached(&graph, &clips, &s, &mut pose, &mut scratch, &mut cache);
            let _ = (
                animator.curve(&graph, &clips, 0, "grip"),
                animator.root_motion(),
            );
            let _ = (
                animator.state_time(&graph, 0),
                animator.transition_progress(&graph, 0),
            );
            animator.play(&graph, usize::MAX, a, dt);
            animator.play(&graph, 0, all[round % 4], dt);
            animator.set_state_time(&graph, 0, dt);
            animator.set_state_time(&graph, 9, dt);
            saved.clear();
            animator.snapshot(&mut saved);
            animator.restore(&graph, &saved).unwrap();
        }
    }
    // The wrong graph or too few clips: nothing happens.
    animator.update(&graph, &clips[..1], Fixed::ONE);
    animator.evaluate(&graph, &[], &s, &mut pose, &mut scratch);
    let _ = animator.curve(&graph, &[], 0, "grip");
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one sweep over every solver entry point"
)]
fn hostile_solver_arguments() {
    let s = arm();
    let mut scratch = ChainScratch::new();
    let joints = [0, 1, 2, 3, usize::MAX];
    for (round, value) in HOSTILE.iter().enumerate() {
        let target = Vec3::new(*value, HOSTILE[(round + 1) % 8], HOSTILE[(round + 5) % 8]);
        for root in joints {
            let mut pose = Pose::from_rest(&s);
            let mut model = model_of(&s, &pose);
            for weight in HOSTILE {
                let ik = TwoBoneIk {
                    root,
                    mid: joints[(round + 1) % 5],
                    tip: joints[(round + 2) % 5],
                    target,
                    pole: Some(Vec3::new(weight, *value, Fixed::MIN)),
                    tip_rotation: Some(Quat::new(weight, *value, Fixed::MAX, Fixed::ZERO)),
                    weight,
                    soft: *value,
                    max_stretch: weight,
                };
                two_bone_ik(&s, &mut pose, &mut model, &ik);
                two_bone_ik(
                    &s,
                    &mut pose,
                    &mut model,
                    &TwoBoneIk {
                        weight,
                        soft: weight,
                        max_stretch: *value,
                        ..TwoBoneIk::new(0, 1, 2, target)
                    },
                );
                let aims = [
                    AimJoint {
                        joint: root,
                        weight,
                        max_angle: Angle::from_bits(u32::MAX),
                    },
                    AimJoint {
                        joint: 1,
                        weight: *value,
                        max_angle: Angle::ZERO,
                    },
                ];
                aim_chain(
                    &s, &mut pose, &mut model, &aims, root, target, target, weight,
                );
                aim_chain(
                    &s,
                    &mut pose,
                    &mut model,
                    &aims,
                    2,
                    Vec3::ZERO,
                    target,
                    weight,
                );
                fabrik(
                    &s,
                    &mut pose,
                    &mut model,
                    &[0, 1, 2],
                    target,
                    u32::MAX,
                    weight,
                    &mut scratch,
                );
                ccd(
                    &s,
                    &mut pose,
                    &mut model,
                    &[0, 1, 2],
                    target,
                    u32::MAX,
                    weight,
                    &mut scratch,
                );
                fabrik(
                    &s,
                    &mut pose,
                    &mut model,
                    &[root, 1, usize::MAX],
                    target,
                    3,
                    weight,
                    &mut scratch,
                );
                ccd(
                    &s,
                    &mut pose,
                    &mut model,
                    &[],
                    target,
                    3,
                    weight,
                    &mut scratch,
                );
                rotate_in_model(
                    &s,
                    &mut pose,
                    root,
                    Quat::new(weight, *value, Fixed::ZERO, Fixed::ZERO),
                );
                set_model_rotation(&s, &mut pose, root, Quat::IDENTITY);
                translate_in_model(&s, &mut pose, root, target);
                let mut ramp = WeightRamp::new(weight, *value);
                ramp.set_target(*value);
                let mut springs = SpringChain::new(vec![SpringBone {
                    joint: root,
                    tip_offset: Vec3::new(Fixed::ONE, *value, Fixed::ZERO),
                    stiffness: weight,
                    damping: *value,
                    gravity: target,
                    max_angle: Angle::from_bits(u32::MAX),
                }]);
                for dt in HOSTILE {
                    ramp.update(dt);
                    assert!(ramp.value() >= Fixed::ZERO && ramp.value() <= Fixed::ONE);
                    let _ = ramp.eased();
                    let world = renew_fixed::Transform3::new(
                        target,
                        Quat::new(dt, weight, Fixed::ONE, Fixed::ZERO),
                    );
                    springs.update(&s, &mut pose, &mut model, world, dt);
                    let _ = springs.digest();
                }
            }
        }
    }
}

#[test]
fn hostile_physics_and_retarget_arguments() {
    let s = arm();
    let mut pose = Pose::from_rest(&s);
    let mut model = ModelPose::new(0);
    let mut targets = [Quat::IDENTITY; 5];
    let mut velocities = [Vec3::ZERO; 5];
    let driven = [2, 0, usize::MAX, 1, 1];
    drive_targets(&s, &pose, &driven, &mut targets);
    drive_targets(&s, &Pose::new(0), &driven, &mut targets[..2]);
    for (round, value) in HOSTILE.iter().enumerate() {
        drive_velocities(&s, &pose, &Pose::new(1), *value, &driven, &mut velocities);
        let world = renew_fixed::Transform3::new(
            Vec3::new(*value, Fixed::MAX, Fixed::MIN),
            Quat::new(*value, HOSTILE[(round + 2) % 8], Fixed::ZERO, Fixed::ZERO),
        );
        let bodies = [
            BodySample { joint: 2, world },
            BodySample { joint: 0, world },
            BodySample {
                joint: usize::MAX,
                world,
            },
            BodySample { joint: 1, world },
        ];
        adopt_bodies(&s, &mut pose, world, &bodies, round % 2 == 0, &mut model);
        adopt_bodies(&s, &mut Pose::new(1), world, &bodies, true, &mut model);
    }
    assert!(Retargeter::new(&s, &s, &[("nobody", "wrist")]).is_err());
    assert!(MirrorMap::new(&s, &[("elbow", "nobody")]).is_err());
    let mut retargeter =
        Retargeter::new(&s, &s, &[("wrist", "shoulder"), ("shoulder", "wrist")]).unwrap();
    let mut mirror = MirrorMap::new(&s, &[("shoulder", "wrist")]).unwrap();
    let _ = MirrorMap::by_marker(&s, "", "");
    let mut out = Pose::new(0);
    for value in HOSTILE {
        retargeter.set_scale(value);
        retargeter.retarget(&s, &s, &pose, &mut out);
        mirror.mirror(&s, &pose, &mut out);
        let _ = mirror.mirror_clip(&s, &bend(), value);
        let _ = mirror.partner(usize::MAX);
    }
}

#[test]
fn exit_time_is_a_level_in_the_direction_of_play() {
    let clips = [timed_clip(Fixed::ONE)];
    let dt = fx(1, 16);
    let build = |speed: Fixed, offset: Fixed, exit: Fixed| {
        let mut b = GraphBuilder::new();
        let go = b.trigger("go");
        let ready = b.flag("ready", false);
        let m = b.machine();
        let idle = b.state(m, StateDesc::new("idle", Motion::Empty)).unwrap();
        let mut once = StateDesc::new("once", Motion::Clip(0)).once();
        once.speed = speed;
        let once = b.state(m, once).unwrap();
        let mut enter = TransitionDesc::when(&[Condition::Trigger(go)], Fixed::ZERO);
        enter.offset = offset;
        b.transition(m, idle, once, enter).unwrap();
        let mut leave = TransitionDesc::at_exit(exit, Fixed::ZERO);
        leave.conditions.push(Condition::IsTrue(ready));
        b.transition(m, once, idle, leave).unwrap();
        b.layer(base_layer(m));
        (b.build(&clips).unwrap(), go, ready, idle, once)
    };
    // Entered past its exit time: free to leave as soon as its condition allows.
    let (graph, go, ready, idle, once) = build(Fixed::ONE, fx(3, 4), Fixed::HALF);
    let mut animator = Animator::new(&graph);
    animator.set_trigger(go);
    animator.update(&graph, &clips, dt);
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.current_state(&graph, 0), Some(once));
    animator.set_flag(ready, true);
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.current_state(&graph, 0), Some(idle));
    // Played backwards from its end: the start is the exit, reached late
    // and held until the condition arrives.
    let (graph, go, ready, idle, once) = build(-Fixed::ONE, Fixed::ONE, Fixed::ZERO);
    let mut animator = Animator::new(&graph);
    animator.set_trigger(go);
    for _ in 0..12 {
        animator.update(&graph, &clips, dt);
    }
    animator.set_flag(ready, true);
    animator.update(&graph, &clips, dt);
    // Not there yet: three quarters of the way back.
    assert_eq!(animator.current_state(&graph, 0), Some(once));
    animator.set_flag(ready, false);
    for _ in 0..40 {
        animator.update(&graph, &clips, dt);
    }
    assert_eq!(animator.current_state(&graph, 0), Some(once));
    animator.set_flag(ready, true);
    animator.update(&graph, &clips, dt);
    assert_eq!(animator.current_state(&graph, 0), Some(idle));
}

// ---- regression tests from the second review ------------------------------

/// How many times each event of `clip` is passed while playback moves from
/// `start` to `end` (unwrapped seconds), the start point included: every
/// distinct (event, instant) pair once. Only passes playback enters count,
/// so starting on a wrap going forwards does not meet the end of the pass
/// below. A ping-pong turn is one instant of one event.
fn expected_fires(clip: &Clip, mode: LoopMode, start: Fixed, end: Fixed) -> Vec<usize> {
    let d = clip.duration().to_bits();
    let (lo, hi) = (start.min(end).to_bits(), start.max(end).to_bits());
    let forward = end >= start;
    let mut entered = start.to_bits().div_euclid(d);
    if !forward && start.to_bits().rem_euclid(d) == 0 {
        entered -= 1;
    }
    let mut seen = std::collections::BTreeSet::new();
    for pass in lo.div_euclid(d) - 1..=hi.div_euclid(d) + 1 {
        if (forward && pass < entered) || (!forward && pass > entered) {
            continue;
        }
        for (i, e) in clip.events().iter().enumerate() {
            let local = if mode == LoopMode::PingPong && pass.rem_euclid(2) == 1 {
                d - e.time.to_bits()
            } else {
                e.time.to_bits()
            };
            let at = pass * d + local;
            if (lo..=hi).contains(&at) {
                seen.insert((i, at));
            }
        }
    }
    let mut counts = vec![0; clip.events().len()];
    for (i, _) in seen {
        counts[i] += 1;
    }
    counts
}

/// A clip `duration` long with events at its start, at 0.3 of it and at
/// its end.
fn marked_clip(duration: Fixed) -> Clip {
    let mut b = ClipBuilder::new("marked", 3);
    b.duration(duration);
    b.event(Fixed::ZERO, "start", Fixed::ZERO);
    b.event(duration * fx(3, 10), "inside", Fixed::ZERO);
    b.event(duration, "end", Fixed::ZERO);
    b.build().unwrap()
}

/// Tick lengths in raw sixteen-bit units: ones that land exactly on the
/// wrap of a one-second clip every pass (1/64 s, 1/4 s), every few passes
/// (3/64 s) or almost never (1/60 s), and a spread of arbitrary ones.
fn tick_sizes() -> Vec<i64> {
    let mut ticks = vec![
        1024, 16384, 3072, 1092, 2185, 512, 4096, 32768, 21845, 49152,
    ];
    let mut rng = Lcg(7);
    for _ in 0..12 {
        ticks.push(i64::from(rng.next(60_000)) + 1);
    }
    ticks
}

#[test]
fn events_fire_exactly_once_per_pass_at_any_tick() {
    for duration in [Fixed::ONE, fx(3, 4)] {
        let clip = marked_clip(duration);
        for tick in tick_sizes() {
            if tick >= duration.to_bits() {
                continue;
            }
            let dt = Fixed::from_bits(tick);
            let ticks = (duration.to_bits() * 20 / tick).clamp(200, 3000);
            for mode in [LoopMode::Loop, LoopMode::PingPong] {
                // Forwards from the start, and backwards from a wrap.
                for (start, speed) in [
                    (Fixed::ZERO, Fixed::ONE),
                    (duration * Fixed::from_int(7), -Fixed::ONE),
                    (duration * fx(1, 3), -Fixed::ONE),
                ] {
                    let mut player = ClipPlayer::new(mode);
                    player.speed = speed;
                    player.seek(start);
                    let mut counts = vec![0; clip.events().len()];
                    let mut fired = Vec::new();
                    for _ in 0..ticks {
                        fired.clear();
                        player.advance(&clip, dt, &mut fired);
                        for e in &fired {
                            counts[*e] += 1;
                        }
                    }
                    let expected = expected_fires(&clip, mode, start, player.time);
                    assert_eq!(
                        counts, expected,
                        "player, {mode:?}, duration {duration:?}, tick {tick}, start {start:?}, speed {speed:?}"
                    );
                }
            }
        }
    }
}

/// A one-state graph playing `motion` on the base layer.
fn single_state_graph(clips: &[Clip], motion: Motion, mode: LoopMode, speed: Fixed) -> Graph {
    let mut b = GraphBuilder::new();
    let m = b.machine();
    let mut state = StateDesc::new("only", motion);
    state.loop_mode = mode;
    state.speed = speed;
    b.state(m, state).unwrap();
    b.layer(base_layer(m));
    b.build(clips).unwrap()
}

#[test]
fn graph_states_fire_every_event_once_per_pass_at_any_tick() {
    // Two one-second clips, so that a blend's cycle is one second and its
    // state time is each clip's playback time.
    let clips = [marked_clip(Fixed::ONE), marked_clip(Fixed::ONE)];
    let blend = |param: ParamId| Motion::Blend1D {
        param,
        space: BlendSpace1D::new(&[Fixed::ZERO, Fixed::ONE]).unwrap(),
        clips: vec![0, 1],
        sync: Vec::new(),
    };
    for tick in tick_sizes() {
        let dt = Fixed::from_bits(tick);
        let ticks = (Fixed::ONE.to_bits() * 20 / tick).clamp(200, 3000);
        for mode in [LoopMode::Loop, LoopMode::PingPong] {
            for speed in [Fixed::ONE, -Fixed::ONE] {
                for blended in [false, true] {
                    let graph = if blended {
                        // Both clips weighted, so both report events.
                        let mut b = GraphBuilder::new();
                        let mix = b.number("mix", fx(2, 5));
                        let m = b.machine();
                        let mut state = StateDesc::new("only", blend(mix));
                        state.loop_mode = mode;
                        state.speed = speed;
                        b.state(m, state).unwrap();
                        b.layer(base_layer(m));
                        b.build(&clips).unwrap()
                    } else {
                        single_state_graph(&clips, Motion::Clip(0), mode, speed)
                    };
                    let mut animator = Animator::new(&graph);
                    let mut counts = [[0; 3]; 2];
                    for _ in 0..ticks {
                        for e in animator.update(&graph, &clips, dt) {
                            counts[e.clip as usize][e.event as usize] += 1;
                        }
                    }
                    // With one-second clips the state time is the clip time.
                    let end = animator.state_time(&graph, 0);
                    let expected = expected_fires(&clips[0], mode, Fixed::ZERO, end);
                    let used = if blended { 2 } else { 1 };
                    for count in &counts[..used] {
                        assert_eq!(
                            count.to_vec(),
                            expected,
                            "graph, {mode:?}, blended {blended}, tick {tick}, speed {speed:?}"
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn a_nested_machine_played_backwards_still_finishes_its_fades() {
    let clips = [marked_clip(Fixed::ONE)];
    let mut b = GraphBuilder::new();
    let rate = b.number("rate", -Fixed::ONE);
    let top = b.machine();
    let sub = b.machine();
    let mut shown = StateDesc::new("shown", Motion::Machine(sub));
    shown.speed_param = Some(rate);
    b.state(top, shown).unwrap();
    let a = b.state(sub, StateDesc::new("a", Motion::Clip(0))).unwrap();
    let bb = b.state(sub, StateDesc::new("b", Motion::Clip(0))).unwrap();
    let c = b.state(sub, StateDesc::new("c", Motion::Clip(0))).unwrap();
    let mut fade = TransitionDesc::when(&[], fx(1, 4));
    fade.curve = FadeCurve::Linear;
    fade.interruption = Interruption::None;
    b.transition(sub, a, bb, fade).unwrap();
    // Only taken once the fade into `b` is over.
    b.transition(sub, bb, c, TransitionDesc::when(&[], Fixed::ZERO))
        .unwrap();
    b.layer(base_layer(top));
    let graph = b.build(&clips).unwrap();
    for direction in [Fixed::ONE, -Fixed::ONE] {
        let mut animator = Animator::new(&graph);
        animator.set_number(rate, direction);
        for _ in 0..64 {
            animator.update(&graph, &clips, fx(1, 64));
        }
        assert_eq!(animator.machine_state(sub), Some(c), "rate {direction:?}");
    }
    // A cross-fade on its own only runs forwards too.
    let mut fade = CrossFade::new(Fixed::ONE, FadeCurve::Linear);
    fade.advance(Fixed::HALF);
    fade.advance(fx(-3, 10));
    assert_eq!(fade.weight(), Fixed::HALF);
}

#[test]
fn resampling_bounds_the_whole_clip_not_only_each_track() {
    // Four hundred joints with one key each: a tiny clip that asks for
    // 400 tracks of 6 002 keys at 30 Hz, each track within its own limit.
    let joints = 400;
    let mut b = ClipBuilder::new("wide", joints);
    b.duration(Fixed::from_int(200));
    for joint in 0..joints {
        b.rotation(joint, Interpolation::Linear, &[Fixed::ZERO], &[rot_z(10)])
            .unwrap();
    }
    let wide = b.build().unwrap();
    assert!(wide.encode().len() < 20_000);
    assert_eq!(
        wide.resampled(Fixed::from_int(30)).err(),
        Some(AnimError::InvalidParameter(
            "resampling would need more than MAX_RESAMPLE_TOTAL_KEYS keys in all"
        ))
    );
    // Within the total it still works.
    let short = wide.trimmed(Fixed::ZERO, Fixed::ONE);
    let baked = short.resampled(Fixed::from_int(30)).unwrap();
    assert_eq!(baked.key_count(), joints * 31);
    // Mirroring samples three tracks for every joint of the skeleton.
    let mut sb = SkeletonBuilder::new();
    let mut parent = None;
    for joint in 0..joints {
        parent = Some(
            sb.joint(&format!("j{joint}"), parent, Trs::IDENTITY)
                .unwrap(),
        );
    }
    let skeleton = sb.build().unwrap();
    let mut mirror = MirrorMap::by_marker(&skeleton, "_l", "_r");
    assert!(
        mirror
            .mirror_clip(&skeleton, &wide, Fixed::from_int(30))
            .is_err()
    );
    assert!(
        mirror
            .mirror_clip(&skeleton, &short, Fixed::from_int(30))
            .is_ok()
    );

    // The per-track limit is inclusive: exactly MAX_RESAMPLE_KEYS keys are
    // allowed, one more is not.
    let one_track = |seconds: Fixed| {
        let mut b = ClipBuilder::new("long", 3);
        b.duration(seconds);
        b.rotation(ELBOW, Interpolation::Linear, &[Fixed::ZERO], &[rot_z(10)])
            .unwrap();
        b.build().unwrap()
    };
    let limit = i32::try_from(MAX_RESAMPLE_KEYS).unwrap();
    let at_limit = one_track(Fixed::from_int(limit - 2) + Fixed::HALF)
        .resampled(Fixed::ONE)
        .unwrap();
    assert_eq!(at_limit.key_count(), MAX_RESAMPLE_KEYS);
    assert!(
        one_track(Fixed::from_int(limit - 1) + Fixed::HALF)
            .resampled(Fixed::ONE)
            .is_err()
    );
}

#[test]
fn mask_weights_stay_fractions() {
    let s = arm();
    let mut mask =
        JointMask::from_weights(vec![Fixed::from_int(1 << 20), -Fixed::ONE, Fixed::HALF]);
    assert_eq!(mask.weights(), &[Fixed::ONE, Fixed::ZERO, Fixed::HALF]);
    mask.set(ELBOW, Fixed::from_int(3));
    mask.set_subtree(&s, WRIST, -Fixed::TWO);
    mask.invert();
    assert_eq!(mask.weights(), &[Fixed::ZERO, Fixed::ZERO, Fixed::ONE]);
    mask.set_chain(&s, WRIST, 0, Fixed::MAX);
    assert_eq!(mask.weights(), &[Fixed::ONE; 3]);
    // An additive through an out-of-range weight is the same as through one.
    let mut reference = Pose::from_rest(&s);
    let mut bent = Pose::from_rest(&s);
    bent.joints_mut()[ELBOW].rotation = rot_z(30);
    let mut delta = Pose::new(3);
    difference(&mut delta, &bent, &reference);
    let mut through_mask = reference.clone();
    add(
        &mut through_mask,
        &delta,
        Fixed::ONE,
        Some(&JointMask::from_weights(vec![Fixed::from_int(4); 3])),
    );
    add(&mut reference, &delta, Fixed::ONE, None);
    assert_eq!(through_mask, reference);
}

#[test]
fn decoding_many_names_and_reducing_long_still_channels_stay_fast() {
    // Twenty thousand curves: each name used to be compared with every
    // earlier one (two hundred million comparisons); now they are sorted.
    let count = 20_000;
    let mut b = ClipBuilder::new("curves", 3);
    for i in 0..count {
        b.curve(
            &format!("c{i}"),
            Interpolation::Step,
            &[Fixed::ZERO],
            &[Fixed::ONE],
        )
        .unwrap();
    }
    let clip = b.build().unwrap();
    let decoded = Clip::decode(&clip.encode()).unwrap();
    assert_eq!(decoded.curve_count(), count);
    // A duplicate is still found, wherever it is.
    let mut b = ClipBuilder::new("dup", 3);
    b.curve("z", Interpolation::Step, &[Fixed::ZERO], &[Fixed::ONE])
        .unwrap();
    b.curve("y", Interpolation::Step, &[Fixed::ZERO], &[Fixed::ONE])
        .unwrap();
    let mut bytes = b.build().unwrap().encode();
    let at = bytes.windows(3).position(|w| w == [1, 0, b'y']).unwrap();
    bytes[at + 2] = b'z';
    reseal(&mut bytes);
    assert_eq!(
        Clip::decode(&bytes),
        Err(AnimError::Malformed("duplicate curve name"))
    );

    // A still joint keyed at 120 Hz for four and a half minutes reduces to
    // one key, and a ramp to its two ends, in n log n fits rather than n².
    let keys = 32_000;
    let times: Vec<Fixed> = (0..keys).map(|k| fx(k, 120)).collect();
    let still = vec![rot_z(20); times.len()];
    let ramp: Vec<Vec3> = (0..keys)
        .map(|k| Vec3::new(fx(k, keys), Fixed::ZERO, Fixed::ZERO))
        .collect();
    let mut b = ClipBuilder::new("take", 3);
    b.rotation(ELBOW, Interpolation::Linear, &times, &still)
        .unwrap();
    b.translation(WRIST, Interpolation::Linear, &times, &ramp)
        .unwrap();
    let reduced = b.build().unwrap().reduced(&Tolerance::default());
    assert_eq!(reduced.key_count(), 3);
}
