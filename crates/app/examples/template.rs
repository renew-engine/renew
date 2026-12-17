//! The file a new game starts from: copy it, rename things, replace the
//! simulation.
//!
//! It is a complete small game — steer a square, collect the dots — laid
//! out the way a larger one is:
//!
//! - [`sim`] is the deterministic half: integers, a seeded generator, no
//!   clock, no device. It can be stepped by a test with no framework at
//!   all, and its digest is what a headless run reports.
//! - [`Collect`] is the game: it turns input into a command per tick,
//!   keeps the last two simulation states to draw between, and owns what
//!   the device needs.
//! - [`TitleBar`] is a plugin: a system in a stage, talking to the game
//!   through a resource.
//!
//! ```text
//! cargo run -p renew-app --example template
//! cargo run -p renew-app --example template -- --demo --frames 600
//! cargo run -p renew-app --example template -- --headless --ticks 3600 --seed 7
//! cargo run -p renew-app --example template -- --shot collect.png --ticks 600
//! ```
//!
//! WASD or the arrows steer, Space dashes, P pauses, Escape quits.
//! `--demo` (an application flag, not a framework one) plays by itself;
//! headless and capture runs always do.

use core::num::NonZeroU32;

use renew_app::rhi::{Extent, Pass, RenderDesc, color_attachment};
use renew_app::{
    App, AppError, Binding, Context, ErrorContext, Event, Game, KeyCode, Plugin, RunMode, Stage,
    WindowEvent,
};
use renew_render2d::{AtlasDesc, Canvas, Region, Sprite, SpriteRenderer};

/// The deterministic half. Nothing in here knows what a frame is.
mod sim {
    use core::num::NonZeroU32;

    use renew_rng::{Rng, Seed, StreamId};

    /// Sub-pixel units per canvas pixel.
    pub const UNIT: i32 = 256;
    /// The arena, in canvas pixels.
    pub const ARENA: [i32; 2] = [320, 180];
    /// The player's side, in canvas pixels.
    pub const PLAYER: i32 = 10;
    /// A dot's side, in canvas pixels.
    pub const DOT: i32 = 6;
    /// Dots on the field at once.
    const DOTS: usize = 6;
    /// Top speed, canvas pixels per second.
    const SPEED: i32 = 110;
    /// How fast speed changes, canvas pixels per second squared.
    const ACCELERATION: i32 = 700;
    /// The speed a dash adds, canvas pixels per second.
    const DASH: i32 = 260;

    /// What the player asked for this tick.
    #[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
    pub struct Command {
        /// -1 left, +1 right.
        pub x: i32,
        /// -1 up, +1 down.
        pub y: i32,
        /// A dash was triggered on this tick.
        pub dash: bool,
    }

    /// The whole simulation state.
    #[derive(Clone, Debug)]
    pub struct World {
        /// The player's top-left corner, in units.
        pub position: [i32; 2],
        /// Units per second.
        pub velocity: [i32; 2],
        /// Each dot's top-left corner, in units.
        pub dots: Vec<[i32; 2]>,
        /// Dots collected.
        pub score: u32,
        rng: Rng,
    }

    impl World {
        /// A fresh world. The same seed is the same game.
        pub fn new(seed: u64) -> Self {
            let mut world = Self {
                position: [
                    (ARENA[0] - PLAYER) / 2 * UNIT,
                    (ARENA[1] - PLAYER) / 2 * UNIT,
                ],
                velocity: [0, 0],
                dots: Vec::with_capacity(DOTS),
                score: 0,
                rng: Rng::new(Seed::from_u64(seed), StreamId::from_name("dots")),
            };
            for _ in 0..DOTS {
                let dot = world.spawn();
                world.dots.push(dot);
            }
            world
        }

