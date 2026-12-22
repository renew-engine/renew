//! A physics scene in motion: a wall of bricks and a stepped tower,
//! simulated in fixed point by the rigid-body engine at 64 ticks a
//! second, struck by a heavy ball. The simulation is deterministic: the
//! run ends with the world's digest, and the same build gives the same
//! digest on every run.
//!
//! In the `wrecking` variant the ball hangs from a beam on a 4.46 m
//! rope (a distance joint that may go slack, drawn as a chain of steel
//! beads), released from the side so it swings down through the wall.

use renew_app::{AppError, Context, ErrorContext, Gpu};
use renew_fixed::{Fixed, Vec3 as SimVec3};
use renew_geom::primitives;
use renew_math::{Mat4, Quat, Vec3};
use renew_render::{
    Ambient, DirectionalLight, Frame, Material, MaterialHandle, MeshHandle, Renderer, Sky, SunDisc,
    SunShadows, TextureDesc, View,
};
use renew_rigid::{BodyDesc, BodyHandle, ColliderDesc, JointDesc, JointKind, World, WorldConfig};

use crate::common::{day_look, hash01, mix, orbit, tinted};

/// One brick's half extents, in metres.
const BRICK: [f32; 3] = [0.4, 0.2, 0.2];

/// The tick the ball is released on.
const LAUNCH_TICK: u64 = 24;

/// Spacing of the beads the wrecking ball's rope is drawn with.
const BEAD_SPACING: f32 = 0.16;

/// What the scene is drawn with, when there is a renderer.
struct Visuals {
    brick_mesh: MeshHandle,
    ball_mesh: MeshHandle,
    floor_mesh: MeshHandle,
    bead_mesh: MeshHandle,
    beam_mesh: MeshHandle,
    clay: MaterialHandle,
    steel: MaterialHandle,
    floor: MaterialHandle,
}

/// The physics scene. Headless runs simulate without drawing.
pub(crate) struct Physics {
    world: World,
    bricks: Vec<(BodyHandle, [f32; 4], [f32; 3])>,
    ball: BodyHandle,
    /// Where the rope hangs from (the wrecking variant only).
    anchor: Option<[f32; 3]>,
    visuals: Option<Visuals>,
}

/// A point in fixed point from tenths of a metre.
fn tenths(x: i32, y: i32, z: i32) -> SimVec3 {
    SimVec3::new(
        Fixed::from_ratio(x, 10),
        Fixed::from_ratio(y, 10),
        Fixed::from_ratio(z, 10),
    )
}

