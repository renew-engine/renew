//! The hero shot: an animated, skinned fox running laps on the lawn of
//! the generated landscape at golden hour. The glTF model goes through
//! `renew-model`: its meshes, material and texture onto the GPU, its
//! node hierarchy into a fixed-point `renew-anim` skeleton, and its run
//! clip sampled every frame into a skinning palette. Low sun with soft
//! cascaded shadows, height fog, bloom, ambient occlusion, depth of
//! field and ACES tone mapping.
//!
//! The `toon` look is the same shot cel-shaded: banded light, rim light
//! and ink outlines on the fox and the land, and a screen-space outline
//! pass from depth and normals.
//!
//! Everything moves on one period, so the frames of one period loop
//! without a seam: the fox runs a whole number of strides per lap and
//! one lap per period, and the camera sways once.

use core::f32::consts::TAU;

use renew_anim::LoopMode;
use renew_app::{AppError, Context, ErrorContext, Gpu};
use renew_math::{Mat4, Quat, Vec3};
use renew_model::{Instance, LoadOptions, Model};
use renew_post::PostSettings;
use renew_render::{
    Ambient, DirectionalLight, Fog, FogMode, Frame, HeightFog, Material, Outline, OutlineColor,
    Renderer, Sky, SunDisc, SunShadows, ToonParams, View,
};

use crate::assets;
use crate::common::{sway, unmirrored};
use crate::landscape::{Landscape, Look};

/// How far the centre of the fox's lap is from the garden's centre.
const LAP_REACH: f32 = 16.0;
/// The radius of the lap, in metres.
const LAP_RADIUS: f32 = 2.0;
/// How long the fox is from nose to tail tip, in metres.
const FOX_LENGTH: f32 = 1.15;

/// The hero scene.
pub(crate) struct Hero {
    world: Landscape,
    fox: Model,
    pose: Instance,
    run: usize,
    run_seconds: f32,
    scale: f32,
    lift: f32,
    toon: bool,
    period: f32,
    /// The centre of the lap, on open lawn between the garden and the
    /// trees, as far from the road as the ring of lawn allows.
    centre: Vec3,
    /// Unit vector from the garden out to the lap: the camera looks
    /// along it, toward the trees and the low sun.
    outward: Vec3,
}

impl Hero {
    pub(crate) fn new(
        ctx: &mut Context,
        renderer: &mut Renderer,
        toon: bool,
        period: f32,
    ) -> Result<Self, AppError> {
        let scene = assets::load(&assets::root(ctx), "Fox")?;
        let mut fox = Model::load(renderer, &scene, &LoadOptions::default())
            .map_err(|error| AppError::game("loading the fox", error))?;
        let run = fox
            .rig()
            .find_clip("Run")
            .context("the fox model has no Run clip")?;
        let run_seconds = fox.rig().clip_duration(run);
        let bounds = fox.bounds().context("the fox model has no geometry")?;
        let size = bounds.max - bounds.min;
        let scale = FOX_LENGTH / size.x.max(size.z).max(1e-3);
        let lift = -bounds.min.y * scale;
        if toon {
            // The fox's own colour texture, cel-shaded with an ink line.
            let materials: Vec<_> = fox.materials().to_vec();
            for (index, handle) in materials.into_iter().enumerate() {
                let base = renderer.material(handle).copied().unwrap_or_default();
                let toon = renderer
                    .create_material(&Material {
                        base_color_texture: base.base_color_texture,
                        outline: Some(Outline {
                            width: 0.012,
                            color: OutlineColor::Darken {
                                factor: 0.22,
                                saturation: 1.2,
                            },
                            ..Outline::default()
                        }),
                        ..Material::toon(
                            [1.0, 1.0, 1.0, 1.0],
                            ToonParams {
                                shadow_tint: [0.5, 0.42, 0.75],
                                shadow_level: 0.45,
                                rim_strength: 0.7,
                                rim_color: [1.0, 0.85, 0.6],
                                specular_strength: 0.0,
                                ..ToonParams::bands(2)
                            },
                        )
                    })
                    .context("toon fox material")?;
                fox.set_material(index, toon);
            }
        }
        let world = Landscape::new(renderer, if toon { Look::Toon } else { Look::Day })?;
        let lawn = (0..72)
            .map(|step| {
                let angle = step as f32 * TAU / 72.0;
                Vec3::new(angle.sin(), 0.0, angle.cos())
            })
            .max_by(|a, b| {
                world
                    .road_distance(*a * LAP_REACH)
                    .total_cmp(&world.road_distance(*b * LAP_REACH))
            })
            .unwrap_or(Vec3::Z);
        let pose = Instance::new(&fox);
        Ok(Self {
            world,
            fox,
            pose,
            run,
            run_seconds,
            scale,
            lift,
            toon,
            period,
            centre: lawn * LAP_REACH,
            outward: lawn,
        })
    }

