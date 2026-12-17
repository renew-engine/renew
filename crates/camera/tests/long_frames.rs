//! Every rig and smoother advanced by one long frame — from a
//! millisecond to ten seconds — after its goal has changed. A long
//! frame (a hitch, a load, the window regaining focus) may close more
//! or less of the gap, but it may never carry the camera further from
//! where it is settling than it already was, and never off to infinity.

use renew_camera::{
    Camera2d, Camera2dConfig, DollyConfig, DollyInput, DollyPath, DollyRig, FirstPersonConfig,
    FirstPersonInput, FirstPersonRig, FlyConfig, FlyInput, FlyRig, FollowConfig, FollowRig,
    FollowTarget, FovKick, HeadBob, LookAt, OrbitConfig, OrbitInput, OrbitRig, ShoulderConfig,
    ShoulderInput, ShoulderRig, SphereCast, TopDownConfig, TopDownInput, TopDownRig,
};
use renew_math::{Vec2, Vec3};

/// Frame lengths from a millisecond to ten seconds.
const STEPS: [f32; 9] = [0.001, 0.004, 0.016, 0.05, 0.1, 0.25, 1.0, 3.0, 10.0];

/// A rig behind a closure: `advance(dt, changed)` steps it with the
/// goal in its first (`false`) or second (`true`) state and returns a
/// point that stands for what it shows.
type Advance = Box<dyn FnMut(f32, bool) -> Vec3>;

/// Settles a rig on its first goal, switches to the second, takes one
/// step of each length in [`STEPS`], and checks that the step lands no
/// further from the settled answer than it started.
fn never_overshoots(name: &str, make: impl Fn() -> Advance) {
    let mut reference = make();
    for _ in 0..240 {
        reference(1.0 / 60.0, false);
    }
    let mut settled = Vec3::ZERO;
    for _ in 0..2400 {
        settled = reference(1.0 / 60.0, true);
    }
    for dt in STEPS {
        let mut rig = make();
        for _ in 0..240 {
            rig(1.0 / 60.0, false);
        }
        let before = (rig(0.0, true) - settled).length();
        let landed = rig(dt, true);
        assert!(landed.is_finite(), "{name}: dt {dt} gave {landed:?}");
        let after = (landed - settled).length();
        assert!(
            after <= before * 1.001 + 1.0e-4,
            "{name}: one step of {dt} s moved from {before} to {after} away from rest"
        );
    }
}

fn level_target(position: Vec3, forward: Vec3, velocity: Vec3) -> FollowTarget {
    FollowTarget {
        position,
        forward,
        velocity,
    }
}

