//! The engine's showcase scenes, each rendered headless through the app
//! framework's capture mode: the scene renderer, its post-processing
//! chain, procedural geometry, glTF models put on screen by
//! `renew-model`, particle effects, the 2D canvas and the fixed-point
//! rigid-body engine.
//!
//! ```text
//! cargo run -p renew-sample-showcase --release -- --shot hero.png --ticks 128 -- --scene hero
//! # a numbered frame sequence: hero_00000.png, hero_00001.png, ...
//! cargo run -p renew-sample-showcase --release -- --shot hero.png --tick-rate 50 --ticks 200 --shot-every 1 -- --scene hero --loop 4
//! # the physics scenes without a GPU: one line, ending with the world's digest
//! cargo run -p renew-sample-showcase --release -- --headless --ticks 192 -- --scene physics
//! ```
//!
//! Scenes: `hero`, `toon` and `showroom` show glTF sample models (run
//! `fetch-assets.sh` or `fetch-assets.ps1` first); `effects`, `cycle`,
//! `day` (the default), `night` and `hud` show the generated landscape;
//! `physics` and `wrecking` are rigid-body scenes; `platformer` is a 2D
//! level on the 2D renderer, `drive` a vehicle on the landscape's road
//! and `character` the character controller on a course; those three
//! simulate in fixed point and run headless too. `--loop SECONDS` sets
//! the period of `hero`, `toon`, `showroom`, `effects` and `cycle`:
//! everything in them moves on that period, so the frames of one period
//! loop without a seam. `--steady` holds their camera still. A capture
//! run renders at 1280x720 unless `--size` says otherwise; the run ends
//! with the framework's report line, whose digest is the simulation's
//! in the simulated scenes. Those also run headless; the others need
//! `--shot`.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    reason = "scene construction over small counts and indices"
)]
#![allow(
    clippy::too_many_lines,
    reason = "each scene is one linear build script"
)]

mod assets;
mod campfire;
mod common;
mod course;
mod drive;
mod effects;
mod hero;
mod landscape;
mod physics;
mod platformer;
mod showroom;
mod studio;

use renew_app::plugins::{CanvasPlugin, RenderPlugin};
use renew_app::{App, AppError, Context, Game};
use renew_render::{Renderer, RendererDesc};

use crate::campfire::Campfire;
use crate::course::Course;
use crate::drive::Drive;
use crate::hero::Hero;
use crate::landscape::{Landscape, Look};
use crate::physics::Physics;
use crate::platformer::Platformer;
use crate::showroom::Showroom;

/// The scene a run draws.
enum Showcase {
    Landscape(Box<Landscape>),
    Physics(Box<Physics>),
    Hero(Box<Hero>),
    Showroom(Box<Showroom>),
    Campfire(Box<Campfire>),
    Platformer(Box<Platformer>),
    Drive(Box<Drive>),
    Course(Box<Course>),
}

/// The error for a scene that only draws pictures, run without a GPU.
fn needs_gpu() -> AppError {
    AppError::msg("this scene renders pictures: run it with --shot")
}

