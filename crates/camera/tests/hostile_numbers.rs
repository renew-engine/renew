//! Every rig and helper fed numbers no sane caller would pass — zero,
//! negative, huge, infinite and not-a-number time steps, positions and
//! configuration. The pictures need not mean anything; nothing may
//! panic, overflow or hang.

use renew_camera::{
    BlendRule, Camera2d, Camera2dConfig, Director, DollyConfig, DollyInput, DollyPath, DollyRig,
    FirstPersonConfig, FirstPersonInput, FirstPersonRig, FlyConfig, FlyInput, FlyRig, FollowConfig,
    FollowRig, FollowTarget, FovKick, LookAt, OrbitConfig, OrbitInput, OrbitRig, ShadowFit, Shot,
    ShotMixer, ShoulderConfig, ShoulderInput, ShoulderRig, TopDownConfig, TopDownInput, TopDownRig,
    View, cascade_splits, fit_cascade, fit_cascades, fit_distance, fov_y_for_aspect, frame_points,
    keep_in_view, letterbox, split_screen,
};
use renew_math::{Rect, Vec2, Vec3};

const HOSTILE: [f32; 10] = [
    0.0,
    -1.0,
    1.0e-9,
    1.0e3,
    1.0e30,
    f32::NAN,
    f32::INFINITY,
    f32::NEG_INFINITY,
    -0.0,
    0.016,
];

fn vector(a: f32) -> Vec3 {
    Vec3::new(a, -a, a * 0.5)
}

fn three_dimensional_rigs(dt: f32, x: f32) {
    let mut orbit = OrbitRig::new(vector(x), x, dt, x, OrbitConfig::default());
    orbit.update(
        dt,
        &OrbitInput {
            rotate: Vec2::new(x, dt),
            zoom: x,
            pan: Vec2::new(dt, x),
            engaged: x > dt,
        },
    );
    orbit.update(x, &OrbitInput::default());
    orbit.frame(vector(dt), x);

    let mut follow = FollowRig::new(FollowConfig {
        slope_follow: 1.0,
        slope_limit: x,
        full_speed: dt,
        teleport_distance: x,
        dodge_rise: dt,
        dodge_pull: x,
        min_apparent_share: 0.7,
        scale: x,
        pull_floor: dt,
        pull_ceiling: x,
        ..FollowConfig::default()
    });
    let target = FollowTarget {
        position: vector(x),
        forward: vector(dt),
        velocity: vector(x),
    };
    follow.update(dt, &target);
    follow.update_with_occlusion(x, &target, |from, to| from.x > to.x);
    follow.update_with_occlusion(dt, &target, |_, _| true);

    let mut shoulder = ShoulderRig::new(
        x,
        ShoulderConfig {
            pitch_min: x,
            pitch_max: dt,
            min_distance: x,
            ..ShoulderConfig::default()
        },
    );
    let input = ShoulderInput {
        position: vector(x),
        look: Vec2::new(dt, x),
        fov_offset: x,
        distance_offset: dt,
    };
    shoulder.update(dt, &input, |sweep| Some(sweep.max_distance * 0.3));
    shoulder.update(x, &input, |_| Some(x));
    shoulder.update_free(dt, &input);
    shoulder.attend(dt, vector(x), x, dt, x);
    shoulder.look_along(vector(x));

    let mut first_person = FirstPersonRig::new(
        x,
        FirstPersonConfig {
            pitch_limit: dt,
            ..FirstPersonConfig::default()
        },
    );
    first_person.update(
        dt,
        &FirstPersonInput {
            position: vector(x),
            look: Vec2::new(x, dt),
            speed: x,
            grounded: true,
        },
    );
    first_person.update(x, &FirstPersonInput::default());

    let mut fly = FlyRig::new(vector(x), x, dt, FlyConfig::default());
    fly.update(
        dt,
        &FlyInput {
            movement: vector(x),
            look: Vec2::new(x, dt),
            boost: true,
            speed_steps: x,
        },
    );

    let path = DollyPath::through(&[vector(x), vector(dt), vector(1.0), vector(x)], 4, x > 0.0);
    let mut dolly = DollyRig::new(x, DollyConfig::default());
    dolly.update(
        dt,
        &path,
        &DollyInput {
            advance: x,
            track: Some(vector(dt)),
            look_at: Some(vector(x)),
        },
    );
    dolly.update(x, &path, &DollyInput::default());
    let empty = DollyPath::from_points(&[], true);
    dolly.update(dt, &empty, &DollyInput::default());
    let _ = (
        empty.position_at(x),
        empty.tangent_at(x),
        empty.closest_distance(vector(x)),
    );
}