        /// Somewhere inside the arena, from the world's own generator.
        fn spawn(&mut self) -> [i32; 2] {
            let mut along = |extent: i32| {
                let span =
                    NonZeroU32::new((extent - DOT).cast_unsigned()).unwrap_or(NonZeroU32::MIN);
                self.rng.below_u32(span).cast_signed() * UNIT
            };
            [along(ARENA[0]), along(ARENA[1])]
        }

        /// Advance one tick of `1 / tick_rate` seconds.
        pub fn step(&mut self, command: Command, tick_rate: u32) {
            let rate = i32::try_from(tick_rate.max(1)).unwrap_or(i32::MAX);
            let change = ACCELERATION * UNIT / rate;
            for (axis, wanted) in [command.x, command.y].into_iter().enumerate() {
                let target = wanted.signum() * SPEED * UNIT;
                let velocity = &mut self.velocity[axis];
                // Approach the wanted speed without overshooting it.
                *velocity += (target - *velocity).clamp(-change, change);
                if command.dash {
                    *velocity += wanted.signum() * DASH * UNIT;
                }
                let limit = (ARENA[axis] - PLAYER) * UNIT;
                let moved = self.position[axis] + *velocity / rate;
                if moved < 0 || moved > limit {
                    // Walls stop the player dead.
                    *velocity = 0;
                }
                self.position[axis] = moved.clamp(0, limit);
            }
            for index in 0..self.dots.len() {
                let dot = self.dots[index];
                let overlaps = |axis: usize| {
                    self.position[axis] < dot[axis] + DOT * UNIT
                        && dot[axis] < self.position[axis] + PLAYER * UNIT
                };
                if overlaps(0) && overlaps(1) {
                    self.score += 1;
                    self.dots[index] = self.spawn();
                }
            }
        }

        /// The command a simple autopilot gives: head for the nearest dot.
        pub fn autopilot(&self) -> Command {
            let centre = |corner: [i32; 2], side: i32| {
                [corner[0] + side * UNIT / 2, corner[1] + side * UNIT / 2]
            };
            let me = centre(self.position, PLAYER);
            let nearest = self
                .dots
                .iter()
                .map(|dot| centre(*dot, DOT))
                .min_by_key(|dot| (dot[0] - me[0]).abs() + (dot[1] - me[1]).abs());
            let Some(dot) = nearest else {
                return Command::default();
            };
            let toward = |delta: i32| {
                if delta.abs() < UNIT {
                    0
                } else {
                    delta.signum()
                }
            };
            Command {
                x: toward(dot[0] - me[0]),
                y: toward(dot[1] - me[1]),
                dash: false,
            }
        }

        /// FNV-1a over every field that can affect a future tick, in a
        /// fixed order.
        pub fn digest(&self) -> u64 {
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            let mut absorb = |value: u64| {
                for byte in value.to_le_bytes() {
                    hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
                }
            };
            for value in self.position.iter().chain(&self.velocity) {
                absorb(u64::from(value.cast_unsigned()));
            }
            for dot in &self.dots {
                absorb(u64::from(dot[0].cast_unsigned()));
                absorb(u64::from(dot[1].cast_unsigned()));
            }
            absorb(u64::from(self.score));
            let (state, increment) = self.rng.parts();
            absorb(state);
            absorb(increment);
            hash
        }
    }
}

/// What the player can do. Bound to keys once, read by name.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Action {
    Left,
    Right,
    Up,
    Down,
    Dash,
}

/// What the game tells the rest of the application: a resource.
#[derive(Default)]
struct Hud {
    score: u32,
}

/// A plugin: keeps the title bar showing the score and the frame rate.
struct TitleBar;

impl Plugin for TitleBar {
    fn build(&self, app: &mut App) {
        app.insert_resource(Hud::default());
        let mut shown = (u32::MAX, 0_u32);
        app.add_system(Stage::PostUpdate, "title bar", move |ctx| {
            let score = ctx.resources.require::<Hud>()?.score;
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "a frame rate, for display"
            )]
            let fps = ctx.time.stats().fps.round() as u32;
            // Relabel when the text changes, and the rate at most twice
            // a second: a title is an operating-system call.
            let rate_due = ctx.time.frame() % 30 == 0 && fps != shown.1;
            if score != shown.0 || rate_due {
                shown = (score, fps);
                ctx.window
                    .set_title(&format!("Collect — {score} — {fps} fps"));
            }
            Ok(())
        });
    }
}

