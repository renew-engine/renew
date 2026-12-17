//! Effects over a scene: the generated landscape at night with a fire
//! burning in the garden's urn. Fire, smoke and sparks rise from it,
//! snow falls through the lamplight and two light ribbons spiral round
//! the urn, all `renew-particles` effects drawn inside the scene
//! renderer's frame against its depth. The fire's flickering point light
//! joins the night scene's fifty lamps, fireflies and spot lights.
//!
//! The camera rides a closed Catmull-Rom dolly path (`renew-camera`)
//! once per period, and the ribbons circle on the same period. The particles do not
//! repeat, so a seamless loop cross-fades the frames after one period
//! into its first frames.

use core::f32::consts::TAU;

use renew_app::{AppError, Context, ErrorContext, Gpu};
use renew_camera::DollyPath;
use renew_math::{Mat4, Quat, Vec3};
use renew_particles::{EffectInstance, Environment, Ribbon, Seed, library};
use renew_render::{Frame, Light, PointLight, Renderer, View};

use crate::common::unmirrored;
use crate::effects::Effects;
use crate::landscape::{Landscape, Look};

/// The top of the urn, where the fire burns.
const FIRE: Vec3 = Vec3::new(0.0, 2.45, 0.0);

/// The campfire scene.
pub(crate) struct Campfire {
    world: Landscape,
    period: f32,
    /// The camera's path: a loop outside the garden's ring of props.
    dolly: DollyPath,
}

impl Campfire {
    pub(crate) fn new(ctx: &mut Context, period: f32) -> Result<Self, AppError> {
        let device = &ctx
            .gpu
            .as_ref()
            .context("the effects scene needs a GPU")?
            .device;
        let renderer = ctx.resources.require_mut::<Renderer>()?;
        let world = Landscape::new(renderer, Look::Night)?;
        let mut effects = Effects::new(device, renderer)
            .map_err(|error| AppError::game("building the effects drawer", error))?;
        let mut fire = EffectInstance::new(&library::fire(), Seed::from_u64(7));
        fire.teleport(FIRE, Quat::IDENTITY);
        fire.set_scale(1.2);
        effects.instances.push(fire);
        let mut sparks = EffectInstance::new(&library::sparks(), Seed::from_u64(8));
        sparks.teleport(FIRE + Vec3::new(0.0, 0.2, 0.0), Quat::IDENTITY);
        sparks.set_looping(true);
        effects.instances.push(sparks);
        let mut smoke = EffectInstance::new(&library::smoke_puff(), Seed::from_u64(9));
        smoke.teleport(FIRE + Vec3::new(0.0, 0.9, 0.0), Quat::IDENTITY);
        smoke.set_looping(true);
        effects.instances.push(smoke);
        let mut snow = EffectInstance::new(&library::snowfall(), Seed::from_u64(10));
        snow.teleport(Vec3::new(0.0, 4.0, 0.0), Quat::IDENTITY);
        snow.set_scale(1.0);
        effects.instances.push(snow);
        let mut streak = library::light_streak();
        streak.lifetime = 0.9;
        streak.max_points = 96;
        streak.width = 0.22;
        for _ in 0..2 {
            effects.ribbons.push(Ribbon::new(&streak));
        }
        ctx.resources.insert(effects);
        ctx.resources
            .require_mut::<renew_app::plugins::RenderExtensions>()?
            .register::<Effects>();
        let around = |angle: f32, reach: f32, height: f32| {
            Vec3::new(angle.sin() * reach, height, angle.cos() * reach)
        };
        let dolly = DollyPath::through(
            &[
                around(2.0, 9.4, 3.0),
                around(2.35, 8.6, 3.6),
                around(2.75, 9.2, 3.2),
                around(2.45, 10.0, 2.7),
            ],
            32,
            true,
        );
        Ok(Self {
            world,
            period,
            dolly,
        })
    }

    /// Where light ribbon `index` is at `seconds`: a helix round the urn
    /// that climbs and falls once per period.
    fn ribbon_head(&self, index: usize, seconds: f32) -> Vec3 {
        let turn = (seconds / self.period).fract() * TAU;
        let spin = turn * 3.0 + index as f32 * core::f32::consts::PI;
        Vec3::new(
            spin.sin() * 2.4,
            1.6 + 1.2 * (turn + index as f32).sin(),
            spin.cos() * 2.4,
        )
    }

    /// Advances the effects by `dt` seconds.
    pub(crate) fn update(&mut self, ctx: &mut Context, seconds: f32, dt: f32) {
        let heads = [self.ribbon_head(0, seconds), self.ribbon_head(1, seconds)];
        let Some(effects) = ctx.resources.get_mut::<Effects>() else {
            return;
        };
        for (ribbon, head) in effects.ribbons.iter_mut().zip(heads) {
            ribbon.push(head);
        }
        let ground = |_: f32, _: f32| 0.3;
        effects.update(
            dt,
            &Environment {
                ground: Some(&ground),
                ..Environment::default()
            },
        );
    }

    pub(crate) fn render(&mut self, ctx: &mut Context, seconds: f32) -> Result<(), AppError> {
        let aspect = ctx.gpu.as_ref().map_or(16.0 / 9.0, Gpu::aspect);
        let phase = (seconds / self.period).fract();
        let turn = phase * TAU;
        let along = if ctx.arg_flag("--steady") { 0.0 } else { phase };
        let eye = self.dolly.position_at(along * self.dolly.length());
        let frame = ctx.resources.require_mut::<Frame>()?;
        let mut view = View::new(
            unmirrored(Mat4::look_at(eye, Vec3::new(0.0, 2.1, 0.0), Vec3::Y)),
            Mat4::perspective(0.8, aspect, 0.1, 300.0),
        );
        view.prepass = true;
        frame.views.push(view);
        self.world.light_night(frame);
        self.world.draw_world(frame, None);
        let flicker = 1.0
            + 0.2 * (turn * 11.0).sin()
            + 0.12 * (turn * 23.0 + 1.3).sin()
            + 0.07 * (turn * 47.0 + 2.1).sin();
        frame.lights.push(Light::Point(PointLight {
            position: FIRE + Vec3::new(0.0, 0.6, 0.0),
            color: [1.0, 0.52, 0.2],
            intensity: 40.0 * flicker,
            range: 16.0,
            ..PointLight::default()
        }));
        Ok(())
    }
}