impl Showcase {
    fn new(ctx: &mut Context) -> Result<Self, AppError> {
        let scene = ctx.arg_value("--scene").unwrap_or("day").to_owned();
        let period = |default: f32| {
            ctx.arg_value("--loop")
                .and_then(|text| text.parse::<f32>().ok())
                .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
                .unwrap_or(default)
        };
        match scene.as_str() {
            "physics" | "wrecking" => {
                let renderer = ctx.resources.get_mut::<Renderer>();
                Ok(Self::Physics(Box::new(Physics::new(
                    renderer,
                    scene == "wrecking",
                )?)))
            }
            "day" | "night" | "hud" | "cycle" => {
                let look = match scene.as_str() {
                    "night" => Look::Night,
                    "hud" => Look::Hud,
                    "cycle" => Look::Cycle,
                    _ => Look::Day,
                };
                let period = period(8.0);
                let renderer = ctx.resources.get_mut::<Renderer>().ok_or_else(needs_gpu)?;
                Ok(Self::Landscape(Box::new(
                    Landscape::new(renderer, look)?.with_period(period),
                )))
            }
            "hero" | "toon" => {
                let toon = scene == "toon";
                let period = period(4.0);
                let hero = ctx
                    .scope::<Renderer, _>(|ctx, renderer| Hero::new(ctx, renderer, toon, period))
                    .ok_or_else(needs_gpu)??;
                Ok(Self::Hero(Box::new(hero)))
            }
            "showroom" => {
                let period = period(6.0);
                let showroom = ctx
                    .scope::<Renderer, _>(|ctx, renderer| Showroom::new(ctx, renderer, period))
                    .ok_or_else(needs_gpu)??;
                Ok(Self::Showroom(Box::new(showroom)))
            }
            "effects" => {
                if ctx.gpu.is_none() {
                    return Err(needs_gpu());
                }
                let period = period(6.0);
                Ok(Self::Campfire(Box::new(Campfire::new(ctx, period)?)))
            }
            "platformer" => {
                let period = period(8.0);
                Ok(Self::Platformer(Box::new(Platformer::new(ctx, period)?)))
            }
            "drive" => {
                let period = period(8.0);
                Ok(Self::Drive(Box::new(Drive::new(ctx, period)?)))
            }
            "character" => {
                let period = period(8.0);
                Ok(Self::Course(Box::new(Course::new(ctx, period)?)))
            }
            other => Err(AppError::msg(format!(
                "unknown scene `{other}`: expected hero, toon, showroom, effects, cycle, \
                 day, night, hud, physics, wrecking, platformer, drive or character"
            ))),
        }
    }
}

/// Seconds of simulated time at the start of the current tick.
fn seconds(ctx: &Context) -> f32 {
    ctx.time.tick() as f32 / ctx.time.tick_rate().max(1) as f32
}

impl Game for Showcase {
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        match self {
            Self::Physics(physics) => physics.fixed_update(ctx),
            Self::Platformer(scene) => scene.fixed_update(ctx),
            Self::Drive(scene) => scene.fixed_update(ctx),
            Self::Course(scene) => scene.fixed_update(ctx),
            _ => {}
        }
        Ok(())
    }

    fn update(&mut self, ctx: &mut Context, dt: f32) -> Result<(), AppError> {
        let now = seconds(ctx);
        match self {
            Self::Campfire(campfire) => campfire.update(ctx, now, dt),
            Self::Platformer(scene) => scene.update(ctx, now, dt),
            Self::Drive(scene) => scene.update(ctx, now, dt),
            Self::Course(scene) => scene.update(ctx, now, dt),
            _ => {}
        }
        Ok(())
    }

    fn render(&mut self, ctx: &mut Context, _alpha: f32) -> Result<(), AppError> {
        let now = seconds(ctx);
        match self {
            Self::Landscape(scene) => scene.render(ctx, now),
            Self::Physics(scene) => scene.render(ctx, now),
            Self::Hero(scene) => scene.render(ctx, now),
            Self::Showroom(scene) => scene.render(ctx, now),
            Self::Campfire(scene) => scene.render(ctx, now),
            Self::Platformer(scene) => scene.render(ctx, now),
            Self::Drive(scene) => scene.render(ctx, now),
            Self::Course(scene) => scene.render(ctx, now),
        }
    }

    fn digest(&self, _ctx: &Context) -> u64 {
        match self {
            Self::Physics(physics) => physics.digest(),
            Self::Platformer(scene) => scene.digest(),
            Self::Drive(scene) => scene.digest(),
            Self::Course(scene) => scene.digest(),
            _ => 0,
        }
    }
}

fn main() -> std::process::ExitCode {
    App::new("showcase")
        .title("renew showcase")
        .size(1280, 720)
        .tick_rate(64)
        .clear_color([0.02, 0.02, 0.03, 1.0])
        .plugin(RenderPlugin::new().desc(RendererDesc {
            shadow_map_size: 2048,
            max_local_shadows: 8,
            ..RendererDesc::default()
        }))
        .plugin(CanvasPlugin)
        .main(Showcase::new)
}
