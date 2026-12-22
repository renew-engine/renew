//! Tyre effects driven by the car's telemetry: smoke from
//! `renew-particles` at every wheel's contact point, its rate following
//! the wheel's skid, and a dark skid mark laid on the road wherever a
//! wheel slides. Both are presentation only: they read the simulation
//! and never feed back into it.
//!
//! Smoke that repeats: given a cycle, each wheel has two smoke instances
//! that take turns. At the start of every cycle the idle one is
//! restarted with the same seed and takes over the emitting, while the
//! other's smoke lives out its last seconds. Every cycle's smoke is then
//! drawn from the same random numbers at the same moments, and a cycle
//! is longer than any puff lives, so the smoke on screen at any moment is
//! the same as one cycle later, as long as the wheels did the same.

use renew_math::{Quat, Vec3};
use renew_particles::{
    Curve, EffectInstance, Environment, MinMaxCurve, Ribbon, Seed, Wind, library, value,
};

use crate::effects::Effects;

/// What the effects need from one wheel, read from the telemetry after
/// each tick.
#[derive(Clone, Copy, Default)]
pub(crate) struct WheelContact {
    /// The tyre is on the ground.
    pub(crate) grounded: bool,
    /// Where it touches, world space.
    pub(crate) point: Vec3,
    /// The surface's normal there.
    pub(crate) normal: Vec3,
    /// How hard it slides, 0..1 (the vehicle's skid telemetry).
    pub(crate) skid: f32,
}

impl WheelContact {
    /// An airborne wheel can spin at any speed without making tyre smoke.
    fn smoke_rate(self) -> f32 {
        if !self.grounded {
            return 0.0;
        }
        let strength = ((self.skid - 0.12) / 0.55).clamp(0.0, 1.0);
        strength * strength
    }
}

/// Seconds a mark lasts in a still shot that loops.
const FLEETING_MARK: f32 = 1.4;

/// Skid below which a wheel lays nothing.
const MARK_FROM: f32 = 0.22;

/// Smoke that rolls off a spinning or sliding tyre: thicker and longer
/// lived than the library's, emitted only as fast as the wheel skids.
fn smoke() -> renew_particles::Effect {
    let mut effect = library::tyre_smoke();
    // The marks are laid by the scene, only where the tyre slides.
    effect.ribbons.clear();
    if let Some(emitter) = effect.emitters.first_mut() {
        emitter.capacity = 900;
        emitter.spawn.rate_over_time = MinMaxCurve::Constant(42.0);
        emitter.spawn.rate_over_distance = 0.0;
        emitter.shape_offset = [0.0, 0.12, 0.0];
        emitter.init.lifetime = MinMaxCurve::Between(2.2, 3.8);
        emitter.init.size = MinMaxCurve::Between(0.5, 0.85);
        emitter.init.speed = MinMaxCurve::Between(0.4, 1.6);
        emitter.init.inherit_velocity = 0.15;
        emitter.init.color = value::color_between([0.3, 0.3, 0.31, 1.0], [0.42, 0.42, 0.43, 1.0]);
        emitter.over_life.size = Some(value::over(Curve::from_points(&[
            (0.0, 0.5),
            (0.25, 1.9),
            (1.0, 5.0),
        ])));
        emitter.over_life.alpha = Some(value::over(Curve::from_points(&[
            (0.0, 0.0),
            (0.06, 0.42),
            (0.45, 0.24),
            (1.0, 0.0),
        ])));
    }
    effect
}

/// The tyre effects of one car: four smoke emitters (eight when the
/// smoke repeats) and four marks.
pub(crate) struct TyreEffects {
    /// Which wheels are laying a mark now.
    laying: [bool; 4],
    /// The period the smoke repeats with, seconds, if it does.
    cycle: Option<f32>,
    /// The cycle the smoke is in.
    epoch: i64,
    /// Where the smoke drifts.
    wind: Vec3,
}

/// The smoke instance seeds of the four wheels.
fn smoke_seed(wheel: usize) -> Seed {
    Seed::from_u64(40 + wheel as u64)
}