/// The canvas the game draws on, stretched over the window.
const CANVAS: [u32; 2] = [sim::ARENA[0].cast_unsigned(), sim::ARENA[1].cast_unsigned()];
/// Sprites one frame may draw.
const MAX_SPRITES: u32 = 32;
/// The atlas: four opaque white texels, tinted per sprite.
const WHITE: [u8; 16] = [255; 16];
const TEXEL: Region = Region {
    x: 0,
    y: 0,
    width: 2,
    height: 2,
};

/// What the device needs.
struct Gfx {
    sprites: SpriteRenderer,
}

impl Gfx {
    /// `None` in a headless run: there is no device to build for.
    fn new(ctx: &Context) -> Result<Option<Self>, AppError> {
        let Some(gpu) = &ctx.gpu else {
            return Ok(None);
        };
        let canvas = Canvas::new(CANVAS[0], CANVAS[1]).context("the canvas has no area")?;
        let atlas = AtlasDesc::new(
            Extent {
                width: 2,
                height: 2,
            },
            &WHITE,
        );
        let capacity = NonZeroU32::new(MAX_SPRITES).context("no sprite capacity")?;
        let sprites = SpriteRenderer::new(&gpu.device, &atlas, canvas, gpu.format(), capacity)
            .context("building the sprite renderer")?;
        Ok(Some(Self { sprites }))
    }
}

/// Simulation units as canvas pixels.
fn pixels(units: i32) -> f32 {
    #[expect(
        clippy::cast_precision_loss,
        reason = "arena coordinates are far below 2^24"
    )]
    let pixels = units as f32 / sim::UNIT as f32;
    pixels
}

/// The game.
struct Collect {
    world: sim::World,
    /// The player's position one tick ago, to draw between ticks.
    previous: [i32; 2],
    /// Play by itself.
    demo: bool,
    gfx: Option<Gfx>,
}

impl Collect {
    /// Called by the framework once the context is complete.
    fn new(ctx: &mut Context) -> Result<Self, AppError> {
        for (key, action) in [
            (KeyCode::KeyA, Action::Left),
            (KeyCode::ArrowLeft, Action::Left),
            (KeyCode::KeyD, Action::Right),
            (KeyCode::ArrowRight, Action::Right),
            (KeyCode::KeyW, Action::Up),
            (KeyCode::ArrowUp, Action::Up),
            (KeyCode::KeyS, Action::Down),
            (KeyCode::ArrowDown, Action::Down),
            (KeyCode::Space, Action::Dash),
        ] {
            ctx.input.bind(Binding::key(key), action);
        }
        let world = sim::World::new(ctx.seed());
        Ok(Self {
            previous: world.position,
            world,
            // Nobody is at the keyboard of a run without a window.
            demo: ctx.arg_flag("--demo") || ctx.mode() != RunMode::Windowed,
            gfx: Gfx::new(ctx)?,
        })
    }

    /// This tick's command, from the per-tick view of the input.
    fn command(&self, ctx: &Context) -> sim::Command {
        if self.demo {
            return self.world.autopilot();
        }
        let axis = |negative, positive| {
            i32::from(ctx.input.held(positive)) - i32::from(ctx.input.held(negative))
        };
        sim::Command {
            x: axis(Action::Left, Action::Right),
            y: axis(Action::Up, Action::Down),
            dash: ctx.input.just_pressed(Action::Dash),
        }
    }
}

