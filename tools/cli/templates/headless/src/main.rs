//! {{title}}: a deterministic fixed-point simulation that reports a digest.
//!
//! Bodies fall under gravity inside a box and bounce off its walls and off
//! each other. Every number is fixed-point, the generator is seeded, and
//! iteration order is the bodies' index order, so the same seed and the
//! same tick count give the same digest on every machine.
//!
//! ```text
//! cargo run -- --headless --ticks 600              # prints `renew-app mode=headless ticks=600 ... digest=…`
//! cargo run -- --headless --ticks 600 --seed 7     # another seed, another digest
//! cargo run -- --shot shot.png --ticks 600         # a picture of tick 600 (feature `view`, on by default)
//! cargo run --no-default-features -- --ticks 600   # no GPU code at all; headless is the only mode
//! cargo test
//! ```

use renew_app::{App, AppError, Context, Game};

/// The simulation. No clock, no floats, no device.
mod sim {
    use core::num::NonZeroU32;

    use renew_fixed::{Fixed, Vec2};
    use renew_rng::{Rng, Seed, StreamId};

    /// The box, in metres: x in 0..WIDTH, y in 0..HEIGHT, +Y up.
    pub const WIDTH: i32 = 32;
    pub const HEIGHT: i32 = 18;
    /// Every body's radius, metres.
    pub const RADIUS: Fixed = Fixed::HALF;
    /// Bodies in the box.
    pub const BODIES: usize = 48;
    /// Gravity, metres per second squared (down).
    const GRAVITY: i32 = -10;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct Body {
        pub position: Vec2,
        pub velocity: Vec2,
    }

    #[derive(Clone, Debug)]
    pub struct World {
        pub bodies: Vec<Body>,
        pub bounces: u64,
        rng: Rng,
    }

    impl World {
        /// A fresh world. The same seed is the same world.
        pub fn new(seed: u64) -> Self {
            let mut rng = Rng::new(Seed::from_u64(seed), StreamId::from_name("bodies"));
            let mut uniform = |range: i32| {
                let span = NonZeroU32::new(u32::try_from(range * 256).unwrap_or(1)).unwrap_or(NonZeroU32::MIN);
                Fixed::from_ratio(rng.below_u32(span).cast_signed(), 256)
            };
            let bodies = (0..BODIES)
                .map(|_| Body {
                    position: Vec2::new(
                        Fixed::ONE + uniform(WIDTH - 2),
                        Fixed::from_int(HEIGHT / 2) + uniform(HEIGHT / 2 - 1),
                    ),
                    velocity: Vec2::new(uniform(8) - Fixed::from_int(4), uniform(4)),
                })
                .collect();
            Self {
                bodies,
                bounces: 0,
                rng,
            }
        }

        /// Advance one tick of `1 / tick_rate` seconds.
        pub fn step(&mut self, tick_rate: u32) {
            let dt = Fixed::from_ratio(1, i32::try_from(tick_rate.max(1)).unwrap_or(i32::MAX));
            let gravity = Fixed::from_int(GRAVITY) * dt;
            for body in &mut self.bodies {
                body.velocity = Vec2::new(body.velocity.x, body.velocity.y + gravity);
                body.position = Vec2::new(
                    body.position.x + body.velocity.x * dt,
                    body.position.y + body.velocity.y * dt,
                );
                // Walls: reflect, losing a tenth of the speed.
                let keep = Fixed::from_ratio(9, 10);
                let (low, high_x, high_y) =
                    (RADIUS, Fixed::from_int(WIDTH) - RADIUS, Fixed::from_int(HEIGHT) - RADIUS);
                if body.position.x < low || body.position.x > high_x {
                    body.position = Vec2::new(body.position.x.clamp(low, high_x), body.position.y);
                    body.velocity = Vec2::new(-body.velocity.x * keep, body.velocity.y);
                    self.bounces += 1;
                }
                if body.position.y < low || body.position.y > high_y {
                    body.position = Vec2::new(body.position.x, body.position.y.clamp(low, high_y));
                    body.velocity = Vec2::new(body.velocity.x, -body.velocity.y * keep);
                    self.bounces += 1;
                }
            }
            // Pairs in index order: overlap pushes both apart and swaps
            // their velocities along the line between them.
            let diameter = RADIUS + RADIUS;
            for i in 0..self.bodies.len() {
                for j in (i + 1)..self.bodies.len() {
                    let (a, b) = (self.bodies[i], self.bodies[j]);
                    let delta = Vec2::new(b.position.x - a.position.x, b.position.y - a.position.y);
                    let distance = delta.length();
                    if distance >= diameter || distance == Fixed::ZERO {
                        continue;
                    }
                    let Some(normal) = delta.normalize() else {
                        continue;
                    };
                    let push = (diameter - distance) / Fixed::from_int(2);
                    let relative = Vec2::new(b.velocity.x - a.velocity.x, b.velocity.y - a.velocity.y);
                    let closing = relative.dot(normal);
                    let exchange = if closing < Fixed::ZERO { closing } else { Fixed::ZERO };
                    self.bodies[i] = super::sim::Body {
                        position: Vec2::new(a.position.x - normal.x * push, a.position.y - normal.y * push),
                        velocity: Vec2::new(a.velocity.x + normal.x * exchange, a.velocity.y + normal.y * exchange),
                    };
                    self.bodies[j] = super::sim::Body {
                        position: Vec2::new(b.position.x + normal.x * push, b.position.y + normal.y * push),
                        velocity: Vec2::new(b.velocity.x - normal.x * exchange, b.velocity.y - normal.y * exchange),
                    };
                }
            }
        }

