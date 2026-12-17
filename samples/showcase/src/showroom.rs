//! A PBR showroom: five glTF sample models (a lantern, a boom box, a
//! sci-fi helmet, a toy car and a corset on a stand) on glossy pedestals
//! in a studio. Every map the files carry is used: base
//! colour, metallic-roughness, normal, occlusion and emissive. The
//! studio is a high-dynamic-range panorama generated in code; it is the
//! sky the metals reflect and the source of the ambient light. A shadowed
//! spot light stands in for the key softbox. Bloom, ambient occlusion,
//! ACES tone mapping and FXAA.
//!
//! Each exhibit turns back and forth once per period, so the frames of
//! one period loop without a seam.

use core::f32::consts::TAU;

use renew_app::{AppError, Context, ErrorContext, Gpu};
use renew_geom::primitives;
use renew_math::{Mat4, Quat, Vec3};
use renew_model::{Instance, LoadOptions, Model};
use renew_post::PostSettings;
use renew_render::{
    Fog, Frame, Light, LocalShadows, Material, MaterialHandle, MeshHandle, Renderer, Sky,
    SpotLight, View,
};

use crate::common::{sway, unmirrored};
use crate::{assets, studio};

/// One exhibit on its pedestal.
struct Exhibit {
    model: Model,
    pose: Instance,
    /// Model space to standing on the pedestal top at the origin.
    fit: Mat4,
    at: Vec3,
    facing: f32,
    /// Height of the pedestal top.
    stand: f32,
}

/// The showroom scene.
pub(crate) struct Showroom {
    exhibits: Vec<Exhibit>,
    pedestal: MeshHandle,
    floor: MeshHandle,
    lacquer: MaterialHandle,
    stage: MaterialHandle,
    period: f32,
}

impl Showroom {
    pub(crate) fn new(
        ctx: &mut Context,
        renderer: &mut Renderer,
        period: f32,
    ) -> Result<Self, AppError> {
        let root = assets::root(ctx);
        // name, place on the floor, largest height, largest width,
        // pedestal height, turn toward the camera.
        let line_up = [
            (
                "Lantern",
                Vec3::new(-2.45, 0.0, -0.95),
                1.45,
                0.9,
                0.42,
                0.5,
            ),
            (
                "BoomBox",
                Vec3::new(-1.25, 0.0, -0.15),
                0.8,
                0.95,
                0.62,
                0.25,
            ),
            (
                "SciFiHelmet",
                Vec3::new(0.0, 0.0, 0.2),
                0.85,
                0.85,
                0.72,
                0.0,
            ),
            ("ToyCar", Vec3::new(1.25, 0.0, -0.15), 0.8, 1.35, 0.62, -0.6),
            ("Corset", Vec3::new(2.45, 0.0, -0.95), 1.35, 0.9, 0.42, -0.5),
        ];
        let mut exhibits = Vec::new();
        for (name, floor, height, width, stand, facing) in line_up {
            let scene = assets::load(&root, name)?;
            let model = Model::load(renderer, &scene, &LoadOptions::default())
                .map_err(|error| AppError::game(format!("loading {name}"), error))?;
            let bounds = model.bounds().context("an exhibit with no geometry")?;
            let size = bounds.max - bounds.min;
            let scale = (height / size.y.max(1e-3)).min(width / size.x.max(size.z).max(1e-3));
            let centre = (bounds.min + bounds.max) * 0.5;
            let fit = Mat4::from_scale(Vec3::splat(scale))
                * Mat4::from_translation(Vec3::new(-centre.x, -bounds.min.y, -centre.z));
            let mut pose = Instance::new(&model);
            pose.update(&model);
            exhibits.push(Exhibit {
                model,
                pose,
                fit,
                at: floor + Vec3::new(0.0, stand, 0.0),
                facing,
                stand,
            });
        }
        let panorama = studio::pixels();
        let sky = renderer
            .create_texture(&studio::desc(&panorama))
            .context("studio panorama")?;
        let ambient = studio::ambient(&panorama, 1.0);
        let frame = ctx.resources.require_mut::<Frame>()?;
        frame.environment.sky = Sky::Equirect {
            texture: sky,
            intensity: 1.0,
            rotation_y: 0.0,
        };
        frame.environment.ambient = ambient;
        frame.environment.ambient_intensity = 1.6;
        frame.environment.fog = Fog::default();
        Ok(Self {
            exhibits,
            pedestal: renderer
                .create_mesh(&primitives::cylinder(0.44, 1.0, 64, true))
                .context("pedestal")?,
            floor: renderer
                .create_mesh(&primitives::cylinder(7.0, 0.04, 96, true))
                .context("floor")?,
            lacquer: renderer
                .create_material(&Material::pbr([0.02, 0.02, 0.022, 1.0], 0.0, 0.12))
                .context("lacquer")?,
            stage: renderer
                .create_material(&Material::pbr([0.05, 0.05, 0.055, 1.0], 0.0, 0.32))
                .context("stage")?,
            period,
        })
    }