impl Physics {
    pub(crate) fn new(renderer: Option<&mut Renderer>, wrecking: bool) -> Result<Self, AppError> {
        let mut world = World::new(WorldConfig::default());
        let ground = world.create_body(&BodyDesc::fixed());
        world
            .create_collider(
                ground,
                &ColliderDesc::plane().with_friction(Fixed::from_ratio(7, 10)),
            )
            .context("ground collider")?;

        let half = SimVec3::new(
            Fixed::from_ratio(4, 10),
            Fixed::from_ratio(2, 10),
            Fixed::from_ratio(2, 10),
        );
        let palette = [
            [0.72, 0.3, 0.2, 1.0],
            [0.8, 0.42, 0.26, 1.0],
            [0.62, 0.26, 0.18, 1.0],
            [0.86, 0.66, 0.42, 1.0],
        ];
        let mut bricks = Vec::new();
        let mut add_brick = |world: &mut World,
                             position: SimVec3,
                             index: u32,
                             scale: [f32; 3]|
         -> Result<(), AppError> {
            let mut desc = BodyDesc::dynamic().at(position);
            desc.start_asleep = true;
            let body = world.create_body(&desc);
            let extents = SimVec3::new(
                half.x * Fixed::from_f32(scale[0]),
                half.y * Fixed::from_f32(scale[1]),
                half.z * Fixed::from_f32(scale[2]),
            );
            world
                .create_collider(
                    body,
                    &ColliderDesc::cuboid(extents)
                        .with_density(Fixed::from_int(600))
                        .with_friction(Fixed::from_ratio(6, 10)),
                )
                .context("brick collider")?;
            let base = palette[(hash01(index) * 4.0) as usize % 4];
            let colour = mix(base, [0.95, 0.9, 0.85, 1.0], hash01(index + 99) * 0.15);
            bricks.push((body, colour, scale));
            Ok(())
        };

        // A running-bond wall: eight courses of six bricks, every other
        // course shifted by half a brick.
        let mut index = 0;
        for course in 0..8_i32 {
            let shifted = course % 2 == 1;
            let count = if shifted { 5 } else { 6 };
            for column in 0..count {
                let x = (column * 2 - count + 1) * 4;
                let position = SimVec3::new(
                    Fixed::from_ratio(x, 10),
                    Fixed::from_ratio(2 + course * 4, 10),
                    Fixed::ZERO,
                );
                add_brick(&mut world, position, index, [1.0, 1.0, 1.0])?;
                index += 1;
            }
        }
        // A stepped tower of cubes behind the wall.
        for level in 0..6_i32 {
            let width = 4 - level / 2;
            for column in 0..width {
                let x = 30 + (column * 2 - width + 1) * 2;
                let position = SimVec3::new(
                    Fixed::from_ratio(x, 10),
                    Fixed::from_ratio(2 + level * 4, 10),
                    Fixed::from_ratio(-24, 10),
                );
                add_brick(&mut world, position, index, [0.5, 1.0, 2.0])?;
                index += 1;
            }
        }

        let mut anchor = None;
        let ball = if wrecking {
            // The rope runs from the beam at (0.3, 6.4, -0.2) down a 3-4-5
            // slope toward +Z, so it starts taut, 53 degrees from hanging:
            // the ball starts at a rational point and the build needs no
            // trigonometry.
            let top = tenths(3, 64, -2);
            anchor = Some([0.3, 6.4, -0.2]);
            let beam = world.create_body(&BodyDesc::fixed().at(top));
            let along = |metres_x100: i32| {
                SimVec3::new(
                    top.x,
                    top.y - Fixed::from_ratio(metres_x100 * 6, 1000),
                    top.z + Fixed::from_ratio(metres_x100 * 8, 1000),
                )
            };
            let ball = world.create_body(&BodyDesc::dynamic().at(along(446)).with_ccd(true));
            world
                .create_collider(
                    ball,
                    &ColliderDesc::sphere(Fixed::from_ratio(1, 2))
                        .with_density(Fixed::from_int(1500)),
                )
                .context("ball collider")?;
            world
                .create_joint(&JointDesc::new(
                    beam,
                    ball,
                    JointKind::Distance {
                        min: Fixed::ZERO,
                        max: Fixed::from_ratio(446, 100),
                        spring: None,
                    },
                ))
                .context("rope joint")?;
            ball
        } else {
            let mut ball_desc = BodyDesc::dynamic()
                .at(SimVec3::new(
                    Fixed::from_ratio(3, 10),
                    Fixed::from_ratio(24, 10),
                    Fixed::from_int(9),
                ))
                .with_ccd(true);
            ball_desc.start_asleep = true;
            ball_desc.gravity_scale = Fixed::ZERO;
            let ball = world.create_body(&ball_desc);
            world
                .create_collider(
                    ball,
                    &ColliderDesc::sphere(Fixed::from_ratio(1, 2))
                        .with_density(Fixed::from_int(4000)),
                )
                .context("ball collider")?;
            ball
        };

        let Some(renderer) = renderer else {
            return Ok(Self {
                world,
                bricks,
                ball,
                anchor,
                visuals: None,
            });
        };
        let brick_mesh = primitives::rounded_box(
            Vec3::new(BRICK[0] * 2.0, BRICK[1] * 2.0, BRICK[2] * 2.0),
            0.03,
            2,
        );
        // Two-metre tiles over an 80 m floor: 40 cells across one texture,
        // so the pattern is sharp at every distance.
        let floor = primitives::grid(renew_math::Vec2::new(80.0, 80.0), 1, 1);
        let mut checker = Vec::with_capacity(1280 * 1280 * 4);
        for y in 0..1280_u32 {
            for x in 0..1280_u32 {
                let light = ((x / 32) + (y / 32)) % 2 == 0;
                checker.extend_from_slice(if light {
                    &[170, 172, 178, 255]
                } else {
                    &[122, 125, 132, 255]
                });
            }
        }
        let visuals = Visuals {
            brick_mesh: renderer.create_mesh(&brick_mesh).context("brick mesh")?,
            ball_mesh: renderer
                .create_mesh(&tinted(primitives::uv_sphere(0.5, 48, 24), [1.0; 4]))
                .context("ball mesh")?,
            floor_mesh: renderer.create_mesh(&floor).context("floor mesh")?,
            bead_mesh: renderer
                .create_mesh(&primitives::uv_sphere(0.075, 16, 8))
                .context("bead mesh")?,
            beam_mesh: renderer
                .create_mesh(&primitives::cuboid(Vec3::new(0.3, 0.3, 6.0)))
                .context("beam mesh")?,
            clay: renderer
                .create_material(&Material::pbr([1.0, 1.0, 1.0, 1.0], 0.0, 0.72))
                .context("clay")?,
            steel: renderer
                .create_material(&Material::pbr([0.9, 0.9, 0.92, 1.0], 1.0, 0.18))
                .context("steel")?,
            floor: {
                let texture = renderer
                    .create_texture(&TextureDesc::srgb(1280, 1280, &checker))
                    .context("floor texture")?;
                renderer
                    .create_material(&Material {
                        base_color_texture: Some(texture),
                        roughness: 0.85,
                        ..Material::default()
                    })
                    .context("floor")?
            },
        };
        Ok(Self {
            world,
            bricks,
            ball,
            anchor,
            visuals: Some(visuals),
        })
    }