#[test]
#[allow(
    clippy::too_many_lines,
    reason = "one short scenario per rig, kept side by side"
)]
fn one_long_frame_never_throws_a_rig_past_where_it_is_settling() {
    never_overshoots("orbit zoom", || {
        let mut rig = OrbitRig::new(Vec3::ZERO, 0.3, 0.2, 10.0, OrbitConfig::default());
        let mut zoomed = false;
        Box::new(move |dt, changed| {
            let zoom = if changed && !zoomed {
                zoomed = true;
                5.0
            } else {
                0.0
            };
            rig.update(
                dt,
                &OrbitInput {
                    zoom,
                    ..OrbitInput::default()
                },
            )
            .eye
        })
    });
    never_overshoots("orbit coast", || {
        let mut rig = OrbitRig::new(Vec3::ZERO, 0.3, 0.2, 10.0, OrbitConfig::default());
        let mut frame = 0;
        Box::new(move |dt, released| {
            frame += 1;
            let rotate = if !released && frame > 230 {
                Vec2::new(0.02, 0.01)
            } else {
                Vec2::ZERO
            };
            rig.update(
                dt,
                &OrbitInput {
                    rotate,
                    engaged: !released,
                    ..OrbitInput::default()
                },
            )
            .eye
        })
    });
    never_overshoots("follow turn", || {
        let mut rig = FollowRig::new(FollowConfig::default());
        Box::new(move |dt, turned| {
            let forward = if turned {
                Vec3::new(1.0, 0.0, 0.0)
            } else {
                Vec3::new(0.0, 0.0, 1.0)
            };
            rig.update(dt, &level_target(Vec3::ZERO, forward, Vec3::ZERO))
                .eye
        })
    });
    never_overshoots("follow speed", || {
        let mut rig = FollowRig::new(FollowConfig::default());
        Box::new(move |dt, moving| {
            let velocity = if moving {
                Vec3::new(0.0, 0.0, 30.0)
            } else {
                Vec3::ZERO
            };
            rig.update(
                dt,
                &level_target(Vec3::ZERO, Vec3::new(0.0, 0.0, 1.0), velocity),
            )
            .eye
        })
    });
    never_overshoots("shoulder pivot", || {
        let mut rig = ShoulderRig::new(0.0, ShoulderConfig::default());
        Box::new(move |dt, moved| {
            let position = if moved {
                Vec3::new(2.0, 1.0, 1.0)
            } else {
                Vec3::ZERO
            };
            rig.update_free(
                dt,
                &ShoulderInput {
                    position,
                    ..ShoulderInput::default()
                },
            )
            .eye
        })
    });
    never_overshoots("shoulder wall", || {
        let mut rig = ShoulderRig::new(0.0, ShoulderConfig::default());
        Box::new(move |dt, walled| {
            rig.update(dt, &ShoulderInput::default(), |cast: &SphereCast| {
                walled.then_some(cast.max_distance * 0.3)
            })
            .eye
        })
    });
    never_overshoots("first person crouch", || {
        let mut rig = FirstPersonRig::new(
            0.0,
            FirstPersonConfig {
                bob: HeadBob::NONE,
                ..FirstPersonConfig::default()
            },
        );
        let standing = rig.config.eye_height;
        Box::new(move |dt, crouched| {
            rig.config.eye_height = if crouched { standing * 0.5 } else { standing };
            rig.update(
                dt,
                &FirstPersonInput {
                    grounded: true,
                    ..FirstPersonInput::default()
                },
            )
            .eye
        })
    });
    never_overshoots("top-down follow", || {
        let mut rig = TopDownRig::new(Vec3::ZERO, 0.0, 0.9, 20.0, TopDownConfig::default());
        Box::new(move |dt, moved| {
            let follow = Some(if moved {
                Vec3::new(5.0, 0.0, 3.0)
            } else {
                Vec3::ZERO
            });
            rig.update(
                dt,
                &TopDownInput {
                    follow,
                    viewport: Vec2::new(800.0, 600.0),
                    ..TopDownInput::default()
                },
            )
            .eye
        })
    });
    never_overshoots("top-down zoom", || {
        let mut rig = TopDownRig::new(Vec3::ZERO, 0.0, 0.9, 20.0, TopDownConfig::default());
        let mut zoomed = false;
        Box::new(move |dt, changed| {
            let zoom = if changed && !zoomed {
                zoomed = true;
                4.0
            } else {
                0.0
            };
            rig.update(
                dt,
                &TopDownInput {
                    zoom,
                    viewport: Vec2::new(800.0, 600.0),
                    ..TopDownInput::default()
                },
            )
            .eye
        })
    });
    never_overshoots("2D", || {
        let mut camera = Camera2d::new(Vec2::ZERO, Camera2dConfig::default());
        Box::new(move |dt, moved| {
            let subject = if moved {
                Vec2::new(30.0, -20.0)
            } else {
                Vec2::ZERO
            };
            let at = camera.update(dt, subject);
            Vec3::new(at.x, at.y, 0.0)
        })
    });
    never_overshoots("dolly track", || {
        let path = DollyPath::through(
            &[
                Vec3::ZERO,
                Vec3::new(10.0, 0.0, 0.0),
                Vec3::new(20.0, 0.0, 10.0),
            ],
            16,
            false,
        );
        let mut rig = DollyRig::new(0.0, DollyConfig::default());
        Box::new(move |dt, moved| {
            let subject = if moved {
                Vec3::new(15.0, 0.0, 5.0)
            } else {
                Vec3::new(1.0, 0.0, 1.0)
            };
            let view = rig.update(
                dt,
                &path,
                &DollyInput {
                    track: Some(subject),
                    look_at: Some(subject),
                    ..DollyInput::default()
                },
            );
            view.eye + (view.target - view.eye).normalize()
        })
    });
    never_overshoots("fly glide", || {
        let mut rig = FlyRig::new(Vec3::ZERO, 0.0, 0.0, FlyConfig::default());
        Box::new(move |dt, released| {
            let movement = if released {
                Vec3::ZERO
            } else {
                Vec3::new(0.0, 0.0, 1.0)
            };
            rig.update(
                dt,
                &FlyInput {
                    movement,
                    ..FlyInput::default()
                },
            )
            .eye
        })
    });
    never_overshoots("look-at", || {
        let mut look = LookAt::new(0.3);
        Box::new(move |dt, moved| {
            let subject = if moved {
                Vec3::new(10.0, 3.0, 2.0)
            } else {
                Vec3::new(0.0, 0.0, 10.0)
            };
            let view = look.update(dt, Vec3::ZERO, subject);
            (view.target - view.eye).normalize()
        })
    });
}

#[test]
fn one_long_frame_of_a_fov_kick_lands_where_many_short_ones_do() {
    for dt in STEPS {
        let mut coarse = FovKick::default();
        coarse.kick(0.3);
        let mut fine = coarse;
        coarse.update(dt);
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "a small positive whole number of slices"
        )]
        let slices = (dt / 0.001).round() as u32;
        for _ in 0..slices {
            fine.update(0.001);
        }
        assert!(
            (coarse.value() - fine.value()).abs() < 1.0e-3,
            "dt {dt}: {} against {}",
            coarse.value(),
            fine.value()
        );
        assert!(coarse.value().abs() <= 0.3);
    }
}
