//! A 2D platformer level at night, drawn pixel-perfect by
//! `renew-render2d` and simulated in fixed point.
//!
//! The level is a `renew-tilemap` map auto-tiled from two 47-tile blob
//! sets; its collision outlines and one-way plank platforms become
//! `renew-rigid2d` chains and boxes. A runner, moved by the 2D
//! character mover on a fixed script of runs and jumps, pushes crates,
//! crosses a rope bridge of fifteen jointed planks that sags under its
//! weight, and passes two creatures whose behaviour tree (`renew-ai`)
//! patrols, notices the runner, raises the alarm and gives chase.
//!
//! The picture is drawn at 400 x 225 and scaled up by whole pixels,
//! with a sub-pixel camera so the scrolling stays smooth: normal-mapped
//! tiles and sprites under torches, lanterns, crystals and fireflies
//! with soft shadows from the ground and the props, a night sky and
//! four parallax layers behind.

mod actors;
mod art;
mod draw;
mod level;

use renew_app::plugins::CanvasLayer;
use renew_app::{AppError, Context, ErrorContext};
use renew_fixed::{Digest, Fixed, Vec2 as SimVec2};
use renew_math::{Rect, Vec2};
use renew_render2d::{Camera2d, CameraFollow};

use self::actors::{Creature, Minds, Runner, Species};
use self::art::{TILE, TileSheet};
use self::draw::{Draw2d, VIRTUAL, outline_pixels, px};
use self::level::{H, Level, Physics, W, top_of_row};

/// What the drawing reads of the simulation for one frame.
pub(crate) struct Snapshot<'a> {
    runner: &'a Runner,
    creatures: &'a [Creature],
    physics: &'a Physics,
    tick: u64,
    /// Ticks a second.
    rate: f32,
}

/// Ticks the physics runs before the first frame, so the bridge and the
/// crates start at rest.
const SETTLE_TICKS: u32 = 120;

/// The platformer scene.
pub(crate) struct Platformer {
    physics: Physics,
    runner: Runner,
    minds: Minds,
    creatures: Vec<Creature>,
    camera: Camera2d,
    follow: CameraFollow,
    draw: Option<Draw2d>,
}

impl Platformer {
    pub(crate) fn new(ctx: &mut Context, _period: f32) -> Result<Self, AppError> {
        let tiles = TileSheet::new();
        let level = Level::new(&tiles.ids)?;
        let mut physics = level.physics()?;
        let dt = Fixed::from_ratio(1, ctx.time.tick_rate().max(1) as i32);
        for _ in 0..SETTLE_TICKS {
            physics.world.step(dt);
        }
        let runner = Runner::new(SimVec2::new(
            Fixed::from_int(3),
            Fixed::from_int(top_of_row(22)),
        ));
        let mut minds = Minds::new(ctx.seed(), ctx.time.tick_rate().max(1))?;
        let raised = Fixed::from_int(top_of_row(20));
        let tenth = |v: i32| Fixed::from_ratio(v, 10);
        let creatures = vec![
            minds.spawn(
                Species::Slime,
                SimVec2::new(tenth(240), raised),
                [tenth(192), tenth(308)],
            ),
            minds.spawn(
                Species::Beetle,
                SimVec2::new(tenth(570), raised),
                [tenth(538), tenth(597)],
            ),
        ];
        let draw = match &ctx.gpu {
            Some(gpu) => Some(Draw2d::new(
                gpu,
                &level,
                &tiles,
                outline_pixels(&physics.outlines),
            )?),
            None => None,
        };
        if draw.is_some() {
            // This scene presents its own frame; the 2D vector canvas
            // has nothing to add to it.
            ctx.resources.remove::<CanvasLayer>();
        }
        let viewport = Vec2::new(VIRTUAL[0], VIRTUAL[1]);
        let mut camera = Camera2d::new(Vec2::ZERO);
        let mut follow = CameraFollow::new()
            .with_drag_margins([0.12, 0.3, 0.12, 0.2])
            .with_smoothing_axes(Vec2::new(0.1, 0.22))
            .with_look_ahead(0.35, 56.0)
            .with_limits(Rect::from_xywh(
                0.0,
                0.0,
                (W as u32 * TILE) as f32,
                (H as u32 * TILE) as f32,
            ));
        let start = runner.position();
        follow.snap_to(&mut camera, Self::focus(start), viewport);
        Ok(Self {
            physics,
            runner,
            minds,
            creatures,
            camera,
            follow,
            draw,
        })
    }

    /// The point the camera follows for a runner standing at `feet`.
    fn focus(feet: SimVec2) -> Vec2 {
        px(feet.x.to_f32(), feet.y.to_f32() + 2.6)
    }

    /// One tick: the runner, the creatures, then the physics.
    pub(crate) fn fixed_update(&mut self, ctx: &mut Context) {
        let dt = Fixed::from_ratio(1, ctx.time.tick_rate().max(1) as i32);
        let tick = ctx.time.tick();
        self.runner.tick(&mut self.physics.world, tick, dt);
        let at = self.runner.position();
        for creature in &mut self.creatures {
            self.minds.tick(creature, &self.physics.world, at, tick, dt);
        }
        self.physics.world.step(dt);
    }

    /// The camera follows the runner, once per frame.
    pub(crate) fn update(&mut self, ctx: &mut Context, _seconds: f32, _dt: f32) {
        let dt = 1.0 / ctx.time.tick_rate().max(1) as f32;
        let v = self.runner.velocity;
        let velocity = Vec2::new(v.x.to_f32(), -v.y.to_f32()) * TILE as f32;
        self.follow.update(
            &mut self.camera,
            Self::focus(self.runner.position()),
            velocity,
            Vec2::new(VIRTUAL[0], VIRTUAL[1]),
            dt,
        );
    }

    pub(crate) fn render(&mut self, ctx: &mut Context, seconds: f32) -> Result<(), AppError> {
        let draw = self.draw.as_mut().context("platformer renderer")?;
        let gpu = ctx.gpu.as_mut().context("platformer GPU")?;
        let snap = Snapshot {
            runner: &self.runner,
            creatures: &self.creatures,
            physics: &self.physics,
            tick: ctx.time.tick(),
            rate: ctx.time.tick_rate().max(1) as f32,
        };
        draw.draw(gpu, &snap, &self.camera, seconds)
    }

    /// The digest of everything that decides the future: the physics
    /// world, the runner, the creatures and their minds.
    pub(crate) fn digest(&self) -> u64 {
        let mut d = Digest::new();
        d.write_u64(self.physics.world.digest());
        self.runner.digest(&mut d);
        for creature in &self.creatures {
            creature.digest(&mut d);
        }
        self.minds.digest(&mut d);
        d.finish()
    }
}