    pub(crate) fn render(&mut self, ctx: &mut Context, seconds: f32) -> Result<(), AppError> {
        let aspect = ctx.gpu.as_ref().map_or(16.0 / 9.0, Gpu::aspect);
        let turn = (seconds / self.period).fract() * TAU;
        let sway = sway(ctx, turn);
        let frame = ctx.resources.require_mut::<Frame>()?;

        frame.draw(
            self.floor,
            self.stage,
            Mat4::from_translation(Vec3::new(0.0, -0.02, 0.0)),
        );
        for (index, exhibit) in self.exhibits.iter_mut().enumerate() {
            frame.draw(
                self.pedestal,
                self.lacquer,
                Mat4::from_trs(
                    Vec3::new(exhibit.at.x, exhibit.stand * 0.5, exhibit.at.z),
                    Quat::IDENTITY,
                    Vec3::new(1.0, exhibit.stand, 1.0),
                ),
            );
            let swing = 0.55 * (turn + index as f32 * 2.1).sin();
            let place = Mat4::from_trs(
                exhibit.at,
                Quat::from_rotation_y(exhibit.facing + swing),
                Vec3::ONE,
            ) * exhibit.fit;
            exhibit.pose.draw(&exhibit.model, frame, place);
        }

        let eye = Vec3::new(sway * 1.5, 1.55 + sway * 0.1, 4.7);
        let mut view = View::new(
            unmirrored(Mat4::look_at(
                eye,
                Vec3::new(sway * 0.3, 0.92, -0.35),
                Vec3::Y,
            )),
            Mat4::perspective(0.6, aspect, 0.05, 60.0),
        );
        view.prepass = true;
        frame.views.push(view);

        frame.sun = None;
        // The key softbox's shadow: a broad, soft spot light from the
        // panorama's key direction, and a cool rim light from behind.
        let key = Vec3::new(-3.0, 4.8, 4.2);
        let rim = Vec3::new(2.6, 3.6, -4.2);
        for (position, color, intensity, shadows) in [
            (key, [1.0, 0.93, 0.84], 140.0, true),
            (rim, [0.7, 0.82, 1.0], 90.0, false),
        ] {
            frame.lights.push(Light::Spot(SpotLight {
                position,
                direction: (Vec3::new(0.0, 0.9, -0.2) - position).normalize(),
                color,
                intensity,
                range: 20.0,
                inner_angle: 0.55,
                outer_angle: 0.85,
                shadows: shadows.then(|| LocalShadows {
                    softness: 3.0,
                    ..LocalShadows::default()
                }),
                layers: u32::MAX,
            }));
        }
        let mut post = PostSettings::default();
        post.bloom.enabled = true;
        post.bloom.intensity *= 0.8;
        post.ambient_occlusion.enabled = true;
        post.vignette.enabled = true;
        post.fxaa.enabled = true;
        post.sharpen.enabled = true;
        post.sharpen.strength = 0.25;
        post.grading.enabled = true;
        post.grading.contrast = 1.06;
        frame.post = Some(post);
        Ok(())
    }
}
