//! {{title}}: a 2D sprite game with fixed-point collision.
//!
//! Steer the square into the ball; knock the ball into the gold target.
//!
//! ```text
//! cargo run                                   # a window; WASD or arrows steer, Escape quits
//! cargo run -- --headless --ticks 600         # no window, no GPU: prints the simulation digest
//! cargo run -- --shot shot.png --ticks 300    # renders tick 300 offscreen and writes a PNG
//! cargo test                                  # the simulation's own tests
//! ```
//!
//! [`sim`] is the deterministic half (fixed-point numbers, a seeded
//! generator, collision through `renew-physics2d`); the game turns input
//! into a command per tick and draws sprites between the last two states.

use core::num::NonZeroU32;

use renew_app::rhi::{Extent, Pass, RenderDesc, color_attachment};
use renew_app::{
    App, AppError, Binding, Context, ErrorContext, Event, Game, KeyCode, RunMode, WindowEvent,
};
use renew_render2d::{AtlasDesc, Canvas, Region, Sprite, SpriteRenderer};

/// The deterministic half. Nothing in here knows what a frame is.
mod sim {
    use core::num::NonZeroU32;

    use renew_fixed::{Fixed, Vec2};
    use renew_physics2d::{Shape, Transform, collide};
    use renew_rng::{Rng, Seed, StreamId};

    /// The arena, in canvas pixels (the simulation's unit).
    pub const ARENA: [i32; 2] = [320, 180];
    /// Half the player's side.
    pub const PLAYER_HALF: i32 = 7;
    /// The ball's radius.
    pub const BALL_RADIUS: i32 = 5;
    /// Half the target's side.
    pub const TARGET_HALF: i32 = 8;
    /// Player speed, pixels per second.
    const PLAYER_SPEED: i32 = 120;
    /// The ball slows by this fraction of its speed per second.
    const DRAG: (i32, i32) = (1, 4);
    /// Speed a hit from the player adds to the ball, pixels per second.
    const KICK: i32 = 150;

    /// What the player asked for this tick: -1, 0 or +1 on each axis
    /// (+Y down, as on the canvas).
    #[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
    pub struct Command {
        pub x: i32,
        pub y: i32,
    }

    /// The whole simulation state.
    #[derive(Clone, Debug)]
    pub struct World {
        pub player: Vec2,
        pub ball: Vec2,
        pub ball_velocity: Vec2,
        pub target: Vec2,
        /// Static walls inside the arena: centre and half extents.
        pub walls: Vec<(Vec2, Vec2)>,
        pub score: u32,
        rng: Rng,
    }

    fn int(value: i32) -> Fixed {
        Fixed::from_int(value)
    }

    fn v(x: i32, y: i32) -> Vec2 {
        Vec2::new(int(x), int(y))
    }

    impl World {
        /// A fresh world. The same seed is the same game.
        pub fn new(seed: u64) -> Self {
            let mut world = Self {
                player: v(40, 90),
                ball: v(160, 90),
                ball_velocity: v(-40, 25),
                target: v(280, 40),
                walls: vec![
                    (v(110, 50), v(6, 30)),
                    (v(210, 130), v(6, 30)),
                    (v(160, 20), v(40, 4)),
                ],
                score: 0,
                rng: Rng::new(Seed::from_u64(seed), StreamId::from_name("target")),
            };
            world.target = world.spawn_target();
            world
        }

        fn spawn_target(&mut self) -> Vec2 {
            let mut along = |extent: i32| {
                let margin = TARGET_HALF * 2;
                let span = u32::try_from(extent - 2 * margin).unwrap_or(1);
                let offset = self.rng.below_u32(NonZeroU32::new(span).unwrap_or(NonZeroU32::MIN));
                int(margin + offset.cast_signed())
            };
            Vec2::new(along(ARENA[0]), along(ARENA[1]))
        }

