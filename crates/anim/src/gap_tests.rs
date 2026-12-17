//! Tests for behaviour the main suite leaves unchecked: error text, lookups,
//! encoder limits, and the less common branches of each module.

use renew_fixed::{Angle, Fixed, Quat, Vec2, Vec3};

use crate::*;

fn fx(n: i32, d: i32) -> Fixed {
    Fixed::from_ratio(n, d)
}

fn v3(x: i32, y: i32, z: i32) -> Vec3 {
    Vec3::from_ints(x, y, z)
}

fn rot_z(degrees: i32) -> Quat {
    Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(degrees))
}

/// Recomputes the trailing checksum so damage reaches the validation behind it.
fn reseal(bytes: &mut [u8]) {
    let body = bytes.len() - 8;
    let mut h = crate::math::Fnv::new();
    h.bytes(&bytes[..body]);
    bytes[body..].copy_from_slice(&h.finish().to_le_bytes());
}

/// root(0) with two children a(1), b(2) and a grandchild c(3) under a.
fn forked() -> Skeleton {
    let mut b = SkeletonBuilder::new();
    let root = b.joint("root", None, Trs::IDENTITY).unwrap();
    let a = b
        .joint("a", Some(root), Trs::from_translation(v3(1, 0, 0)))
        .unwrap();
    b.joint("b", Some(root), Trs::from_translation(v3(0, 1, 0)))
        .unwrap();
    b.joint("c", Some(a), Trs::from_translation(v3(1, 0, 0)))
        .unwrap();
    b.socket("hand", a, Trs::IDENTITY).unwrap();
    b.build().unwrap()
}

#[test]
fn errors_describe_what_went_wrong() {
    let cases = [
        (
            AnimError::TooManyJoints,
            "a skeleton holds at most 65535 joints",
        ),
        (
            AnimError::DuplicateName("x".into()),
            "the name `x` is used twice",
        ),
        (AnimError::UnknownName("y".into()), "nothing is named `y`"),
        (
            AnimError::JointOutOfRange { joint: 7, count: 3 },
            "joint 7 is out of range for 3 joints",
        ),
        (
            AnimError::SingularBind { joint: 2 },
            "the rest pose of joint 2 cannot be inverted",
        ),
        (AnimError::Empty, "a track or table has no entries"),
        (
            AnimError::LengthMismatch {
                expected: 4,
                found: 3,
            },
            "expected 4 values, found 3",
        ),
        (
            AnimError::TimesNotIncreasing,
            "key times must be non-negative and strictly increasing",
        ),
        (
            AnimError::DuplicateChannel,
            "the same channel was supplied twice",
        ),
        (AnimError::InvalidParameter("p"), "invalid parameter: p"),
        (AnimError::InvalidGraph("g"), "invalid graph: g"),
        (AnimError::Malformed("m"), "malformed data: m"),
    ];
    for (error, text) in cases {
        assert_eq!(error.to_string(), text);
    }
}

#[test]
fn skeleton_builder_refuses_too_many_and_repeated_names() {
    let mut b = SkeletonBuilder::new();
    for i in 0..65_535 {
        b.joint(&format!("j{i}"), None, Trs::IDENTITY).unwrap();
    }
    assert_eq!(
        b.joint("one-too-many", None, Trs::IDENTITY),
        Err(AnimError::TooManyJoints)
    );

    let mut b = SkeletonBuilder::new();
    let j = b.joint("j", None, Trs::IDENTITY).unwrap();
    assert_eq!(
        b.joint("j", None, Trs::IDENTITY),
        Err(AnimError::DuplicateName("j".into()))
    );
    b.socket("s", j, Trs::IDENTITY).unwrap();
    assert_eq!(
        b.socket("s", j, Trs::IDENTITY),
        Err(AnimError::DuplicateName("s".into()))
    );
}

#[test]
fn skeleton_sockets_and_poses_can_be_looked_up() {
    let s = forked();
    assert_eq!(s.find_socket("hand"), Some(0));
    assert_eq!(s.find_socket("foot"), None);
    assert_eq!(JointMask::all(&s).weight(3), Fixed::ONE);

    let pose = Pose::from_rest(&s);
    assert!(!pose.is_empty());
    assert_eq!(pose.len(), 4);
    let mut model = ModelPose::new(4);
    assert!(!model.is_empty());
    model.compute(&s, &pose);
    assert_eq!(model.joints().len(), 4);
    assert_eq!(model.position(3), v3(2, 0, 0));
    // Editing the matrices directly moves what is read back.
    model.joints_mut()[3].translation = v3(9, 9, 9);
    assert_eq!(model.position(3), v3(9, 9, 9));

    let empty = Pose::from_rest(&SkeletonBuilder::new().build().unwrap());
    assert!(empty.is_empty());
    assert!(ModelPose::new(0).is_empty());
}

#[test]
fn a_short_pose_leaves_missing_joints_out_of_a_model_rotation() {
    let s = forked();
    let mut pose = Pose::from_rest(&s);
    pose.joints_mut()[1].rotation = rot_z(90);
    let full = crate::skeleton::model_rotation(&s, &pose, Some(3));
    assert_eq!(full, rot_z(90));
    // A pose that stops before joint 3 contributes nothing for it.
    let short = Pose::from_rest(&SkeletonBuilder::new().build().unwrap());
    assert_eq!(
        crate::skeleton::model_rotation(&s, &short, Some(3)),
        Quat::IDENTITY
    );
}

#[test]
fn masks_on_a_branching_skeleton_leave_other_branches_alone() {
    let s = forked();
    let sub = JointMask::subtree(&s, 1, Fixed::ONE);
    assert_eq!(
        [sub.weight(0), sub.weight(1), sub.weight(2), sub.weight(3)],
        [Fixed::ZERO, Fixed::ONE, Fixed::ZERO, Fixed::ONE]
    );
    let mut feathered = JointMask::none(&s);
    feathered.set_subtree_feathered(&s, 1, 1);
    // The root of the subtree starts at half, one level down is full, and the
    // sibling branch is untouched.
    assert_eq!(feathered.weight(1), fx(1, 2));
    assert_eq!(feathered.weight(3), Fixed::ONE);
    assert_eq!(feathered.weight(2), Fixed::ZERO);
    assert_eq!(feathered.weight(0), Fixed::ZERO);
}

#[test]
fn trs_conversions_and_composition() {
    assert_eq!(Trs::default(), Trs::IDENTITY);
    let t = Trs::from_translation(v3(1, 2, 3));
    assert_eq!(t.to_affine().translation, v3(1, 2, 3));
    assert_eq!(t.to_rigid().translation, v3(1, 2, 3));
    let back = Trs::from_rigid(t.to_rigid());
    assert_eq!(back, t);

    // Unit scale: the child's offset is only rotated and moved.
    let parent = Trs {
        translation: v3(0, 0, 5),
        rotation: rot_z(90),
        scale: Vec3::ONE,
    };
    let child = Trs::from_translation(v3(1, 0, 0));
    let c = parent.compose(&child);
    assert_eq!(c.translation, v3(0, 1, 5));
    assert_eq!(c.rotation, rot_z(90));
    assert_eq!(c.scale, Vec3::ONE);

    // Non-unit scale scales the child's offset and multiplies the scales.
    let scaled = Trs {
        translation: Vec3::ZERO,
        rotation: Quat::IDENTITY,
        scale: v3(2, 3, 4),
    };
    let c = scaled.compose(&Trs {
        translation: v3(1, 1, 1),
        rotation: Quat::IDENTITY,
        scale: v3(1, 2, 1),
    });
    assert_eq!(c.translation, v3(2, 3, 4));
    assert_eq!(c.scale, v3(2, 6, 4));
}

#[test]
fn quaternion_dot_handles_large_components() {
    let big = Quat::new(
        Fixed::from_int(20_000),
        Fixed::ZERO,
        Fixed::ZERO,
        Fixed::ZERO,
    );
    assert_eq!(
        crate::math::quat_dot(big, big),
        Fixed::from_int(400_000_000)
    );
    assert_eq!(crate::math::quat_dot(rot_z(0), rot_z(0)), Fixed::ONE);
}

#[test]
fn names_longer_than_the_format_allows_are_cut_on_a_character_boundary() {
    // The second byte of the last character straddles the 65 535 byte limit.
    let long = format!("{}\u{e9}", "a".repeat(65_534));
    let mut b = SkeletonBuilder::new();
    b.joint(&long, None, Trs::IDENTITY).unwrap();
    let s = b.build().unwrap();
    let decoded = Skeleton::decode(&s.encode()).unwrap();
    assert_eq!(decoded.name(0), "a".repeat(65_534));
}