    pub(crate) fn fixed_update(&mut self, ctx: &Context) {
        if self.anchor.is_none() && ctx.time.tick() == LAUNCH_TICK {
            self.world.wake(self.ball);
            self.world.set_linear_velocity(
                self.ball,
                SimVec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::from_int(-20)),
            );
            self.world.set_gravity_scale(self.ball, Fixed::ONE);
        }
        let rate = i32::try_from(ctx.time.tick_rate().max(1)).unwrap_or(64);
        self.world.step(Fixed::from_ratio(1, rate));
    }

    pub(crate) fn digest(&self) -> u64 {
        self.world.digest()
    }

    pub(crate) fn render(&self, ctx: &mut Context, seconds: f32) -> Result<(), AppError> {
        let Some(visuals) = &self.visuals else {
            return Ok(());
        };
        let aspect = ctx.gpu.as_ref().map_or(16.0 / 9.0, Gpu::aspect);
        // `--steady` holds the camera still, so a loop can fade its end
        // into its start without the picture moving under it.
        let drift = if ctx.arg_flag("--steady") {
            0.0
        } else {
            seconds
        };
        let frame = ctx.resources.require_mut::<Frame>()?;
        let camera = if self.anchor.is_some() {
            // From the side, so the whole swing is in the picture.
            orbit(Vec3::new(0.5, 2.5, 0.5), 9.0, 0.9, 1.0 + drift * 0.04)
        } else {
            orbit(Vec3::new(0.8, 1.0, -0.8), 8.0, 2.6, 0.7 + drift * 0.05)
        };
        let fov = if self.anchor.is_some() { 0.75 } else { 0.85 };
        let mut view = View::new(camera, Mat4::perspective(fov, aspect, 0.1, 200.0));
        view.prepass = true;
        frame.views.push(view);
        frame.sun = Some(DirectionalLight {
            direction: Vec3::new(0.35, -0.8, -0.45).normalize(),
            color: [1.0, 0.95, 0.88],
            illuminance: 2.2,
            shadows: Some(SunShadows {
                distance: 40.0,
                tint: [0.05, 0.07, 0.15],
                ..SunShadows::default()
            }),
        });
        frame.environment.ambient = Ambient::Trilight {
            sky: [0.22, 0.28, 0.42],
            equator: [0.16, 0.16, 0.17],
            ground: [0.08, 0.07, 0.06],
        };
        frame.environment.sky = Sky::Gradient {
            zenith: [0.16, 0.26, 0.48],
            horizon: [0.62, 0.66, 0.72],
            ground: [0.22, 0.22, 0.22],
            horizon_sharpness: 3.0,
            sun_disc: Some(SunDisc {
                angular_radius: 0.02,
                intensity: 20.0,
                glow: 0.2,
            }),
        };
        frame.post = Some(day_look());

        frame.draw(visuals.floor_mesh, visuals.floor, Mat4::IDENTITY);
        for (body, shade, scale) in &self.bricks {
            if let Some(body) = self.world.body(*body) {
                let (position, rotation) = body.transform().to_f32();
                frame
                    .draw(
                        visuals.brick_mesh,
                        visuals.clay,
                        Mat4::from_trs(
                            Vec3::from_array(position),
                            Quat::from_array(rotation),
                            Vec3::from_array(*scale),
                        ),
                    )
                    .color = *shade;
            }
        }
        if let (Some(anchor), Some(ball)) = (self.anchor, self.world.body(self.ball)) {
            // The rope, drawn as beads from the beam to the top of the ball.
            let top = Vec3::from_array(anchor);
            let (position, _) = ball.transform().to_f32();
            let span = Vec3::from_array(position) - top;
            let reach = span.length() - 0.5;
            let beads = (reach / BEAD_SPACING).max(0.0) as u32;
            for bead in 1..=beads {
                let at = top + span * (bead as f32 * BEAD_SPACING / span.length().max(1e-3));
                frame.draw(visuals.bead_mesh, visuals.steel, Mat4::from_translation(at));
            }
        }
        if let Some(anchor) = self.anchor {
            frame.draw(
                visuals.beam_mesh,
                visuals.steel,
                Mat4::from_translation(Vec3::from_array(anchor) + Vec3::new(0.0, 0.15, 0.0)),
            );
        }
        if let Some(ball) = self.world.body(self.ball) {
            let (position, rotation) = ball.transform().to_f32();
            frame.draw(
                visuals.ball_mesh,
                visuals.steel,
                Mat4::from_trs(
                    Vec3::from_array(position),
                    Quat::from_array(rotation),
                    Vec3::ONE,
                ),
            );
        }
        Ok(())
    }
}