        /// FNV-1a over every field that can affect a future tick.
        pub fn digest(&self) -> u64 {
            let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
            let mut absorb = |value: u64| {
                for byte in value.to_le_bytes() {
                    hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
                }
            };
            for body in &self.bodies {
                for value in [body.position.x, body.position.y, body.velocity.x, body.velocity.y] {
                    absorb(value.to_bits().cast_unsigned());
                }
            }
            absorb(self.bounces);
            let (state, increment) = self.rng.parts();
            absorb(state);
            absorb(increment);
            hash
        }
    }
}

/// Drawing, only with the `view` feature.
#[cfg(feature = "view")]
mod view {
    use core::num::NonZeroU32;

    use renew_app::rhi::{Extent, Pass, RenderDesc, color_attachment};
    use renew_app::{AppError, Context, ErrorContext};
    use renew_render2d::{AtlasDesc, Canvas, Region, Sprite, SpriteRenderer};

    use super::sim;

    /// Canvas pixels per metre.
    const SCALE: u32 = 20;
    const DISC: Region = Region { x: 0, y: 0, width: 16, height: 16 };

    pub struct View {
        sprites: SpriteRenderer,
    }

    impl View {
        pub fn new(ctx: &Context) -> Result<Option<Self>, AppError> {
            let Some(gpu) = &ctx.gpu else {
                return Ok(None);
            };
            let width = u32::try_from(sim::WIDTH).unwrap_or(1) * SCALE;
            let height = u32::try_from(sim::HEIGHT).unwrap_or(1) * SCALE;
            let canvas = Canvas::new(width, height).context("the canvas has no area")?;
            let mut pixels = vec![0_u8; 16 * 16 * 4];
            for y in 0..16 {
                for x in 0..16 {
                    let (dx, dy) = (x as f32 - 7.5, y as f32 - 7.5);
                    if dx * dx + dy * dy <= 56.25 {
                        pixels[(y * 16 + x) * 4..(y * 16 + x) * 4 + 4].copy_from_slice(&[255; 4]);
                    }
                }
            }
            let atlas = AtlasDesc::new(Extent { width: 16, height: 16 }, &pixels);
            let capacity = NonZeroU32::new(sim::BODIES as u32 + 1).context("no sprite capacity")?;
            let sprites = SpriteRenderer::new(&gpu.device, &atlas, canvas, gpu.format(), capacity)
                .context("building the sprite renderer")?;
            Ok(Some(Self { sprites }))
        }

        pub fn draw(&mut self, ctx: &mut Context, world: &sim::World) -> Result<(), AppError> {
            let Some(gpu) = ctx.gpu.as_mut() else {
                return Ok(());
            };
            let scale = SCALE as f32;
            let radius = sim::RADIUS.to_f32() * scale;
            let height = sim::HEIGHT as f32 * scale;
            self.sprites.begin();
            for (index, body) in world.bodies.iter().enumerate() {
                let [x, y] = body.position.to_f32();
                // +Y is up in the simulation and down on the canvas.
                let shade = 0.5 + 0.5 * (index as f32 / sim::BODIES as f32);
                self.sprites.push(
                    &Sprite::new(DISC, x * scale - radius, height - y * scale - radius)
                        .size(radius * 2.0, radius * 2.0)
                        .tint([0.3 * shade, 0.75 * shade, 1.0 * shade, 1.0]),
                );
            }
            let color = [color_attachment(gpu.clear_color())];
            let items = [self.sprites.item()];
            let passes = [Pass::new(&color, &items)];
            gpu.render(&RenderDesc::new(&passes))?;
            Ok(())
        }
    }
}

struct Simulation {
    world: sim::World,
    #[cfg(feature = "view")]
    view: Option<view::View>,
}

impl Simulation {
    fn new(ctx: &mut Context) -> Result<Self, AppError> {
        Ok(Self {
            world: sim::World::new(ctx.seed()),
            #[cfg(feature = "view")]
            view: view::View::new(ctx)?,
        })
    }
}

impl Game for Simulation {
    fn fixed_update(&mut self, ctx: &mut Context) -> Result<(), AppError> {
        self.world.step(ctx.time.tick_rate());
        Ok(())
    }

    #[cfg(feature = "view")]
    fn render(&mut self, ctx: &mut Context, _alpha: f32) -> Result<(), AppError> {
        if let Some(view) = &mut self.view {
            view.draw(ctx, &self.world)?;
        }
        Ok(())
    }

    fn shutdown(&mut self, ctx: &mut Context) {
        ctx.info(&format!("{} wall bounces", self.world.bounces));
    }

    fn digest(&self, _ctx: &Context) -> u64 {
        self.world.digest()
    }
}

fn main() -> std::process::ExitCode {
    let app = App::new("{{name}}")
        .title("{{title}}")
        .size(640, 360)
        .tick_rate(64)
        .clear_color([0.02, 0.025, 0.04, 1.0]);
    // Without a window in the build, every run is headless.
    #[cfg(not(feature = "view"))]
    let app = app.mode(renew_app::RunMode::Headless);
    app.main(Simulation::new)
}

#[cfg(test)]
mod tests {
    use super::sim::World;

    fn run(seed: u64, ticks: u32) -> u64 {
        let mut world = World::new(seed);
        for _ in 0..ticks {
            world.step(64);
        }
        world.digest()
    }

    #[test]
    fn the_same_seed_gives_the_same_digest() {
        assert_eq!(run(1, 1000), run(1, 1000));
        assert_ne!(run(1, 1000), run(2, 1000));
    }

    #[test]
    fn bodies_stay_in_the_box() {
        let mut world = World::new(5);
        for _ in 0..2000 {
            world.step(64);
        }
        for body in &world.bodies {
            let [x, y] = body.position.to_f32();
            assert!((0.0..=32.0).contains(&x) && (0.0..=18.0).contains(&y), "{x}, {y}");
        }
    }
}