#[test]
fn decoders_refuse_repeated_names_empty_time_sets_and_trailing_bytes() {
    let mut b = SkeletonBuilder::new();
    let r = b.joint("ab", None, Trs::IDENTITY).unwrap();
    b.joint("cd", Some(r), Trs::IDENTITY).unwrap();
    b.socket("ef", r, Trs::IDENTITY).unwrap();
    b.socket("gh", r, Trs::IDENTITY).unwrap();
    let bytes = b.build().unwrap().encode();
    assert!(Skeleton::decode(&bytes).is_ok());

    let find = |needle: &[u8]| {
        bytes
            .windows(needle.len())
            .position(|w| w == needle)
            .unwrap()
    };
    let mut damaged = bytes.clone();
    let at = find(b"cd");
    damaged[at..at + 2].copy_from_slice(b"ab");
    reseal(&mut damaged);
    assert_eq!(
        Skeleton::decode(&damaged),
        Err(AnimError::Malformed("duplicate joint name"))
    );

    let mut damaged = bytes.clone();
    let at = find(b"gh");
    damaged[at..at + 2].copy_from_slice(b"ef");
    reseal(&mut damaged);
    assert_eq!(
        Skeleton::decode(&damaged),
        Err(AnimError::Malformed("duplicate socket name"))
    );

    let mut padded = bytes[..bytes.len() - 8].to_vec();
    padded.extend_from_slice(&[0; 9]);
    reseal(&mut padded);
    assert_eq!(
        Skeleton::decode(&padded),
        Err(AnimError::Malformed("trailing bytes"))
    );

    // A clip whose first time set claims zero keys.
    let mut c = ClipBuilder::new("x", 1);
    c.rotation(
        0,
        Interpolation::Linear,
        &[Fixed::ZERO, Fixed::ONE],
        &[rot_z(0), rot_z(90)],
    )
    .unwrap();
    let mut bytes = c.build().unwrap().encode();
    let at = 4 + 2 + 2 + (2 + 1) + 4 + 8 + 4;
    assert_eq!(&bytes[at..at + 4], &2u32.to_le_bytes());
    bytes[at..at + 4].copy_from_slice(&0u32.to_le_bytes());
    reseal(&mut bytes);
    assert_eq!(
        Clip::decode(&bytes),
        Err(AnimError::Malformed("empty time set"))
    );
}

fn arm3() -> Skeleton {
    let mut b = SkeletonBuilder::new();
    let a = b.joint("a", None, Trs::IDENTITY).unwrap();
    let c = b.joint("b", Some(a), Trs::IDENTITY).unwrap();
    b.joint("c", Some(c), Trs::IDENTITY).unwrap();
    b.build().unwrap()
}

#[test]
fn blending_scale_and_additive_scale() {
    let s = arm3();
    let a = Pose::from_rest(&s);
    let mut b = Pose::from_rest(&s);
    b.joints_mut()[0].scale = v3(3, 3, 3);
    let mut out = Pose::new(3);
    blend(&mut out, &a, &b, Fixed::HALF);
    assert_eq!(out.joints()[0].scale, v3(2, 2, 2));

    // An additive scale multiplies the base by the interpolated factor.
    let mut base = Pose::from_rest(&s);
    base.joints_mut()[0].scale = v3(2, 2, 2);
    let mut delta = Pose::new(3);
    delta.joints_mut()[0].scale = v3(3, 3, 3);
    add(&mut base, &delta, Fixed::ONE, None);
    assert_eq!(base.joints()[0].scale, v3(6, 6, 6));
}

#[test]
fn blend_spaces_report_size_and_clamp_outside_their_range() {
    let one = BlendSpace1D::new(&[fx(0, 1), fx(1, 1)]).unwrap();
    assert_eq!(one.len(), 2);
    assert!(!one.is_empty());
    // Before the first sample the first one takes all the weight.
    assert_eq!(one.bracket(fx(-1, 1)), (0, 0, Fixed::ZERO));
    let mut w = [Fixed::ZERO; 2];
    one.weights(fx(-1, 1), &mut w);
    assert_eq!(w, [Fixed::ONE, Fixed::ZERO]);

    let origin = Vec2::new(Fixed::ZERO, Fixed::ZERO);
    for mode in [BlendSpace2DMode::Cartesian, BlendSpace2DMode::Directional] {
        // A single sample is everything, wherever the parameter is.
        let single = BlendSpace2D::new(&[origin], mode).unwrap();
        assert_eq!(single.len(), 1);
        assert!(!single.is_empty());
        let mut w = [Fixed::ZERO];
        single.weights(Vec2::new(fx(3, 1), fx(-2, 1)), &mut w);
        assert_eq!(w, [Fixed::ONE]);
    }
}

#[test]
fn inertialisation_drops_offsets_too_small_to_decay_and_ignores_sign_flips() {
    let s = arm3();
    let target = Pose::from_rest(&s);

    // A one-bit offset that was closing very fast would last no time at all:
    // nothing is left to add back.
    let mut from = Pose::from_rest(&s);
    from.joints_mut()[0].translation = Vec3::new(Fixed::from_bits(1), Fixed::ZERO, Fixed::ZERO);
    let mut before = Pose::from_rest(&s);
    before.joints_mut()[0].translation = v3(1, 0, 0);
    let mut inertia = Inertializer::new(3);
    inertia.start(&from, &before, fx(1, 1000), &target, Fixed::ONE);
    let mut out = target.clone();
    inertia.apply(&mut out, fx(1, 100));
    assert_eq!(out, target);

    // The same rotation written with the opposite sign is not motion: the
    // offset decays exactly as if it had started at rest.
    let mut now = Pose::from_rest(&s);
    now.joints_mut()[1].rotation = rot_z(10);
    let mut flipped = Pose::from_rest(&s);
    flipped.joints_mut()[1].rotation = -rot_z(-10);
    let mut a = Inertializer::new(3);
    let mut b = Inertializer::new(3);
    a.start(&now, &flipped, fx(1, 60), &target, Fixed::ONE);
    b.start(&now, &now, fx(1, 60), &target, Fixed::ONE);
    let mut pa = target.clone();
    let mut pb = target.clone();
    a.apply(&mut pa, fx(1, 4));
    b.apply(&mut pb, fx(1, 4));
    assert_eq!(pa, pb);
    assert_ne!(pa, target);

    // Cancelling drops what is in flight.
    assert!(a.active());
    a.cancel();
    assert!(!a.active());
    let mut untouched = target.clone();
    a.apply(&mut untouched, fx(1, 4));
    assert_eq!(untouched, target);
}

#[test]
fn the_inertial_filter_smooths_a_switch_after_one_recorded_pose_and_resets() {
    let s = arm3();
    let rest = Pose::from_rest(&s);
    let mut moved = Pose::from_rest(&s);
    moved.joints_mut()[0].translation = v3(0, 1, 0);
    let dt = fx(1, 60);

    let mut filter = InertialFilter::new(3);
    let mut pose = rest.clone();
    filter.filter(&mut pose, None, dt);
    // Only one tick of history: the switch still starts, from rest.
    let mut pose = moved.clone();
    filter.filter(&mut pose, Some(Fixed::ONE), dt);
    assert!(filter.active());
    assert!(pose.joints()[0].translation.y > Fixed::ZERO);
    assert!(pose.joints()[0].translation.y < Fixed::ONE);

    filter.reset();
    assert!(!filter.active());
    // With the history gone a switch has nothing to smooth from.
    let mut pose = moved.clone();
    filter.filter(&mut pose, Some(Fixed::ONE), dt);
    assert!(!filter.active());
    assert_eq!(pose, moved);
}

fn x_of(pose: &Pose, joint: usize) -> Fixed {
    pose.joints()[joint].translation.x
}

fn line_clip(name: &str, interpolation: Interpolation, xs: &[i32]) -> Clip {
    let mut b = ClipBuilder::new(name, 3);
    let times: Vec<Fixed> = (0..xs.len())
        .map(|i| Fixed::from_int(i32::try_from(i).unwrap()))
        .collect();
    let values: Vec<Vec3> = xs.iter().map(|x| v3(*x, 0, 0)).collect();
    b.translation(0, interpolation, &times, &values).unwrap();
    b.build().unwrap()
}

#[test]
fn a_cursor_far_behind_the_time_finds_its_key_and_can_be_reset() {
    let xs: Vec<i32> = (0..12).collect();
    let clip = line_clip("ramp", Interpolation::Linear, &xs);
    let mut cursor = ClipCursor::new(&clip);
    let mut pose = Pose::new(3);
    clip.sample(fx(1, 2), &mut cursor, &mut pose);
    assert_eq!(x_of(&pose, 0), fx(1, 2));
    // Jumping eight keys ahead falls back to a search.
    clip.sample(fx(17, 2), &mut cursor, &mut pose);
    assert_eq!(x_of(&pose, 0), fx(17, 2));
    // After a reset the cursor starts from the first key again.
    cursor.reset();
    clip.sample(fx(5, 2), &mut cursor, &mut pose);
    assert_eq!(x_of(&pose, 0), fx(5, 2));
}