impl TyreEffects {
    /// Puts the emitters and ribbons into `effects`; the car's wheels
    /// own instances and ribbons 0 to 3. With `fleeting`, the smoke thins
    /// out and the marks fade within about a second and a half, so a
    /// still shot is empty again soon after the car has gone. With a
    /// `cycle` (seconds, longer than any puff lives) the smoke repeats
    /// with that period, and drifts across the skid pad's still shot,
    /// away from its camera.
    pub(crate) fn new(effects: &mut Effects, fleeting: bool, cycle: Option<f32>) -> Self {
        let mut effect = smoke();
        let mut mark = library::skid_mark();
        mark.lifetime = 60.0;
        if let Some(cycle) = cycle {
            // Round and round the same circle: thicker smoke that lives
            // well under a lap, and marks that last exactly two laps
            // without fading, so each ends where the car is now and the
            // rings stay as they are everywhere else.
            if let Some(emitter) = effect.emitters.first_mut() {
                emitter.capacity = 1000;
                emitter.spawn.rate_over_time = MinMaxCurve::Constant(64.0);
                emitter.init.lifetime = MinMaxCurve::Between(1.3, 2.2);
                emitter.init.size = MinMaxCurve::Between(0.55, 0.85);
            }
            mark.lifetime = 2.0 * cycle;
            mark.style.color_over_age =
                value::gradient_two([1.0, 1.0, 1.0, 0.5], [1.0, 1.0, 1.0, 0.5]);
        }
        if fleeting {
            if let Some(emitter) = effect.emitters.first_mut() {
                emitter.init.lifetime = MinMaxCurve::Between(0.8, 1.3);
            }
            mark.lifetime = FLEETING_MARK;
            mark.style.color_over_age =
                value::gradient_two([1.0, 1.0, 1.0, 1.0], [1.0, 1.0, 1.0, 0.0]);
        }
        mark.max_points = 1024;
        mark.width = 0.27;
        mark.min_vertex_distance = 0.2;
        let instances = if cycle.is_some() { 8 } else { 4 };
        for index in 0..instances {
            let mut instance = EffectInstance::new(&effect, smoke_seed(index % 4));
            instance.set_emission_scale(0.0);
            effects.instances.push(instance);
        }
        for _ in 0..4 {
            effects.ribbons.push(Ribbon::new(&mark));
        }
        Self {
            laying: [false; 4],
            cycle,
            epoch: 0,
            wind: if cycle.is_some() {
                Vec3::new(0.75, 0.0, 0.55)
            } else {
                Vec3::new(-0.9, 0.0, 0.25)
            },
        }
    }

    /// Follows the wheels and advances the effects by `dt` seconds, to
    /// `seconds` into the run.
    pub(crate) fn update(
        &mut self,
        effects: &mut Effects,
        wheels: &[WheelContact; 4],
        seconds: f32,
        dt: f32,
    ) {
        // Which instance of each wheel emits: with a cycle, they swap at
        // the start of each, the new one restarted with the wheel's seed.
        let mut active = 0;
        if let Some(cycle) = self.cycle {
            // A frame's time is a whole number of ticks; the nudge keeps
            // one that lands on a cycle's start inside that cycle.
            let epoch = ((seconds + 1e-3) / cycle).floor() as i64;
            active = (epoch.rem_euclid(2) as usize) * 4;
            if epoch != self.epoch {
                self.epoch = epoch;
                for wheel in 0..4 {
                    if let Some(instance) = effects.instances.get_mut(active + wheel) {
                        instance.restart(smoke_seed(wheel));
                    }
                    if let Some(idle) = effects.instances.get_mut((active + 4) % 8 + wheel) {
                        idle.set_emission_scale(0.0);
                    }
                }
            }
        }
        for (index, wheel) in wheels.iter().enumerate() {
            if let Some(instance) = effects.instances.get_mut(active + index) {
                instance.set_transform(wheel.point, Quat::IDENTITY);
                instance.set_emission_scale(wheel.smoke_rate());
            }
            if let Some(ribbon) = effects.ribbons.get_mut(index) {
                if wheel.grounded && wheel.skid > MARK_FROM {
                    let shade = ((wheel.skid - MARK_FROM) / 0.4).clamp(0.25, 1.0);
                    ribbon.push_with(wheel.point, wheel.normal, [1.0, 1.0, 1.0, shade], 1.0);
                    self.laying[index] = true;
                } else if self.laying[index] {
                    ribbon.break_strip();
                    self.laying[index] = false;
                }
            }
        }
        effects.update(
            dt,
            &Environment {
                wind: Wind::Uniform(self.wind),
                ..Environment::default()
            },
        );
    }
}

#[test]
fn the_road_must_be_in_contact_to_make_smoke() {
    let mut wheel = WheelContact {
        skid: 1.0,
        ..WheelContact::default()
    };
    assert!(wheel.smoke_rate().abs() < f32::EPSILON);
    wheel.grounded = true;
    assert!((wheel.smoke_rate() - 1.0).abs() < f32::EPSILON);
    wheel.skid = 0.395;
    assert!((wheel.smoke_rate() - 0.25).abs() < 1e-5);
    wheel.skid = 0.05;
    assert!(wheel.smoke_rate().abs() < f32::EPSILON);
}
