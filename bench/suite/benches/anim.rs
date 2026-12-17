//! Skeletal animation timings: one tick for a crowd of characters, each
//! sampling two looping clips, blending them, converting the pose to
//! model space and writing a skinning palette, all in fixed point
//! except the final `f32` palette.
//!
//! The skeleton has 60 joints in a branching tree; each clip keys every
//! joint's rotation 31 times over one second. Characters run at
//! different clip times so no two sample the same keys. One iteration
//! is one tick for the whole crowd.

#![allow(
    clippy::cast_precision_loss,
    reason = "key and joint indices below a hundred, turned into clip times and phases"
)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use renew_anim::{
    AnimError, Clip, ClipBuilder, ClipCursor, Interpolation, LoopMode, ModelPose, Pose, Skeleton,
    SkeletonBuilder, blend,
};
use renew_fixed::Fixed;

const JOINTS: usize = 60;
const KEYS: usize = 31;

/// A 60-joint tree: each joint hangs off the joint half its index, a
/// shape with long chains and many branches, like a body with fingers.
fn skeleton() -> Result<Skeleton, AnimError> {
    let mut builder = SkeletonBuilder::new();
    for joint in 0..JOINTS {
        let parent = if joint == 0 {
            None
        } else {
            Some((joint - 1) / 2)
        };
        builder.joint_f32(
            &format!("joint{joint}"),
            parent,
            [0.0, 0.1, 0.0],
            [0.0, 0.0, 0.0, 1.0],
            [1.0, 1.0, 1.0],
        )?;
    }
    builder.build()
}

/// A clip turning every joint about an axis that depends on the joint,
/// by an angle that swings `amplitude` radians either way over a second.
fn clip(name: &str, amplitude: f32) -> Result<Clip, AnimError> {
    let mut builder = ClipBuilder::new(name, JOINTS);
    let times: Vec<f32> = (0..KEYS)
        .map(|key| key as f32 / (KEYS - 1) as f32)
        .collect();
    for joint in 0..JOINTS {
        let mut values = Vec::with_capacity(KEYS * 4);
        for key in 0..KEYS {
            let phase = key as f32 / (KEYS - 1) as f32 * core::f32::consts::TAU;
            let half = (phase + joint as f32).sin() * amplitude * 0.5;
            let (sin, cos) = half.sin_cos();
            match joint % 3 {
                0 => values.extend_from_slice(&[sin, 0.0, 0.0, cos]),
                1 => values.extend_from_slice(&[0.0, sin, 0.0, cos]),
                _ => values.extend_from_slice(&[0.0, 0.0, sin, cos]),
            }
        }
        builder.rotation_f32(joint, Interpolation::Linear, &times, &values)?;
    }
    builder.build()
}

/// One character's working state.
struct Character {
    walk: Pose,
    run: Pose,
    blended: Pose,
    model: ModelPose,
    walk_cursor: ClipCursor,
    run_cursor: ClipCursor,
    time: Fixed,
}

fn anim(c: &mut Criterion) {
    let built = skeleton().and_then(|skeleton| {
        let walk = clip("walk", 0.6)?;
        let run = clip("run", 1.1)?;
        Ok((skeleton, walk, run))
    });
    assert!(built.is_ok(), "the benchmark skeleton and clips must build");
    let Ok((skeleton, walk, run)) = built else {
        return;
    };
    let mut palette = vec![[0.0_f32; 16]; JOINTS];

    for count in [100_i32, 400] {
        let mut crowd: Vec<Character> = (0..count)
            .map(|index| Character {
                walk: Pose::from_rest(&skeleton),
                run: Pose::from_rest(&skeleton),
                blended: Pose::from_rest(&skeleton),
                model: ModelPose::new(JOINTS),
                walk_cursor: ClipCursor::new(&walk),
                run_cursor: ClipCursor::new(&run),
                time: Fixed::from_ratio(index % 64, 64),
            })
            .collect();
        let dt = Fixed::from_ratio(1, 64);
        let weight = Fixed::from_ratio(3, 10);
        c.bench_function(&format!("anim_{count}_characters_{JOINTS}_joints"), |b| {
            b.iter(|| {
                for character in &mut crowd {
                    character.time += dt;
                    let at = LoopMode::Loop.wrap(character.time, walk.duration());
                    character.walk.reset_to_rest(&skeleton);
                    walk.sample(at, &mut character.walk_cursor, &mut character.walk);
                    character.run.reset_to_rest(&skeleton);
                    run.sample(at, &mut character.run_cursor, &mut character.run);
                    blend(
                        &mut character.blended,
                        &character.walk,
                        &character.run,
                        weight,
                    );
                    character.model.compute(&skeleton, &character.blended);
                    character.model.palette(&skeleton, &mut palette);
                }
                black_box(&palette);
            });
        });
    }
}

criterion_group!(benches, anim);
criterion_main!(benches);