#[test]
fn spline_curves_ease_between_keys_and_hold_the_last_value() {
    let mut b = ClipBuilder::new("c", 1);
    b.curve(
        "ease",
        Interpolation::CubicSpline,
        &[Fixed::ZERO, Fixed::ONE],
        &[
            Fixed::ZERO,
            Fixed::ZERO,
            Fixed::ZERO,
            Fixed::ZERO,
            Fixed::from_int(10),
            Fixed::ZERO,
        ],
    )
    .unwrap();
    let clip = b.build().unwrap();
    assert_eq!(clip.sample_curve(0, Fixed::HALF), Fixed::from_int(5));
    assert_eq!(
        clip.sample_curve(0, Fixed::from_int(3)),
        Fixed::from_int(10)
    );
    assert_eq!(clip.sample_curve(0, Fixed::ZERO), Fixed::ZERO);
}

#[test]
fn clips_report_their_names_and_builders_refuse_bad_keys() {
    let mut b = ClipBuilder::new("walk", 3);
    b.additive(true);
    b.curve("grip", Interpolation::Linear, &[Fixed::ZERO], &[Fixed::ONE])
        .unwrap();
    assert_eq!(
        b.curve("grip", Interpolation::Linear, &[Fixed::ZERO], &[Fixed::ONE])
            .err(),
        Some(AnimError::DuplicateChannel)
    );
    b.translation(0, Interpolation::Step, &[Fixed::ZERO], &[Vec3::ZERO])
        .unwrap();
    assert_eq!(
        b.translation(0, Interpolation::Step, &[Fixed::ZERO], &[Vec3::ZERO])
            .err(),
        Some(AnimError::DuplicateChannel)
    );
    assert_eq!(
        b.translation(1, Interpolation::Step, &[fx(-1, 2)], &[Vec3::ZERO])
            .err(),
        Some(AnimError::TimesNotIncreasing)
    );
    assert_eq!(
        b.translation(
            1,
            Interpolation::Linear,
            &[Fixed::ZERO, Fixed::ZERO],
            &[Vec3::ZERO, Vec3::ZERO]
        )
        .err(),
        Some(AnimError::TimesNotIncreasing)
    );
    let clip = b.build().unwrap();
    assert!(clip.is_additive());
    assert_eq!(clip.name(), "walk");
    assert_eq!(clip.joint_count(), 3);
    assert_eq!(clip.curve_name(0), "grip");
    assert_eq!(clip.curve_name(5), "");
}

#[test]
fn reduction_handles_step_spline_and_single_key_channels() {
    let tolerance = Tolerance::default();
    let step = line_clip("step", Interpolation::Step, &[0, 0, 1, 1]);
    let reduced = step.reduced(&tolerance);
    assert_eq!(step.key_count(), 4);
    assert_eq!(reduced.key_count(), 2);
    let mut pose = Pose::new(3);
    reduced.sample_at(fx(3, 2), &mut pose);
    assert_eq!(x_of(&pose, 0), Fixed::ZERO);
    reduced.sample_at(fx(5, 2), &mut pose);
    assert_eq!(x_of(&pose, 0), Fixed::ONE);

    let spline = |end: i32| {
        let mut b = ClipBuilder::new("spline", 3);
        let z = Vec3::ZERO;
        b.translation(
            0,
            Interpolation::CubicSpline,
            &[Fixed::ZERO, Fixed::ONE],
            &[z, v3(1, 0, 0), z, z, v3(end, 0, 0), z],
        )
        .unwrap();
        b.build().unwrap()
    };
    // A spline that never moves collapses to one key; one that does stays.
    let flat = spline(1).reduced(&tolerance);
    assert_eq!(flat.key_count(), 1);
    flat.sample_at(fx(1, 2), &mut pose);
    assert_eq!(x_of(&pose, 0), Fixed::ONE);
    assert_eq!(spline(3).reduced(&tolerance).key_count(), 2);

    let single = line_clip("one", Interpolation::Linear, &[4]);
    assert_eq!(single.reduced(&tolerance).key_count(), 1);
}

#[test]
fn additive_clips_divide_scale_and_leave_zero_reference_scale_alone() {
    let mut b = ClipBuilder::new("grow", 3);
    b.scale(0, Interpolation::Step, &[Fixed::ZERO], &[v3(4, 4, 4)])
        .unwrap();
    b.scale(1, Interpolation::Step, &[Fixed::ZERO], &[v3(4, 4, 4)])
        .unwrap();
    let clip = b.build().unwrap();
    let mut reference = Pose::new(3);
    reference.joints_mut()[0].scale = v3(2, 2, 2);
    reference.joints_mut()[1].scale = Vec3::ZERO;
    let additive = clip.to_additive(&reference);
    let mut out = Pose::new(3);
    additive.sample_at(Fixed::ZERO, &mut out);
    assert_eq!(out.joints()[0].scale, v3(2, 2, 2));
    assert_eq!(out.joints()[1].scale, v3(4, 4, 4));
}

#[test]
fn clips_without_duration_have_no_motion_to_extract_or_warp() {
    let clip = line_clip("still", Interpolation::Step, &[3]);
    assert_eq!(clip.duration(), Fixed::ZERO);
    let config = RootMotion::planar(0);
    assert_eq!(
        clip.root_motion(&config, Fixed::ZERO, Fixed::ONE, LoopMode::Loop),
        renew_fixed::Transform3::IDENTITY
    );
    let warp = TimeWarp::new(&[
        (Fixed::ZERO, Fixed::ZERO),
        (Fixed::HALF, fx(1, 4)),
        (Fixed::ONE, Fixed::ONE),
    ])
    .unwrap();
    assert_eq!(clip.warped(&warp), clip);
    assert_eq!(
        SyncTrack::from_events(&clip, &["x"]),
        Err(AnimError::InvalidParameter("clip has no duration"))
    );
    assert!(!SyncTrack::new(&[Fixed::ZERO]).unwrap().is_empty());
}

#[test]
fn root_motion_without_yaw_extracts_no_turning() {
    let config = RootMotion {
        yaw: false,
        ..RootMotion::planar(0)
    };
    let root = Trs {
        translation: v3(1, 2, 3),
        rotation: rot_z(40),
        scale: Vec3::ONE,
    };
    let motion = config.motion_of(&root);
    assert_eq!(motion.rotation, Quat::IDENTITY);
    assert_eq!(motion.translation, v3(1, 0, 3));
}

#[test]
fn quantising_leaves_values_that_would_overflow() {
    let mut b = ClipBuilder::new("big", 3);
    let big = Fixed::from_bits(i64::MAX);
    b.translation(
        0,
        Interpolation::Step,
        &[Fixed::ZERO],
        &[Vec3::new(big, Fixed::ZERO, Fixed::ZERO)],
    )
    .unwrap();
    let clip = b.build().unwrap();
    let q = clip.quantised(4);
    let mut pose = Pose::new(3);
    q.sample_at(Fixed::ZERO, &mut pose);
    assert_eq!(x_of(&pose, 0), big);
}

#[test]
fn resampling_a_very_fast_rate_keeps_key_times_strictly_increasing() {
    let mut b = ClipBuilder::new("fine", 3);
    b.translation(
        0,
        Interpolation::Linear,
        &[Fixed::ZERO, fx(1, 4)],
        &[v3(0, 0, 0), v3(1, 0, 0)],
    )
    .unwrap();
    // A step channel is left as authored.
    b.translation(1, Interpolation::Step, &[Fixed::ZERO], &[v3(7, 0, 0)])
        .unwrap();
    b.curve("held", Interpolation::Step, &[Fixed::ZERO], &[Fixed::ONE])
        .unwrap();
    let clip = b.build().unwrap();
    let baked = clip.resampled(Fixed::from_int(200_000)).unwrap();
    // Faster than the 1/65536 s the times can express: one key per
    // representable instant, not one per requested frame. The step channel
    // and the step curve share one single-key time set.
    assert_eq!(baked.key_count(), 16_385 + 1);
    let mut pose = Pose::new(3);
    baked.sample_at(fx(1, 8), &mut pose);
    assert_eq!(x_of(&pose, 0), fx(1, 2));
    assert_eq!(x_of(&pose, 1), fx(7, 1));
    assert_eq!(baked.sample_curve(0, fx(1, 8)), Fixed::ONE);
}