fn flat_rigs(dt: f32, x: f32) {
    let mut top_down = TopDownRig::new(
        vector(x),
        x,
        dt,
        x,
        TopDownConfig {
            edge_margin: x,
            bounds: Some(Rect::from_xywh(x, dt, x, dt)),
            orthographic: x > 0.0,
            lift_max: x,
            distance_min: x,
            distance_max: dt,
            ..TopDownConfig::default()
        },
    );
    let input = TopDownInput {
        follow: None,
        pan: Vec2::new(x, dt),
        cursor: Some(Vec2::new(dt, x)),
        viewport: Vec2::new(x, dt),
        zoom: x,
        rotate: dt,
        tilt: x,
    };
    top_down.update(dt, &input);
    top_down.update_with_occlusion(x, &input, |_, _| true);
    top_down.cut(vector(dt));
    top_down.update_with_occlusion(dt, &input, |_, _| true);
    let _ = top_down.ground_under(Vec2::new(x, dt), Vec2::new(dt, x));
    let _ = top_down.orthographic(x, dt, x);

    let mut flat = Camera2d::new(
        Vec2::new(x, dt),
        Camera2dConfig {
            look_ahead: x,
            pixels_per_unit: Some(dt),
            bounds: Some(Rect::from_xywh(x, dt, x, dt)),
            zoom_min: x,
            zoom_max: dt,
            ..Camera2dConfig::default()
        },
    );
    flat.update(dt, Vec2::new(x, dt));
    flat.zoom_by(x);
    flat.update(x, Vec2::new(dt, x));
    let _ = (
        flat.matrix(),
        flat.parallax_offset(Vec2::new(x, dt)),
        flat.screen_to_world(Vec2::new(x, dt), Vec2::new(dt, x)),
        flat.zoom_to_fit(Rect::from_xywh(x, dt, x, dt), dt),
    );
}

fn shots_and_projection(dt: f32, x: f32) {
    let view = View::look_at(vector(x), vector(dt));
    let shot = Shot {
        view,
        roll: x,
        fov_y: dt,
    };
    let other = Shot::new(View::look_at(vector(dt), vector(x)), x);
    let _ = (
        shot.matrix(),
        shot.shaken(vector(x), vector(dt)),
        Shot::blend(shot, other, dt),
        shot.view_projection(x, dt, x),
    );
    let lens = shot.with_lens(x, dt, x);
    let _ = (
        lens.world_to_screen(Rect::from_xywh(x, dt, x, dt), vector(x)),
        lens.screen_to_ray(Rect::from_xywh(dt, x, dt, x), Vec2::new(x, dt)),
        lens.frustum(),
        lens.frustum_corners(dt, x),
    );
    let mut mixer = ShotMixer::new();
    mixer.update(dt, shot);
    mixer.blend(x, |t| t * t);
    mixer.update(dt, other);
    mixer.update(x, shot);
    let mut director = Director::new(x);
    director.add_rule(BlendRule {
        from: None,
        to: Some(2),
        duration: dt,
        ease: |t| 1.0 / t,
    });
    assert!(director.update(dt).is_none());
    director.submit(1, 0, shot);
    director.update(dt);
    director.submit(1, i32::MIN, shot);
    director.submit(2, i32::MAX, other);
    director.update(x);
    director.update(dt);
    let mut aim = LookAt::new(x);
    aim.max_speed = dt;
    aim.dead_angle = x;
    aim.update(dt, vector(x), vector(dt));
    aim.update(x, vector(dt), vector(x));
    aim.update_framed(dt, vector(x), vector(dt), Vec2::new(x, dt), x, dt);
    let mut kick = FovKick::new(x, dt);
    kick.limit = x;
    kick.kick(x);
    kick.update(dt);

    let camera = shot.camera(x, dt, x);
    let viewport = Rect::from_xywh(x, dt, x, dt);
    let _ = (
        camera.world_to_screen(viewport, vector(x)),
        camera.screen_to_ray(viewport, Vec2::new(x, dt)),
        camera.frustum(),
        camera.frustum_corners(x, dt),
        camera.projected_size(x, dt, x),
    );
    let _ = keep_in_view(
        view,
        x,
        dt,
        &[vector(x), vector(dt), vector(1.0)],
        Vec2::new(x, dt),
    );
    let _ = (
        frame_points(&[vector(x), vector(dt)], x, dt, x),
        fit_distance(x, dt, x),
        split_screen(viewport, usize::MAX, 3, x),
        letterbox(viewport, x),
        fov_y_for_aspect(x, dt, x),
    );
    let mut splits = [0.0f32; 4];
    cascade_splits(x, dt, x, &mut splits);
    let mut cascades = [fit_cascade(&camera, x, dt, vector(x), 0, ShadowFit::Stable, x); 4];
    let _ = fit_cascades(
        &camera,
        &splits,
        vector(dt),
        1024,
        ShadowFit::Tight,
        dt,
        &mut cascades,
    );
}

#[test]
fn hostile_numbers_never_panic() {
    for dt in HOSTILE {
        for x in HOSTILE {
            three_dimensional_rigs(dt, x);
            flat_rigs(dt, x);
            shots_and_projection(dt, x);
        }
    }
}
