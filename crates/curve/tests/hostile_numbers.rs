//! Every stateful tool and evaluator fed numbers no sane caller would
//! pass — zero, negative, huge, infinite and not-a-number time steps
//! and parameters. The results need not mean anything; nothing may
//! panic, overflow or hang.

use renew_curve::{
    Basis, Cooldown, Curve, CurveCursor, Distance, Ease, Fractal, Gradient, Key, MinMaxCurve,
    Noise, Repeat, SecondOrder, Sequence, Shake, Span, Spring, SpringQuat, StepPosition, TimeScale,
    Timeline, Timer, Tween, Wrap, ease, smooth_damp, smooth_damp_angle, smooth_damp_vec3,
};
use renew_math::{Quat, Vec3};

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

fn tweens_and_time(dt: f32, x: f32) {
    let mut tween = Tween::new(x, 1.0f32, dt)
        .with_delay(x)
        .with_repeat(Repeat::Times(3))
        .with_yoyo(true);
    tween.update(dt);
    tween.update(x);
    let _ = (tween.value(), tween.is_finished(), tween.progress());
    tween.seek(x);
    let mut forever = Tween::new(0.0f32, 1.0, x).with_repeat(Repeat::Forever);
    forever.update(dt);
    let _ = forever.value_with(|t| t * x);
    let mut sequence = Sequence::new(x)
        .then(1.0, dt, Ease::BackOut)
        .wait(x)
        .with_repeat(Repeat::Forever);
    sequence.update(dt);
    let _ = sequence.value();

    let mut timeline = Timeline::new();
    let clip = timeline.append(Span::new(x).with_delay(dt));
    timeline.join(Span::new(dt).with_repeat(Repeat::Forever));
    timeline.insert(x, Span::new(1.0));
    timeline.insert_marker(dt, 1);
    timeline.add_label("label");
    timeline.append_staggered(3, Span::new(dt), x);
    timeline.repeat = Repeat::Forever;
    timeline.speed = x;
    timeline.update(dt, |_| {});
    timeline.update(1.0, |_| {});
    timeline.seek(x);
    let _ = (timeline.progress(clip), timeline.state(clip));

    let mut timer = Timer::repeating(x);
    timer.tick(dt);
    let mut timer = Timer::once(dt);
    timer.tick(x);
    let _ = timer.fraction();
    let mut cooldown = Cooldown::with_charges(x, 3);
    cooldown.try_use();
    cooldown.tick(dt);
    let _ = cooldown.fraction();
    let mut scale = TimeScale::new();
    let layer = scale.push(x, dt);
    scale.hit_stop(dt, x, dt);
    scale.update(dt);
    scale.set(layer, dt, x);
    scale.update(x);
    scale.release(layer, x);
    scale.update(dt);
}

fn springs(dt: f32, x: f32) {
    let mut spring = Spring::new(vector(x), x, dt);
    spring.target = vector(1.0);
    spring.update(dt);
    spring.impulse(vector(x));
    spring.update(x);
    let _ = spring.is_settled(1.0e-3);
    let mut rotation = SpringQuat::new(Quat::IDENTITY, x, dt);
    rotation.impulse(vector(x));
    rotation.update(dt);
    let mut second = SecondOrder::new(x, dt, x, 0.0f32);
    second.update(dt, x);
    second.update(x, 1.0);
    let mut velocity = x;
    let _ = smooth_damp(x, 1.0, &mut velocity, dt, x, dt);
    let _ = smooth_damp_angle(x, dt, &mut velocity, x, f32::INFINITY, dt);
    let mut velocity = vector(x);
    let _ = smooth_damp_vec3(vector(dt), vector(x), &mut velocity, dt, x, dt);
    let mut shake = Shake::new(1);
    shake.add_trauma(x);
    shake.kick(vector(x));
    shake.kick_rotation(vector(dt));
    shake.frequency = x;
    shake.decay = dt;
    shake.update(dt);
    shake.update(x);
    let _ = shake.is_idle();
}

fn curves(dt: f32, x: f32) {
    let curve = Curve::from_keys(vec![
        Key::new(x, dt),
        Key::clamped(dt, x),
        Key::with_tangents(1.0, 2.0, x, dt).with_weights(x, dt),
        Key::linear(2.0, x),
    ])
    .with_wrap(Wrap::PingPong, Wrap::Loop);
    let mut cursor = CurveCursor::default();
    let _ = (
        curve.sample(x),
        curve.sample(dt),
        curve.sample_with(&mut cursor, x),
        curve.sample_derivative(dt),
    );
    let _ = Curve::<f32>::from_data(&curve.to_data());
    let _ = Curve::<f32>::from_data(&[x, dt, x, dt, x]);
    let rotations = Curve::from_keys(vec![
        Key::new(0.0, Quat::new(x, dt, 0.0, 1.0)),
        Key::new(1.0, Quat::IDENTITY),
    ]);
    let _ = rotations.sample(x);
    let gradient = Gradient::from_rgba(&[(x, [x, dt, 0.0, 1.0]), (dt, [0.0; 4]), (0.5, [1.0; 4])]);
    let _ = (gradient.sample(x), gradient.sample(dt));
    let _ = Gradient::from_data(&gradient.to_data());
    let _ = Gradient::from_data(&[x, dt, x]);
    let between = MinMaxCurve::BetweenCurves {
        min: curve.clone(),
        max: curve,
        scale: x,
    };
    let _ = between.evaluate(dt, x);
    let _ = MinMaxCurve::from_data(&[x, dt]);
    for shape in [
        Ease::ElasticInOut,
        Ease::BounceIn,
        Ease::CubicBezier(x, dt, x, dt),
        Ease::Steps(0, StepPosition::None),
        Ease::Steps(u32::MAX, StepPosition::Both),
        Ease::ExpoInOut,
        Ease::BackInOut,
        Ease::CircInOut,
    ] {
        let _ = shape.apply(x);
        let _ = Ease::from_data(&shape.to_data());
    }
    let _ = ease::elastic_out_with(x, dt, x);
    let _ = ease::back_in_out_with(x, dt);
}

fn noise(dt: f32, x: f32) {
    let noise = Noise::new(x.to_bits());
    let fractal = Fractal {
        octaves: u32::MAX,
        lacunarity: x,
        gain: dt,
    };
    let _ = (
        noise.value4(x, dt, x, dt),
        noise.perlin4(x, dt, x, dt),
        noise.simplex4(x, dt, x, dt),
        noise.simplex3(x, dt, x),
        noise.simplex2(x, dt),
        noise.simplex2_tiled(x, dt, x, dt),
        noise.perlin3_tiled(x, dt, x, [3, 0, 9]),
    );
    let _ = (
        noise.cellular3(x, dt, x, dt, Distance::Chebyshev),
        noise.cellular2_tiled(x, dt, [0, u32::MAX], x, Distance::Euclidean),
        noise.fbm3(Basis::Simplex, x, dt, x, &fractal),
        noise.fbm2_tiled(Basis::Value, x, dt, [0, 7], &fractal),
        noise.ridged2(Basis::Perlin, x, dt, &fractal),
        noise.warp3(Basis::Value, vector(x), dt, &fractal),
        noise.curl2(x, dt, &Fractal::octaves(2)),
        noise.curl3(vector(x), &Fractal::octaves(2)),
    );
}

#[test]
fn hostile_numbers_never_panic() {
    for dt in HOSTILE {
        for x in HOSTILE {
            tweens_and_time(dt, x);
            springs(dt, x);
            curves(dt, x);
            noise(dt, x);
        }
    }
}