        /// Advance one tick of `1 / tick_rate` seconds.
        pub fn step(&mut self, command: Command, tick_rate: u32) {
            let rate = i32::try_from(tick_rate.max(1)).unwrap_or(i32::MAX);
            let dt = Fixed::from_ratio(1, rate);

            // The player moves at a fixed speed and stays inside the arena.
            let step = Fixed::from_ratio(PLAYER_SPEED, rate);
            let clamp = |value: Fixed, half: i32, extent: i32| value.clamp(int(half), int(extent - half));
            self.player = Vec2::new(
                clamp(self.player.x + step * int(command.x), PLAYER_HALF, ARENA[0]),
                clamp(self.player.y + step * int(command.y), PLAYER_HALF, ARENA[1]),
            );

            // The ball moves, slows, and bounces off the arena's edges.
            let drag = Fixed::ONE - Fixed::from_ratio(DRAG.0, DRAG.1 * rate);
            self.ball_velocity = Vec2::new(self.ball_velocity.x * drag, self.ball_velocity.y * drag);
            self.ball = Vec2::new(
                self.ball.x + self.ball_velocity.x * dt,
                self.ball.y + self.ball_velocity.y * dt,
            );
            for axis in 0..2 {
                let (position, velocity, extent) = if axis == 0 {
                    (&mut self.ball.x, &mut self.ball_velocity.x, ARENA[0])
                } else {
                    (&mut self.ball.y, &mut self.ball_velocity.y, ARENA[1])
                };
                if *position < int(BALL_RADIUS) {
                    *position = int(BALL_RADIUS);
                    *velocity = velocity.abs();
                } else if *position > int(extent - BALL_RADIUS) {
                    *position = int(extent - BALL_RADIUS);
                    *velocity = -velocity.abs();
                }
            }

            // Walls bounce the ball; the player bounces it and kicks it.
            let ball_shape = Shape::Circle { radius: int(BALL_RADIUS) };
            let walls = self.walls.clone();
            for (centre, half) in walls {
                self.bounce(ball_shape, Shape::Box { half_extents: half }, centre, Fixed::ZERO);
            }
            let player_shape = Shape::Box { half_extents: v(PLAYER_HALF, PLAYER_HALF) };
            self.bounce(ball_shape, player_shape, self.player, int(KICK));

            // Touching the target scores and moves it.
            let target_shape = Shape::Box { half_extents: v(TARGET_HALF, TARGET_HALF) };
            if collide(ball_shape, Transform::at(self.ball), target_shape, Transform::at(self.target)).is_some() {
                self.score += 1;
                self.target = self.spawn_target();
            }
        }

        /// Push the ball out of `shape` at `centre` and reflect its velocity;
        /// `kick` adds speed along the push.
        fn bounce(&mut self, ball: Shape, shape: Shape, centre: Vec2, kick: Fixed) {
            let Some(manifold) = collide(ball, Transform::at(self.ball), shape, Transform::at(centre)) else {
                return;
            };
            // The normal points from the ball toward the shape.
            let normal = manifold.normal;
            let depth = manifold.points[0].depth;
            self.ball = Vec2::new(self.ball.x - normal.x * depth, self.ball.y - normal.y * depth);
            let into = self.ball_velocity.dot(normal);
            if into > Fixed::ZERO {
                let twice = into + into;
                self.ball_velocity = Vec2::new(
                    self.ball_velocity.x - normal.x * twice,
                    self.ball_velocity.y - normal.y * twice,
                );
            }
            self.ball_velocity = Vec2::new(
                self.ball_velocity.x - normal.x * kick,
                self.ball_velocity.y - normal.y * kick,
            );
        }

        /// What plays when nobody is at the keyboard: get behind the ball.
        pub fn autopilot(&self) -> Command {
            let toward = |from: Fixed, to: Fixed| {
                let delta = to - from;
                if delta > int(2) {
                    1
                } else if delta < int(-2) {
                    -1
                } else {
                    0
                }
            };
            // Aim at the side of the ball away from the target.
            let behind = Vec2::new(
                self.ball.x + (self.ball.x - self.target.x) / int(8),
                self.ball.y + (self.ball.y - self.target.y) / int(8),
            );
            Command {
                x: toward(self.player.x, behind.x),
                y: toward(self.player.y, behind.y),
            }
        }

        /// FNV-1a over every field that can affect a future tick.
        pub fn digest(&self) -> u64 {
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            let mut absorb = |value: i64| {
                for byte in value.to_le_bytes() {
                    hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
                }
            };
            for vector in [self.player, self.ball, self.ball_velocity, self.target] {
                absorb(vector.x.to_bits());
                absorb(vector.y.to_bits());
            }
            absorb(i64::from(self.score));
            let (state, increment) = self.rng.parts();
            absorb(state.cast_signed());
            absorb(increment.cast_signed());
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
}

/// The canvas the game draws on, stretched over the window.
const CANVAS: [u32; 2] = [320, 180];
/// Sprites one frame may draw.
const MAX_SPRITES: u32 = 64;
/// Atlas layout: a 2x2 white block for rectangles, a 16x16 disc for the ball.
const ATLAS: [u32; 2] = [32, 16];
const SOLID: Region = Region { x: 0, y: 0, width: 2, height: 2 };
const DISC: Region = Region { x: 16, y: 0, width: 16, height: 16 };

/// The atlas pixels: straight RGBA8, white, tinted per sprite.
fn atlas_pixels() -> Vec<u8> {
    let mut pixels = vec![0_u8; (ATLAS[0] * ATLAS[1] * 4) as usize];
    for y in 0..ATLAS[1] {
        for x in 0..ATLAS[0] {
            let inside = if x < 2 && y < 2 {
                true
            } else if x >= 16 {
                let dx = x as f32 - 23.5;
                let dy = y as f32 - 7.5;
                dx * dx + dy * dy <= 7.5 * 7.5
            } else {
                false
            };
            if inside {
                let at = ((y * ATLAS[0] + x) * 4) as usize;
                pixels[at..at + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }
    pixels
}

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
        let pixels = atlas_pixels();
        let atlas = AtlasDesc::new(
            Extent {
                width: ATLAS[0],
                height: ATLAS[1],
            },
            &pixels,
        );
        let capacity = NonZeroU32::new(MAX_SPRITES).context("no sprite capacity")?;
        let sprites = SpriteRenderer::new(&gpu.device, &atlas, canvas, gpu.format(), capacity)
            .context("building the sprite renderer")?;
        Ok(Some(Self { sprites }))
    }
}

/// The game.
struct Game2d {
    world: sim::World,
    /// The world one tick ago, to draw between ticks.
    previous: sim::World,
    /// Play by itself (always, in a run without a window).
    demo: bool,
    gfx: Option<Gfx>,
}

impl Game2d {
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
        ] {
            ctx.input.bind(Binding::key(key), action);
        }
        let world = sim::World::new(ctx.seed());
        Ok(Self {
            previous: world.clone(),
            world,
            demo: ctx.arg_flag("--demo") || ctx.mode() != RunMode::Windowed,
            gfx: Gfx::new(ctx)?,
        })
    }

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
        }
    }
}