#[test]
fn warping_keys_that_land_on_the_same_instant_merges_them() {
    let mut b = ClipBuilder::new("spline", 3);
    let z = Vec3::ZERO;
    let times = [
        Fixed::ZERO,
        fx(1, 5),
        fx(1, 5) + Fixed::from_bits(1),
        Fixed::ONE,
    ];
    let values: Vec<Vec3> = (0..4).flat_map(|i| [z, v3(i, 0, 0), z]).collect();
    b.translation(0, Interpolation::CubicSpline, &times, &values)
        .unwrap();
    let clip = b.build().unwrap();
    // The first half of the clip is squeezed into a thousandth of playback.
    let warp = TimeWarp::new(&[
        (Fixed::ZERO, Fixed::ZERO),
        (fx(1, 1000), Fixed::HALF),
        (Fixed::ONE, Fixed::ONE),
    ])
    .unwrap();
    let warped = clip.warped(&warp);
    assert_eq!(clip.key_count(), 4);
    assert_eq!(warped.key_count(), 3);
    let mut pose = Pose::new(3);
    warped.sample_at(warped.duration(), &mut pose);
    assert_eq!(x_of(&pose, 0), Fixed::from_int(3));
}

fn model_of(skeleton: &Skeleton, pose: &Pose) -> ModelPose {
    let mut model = ModelPose::new(skeleton.joint_count());
    model.compute(skeleton, pose);
    model
}

/// A pelvis with one leg; the hip, knee and ankle hang below it.
fn leg() -> (Skeleton, FootPlacementConfig, Foot) {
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
    let config = FootPlacementConfig {
        pelvis,
        max_pelvis_drop: Fixed::HALF,
        max_pelvis_raise: Fixed::ZERO,
        max_ankle_angle: Angle::from_degrees(30),
        pelvis_speed: Fixed::ONE,
        foot_speed: Fixed::TWO,
    };
    let foot = Foot {
        hip,
        knee,
        ankle,
        ground_height: fx(3, 10),
        ground_normal: Vec3::Y,
        pole: None,
    };
    (b.build().unwrap(), config, foot)
}

#[test]
fn foot_placement_leaves_the_pose_alone_when_it_has_nothing_to_do() {
    let (s, config, foot) = leg();
    let dt = fx(1, 60);
    let rest = Pose::from_rest(&s);
    let run = |config: FootPlacementConfig, feet: &[Foot], weight: Fixed| {
        let mut placer = FootPlacement::new(config, 1);
        let mut pose = Pose::from_rest(&s);
        let mut model = model_of(&s, &pose);
        placer.solve(&s, &mut pose, &mut model, feet, weight, dt);
        pose
    };
    // No feet, a pelvis that does not exist, no weight.
    assert_eq!(run(config, &[], Fixed::ONE), rest);
    let missing_pelvis = FootPlacementConfig {
        pelvis: 99,
        ..config
    };
    assert_eq!(run(missing_pelvis, &[foot], Fixed::ONE), rest);
    assert_eq!(run(config, &[foot], Fixed::ZERO), rest);

    // A foot naming a joint that does not exist is skipped; the real leg
    // keeps its animated rotations.
    let bad = Foot { ankle: 99, ..foot };
    let pose = run(config, &[bad], Fixed::ONE);
    for joint in [foot.hip, foot.knee, foot.ankle] {
        assert_eq!(pose.joints()[joint].rotation, rest.joints()[joint].rotation);
    }
}

#[test]
fn solvers_refuse_degenerate_limbs_and_chains() {
    // A target exactly on the root has no direction to reach along.
    let s = arm3();
    let mut b = SkeletonBuilder::new();
    let a = b.joint("a", None, Trs::IDENTITY).unwrap();
    let c = b
        .joint("b", Some(a), Trs::from_translation(v3(1, 0, 0)))
        .unwrap();
    b.joint("c", Some(c), Trs::from_translation(v3(1, 0, 0)))
        .unwrap();
    let arm = b.build().unwrap();
    let mut pose = Pose::from_rest(&arm);
    let mut model = model_of(&arm, &pose);
    let ik = TwoBoneIk::new(0, 1, 2, Vec3::ZERO);
    assert!(!two_bone_ik(&arm, &mut pose, &mut model, &ik));
    assert_eq!(pose, Pose::from_rest(&arm));

    // Three joints at one point: no bone to turn, so CCD cannot reach.
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    let mut scratch = ChainScratch::new();
    assert!(!ccd(
        &s,
        &mut pose,
        &mut model,
        &[0, 1, 2],
        v3(1, 0, 0),
        4,
        fx(1, 100),
        &mut scratch
    ));
    assert_eq!(pose, Pose::from_rest(&s));
}

#[test]
fn spring_chains_restart_from_the_animated_pose_after_a_reset() {
    let (s, _, _) = leg();
    let bone = SpringBone {
        joint: 1,
        tip_offset: v3(0, -1, 0),
        stiffness: Fixed::from_int(40),
        damping: Fixed::from_int(4),
        gravity: v3(0, -10, 0),
        max_angle: Angle::from_degrees(60),
    };
    let step = |chain: &mut SpringChain, lift: i32| {
        let mut pose = Pose::from_rest(&s);
        let mut model = model_of(&s, &pose);
        let world = renew_fixed::Transform3::from_translation(v3(0, lift, 0));
        chain.update(&s, &mut pose, &mut model, world, fx(1, 60));
        pose
    };
    let mut used = SpringChain::new(vec![bone]);
    for tick in 0..20 {
        step(&mut used, tick);
    }
    used.reset();
    let mut fresh = SpringChain::new(vec![bone]);
    assert_eq!(step(&mut used, 3), step(&mut fresh, 3));
    assert_eq!(used.digest(), fresh.digest());
}

#[test]
fn retargeting_by_unknown_or_unshared_names() {
    let source = arm3();
    let target = forked();
    assert_eq!(
        Retargeter::new(&source, &target, &[("nope", "a")]).err(),
        Some(AnimError::UnknownName("nope".into()))
    );
    assert_eq!(
        Retargeter::new(&source, &target, &[("a", "nope")]).err(),
        Some(AnimError::UnknownName("nope".into()))
    );
    // Nothing shared: no size to compare, so translations pass at full scale,
    // and the target stays at rest.
    let mut unrelated = Retargeter::new(&source, &target, &[]).unwrap();
    assert_eq!(unrelated.height_ratio(), Fixed::ONE);
    let mut posed = Pose::from_rest(&source);
    posed.joints_mut()[1].rotation = rot_z(90);
    let mut out = Pose::new(4);
    unrelated.retarget(&source, &target, &posed, &mut out);
    assert_eq!(out, Pose::from_rest(&target));
}

#[test]
fn mirror_maps_refuse_unknown_names_and_ignore_unpaired_markers() {
    let s = forked();
    assert_eq!(
        MirrorMap::new(&s, &[("nope", "a")]).err(),
        Some(AnimError::UnknownName("nope".into()))
    );
    assert_eq!(
        MirrorMap::new(&s, &[("a", "nope")]).err(),
        Some(AnimError::UnknownName("nope".into()))
    );
    // Joint "a" has no "z" partner and "root" has no marker: all map to self.
    let map = MirrorMap::by_marker(&s, "a", "z");
    for joint in 0..4 {
        assert_eq!(map.partner(joint), joint);
    }
}

#[test]
fn additive_translation_splines_keep_their_tangents() {
    let mut b = ClipBuilder::new("spline", 3);
    let z = Vec3::ZERO;
    b.translation(
        0,
        Interpolation::CubicSpline,
        &[Fixed::ZERO, Fixed::ONE],
        &[v3(1, 1, 1), v3(5, 5, 5), v3(1, 1, 1), z, v3(9, 9, 9), z],
    )
    .unwrap();
    let clip = b.build().unwrap();
    let mut reference = Pose::new(3);
    reference.joints_mut()[0].translation = v3(2, 2, 2);
    let additive = clip.to_additive(&reference);
    let mut pose = Pose::new(3);
    additive.sample_at(Fixed::ZERO, &mut pose);
    assert_eq!(pose.joints()[0].translation, v3(3, 3, 3));
    additive.sample_at(Fixed::ONE, &mut pose);
    assert_eq!(pose.joints()[0].translation, v3(7, 7, 7));
    // Tangents are rates of change and do not move with the reference: the
    // first segment still starts out going at (1, 1, 1) per second.
    let early = {
        additive.sample_at(Fixed::from_bits(655), &mut pose);
        pose.joints()[0].translation.x - v3(3, 3, 3).x
    };
    assert!(early > Fixed::ZERO && early < fx(1, 50));
}

// ---- graph ----