impl Game for Collect {
    fn event(&mut self, ctx: &mut Context, event: &Event) {
        match event {
            // A player who switches away comes back to a paused game.
            Event::Window(WindowEvent::Focused(false)) if !self.demo => {
                ctx.time.set_paused(true);
            }
            // After a lost surface the target may have another format.
            Event::TargetReady if self.gfx.is_some() => match Gfx::new(ctx) {
                Ok(gfx) => self.gfx = gfx,
                Err(error) => ctx.fail(error),
            },
            _ => {}
        }
    }

    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        let command = self.command(ctx);
        self.previous = self.world.position;
        self.world.step(command, ctx.time.tick_rate());
        Ok(())
    }

    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        if ctx.input.key_pressed(KeyCode::Escape) {
            ctx.quit();
        }
        if ctx.input.key_pressed(KeyCode::KeyP) {
            let paused = ctx.time.paused();
            ctx.time.set_paused(!paused);
        }
        ctx.resources.require_mut::<Hud>()?.score = self.world.score;
        Ok(())
    }

    fn render(&mut self, ctx: &mut Context, alpha: f32) -> Result<(), AppError> {
        let (Some(gpu), Some(gfx)) = (ctx.gpu.as_mut(), self.gfx.as_mut()) else {
            return Ok(());
        };
        let dot_side = pixels(sim::DOT * sim::UNIT);
        let player_side = pixels(sim::PLAYER * sim::UNIT);
        let sprites = &mut gfx.sprites;
        sprites.begin();
        for dot in &self.world.dots {
            sprites.push(
                &Sprite::new(TEXEL, pixels(dot[0]), pixels(dot[1]))
                    .size(dot_side, dot_side)
                    .tint([1.0, 0.78, 0.2, 1.0]),
            );
        }
        // The player is drawn between its last two simulated positions.
        let blend = |axis: usize| {
            let (from, to) = (
                pixels(self.previous[axis]),
                pixels(self.world.position[axis]),
            );
            from + (to - from) * alpha
        };
        sprites.push(
            &Sprite::new(TEXEL, blend(0), blend(1))
                .size(player_side, player_side)
                .tint([0.35, 0.8, 1.0, 1.0]),
        );
        if ctx.time.paused() {
            // A veil over the field while paused.
            sprites.push(
                &Sprite::new(TEXEL, 0.0, 0.0)
                    .size(
                        pixels(sim::ARENA[0] * sim::UNIT),
                        pixels(sim::ARENA[1] * sim::UNIT),
                    )
                    .tint([0.0, 0.0, 0.0, 0.5]),
            );
        }
        let color = [color_attachment(gpu.clear_color())];
        let items = [sprites.item()];
        let passes = [Pass::new(&color, &items)];
        gpu.render(&RenderDesc::new(&passes))?;
        Ok(())
    }

    fn shutdown(&mut self, ctx: &mut Context) {
        ctx.info(&format!("final score {}", self.world.score));
    }

    fn digest(&self, _ctx: &Context) -> u64 {
        self.world.digest()
    }
}

fn main() -> std::process::ExitCode {
    App::new("collect")
        .title("Collect")
        .size(960, 540)
        .min_size(320, 180)
        .tick_rate(120)
        .clear_color([0.02, 0.03, 0.05, 1.0])
        .plugin(TitleBar)
        .main(Collect::new)
}

#[cfg(test)]
mod tests {
    use super::sim::{Command, World};

    #[test]
    fn the_same_seed_and_commands_give_the_same_world() {
        let run = |seed| {
            let mut world = World::new(seed);
            for _ in 0..2000 {
                let command = world.autopilot();
                world.step(command, 120);
            }
            (world.digest(), world.score)
        };
        assert_eq!(run(3), run(3));
        assert_ne!(run(3).0, run(4).0);
        assert!(run(3).1 > 0, "the autopilot collects something");
        let mut still = World::new(1);
        let before = still.position;
        still.step(Command::default(), 120);
        assert_eq!(still.position, before);
    }
}