impl Game for Game2d {
    fn event(&mut self, ctx: &mut Context, event: &Event) {
        match event {
            // A player who switches away comes back to a paused game.
            Event::Window(WindowEvent::Focused(false)) if !self.demo => ctx.time.set_paused(true),
            Event::Window(WindowEvent::Focused(true)) if !self.demo => ctx.time.set_paused(false),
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
        self.previous = self.world.clone();
        self.world.step(command, ctx.time.tick_rate());
        Ok(())
    }

    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        if ctx.input.key_pressed(KeyCode::Escape) {
            ctx.quit();
        }
        Ok(())
    }

    fn render(&mut self, ctx: &mut Context, alpha: f32) -> Result<(), AppError> {
        let (Some(gpu), Some(gfx)) = (ctx.gpu.as_mut(), self.gfx.as_mut()) else {
            return Ok(());
        };
        // Between the last two ticks, in canvas pixels.
        let blend = |from: renew_fixed::Vec2, to: renew_fixed::Vec2| {
            let [fx, fy] = from.to_f32();
            let [tx, ty] = to.to_f32();
            [fx + (tx - fx) * alpha, fy + (ty - fy) * alpha]
        };
        let sprites = &mut gfx.sprites;
        sprites.begin();
        let centred = |region: Region, centre: [f32; 2], half: [f32; 2], tint: [f32; 4]| {
            Sprite::new(region, centre[0] - half[0], centre[1] - half[1])
                .size(half[0] * 2.0, half[1] * 2.0)
                .tint(tint)
        };
        for (centre, half) in &self.world.walls {
            sprites.push(&centred(SOLID, centre.to_f32(), half.to_f32(), [0.35, 0.38, 0.45, 1.0]));
        }
        let target_half = sim::TARGET_HALF as f32;
        sprites.push(&centred(
            SOLID,
            self.world.target.to_f32(),
            [target_half, target_half],
            [1.0, 0.78, 0.2, 1.0],
        ));
        let player_half = sim::PLAYER_HALF as f32;
        sprites.push(&centred(
            SOLID,
            blend(self.previous.player, self.world.player),
            [player_half, player_half],
            [0.35, 0.8, 1.0, 1.0],
        ));
        let radius = sim::BALL_RADIUS as f32;
        sprites.push(&centred(
            DISC,
            blend(self.previous.ball, self.world.ball),
            [radius, radius],
            [0.95, 0.95, 0.95, 1.0],
        ));
        // The score as a row of pips along the top edge.
        for pip in 0..self.world.score.min(30) {
            sprites.push(
                &Sprite::new(SOLID, 4.0 + pip as f32 * 6.0, 4.0)
                    .size(4.0, 4.0)
                    .tint([1.0, 0.78, 0.2, 0.9]),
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
    App::new("{{name}}")
        .title("{{title}}")
        .size(960, 540)
        .min_size(320, 180)
        .tick_rate(64)
        .clear_color([0.03, 0.035, 0.05, 1.0])
        .main(Game2d::new)
}

#[cfg(test)]
mod tests {
    use super::sim::{Command, World};

    fn run(seed: u64, ticks: u32) -> (u64, u32) {
        let mut world = World::new(seed);
        for _ in 0..ticks {
            let command = world.autopilot();
            world.step(command, 64);
        }
        (world.digest(), world.score)
    }

    #[test]
    fn the_same_seed_and_commands_give_the_same_world() {
        assert_eq!(run(3, 2000), run(3, 2000));
        assert_ne!(run(3, 2000).0, run(4, 2000).0);
    }

    #[test]
    fn the_ball_stays_inside_the_arena() {
        let mut world = World::new(1);
        for _ in 0..4000 {
            world.step(Command { x: 1, y: 1 }, 64);
            let [x, y] = world.ball.to_f32();
            assert!((0.0..=320.0).contains(&x) && (0.0..=180.0).contains(&y), "{x}, {y}");
        }
    }
}