/// A state id that is out of range for most graphs: the `n`th state of a
/// scratch machine.
fn state_id(n: usize) -> StateId {
    let mut b = GraphBuilder::new();
    let m = b.machine();
    let mut last = None;
    for i in 0..=n {
        last = b
            .state(m, StateDesc::new(&format!("s{i}"), Motion::Empty))
            .ok();
    }
    last.unwrap()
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

/// A clip that moves joint 0 along +X by `to` over `seconds`.
fn slide(name: &str, seconds: i32, to: i32) -> Clip {
    let mut b = ClipBuilder::new(name, 3);
    b.translation(
        0,
        Interpolation::Linear,
        &[Fixed::ZERO, Fixed::from_int(seconds)],
        &[v3(0, 0, 0), v3(to, 0, 0)],
    )
    .unwrap();
    b.build().unwrap()
}

#[test]
#[expect(clippy::too_many_lines, reason = "one table of refusals")]
fn graph_builders_refuse_inconsistent_descriptions() {
    let clips = [slide("a", 1, 1)];
    let layer = |b: &mut GraphBuilder, m: MachineId| {
        b.layer(base_layer(m));
    };
    let build_error = |b: GraphBuilder| b.build(&clips).err();

    // Another builder's ids, which this one has too few of.
    let mut other = GraphBuilder::new();
    let foreign_param = {
        other.number("p0", Fixed::ZERO);
        other.number("p1", Fixed::ZERO)
    };
    let foreign_machine = {
        other.machine();
        other.machine()
    };

    let mut b = GraphBuilder::new();
    assert_eq!(
        b.state(foreign_machine, StateDesc::new("x", Motion::Empty))
            .err(),
        Some(AnimError::InvalidGraph("no such machine"))
    );
    let m = b.machine();
    let one = b.state(m, StateDesc::new("one", Motion::Empty)).unwrap();
    assert_eq!(
        b.state(m, StateDesc::new("one", Motion::Empty)).err(),
        Some(AnimError::DuplicateName("one".into()))
    );
    assert_eq!(
        b.transition(m, state_id(9), one, TransitionDesc::default())
            .err(),
        Some(AnimError::InvalidGraph("no such source state"))
    );
    assert_eq!(
        b.any_transition(foreign_machine, one, TransitionDesc::default())
            .err(),
        Some(AnimError::InvalidGraph("no such machine"))
    );

    // Nothing to play on.
    assert_eq!(
        build_error(GraphBuilder::new()),
        Some(AnimError::InvalidGraph("a graph needs a layer"))
    );
    let mut b = GraphBuilder::new();
    let m = b.machine();
    layer(&mut b, m);
    assert_eq!(
        build_error(b),
        Some(AnimError::InvalidGraph("a machine needs a state"))
    );
    let mut b = GraphBuilder::new();
    layer(&mut b, foreign_machine);
    assert_eq!(
        build_error(b),
        Some(AnimError::InvalidGraph("layer uses a missing machine"))
    );

    // An entry state that is not in the machine.
    let mut b = GraphBuilder::new();
    let m = b.machine();
    b.state(m, StateDesc::new("one", Motion::Empty)).unwrap();
    b.entry(m, state_id(4));
    b.entry(foreign_machine, state_id(0));
    layer(&mut b, m);
    assert_eq!(
        build_error(b),
        Some(AnimError::InvalidGraph("entry state is missing"))
    );

    // Transitions that lead nowhere or take negative time.
    let transition_case = |desc: TransitionDesc, to: StateId| {
        let mut b = GraphBuilder::new();
        let m = b.machine();
        let one = b.state(m, StateDesc::new("one", Motion::Empty)).unwrap();
        b.transition(m, one, to, desc).unwrap();
        layer(&mut b, m);
        b.build(&clips).err()
    };
    assert_eq!(
        transition_case(TransitionDesc::default(), state_id(7)),
        Some(AnimError::InvalidGraph("transition to a missing state"))
    );
    assert_eq!(
        transition_case(TransitionDesc::when(&[], fx(-1, 2)), state_id(0)),
        Some(AnimError::InvalidGraph("negative transition time"))
    );
    assert_eq!(
        transition_case(TransitionDesc::at_exit(fx(-1, 2), Fixed::ONE), state_id(0)),
        Some(AnimError::InvalidGraph("negative transition time"))
    );

    // Parameters of the wrong kind, or that do not exist.
    let condition_case = |build: &dyn Fn(&mut GraphBuilder) -> Condition| {
        let mut b = GraphBuilder::new();
        let condition = build(&mut b);
        let m = b.machine();
        let one = b.state(m, StateDesc::new("one", Motion::Empty)).unwrap();
        b.transition(m, one, one, TransitionDesc::when(&[condition], Fixed::ONE))
            .unwrap();
        layer(&mut b, m);
        b.build(&clips).err()
    };
    let wrong = Some(AnimError::InvalidGraph("parameter has the wrong kind"));
    assert_eq!(
        condition_case(&|b| Condition::Greater(b.flag("f", false), Fixed::ZERO)),
        wrong
    );
    assert_eq!(
        condition_case(&|b| Condition::IsTrue(b.number("n", Fixed::ZERO))),
        wrong
    );
    assert_eq!(
        condition_case(&|b| Condition::IsFalse(b.trigger("t"))),
        wrong
    );
    assert_eq!(
        condition_case(&|b| Condition::Trigger(b.flag("f", false))),
        wrong
    );
    assert_eq!(
        condition_case(&|_| Condition::Less(foreign_param, Fixed::ZERO)),
        Some(AnimError::InvalidGraph("no such parameter"))
    );

    // Repeated parameter names.
    let mut b = GraphBuilder::new();
    b.number("speed", Fixed::ZERO);
    b.flag("speed", false);
    let m = b.machine();
    b.state(m, StateDesc::new("one", Motion::Empty)).unwrap();
    layer(&mut b, m);
    assert_eq!(
        build_error(b),
        Some(AnimError::DuplicateName("speed".into()))
    );
}

#[test]
fn graph_builders_check_every_kind_of_motion() {
    let clips = [slide("a", 1, 1), slide("b", 1, 2)];
    let case = |motion: &dyn Fn(&mut GraphBuilder, ParamId) -> Motion| {
        let mut b = GraphBuilder::new();
        let p = b.number("p", Fixed::ZERO);
        let m = b.machine();
        let motion = motion(&mut b, p);
        b.state(m, StateDesc::new("s", motion)).unwrap();
        b.layer(base_layer(m));
        b.build(&clips).err()
    };
    let space =
        |n: i32| BlendSpace1D::new(&(0..n).map(Fixed::from_int).collect::<Vec<_>>()).unwrap();
    let no_clip = Some(AnimError::InvalidGraph("no such clip"));
    assert_eq!(case(&|_, _| Motion::Clip(2)), no_clip);
    assert_eq!(case(&|_, p| Motion::Scrub { clip: 2, param: p }), no_clip);
    assert_eq!(
        case(&|_, p| Motion::Blend1D {
            param: p,
            space: space(2),
            clips: vec![0, 5],
            sync: vec![],
        }),
        no_clip
    );
    // One clip per sample, and a sync track per clip or none.
    let mismatch = Some(AnimError::InvalidGraph(
        "blend space needs one clip per sample",
    ));
    assert_eq!(
        case(&|_, p| Motion::Blend1D {
            param: p,
            space: space(2),
            clips: vec![0],
            sync: vec![],
        }),
        mismatch
    );
    assert_eq!(
        case(&|_, p| Motion::Blend1D {
            param: p,
            space: space(2),
            clips: vec![0, 1],
            sync: vec![None],
        }),
        mismatch
    );
    let many = i32::try_from(MAX_BLEND_SAMPLES).unwrap() + 1;
    assert_eq!(
        case(&|_, p| Motion::Blend1D {
            param: p,
            space: space(many),
            clips: vec![0; MAX_BLEND_SAMPLES + 1],
            sync: vec![],
        }),
        Some(AnimError::InvalidGraph("blend space has too many samples"))
    );
    assert_eq!(
        case(&|b, p| Motion::BlendDirect {
            params: vec![p, b.flag("f", false)],
            clips: vec![0, 1],
            sync: vec![],
        }),
        Some(AnimError::InvalidGraph("parameter has the wrong kind"))
    );
    assert_eq!(
        case(&|b, p| Motion::Blend2D {
            x: p,
            y: b.flag("f", false),
            space: BlendSpace2D::new(&[renew_fixed::Vec2::ZERO], BlendSpace2DMode::Cartesian)
                .unwrap(),
            clips: vec![0],
            sync: vec![],
        }),
        Some(AnimError::InvalidGraph("parameter has the wrong kind"))
    );
}

#[test]
fn nested_machines_may_be_used_in_one_place_only() {
    let clips = [slide("a", 1, 1)];
    let mut b = GraphBuilder::new();
    let outer = b.machine();
    let inner = b.machine();
    b.state(inner, StateDesc::new("leaf", Motion::Empty))
        .unwrap();
    b.state(outer, StateDesc::new("one", Motion::Machine(inner)))
        .unwrap();
    b.state(outer, StateDesc::new("two", Motion::Machine(inner)))
        .unwrap();
    b.layer(base_layer(outer));
    assert_eq!(
        b.build(&clips).err(),
        Some(AnimError::InvalidGraph("a machine is used more than once"))
    );
    let mut b = GraphBuilder::new();
    let outer = b.machine();
    let mut other = GraphBuilder::new();
    other.machine();
    let missing = other.machine();
    b.state(outer, StateDesc::new("one", Motion::Machine(missing)))
        .unwrap();
    b.layer(base_layer(outer));
    assert_eq!(
        b.build(&clips).err(),
        Some(AnimError::InvalidGraph("state uses a missing machine"))
    );
}

#[test]
fn a_machine_holds_at_most_65536_states() {
    let mut b = GraphBuilder::new();
    let m = b.machine();
    for i in 0..=65_535 {
        b.state(m, StateDesc::new(&format!("s{i}"), Motion::Empty))
            .unwrap();
    }
    assert_eq!(
        b.state(m, StateDesc::new("one-more", Motion::Empty)).err(),
        Some(AnimError::InvalidGraph("too many states"))
    );
}

/// A clip that holds joint 0 at x = `x` for one second.
fn hold_x(name: &str, x: i32) -> Clip {
    let mut b = ClipBuilder::new(name, 3);
    b.translation(
        0,
        Interpolation::Linear,
        &[Fixed::ZERO, Fixed::ONE],
        &[v3(x, 0, 0), v3(x, 0, 0)],
    )
    .unwrap();
    b.build().unwrap()
}

fn pose_x(graph: &Graph, clips: &[Clip], animator: &Animator) -> Fixed {
    let s = arm3();
    let mut pose = Pose::from_rest(&s);
    animator.evaluate(graph, clips, &s, &mut pose, &mut EvalScratch::new());
    pose.joints()[0].translation.x
}

#[test]
fn graphs_can_be_searched_by_name_and_parameters_set_and_cleared() {
    let clips = [slide("a", 1, 1)];
    let mut b = GraphBuilder::new();
    let speed = b.number("speed", fx(3, 2));
    let go = b.trigger("go");
    let m = b.machine();
    let idle = b.state(m, StateDesc::new("idle", Motion::Empty)).unwrap();
    let run = b.state(m, StateDesc::new("run", Motion::Clip(0))).unwrap();
    b.layer(base_layer(m));
    let graph = b.build(&clips).unwrap();
    assert_eq!(graph.find_param("speed"), Some(speed));
    assert_eq!(graph.find_param("nothing"), None);
    assert_eq!(graph.find_state(m, "run"), Some(run));
    assert_eq!(graph.find_state(m, "nothing"), None);
    let mut other = GraphBuilder::new();
    other.machine();
    let foreign = other.machine();
    assert_eq!(graph.find_state(foreign, "run"), None);
    assert_eq!(graph.state_name(m, idle), "idle");
    assert_eq!(graph.state_name(m, run), "run");
    assert_eq!(graph.state_name(foreign, run), "");
    assert_eq!(graph.state_name(m, state_id(5)), "");
    assert_eq!(graph.layer_count(), 1);

    let mut animator = Animator::new(&graph);
    assert_eq!(animator.number(speed), fx(3, 2));
    animator.set_trigger(go);
    assert!(animator.flag(go));
    animator.reset_trigger(go);
    assert!(!animator.flag(go));
    // A parameter this graph does not have is ignored.
    let mut bigger = GraphBuilder::new();
    bigger.number("a", Fixed::ZERO);
    bigger.number("b", Fixed::ZERO);
    bigger.number("c", Fixed::ZERO);
    let unknown = bigger.number("d", Fixed::ZERO);
    animator.set_number(unknown, Fixed::ONE);
    assert_eq!(animator.number(unknown), Fixed::ZERO);

    assert_eq!(animator.layer_weight(0), Fixed::ONE);
    assert_eq!(animator.layer_weight(4), Fixed::ZERO);
    animator.set_layer_weight(0, fx(5, 1));
    assert_eq!(animator.layer_weight(0), Fixed::ONE);
}

#[test]
fn every_kind_of_condition_gates_a_transition() {
    let clips = [slide("a", 1, 1)];
    let reaches = |condition: &dyn Fn(ParamId, ParamId) -> Condition, n: i32, flag: bool| -> bool {
        let mut b = GraphBuilder::new();
        let number = b.number("n", Fixed::ZERO);
        let on = b.flag("f", false);
        let m = b.machine();
        let from = b.state(m, StateDesc::new("from", Motion::Empty)).unwrap();
        let to = b.state(m, StateDesc::new("to", Motion::Empty)).unwrap();
        b.transition(
            m,
            from,
            to,
            TransitionDesc::when(&[condition(number, on)], Fixed::ZERO),
        )
        .unwrap();
        b.layer(base_layer(m));
        let graph = b.build(&clips).unwrap();
        let mut animator = Animator::new(&graph);
        animator.set_number(number, Fixed::from_int(n));
        animator.set_flag(on, flag);
        animator.update(&graph, &clips, fx(1, 60));
        animator.current_state(&graph, 0) == Some(to)
    };
    let two = Fixed::TWO;
    assert!(reaches(&|n, _| Condition::Greater(n, Fixed::ONE), 2, false));
    assert!(!reaches(&|n, _| Condition::Greater(n, two), 2, false));
    assert!(reaches(&|n, _| Condition::Less(n, two), 1, false));
    assert!(!reaches(&|n, _| Condition::Less(n, two), 2, false));
    assert!(reaches(&|n, _| Condition::Equal(n, two), 2, false));
    assert!(!reaches(&|n, _| Condition::Equal(n, two), 3, false));
    assert!(reaches(&|n, _| Condition::NotEqual(n, two), 3, false));
    assert!(!reaches(&|n, _| Condition::NotEqual(n, two), 2, false));
    assert!(reaches(&|_, f| Condition::IsTrue(f), 0, true));
    assert!(!reaches(&|_, f| Condition::IsTrue(f), 0, false));
    assert!(reaches(&|_, f| Condition::IsFalse(f), 0, false));
    assert!(!reaches(&|_, f| Condition::IsFalse(f), 0, true));
}

#[test]
fn states_hold_or_bounce_at_the_end_of_their_clip() {
    let clips = [slide("a", 2, 2)];
    let play = |mode: LoopMode| {
        let mut b = GraphBuilder::new();
        let m = b.machine();
        let mut desc = StateDesc::new("s", Motion::Clip(0));
        desc.loop_mode = mode;
        b.state(m, desc).unwrap();
        b.layer(base_layer(m));
        let graph = b.build(&clips).unwrap();
        let mut animator = Animator::new(&graph);
        // Three seconds into a two second clip.
        for _ in 0..3 {
            animator.update(&graph, &clips, Fixed::ONE);
        }
        pose_x(&graph, &clips, &animator)
    };
    assert_eq!(play(LoopMode::Clamp), Fixed::TWO);
    assert_eq!(play(LoopMode::Loop), Fixed::ONE);
    assert_eq!(play(LoopMode::PingPong), Fixed::ONE);
    // Four seconds in, the bounce is back at the start; quarter-way is 1/2.
    let mut b = GraphBuilder::new();
    let m = b.machine();
    let mut desc = StateDesc::new("s", Motion::Clip(0));
    desc.loop_mode = LoopMode::PingPong;
    b.state(m, desc).unwrap();
    b.layer(base_layer(m));
    let graph = b.build(&clips).unwrap();
    let mut animator = Animator::new(&graph);
    animator.update(&graph, &clips, fx(5, 2));
    assert_eq!(pose_x(&graph, &clips, &animator), fx(3, 2));
}

#[test]
fn a_blend_with_no_weight_plays_nothing() {
    let clips = [hold_x("a", 5), hold_x("b", 9)];
    let mut b = GraphBuilder::new();
    let wa = b.number("wa", Fixed::ZERO);
    let wb = b.number("wb", Fixed::ZERO);
    let m = b.machine();
    b.state(
        m,
        StateDesc::new(
            "mix",
            Motion::BlendDirect {
                params: vec![wa, wb],
                clips: vec![0, 1],
                sync: vec![],
            },
        ),
    )
    .unwrap();
    b.layer(base_layer(m));
    let graph = b.build(&clips).unwrap();
    let mut animator = Animator::new(&graph);
    animator.update(&graph, &clips, fx(1, 10));
    // Nothing weighted: the rest pose, no time passing, no curves.
    assert_eq!(pose_x(&graph, &clips, &animator), Fixed::ZERO);
    assert_eq!(animator.state_time(&graph, 0), Fixed::ZERO);
    assert_eq!(animator.curve(&graph, &clips, 0, "any"), Fixed::ZERO);
    animator.set_number(wa, Fixed::ONE);
    animator.set_number(wb, Fixed::from_int(3));
    animator.update(&graph, &clips, fx(1, 10));
    assert_eq!(pose_x(&graph, &clips, &animator), fx(8, 1));
}

#[test]
fn entry_points_ignore_animators_and_layers_that_do_not_belong() {
    let clips = [slide("a", 1, 1)];
    let mut b = GraphBuilder::new();
    let m = b.machine();
    let inner = b.machine();
    let one = b
        .state(inner, StateDesc::new("leaf", Motion::Clip(0)))
        .unwrap();
    b.state(m, StateDesc::new("outer", Motion::Machine(inner)))
        .unwrap();
    b.layer(base_layer(m));
    let graph = b.build(&clips).unwrap();
    let mut animator = Animator::new(&graph);

    // A layer that does not exist.
    animator.play(&graph, 3, one, Fixed::ONE);
    animator.set_state_time(&graph, 3, Fixed::ONE);
    assert_eq!(animator.transition_source(&graph, 3), None);
    // A state the machine does not have.
    animator.play(&graph, 0, state_id(4), Fixed::ONE);
    assert!(!animator.in_transition(&graph, 0));
    assert_eq!(animator.transition_source(&graph, 0), None);

    // An animator made for a smaller graph.
    let mut tiny = GraphBuilder::new();
    let tm = tiny.machine();
    tiny.state(tm, StateDesc::new("x", Motion::Empty)).unwrap();
    tiny.layer(base_layer(tm));
    let tiny = tiny.build(&[]).unwrap();
    let mut small = Animator::new(&tiny);
    let before = small.digest();
    small.play(&graph, 0, one, Fixed::ONE);
    small.set_state_time(&graph, 0, Fixed::ONE);
    assert_eq!(small.update(&graph, &clips, Fixed::ONE).len(), 0);
    assert_eq!(small.digest(), before);
    assert_eq!(small.curve(&graph, &clips, 0, "c"), Fixed::ZERO);
    assert_eq!(
        small.restore(&graph, &[]),
        Err(AnimError::Malformed(
            "animator snapshot does not fit the graph"
        ))
    );
}

#[test]
fn restarting_a_nested_machine_restarts_the_machine_inside_its_entry_state() {
    let clips = [slide("a", 1, 1)];
    let mut b = GraphBuilder::new();
    let outer = b.machine();
    let mid = b.machine();
    let inner = b.machine();
    b.state(inner, StateDesc::new("a", Motion::Clip(0)))
        .unwrap();
    let b2 = b.state(inner, StateDesc::new("b", Motion::Empty)).unwrap();
    b.state(mid, StateDesc::new("wrap", Motion::Machine(inner)))
        .unwrap();
    let rest = b
        .state(outer, StateDesc::new("rest", Motion::Empty))
        .unwrap();
    let nested = b
        .state(outer, StateDesc::new("nested", Motion::Machine(mid)))
        .unwrap();
    b.layer(base_layer(outer));
    let graph = b.build(&clips).unwrap();
    let mut animator = Animator::new(&graph);
    animator.play(&graph, 0, nested, Fixed::ZERO);
    animator.update(&graph, &clips, fx(1, 2));
    animator.play(&graph, 0, rest, Fixed::ZERO);
    animator.update(&graph, &clips, fx(1, 2));
    // Coming back starts the innermost machine from its entry state again.
    animator.play(&graph, 0, nested, Fixed::ZERO);
    assert_eq!(animator.machine_state(inner), Some(state_id(0)));
    assert_ne!(animator.machine_state(inner), Some(b2));
}

#[test]
fn snapshots_round_trip_every_fade_curve_and_interruption() {
    let clips = [slide("a", 1, 1)];
    let curves = [
        FadeCurve::Linear,
        FadeCurve::Smooth,
        FadeCurve::EaseIn,
        FadeCurve::EaseOut,
    ];
    let modes = [
        Interruption::None,
        Interruption::Source,
        Interruption::Destination,
        Interruption::SourceThenDestination,
        Interruption::DestinationThenSource,
    ];
    for (i, mode) in modes.into_iter().enumerate() {
        let mut b = GraphBuilder::new();
        let go = b.flag("go", false);
        let m = b.machine();
        let from = b.state(m, StateDesc::new("from", Motion::Clip(0))).unwrap();
        let to = b.state(m, StateDesc::new("to", Motion::Clip(0))).unwrap();
        b.transition(
            m,
            from,
            to,
            TransitionDesc {
                curve: curves[i % 4],
                interruption: mode,
                ..TransitionDesc::when(&[Condition::IsTrue(go)], Fixed::from_int(4))
            },
        )
        .unwrap();
        b.layer(base_layer(m));
        let graph = b.build(&clips).unwrap();
        let mut a = Animator::new(&graph);
        a.set_flag(go, true);
        a.update(&graph, &clips, fx(1, 4));
        assert!(a.in_transition(&graph, 0));
        let mut bytes = Vec::new();
        a.snapshot(&mut bytes);
        let mut restored = Animator::new(&graph);
        restored.restore(&graph, &bytes).unwrap();
        assert_eq!(restored.digest(), a.digest());
        let mut again = Vec::new();
        restored.snapshot(&mut again);
        assert_eq!(again, bytes);
        // And they stay together.
        a.update(&graph, &clips, fx(1, 3));
        restored.update(&graph, &clips, fx(1, 3));
        assert_eq!(restored.digest(), a.digest());
    }
}

#[test]
fn restoring_refuses_snapshots_that_do_not_describe_the_graph() {
    let clips = [slide("a", 1, 1)];
    let mut b = GraphBuilder::new();
    b.number("p", Fixed::ZERO);
    let m = b.machine();
    let one = b.state(m, StateDesc::new("one", Motion::Clip(0))).unwrap();
    let two = b.state(m, StateDesc::new("two", Motion::Empty)).unwrap();
    b.layer(base_layer(m));
    let graph = b.build(&clips).unwrap();
    let mut animator = Animator::new(&graph);
    animator.update(&graph, &clips, fx(1, 4));
    let mut bytes = Vec::new();
    animator.snapshot(&mut bytes);
    let words: Vec<i64> = bytes
        .as_chunks::<8>()
        .0
        .iter()
        .map(|c| i64::from_le_bytes(*c))
        .collect();
    // 0 params, 1 value, 2 layers, 3 weight, 4 machines, 5..=11 current
    // instance, 12 fading count, 13 flags, 14 elapsed, 15 duration,
    // 16 curve, 17 interruption, 18 index.
    assert_eq!(words.len(), 19);
    let pack = |w: &[i64]| -> Vec<u8> { w.iter().flat_map(|v| v.to_le_bytes()).collect() };
    let bad = Err(AnimError::Malformed(
        "animator snapshot does not fit the graph",
    ));
    let before = animator.digest();
    let mut check = |edit: &dyn Fn(&mut Vec<i64>)| {
        let mut w = words.clone();
        edit(&mut w);
        assert_eq!(animator.restore(&graph, &pack(&w)), bad);
        assert_eq!(animator.digest(), before);
    };
    check(&|w| w[0] = 2);
    check(&|w| w[2] = 2);
    check(&|w| w[4] = 2);
    check(&|w| w[5] = 2);
    check(&|w| w[5] = -1);
    check(&|w| w[11] = 4);
    check(&|w| w[12] = 9);
    check(&|w| w[12] = -1);
    check(&|w| w[13] = 64);
    check(&|w| w[16] = 4);
    check(&|w| w[17] = 5);
    check(&|w| w[18] = -1);
    // A fade in progress needs something fading out, for some time.
    check(&|w| w[13] |= 1);
    check(&|w| w.push(0));
    check(&|w| w.truncate(10));
    check(&|w| w.truncate(18));
    assert_eq!(animator.restore(&graph, &bytes[..bytes.len() - 3]), bad);
    // A fade whose outgoing instance names a state that does not exist.
    let mut w = words.clone();
    w[12] = 1;
    w[13] |= 1;
    w[15] = Fixed::ONE.to_bits();
    let tail = w.split_off(13);
    let mut fading = vec![99, 0, 0, 0, 0, 0, 0, Fixed::ONE.to_bits()];
    w.extend(fading.clone());
    w.extend(tail.clone());
    assert_eq!(animator.restore(&graph, &pack(&w)), bad);
    // The same, with every part valid, is accepted.
    fading[0] = 1;
    let mut w = words.clone();
    w[12] = 1;
    let tail = w.split_off(13);
    w.extend(fading);
    let mut tail = tail;
    tail[0] |= 1;
    tail[2] = Fixed::ONE.to_bits();
    w.extend(tail);
    assert_eq!(animator.restore(&graph, &pack(&w)), Ok(()));
    assert!(animator.in_transition(&graph, 0));
    assert_eq!(animator.transition_source(&graph, 0), Some(two));
    let _ = one;
}

/// Two clips of different speed, blended along one parameter, in a state
/// with the given loop mode and speed.
fn blend_state(mode: LoopMode, speed: Fixed, sync: bool) -> (Graph, [Clip; 2], Animator) {
    let clips = [slide("slow", 2, 2), slide("fast", 1, 2)];
    let mut b = GraphBuilder::new();
    let p = b.number("p", Fixed::HALF);
    let m = b.machine();
    let marks = SyncTrack::new(&[Fixed::ZERO, Fixed::HALF]).unwrap();
    let mut desc = StateDesc::new(
        "mix",
        Motion::Blend1D {
            param: p,
            space: BlendSpace1D::new(&[Fixed::ZERO, Fixed::ONE]).unwrap(),
            clips: vec![0, 1],
            sync: if sync {
                vec![Some(marks.clone()), Some(marks)]
            } else {
                vec![]
            },
        },
    );
    desc.loop_mode = mode;
    desc.speed = speed;
    b.state(m, desc).unwrap();
    b.layer(base_layer(m));
    let graph = b.build(&clips).unwrap();
    let animator = Animator::new(&graph);
    (graph, clips, animator)
}

#[test]
fn blended_states_clamp_or_bounce_their_clips() {
    // Cycle length is the mean of 2 s and 1 s: 1.5 s. Two seconds in, a
    // clamped blend holds the end and a bouncing one is a third of the way back.
    let at_two = |mode| {
        let (graph, clips, mut a) = blend_state(mode, Fixed::ONE, false);
        a.update(&graph, &clips, Fixed::TWO);
        pose_x(&graph, &clips, &a)
    };
    assert_eq!(at_two(LoopMode::Clamp), Fixed::TWO);
    let bounced = at_two(LoopMode::PingPong);
    assert!(bounced > Fixed::ONE && bounced < fx(3, 2), "{bounced:?}");
}

#[test]
fn synchronised_blends_play_backwards_across_the_loop_point() {
    let (graph, clips, mut a) = blend_state(LoopMode::Loop, -Fixed::ONE, true);
    let mut fired = 0;
    for _ in 0..30 {
        fired += a.update(&graph, &clips, fx(1, 20)).len();
    }
    assert_eq!(fired, 0);
    // Backwards from the start wraps to the end of the cycle and keeps going.
    let t = a.state_time(&graph, 0);
    assert!(t < Fixed::ZERO, "{t:?}");
    let x = pose_x(&graph, &clips, &a);
    assert!(x >= Fixed::ZERO && x <= Fixed::TWO);
}

#[test]
fn an_exit_time_already_passed_on_the_first_tick_takes_the_transition() {
    let clips = [slide("a", 1, 1)];
    let mut b = GraphBuilder::new();
    let m = b.machine();
    let first = b
        .state(m, StateDesc::new("first", Motion::Clip(0)))
        .unwrap();
    let next = b.state(m, StateDesc::new("next", Motion::Empty)).unwrap();
    b.transition(
        m,
        first,
        next,
        TransitionDesc::at_exit(Fixed::HALF, Fixed::ZERO),
    )
    .unwrap();
    b.layer(base_layer(m));
    let graph = b.build(&clips).unwrap();
    let mut a = Animator::new(&graph);
    a.update(&graph, &clips, fx(3, 4));
    assert_eq!(a.current_state(&graph, 0), Some(next));
}

#[test]
fn curves_of_a_state_with_nothing_to_play_are_zero() {
    let clips = [slide("a", 1, 1)];
    let mut b = GraphBuilder::new();
    let m = b.machine();
    b.state(m, StateDesc::new("idle", Motion::Empty)).unwrap();
    b.layer(base_layer(m));
    let graph = b.build(&clips).unwrap();
    let a = Animator::new(&graph);
    assert_eq!(a.curve(&graph, &clips, 0, "anything"), Fixed::ZERO);
}

#[test]
fn ordered_interruptions_only_yield_to_earlier_transitions() {
    let clips = [slide("a", 1, 1)];
    let build = |from_any: bool| {
        let mut b = GraphBuilder::new();
        let go = b.flag("go", false);
        let early = b.flag("early", false);
        let late = b.flag("late", false);
        let m = b.machine();
        let idle = b.state(m, StateDesc::new("idle", Motion::Empty)).unwrap();
        let slow = b.state(m, StateDesc::new("slow", Motion::Empty)).unwrap();
        let by_early = b.state(m, StateDesc::new("early", Motion::Empty)).unwrap();
        let by_late = b.state(m, StateDesc::new("late", Motion::Empty)).unwrap();
        let long = TransitionDesc {
            interruption: Interruption::Source,
            ordered_interruption: true,
            ..TransitionDesc::when(&[Condition::IsTrue(go)], Fixed::from_int(10))
        };
        let quick = |flag| TransitionDesc::when(&[Condition::IsTrue(flag)], Fixed::ONE);
        if from_any {
            b.any_transition(m, slow, long).unwrap();
        } else {
            b.transition(m, idle, by_early, quick(early)).unwrap();
            b.transition(m, idle, slow, long).unwrap();
        }
        b.transition(m, idle, by_late, quick(late)).unwrap();
        b.layer(base_layer(m));
        (
            b.build(&clips).unwrap(),
            go,
            early,
            late,
            [slow, by_early, by_late],
        )
    };
    let dt = fx(1, 10);

    // A state transition is taken second: only the one listed before it
    // may cut in, and the one after it may not.
    let (graph, go, early, late, [slow, by_early, by_late]) = build(false);
    let mut a = Animator::new(&graph);
    a.set_flag(go, true);
    a.update(&graph, &clips, dt);
    a.set_flag(go, false);
    assert_eq!(a.current_state(&graph, 0), Some(slow));
    a.set_flag(late, true);
    a.update(&graph, &clips, dt);
    assert_eq!(a.current_state(&graph, 0), Some(slow));
    a.set_flag(early, true);
    a.update(&graph, &clips, dt);
    assert_eq!(a.current_state(&graph, 0), Some(by_early));
    assert_ne!(a.current_state(&graph, 0), Some(by_late));

    // Begun from any state, it outranks every state transition.
    let (graph, go, _, late, [slow, ..]) = build(true);
    let mut a = Animator::new(&graph);
    a.set_flag(go, true);
    a.update(&graph, &clips, dt);
    assert_eq!(a.current_state(&graph, 0), Some(slow));
    a.set_flag(late, true);
    a.update(&graph, &clips, dt);
    assert_eq!(a.current_state(&graph, 0), Some(slow));
}

#[test]
fn quick_succession_of_interruptions_keeps_only_the_eight_strongest_fades() {
    let clips: Vec<Clip> = (0..12).map(|i| hold_x(&format!("c{i}"), i)).collect();
    let mut b = GraphBuilder::new();
    let m = b.machine();
    let states: Vec<StateId> = (0..12)
        .map(|i| {
            b.state(
                m,
                StateDesc::new(&format!("s{i}"), Motion::Clip(usize::try_from(i).unwrap())),
            )
            .unwrap()
        })
        .collect();
    for pair in states.windows(2) {
        b.transition(
            m,
            pair[0],
            pair[1],
            TransitionDesc {
                interruption: Interruption::Destination,
                curve: FadeCurve::Linear,
                ..TransitionDesc::when(&[], Fixed::from_int(100))
            },
        )
        .unwrap();
    }
    b.layer(base_layer(m));
    let graph = b.build(&clips).unwrap();
    let mut a = Animator::new(&graph);
    for _ in 0..11 {
        a.update(&graph, &clips, fx(1, 10));
    }
    assert_eq!(a.current_state(&graph, 0), Some(states[11]));
    assert!(a.in_transition(&graph, 0));
    assert_eq!(a.transition_source(&graph, 0), Some(states[10]));
    // Every state is held at its own x, so a convex mix stays inside them.
    let x = pose_x(&graph, &clips, &a);
    assert!(x >= Fixed::ZERO && x <= Fixed::from_int(11), "{x:?}");
    let mut bytes = Vec::new();
    a.snapshot(&mut bytes);
    let mut restored = Animator::new(&graph);
    restored.restore(&graph, &bytes).unwrap();
    assert_eq!(pose_x(&graph, &clips, &restored), x);
}

#[test]
fn a_two_bone_limb_with_a_zero_length_bone_is_refused() {
    let s = arm3();
    let mut pose = Pose::from_rest(&s);
    let mut model = model_of(&s, &pose);
    let ik = TwoBoneIk::new(0, 1, 2, v3(1, 0, 0));
    assert!(!two_bone_ik(&s, &mut pose, &mut model, &ik));
    assert_eq!(pose, Pose::from_rest(&s));
}

#[test]
fn weighing_with_no_room_for_weights_is_harmless() {
    use renew_fixed::Vec2;
    let space = BlendSpace2D::new(
        &[Vec2::ZERO, Vec2::new(Fixed::ONE, Fixed::ZERO)],
        BlendSpace2DMode::Cartesian,
    )
    .unwrap();
    space.weights(Vec2::ZERO, &mut []);
    // A parameter beyond the range the space can express still names the
    // sample nearest to it.
    let far = Vec2::new(Fixed::from_bits(i64::MAX), Fixed::from_bits(i64::MIN));
    let mut w = [Fixed::ZERO; 2];
    space.weights(far, &mut w);
    assert_eq!(w[1], Fixed::ONE);
}