    pub(crate) fn render(&mut self, ctx: &mut Context, seconds: f32) -> Result<(), AppError> {
        let aspect = ctx.gpu.as_ref().map_or(16.0 / 9.0, Gpu::aspect);
        let phase = (seconds / self.period).fract();
        let turn = phase * TAU;
        let sway = sway(ctx, turn);
        let frame = ctx.resources.require_mut::<Frame>()?;

        // A whole number of strides per lap, so the lap and the run
        // cycle meet again at the end of the period.
        let strides = (self.period / self.run_seconds).round().max(1.0);
        let clip_time = phase * strides * self.run_seconds;
        self.pose
            .sample_f32(&self.fox, self.run, clip_time, LoopMode::Loop);
        self.pose.update(&self.fox);

        // Anticlockwise seen from above; the fox faces along its path
        // and leans into the turn.
        let at = self.centre + Vec3::new(turn.sin(), 0.0, turn.cos()) * LAP_RADIUS;
        let heading = turn.cos().atan2(-turn.sin());
        let placement = Mat4::from_trs(
            at + Vec3::new(0.0, self.lift, 0.0),
            Quat::from_rotation_y(heading) * Quat::from_axis_angle(Vec3::Z, -0.12),
            Vec3::splat(self.scale),
        );
        self.pose.draw(&self.fox, frame, placement);
        self.world.draw_world(frame, Some(turn));

        // The camera sways once per period on a slow ease.
        let side = Vec3::new(self.outward.z, 0.0, -self.outward.x);
        let eye = self.centre - self.outward * 7.0
            + side * (sway * 1.8)
            + Vec3::new(0.0, 0.95 + sway * 0.2, 0.0);
        let look = self.centre + side * (sway * 0.4) + Vec3::new(0.0, 0.45, 0.0);
        let mut view = View::new(
            unmirrored(Mat4::look_at(eye, look, Vec3::Y)),
            Mat4::perspective(0.56, aspect, 0.1, 400.0),
        );
        view.prepass = true;
        frame.views.push(view);
        light(frame, self.toon, (eye - at).length(), self.outward, side);
        Ok(())
    }
}

/// Golden hour: a low warm sun from behind the lap, so the fox is
/// rim-lit, a warm horizon and a light haze.
fn light(frame: &mut Frame, toon: bool, focus: f32, outward: Vec3, side: Vec3) {
    frame.sun = Some(DirectionalLight {
        direction: (-outward * 0.55 + side * 0.85 + Vec3::new(0.0, -0.36, 0.0)).normalize(),
        color: [1.0, 0.74, 0.48],
        illuminance: if toon { 2.6 } else { 3.6 },
        shadows: Some(SunShadows {
            cascades: 4,
            distance: 70.0,
            softness: 2.5,
            tint: [0.1, 0.1, 0.24],
            ..SunShadows::default()
        }),
    });
    frame.environment.ambient = Ambient::Trilight {
        sky: [0.24, 0.3, 0.48],
        equator: [0.3, 0.22, 0.17],
        ground: [0.08, 0.07, 0.05],
    };
    frame.environment.ambient_intensity = 1.0;
    frame.environment.sky = Sky::Gradient {
        zenith: [0.05, 0.11, 0.32],
        horizon: [1.0, 0.58, 0.32],
        ground: [0.2, 0.16, 0.12],
        horizon_sharpness: 5.0,
        sun_disc: Some(SunDisc {
            angular_radius: 0.03,
            intensity: 30.0,
            glow: 0.6,
        }),
    };
    frame.environment.fog = Fog {
        mode: FogMode::Exponential,
        color: [0.95, 0.66, 0.44],
        start: 14.0,
        density: 0.0035,
        max_opacity: 0.55,
        height: Some(HeightFog {
            base: 0.0,
            falloff: 0.5,
            density: 0.004,
        }),
        sun_scatter: 0.8,
        affect_sky: false,
        ..Fog::default()
    };
    if toon {
        // Clean flat colour: less haze between the bands.
        frame.environment.fog.density *= 0.35;
        frame.environment.fog.height = None;
    }
    let mut post = PostSettings::default();
    post.bloom.enabled = true;
    post.bloom.intensity *= 1.3;
    post.ambient_occlusion.enabled = true;
    post.vignette.enabled = true;
    post.fxaa.enabled = true;
    post.grading.enabled = true;
    if toon {
        post.outline.enabled = true;
        post.outline.thickness = 1.6;
        post.outline.color = [0.08, 0.05, 0.1];
        post.grading.saturation = 1.25;
        post.grading.contrast = 1.05;
    } else {
        post.grading.saturation = 1.1;
        post.grading.contrast = 1.08;
        post.grading.temperature = 0.12;
        post.depth_of_field.enabled = true;
        post.depth_of_field.focus_distance = focus;
        post.depth_of_field.focal_length = 55.0;
        post.depth_of_field.aperture = 2.8;
    }
    frame.post = Some(post);
}
