//! Pitch limits configured beyond straight up or down. Every rig stops
//! its line of sight just short of the pole; the angle it keeps must
//! stop there too, or input on the way back is swallowed.

use core::f32::consts::{FRAC_PI_2, PI};

use renew_camera::{
    FirstPersonConfig, FirstPersonInput, FirstPersonRig, FlyConfig, FlyInput, FlyRig, OrbitConfig,
    OrbitInput, OrbitRig, ShoulderConfig, ShoulderInput, ShoulderRig, View,
};
use renew_math::{Vec2, Vec3};

/// How far above the horizon a view looks, radians.
fn elevation(view: &View) -> f32 {
    let forward = (view.target - view.eye).normalize();
    forward.y.clamp(-1.0, 1.0).asin()
}

/// N4: after looking far past the pole, one radian back down moves the
/// view one radian down.
#[test]
fn input_back_from_a_limit_beyond_the_pole_answers_at_once() {
    let look = |y: f32| Vec2::new(0.0, y);
    let mut first = FirstPersonRig::new(
        0.0,
        FirstPersonConfig {
            pitch_limit: PI,
            ..FirstPersonConfig::default()
        },
    );
    let mut fly = FlyRig::new(
        Vec3::ZERO,
        0.0,
        0.0,
        FlyConfig {
            pitch_limit: PI,
            ..FlyConfig::default()
        },
    );
    let mut orbit = OrbitRig::new(
        Vec3::ZERO,
        0.0,
        0.0,
        5.0,
        OrbitConfig {
            pitch_min: -3.0,
            pitch_max: 3.0,
            inertia: 0.0,
            ..OrbitConfig::default()
        },
    );
    let mut shoulder = ShoulderRig::new(
        0.0,
        ShoulderConfig {
            pitch_min: -PI,
            pitch_max: PI,
            ..ShoulderConfig::default()
        },
    );
    let mut views: Vec<Box<dyn FnMut(f32) -> View>> = vec![
        Box::new(move |y| {
            first.update(
                0.016,
                &FirstPersonInput {
                    look: look(y),
                    ..FirstPersonInput::default()
                },
            )
        }),
        Box::new(move |y| {
            fly.update(
                0.016,
                &FlyInput {
                    look: look(y),
                    ..FlyInput::default()
                },
            )
        }),
        Box::new(move |y| {
            orbit.update(
                0.016,
                &OrbitInput {
                    rotate: look(y),
                    engaged: true,
                    ..OrbitInput::default()
                },
            )
        }),
        Box::new(move |y| {
            shoulder.update_free(
                0.016,
                &ShoulderInput {
                    look: look(y),
                    ..ShoulderInput::default()
                },
            )
        }),
    ];
    for (rig, advance) in views.iter_mut().enumerate() {
        for direction in [1.0f32, -1.0] {
            let at_limit = elevation(&advance(3.0 * direction));
            assert!(at_limit.abs() > FRAC_PI_2 - 0.01, "rig {rig}: {at_limit}");
            let back = elevation(&advance(-direction));
            let moved = (at_limit - back) * direction;
            assert!(
                (moved - 1.0).abs() < 0.01,
                "rig {rig}, direction {direction}: moved {moved}"
            );
            advance(-2.0 * direction);
        }
    }
}
