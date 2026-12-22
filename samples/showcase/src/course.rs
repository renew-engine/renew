//! The character scene: a wooden mannequin runs a circuit of stairs, a
//! shuttle platform over a gap, a ramp, two crates and a hurdle, moved
//! by the kinematic character controller (`renew-character`) over the
//! fixed-point rigid world (`renew-rigid`).
//!
//! The simulation runs in `fixed_update` in fixed point only: the
//! shuttle follows a timetable through `set_kinematic_target`, the world
//! steps, a scripted player turns waypoints into movement input, and the
//! movement layer moves the character. The run ends with a digest of the
//! world, the character, the movement layer and the script, the same in
//! capture mode and headless, whatever the camera.
//!
//! The figure is posed every frame from the controller's real state
//! (see `figure`). `--camera follow` (the default) frames it with a
//! follow camera on critically damped springs, advanced once per tick:
//! the lap opens and closes on the same high shot of the figure on its
//! mark, and lasts four shuttle periods (26 s), so a run of that length
//! cuts from its last frame back to its first. `--camera stairs` holds a
//! still camera on the stairs: the figure runs in, climbs and leaves,
//! and the frame is empty and unchanged at both ends of the climb.

mod figure;
mod layout;
mod route;

use renew_app::{AppError, Context, ErrorContext, Gpu};
use renew_character::{
    Character, CharacterConfig, CharacterDesc, CharacterShape, HitKind, Movement, MovementSettings,
};
use renew_fixed::{Angle, Digest, Fixed, Vec3 as SimVec3};
use renew_geom::primitives;
use renew_math::{Mat4, Quat, Vec2, Vec3};
use renew_render::{
    Ambient, DirectionalLight, Fog, FogMode, Frame, Material, MaterialHandle, MeshHandle, Renderer,
    Sky, SunDisc, SunShadows, TextureDesc, UvTransform, View,
};
use renew_rigid::{BodyHandle, QueryFilter, World};

use self::figure::{Gait, PIECES, Piece, PoseInput};
use self::layout::{Bodies, PLATFORM_LAYER, STATIC_LAYER, at, mm, to_f32};
use self::route::{Driver, START, Shot};
use crate::common::{day_look, hash01, unmirrored};

/// The figure's capsule: radius and height, millimetres.
const RADIUS: i32 = 280;
const HEIGHT: i32 = 1800;

/// Fixed-point radians from degrees.
fn radians(degrees: i32) -> Fixed {
    Fixed::from_int(degrees) * Fixed::PI / Fixed::from_int(180)
}

/// One step of a critically damped spring of angular frequency `omega`
/// (rad/s) pulling `value` toward `value + error`.
fn spring(value: &mut Fixed, speed: &mut Fixed, error: Fixed, omega: Fixed, dt: Fixed) {
    let accel = omega * omega * error - Fixed::from_int(2) * omega * *speed;
    *speed += accel * dt;
    *value += *speed * dt;
}

/// The follow camera: where it looks, from which side, how far back and
/// how high, each on a critically damped spring advanced once per tick
/// in fixed point, so a given tick always frames the same picture.
#[derive(Clone, Debug)]
struct Camera {
    focus: SimVec3,
    focus_speed: SimVec3,
    yaw: Fixed,
    yaw_speed: Fixed,
    distance: Fixed,
    distance_speed: Fixed,
    height: Fixed,
    height_speed: Fixed,
}

impl Camera {
    fn new(focus: SimVec3, shot: Shot) -> Self {
        Self {
            focus,
            focus_speed: SimVec3::ZERO,
            yaw: radians(shot.yaw),
            yaw_speed: Fixed::ZERO,
            distance: mm(shot.distance),
            distance_speed: Fixed::ZERO,
            height: mm(shot.height),
            height_speed: Fixed::ZERO,
        }
    }

    fn advance(&mut self, focus: SimVec3, shot: Shot, dt: Fixed) {
        let follow = Fixed::from_milli(2600);
        let error = focus - self.focus;
        spring(
            &mut self.focus.x,
            &mut self.focus_speed.x,
            error.x,
            follow,
            dt,
        );
        spring(
            &mut self.focus.y,
            &mut self.focus_speed.y,
            error.y,
            follow,
            dt,
        );
        spring(
            &mut self.focus.z,
            &mut self.focus_speed.z,
            error.z,
            follow,
            dt,
        );
        let swing = Fixed::from_milli(1500);
        // The shortest way round to the wanted side.
        let turn = Angle::from_radians(radians(shot.yaw) - self.yaw).to_radians();
        spring(&mut self.yaw, &mut self.yaw_speed, turn, swing, dt);
        let distance = mm(shot.distance) - self.distance;
        spring(
            &mut self.distance,
            &mut self.distance_speed,
            distance,
            swing,
            dt,
        );
        let height = mm(shot.height) - self.height;
        spring(&mut self.height, &mut self.height_speed, height, swing, dt);
    }

    /// The eye and the point looked at.
    fn eye_and_target(&self) -> (Vec3, Vec3) {
        let yaw = self.yaw.to_f32();
        let look = Vec3::new(yaw.sin(), 0.0, yaw.cos());
        let target = to_f32(self.focus);
        let eye = target - look * self.distance.to_f32() + Vec3::Y * self.height.to_f32();
        (eye, target)
    }
}

/// Where the camera aims: a little above the figure's waist and ahead of
/// it by a third of a second of travel.
fn focus_of(character: &Character) -> SimVec3 {
    let velocity = character.world_velocity();
    let ahead = SimVec3::new(velocity.x, Fixed::ZERO, velocity.z) * Fixed::from_milli(330);
    character.position() + SimVec3::Y * Fixed::from_milli(1000) + ahead
}

/// How the scene is framed (`--camera`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Framing {
    /// The follow camera, round the whole lap (the default).
    Follow,
    /// A still camera on the stairs: the figure runs in from the left,
    /// climbs and leaves on the right, and the frame is empty at both
    /// ends of the climb, so that stretch loops without a seam.
    Stairs,
}

impl Framing {
    /// Eye and target of the still stairs camera.
    const STAIRS: (Vec3, Vec3) = (Vec3::new(-3.5, 2.5, 5.6), Vec3::new(-3.5, 0.85, 0.0));

    fn parse(ctx: &Context) -> Result<Self, AppError> {
        match ctx.arg_value("--camera") {
            None | Some("follow") => Ok(Self::Follow),
            Some("stairs") => Ok(Self::Stairs),
            Some(other) => Err(AppError::msg(format!(
                "unknown camera `{other}`: expected follow or stairs"
            ))),
        }
    }
}

/// What the scene is drawn with, when there is a renderer.
struct Visuals {
    course: MeshHandle,
    floor: MeshHandle,
    pool: MeshHandle,
    shuttle: MeshHandle,
    crate_mesh: MeshHandle,
    pieces: [MeshHandle; PIECES.len()],
    painted: MaterialHandle,
    tiles: MaterialHandle,
    water: MaterialHandle,
    timber: MaterialHandle,
    wood: MaterialHandle,
}

/// A pale beech grain: soft bands across `u` that wander along `v`.
fn wood_pixels(size: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let u = x as f32 / size as f32;
            let v = y as f32 / size as f32;
            let wander = (v * core::f32::consts::TAU * 2.0).sin() * 0.04
                + (v * core::f32::consts::TAU * 5.0 + u * 9.0).sin() * 0.012;
            let band = ((u + wander) * core::f32::consts::TAU * 9.0).sin() * 0.5 + 0.5;
            let fleck = hash01(x * 131 + y * 7) * 0.05;
            let tone = 0.9 - band.powf(3.0) * 0.16 - fleck;
            let rgb = [0.86 * tone, 0.66 * tone, 0.46 * tone];
            for channel in rgb {
                pixels.push((channel.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0) as u8);
            }
            pixels.push(255);
        }
    }
    pixels
}

impl Visuals {
    fn new(renderer: &mut Renderer) -> Result<Self, AppError> {
        let mut meshes = Vec::with_capacity(PIECES.len());
        for piece in PIECES {
            meshes.push(
                renderer
                    .create_mesh(&figure::piece_mesh(piece))
                    .context("figure piece")?,
            );
        }
        let pieces: [MeshHandle; PIECES.len()] = meshes
            .try_into()
            .map_err(|_| AppError::msg("figure pieces"))?;
        let floor_pixels = layout::floor_pixels();
        let floor_texture = renderer
            .create_texture(&TextureDesc::srgb(1024, 1024, &floor_pixels))
            .context("floor texture")?;
        let wood = wood_pixels(256);
        let wood_texture = renderer
            .create_texture(&TextureDesc::srgb(256, 256, &wood))
            .context("wood texture")?;
        let floor_size = 400.0;
        Ok(Self {
            course: renderer
                .create_mesh(&layout::course_mesh())
                .context("course mesh")?,
            floor: renderer
                .create_mesh(&primitives::grid(Vec2::new(floor_size, floor_size), 1, 1))
                .context("floor mesh")?,
            pool: renderer
                .create_mesh(&layout::pool_mesh())
                .context("pool mesh")?,
            shuttle: renderer
                .create_mesh(&layout::shuttle_mesh())
                .context("shuttle mesh")?,
            crate_mesh: renderer
                .create_mesh(&layout::crate_mesh())
                .context("crate mesh")?,
            pieces,
            painted: renderer
                .create_material(&Material::pbr([1.0, 1.0, 1.0, 1.0], 0.0, 0.62))
                .context("painted")?,
            tiles: renderer
                .create_material(&Material {
                    base_color_texture: Some(floor_texture),
                    roughness: 0.8,
                    uv_transform: UvTransform {
                        scale: [floor_size / 16.0, floor_size / 16.0],
                        ..UvTransform::default()
                    },
                    ..Material::default()
                })
                .context("tiles")?,
            water: renderer
                .create_material(&Material::pbr([0.08, 0.3, 0.42, 1.0], 0.0, 0.06))
                .context("water")?,
            timber: renderer
                .create_material(&Material::pbr([1.0, 1.0, 1.0, 1.0], 0.0, 0.7))
                .context("timber")?,
            wood: renderer
                .create_material(&Material {
                    base_color_texture: Some(wood_texture),
                    roughness: 0.42,
                    ..Material::default()
                })
                .context("wood")?,
        })
    }
}

/// The character scene. Headless runs simulate without drawing.
pub(crate) struct Course {
    world: World,
    bodies: Bodies,
    character: Character,
    movement: Movement,
    driver: Driver,
    gait: Gait,
    camera: Camera,
    framing: Framing,
    visuals: Option<Visuals>,
}

impl Course {
    /// Builds the course. `--loop` does not apply: this is a simulation,
    /// and a run plays the circuit once from the start.
    pub(crate) fn new(ctx: &mut Context, _period: f32) -> Result<Self, AppError> {
        let (mut world, bodies) =
            layout::build_world().map_err(|error| AppError::game("building the course", error))?;
        let shape = CharacterShape::capsule(mm(RADIUS), mm(HEIGHT));
        let config = CharacterConfig {
            push_force: Fixed::from_int(520),
            ..CharacterConfig::default()
        };
        let desc = CharacterDesc::new(shape, at(START[0], 0, START[1]))
            .with_config(config)
            .with_facing(Angle::QUARTER);
        let character = Character::new(&mut world, &desc)
            .map_err(|error| AppError::game("placing the figure", error))?;
        let movement = Movement::new(MovementSettings {
            walk_speed: Fixed::from_milli(3000),
            air_speed: Fixed::from_milli(3200),
            ground_acceleration: Fixed::from_int(14),
            braking: Fixed::from_int(16),
            jump_speed: Fixed::from_milli(4400),
            turn_rate: Fixed::PI * Fixed::from_int(3),
            ..MovementSettings::default()
        });
        let framing = Framing::parse(ctx)?;
        let driver = Driver::new();
        let camera = Camera::new(focus_of(&character), driver.shot());
        let visuals = match ctx.resources.get_mut::<Renderer>() {
            Some(renderer) => Some(Visuals::new(renderer)?),
            None => None,
        };
        Ok(Self {
            world,
            bodies,
            character,
            movement,
            driver,
            gait: Gait::new(),
            camera,
            framing,
            visuals,
        })
    }

    /// One simulation tick.
    pub(crate) fn fixed_update(&mut self, ctx: &mut Context) {
        let rate = i32::try_from(ctx.time.tick_rate().max(1)).unwrap_or(64);
        let dt = Fixed::from_ratio(1, rate);
        let next = i32::try_from(ctx.time.tick().saturating_add(1)).unwrap_or(i32::MAX);
        // Seconds at the end of this tick: where the shuttle must be when
        // the step is done.
        let end = Fixed::from_ratio(next, rate);
        let (shuttle_x, _) = route::shuttle(end);
        self.world
            .set_kinematic_target(self.bodies.shuttle, layout::shuttle_pose(shuttle_x));
        self.world.step(dt);
        let input = self.driver.input(self.character.position(), end);
        let events = self
            .movement
            .update(&mut self.character, &mut self.world, &input, dt);
        let feet = self.character.position();
        let forward = self.character.forward();
        let pushing = self
            .character
            .hits()
            .iter()
            .filter(|hit| hit.kind == HitKind::Wall && self.bodies.crates.contains(&hit.body))
            .map(|hit| {
                let offset = hit.point - feet;
                SimVec3::new(offset.x, Fixed::ZERO, offset.z).dot(forward)
            })
            .max();
        self.gait.advance(&self.character, &events, pushing, dt);
        self.camera
            .advance(focus_of(&self.character), self.driver.shot(), dt);
    }

    /// Presentation-rate work: none, the camera moves with the ticks.
    #[allow(clippy::unused_self, reason = "the scene interface every scene keeps")]
    pub(crate) fn update(&mut self, _ctx: &mut Context, _seconds: f32, _dt: f32) {}

    /// The floor's height and normal under `point`: the course and the
    /// shuttle, not the crates or the figure itself.
    fn floor_under(world: &World, point: Vec3) -> Option<(f32, Vec3)> {
        let filter = QueryFilter {
            mask: STATIC_LAYER | PLATFORM_LAYER,
            ..QueryFilter::default()
        };
        let origin = SimVec3::from_f32([point.x, point.y + 0.7, point.z]);
        world
            .cast_ray(origin, -SimVec3::Y, Fixed::from_int(2), &filter)
            .map(|hit| (hit.point.y.to_f32(), to_f32(hit.normal)))
    }

    /// Draws the scene as it stands `seconds` into the run.
    pub(crate) fn render(&mut self, ctx: &mut Context, seconds: f32) -> Result<(), AppError> {
        let Some(visuals) = &self.visuals else {
            return Ok(());
        };
        let aspect = ctx.gpu.as_ref().map_or(16.0 / 9.0, Gpu::aspect);
        let frame = ctx.resources.require_mut::<Frame>()?;

        let (eye, target, focus) = match self.framing {
            Framing::Follow => {
                let (eye, target) = self.camera.eye_and_target();
                (eye, target, (eye - target).length())
            }
            // A still camera focuses on the middle of the stairs, so the
            // picture holds still when the figure is gone.
            Framing::Stairs => {
                let (eye, target) = Framing::STAIRS;
                (eye, target, (eye - target).length())
            }
        };
        let mut view = View::new(
            unmirrored(Mat4::look_at(eye, target, Vec3::Y)),
            Mat4::perspective(0.72, aspect, 0.1, 300.0),
        );
        view.prepass = true;
        frame.views.push(view);
        light(frame, focus);

        frame.draw(visuals.floor, visuals.tiles, Mat4::IDENTITY);
        frame.draw(visuals.pool, visuals.water, Mat4::IDENTITY);
        frame.draw(visuals.course, visuals.painted, Mat4::IDENTITY);
        let pose_of = |body: BodyHandle| {
            self.world.body(body).map(|body| {
                let (position, rotation) = body.transform().to_f32();
                Mat4::from_rotation_translation(
                    Quat::from_array(rotation),
                    Vec3::from_array(position),
                )
            })
        };
        if let Some(transform) = pose_of(self.bodies.shuttle) {
            frame.draw(visuals.shuttle, visuals.painted, transform);
        }
        for body in self.bodies.crates {
            if let Some(transform) = pose_of(body) {
                frame.draw(visuals.crate_mesh, visuals.timber, transform);
            }
        }

        let input = PoseInput::new(&self.character, &self.gait, seconds);
        let world = &self.world;
        let pose = figure::solve(&input, &|point| Self::floor_under(world, point));
        for part in pose.parts() {
            let mesh = visuals.pieces[part.piece as usize];
            let tint = if part.joint {
                [0.62, 0.48, 0.36, 1.0]
            } else if part.piece == Piece::Head {
                [1.04, 1.0, 0.96, 1.0]
            } else {
                [1.0; 4]
            };
            frame.draw(mesh, visuals.wood, part.transform).color = tint;
        }
        Ok(())
    }

    /// The simulation's digest: the rigid world, the character, the
    /// movement layer and the script.
    pub(crate) fn digest(&self) -> u64 {
        let mut digest = Digest::new();
        digest.write_digest(self.world.digest());
        digest.write_digest(self.character.digest());
        digest.write_digest(self.movement.digest());
        self.driver.write_digest(&mut digest);
        digest.finish()
    }
}

/// Late afternoon: a low, warm sun from the south-west with crisp
/// shadows, a clear blue sky, a trace of haze far off, bloom, contact
/// occlusion, depth of field and grading. No vignette: its wide soft
/// gradient bands in a 256-colour GIF. `focus` is the distance to keep
/// sharp.
fn light(frame: &mut Frame, focus: f32) {
    frame.sun = Some(DirectionalLight {
        direction: Vec3::new(0.66, -0.5, 0.56).normalize(),
        color: [1.0, 0.8, 0.58],
        illuminance: 3.6,
        shadows: Some(SunShadows {
            cascades: 4,
            distance: 45.0,
            softness: 1.2,
            tint: [0.08, 0.1, 0.26],
            ..SunShadows::default()
        }),
    });
    frame.environment.ambient = Ambient::Trilight {
        sky: [0.25, 0.33, 0.52],
        equator: [0.2, 0.19, 0.16],
        ground: [0.06, 0.08, 0.04],
    };
    frame.environment.ambient_intensity = 1.0;
    frame.environment.sky = Sky::Gradient {
        zenith: [0.06, 0.17, 0.5],
        horizon: [0.42, 0.56, 0.78],
        ground: [0.42, 0.56, 0.78],
        horizon_sharpness: 5.0,
        sun_disc: Some(SunDisc {
            angular_radius: 0.025,
            intensity: 30.0,
            glow: 0.25,
        }),
    };
    frame.environment.fog = Fog {
        mode: FogMode::Exponential,
        color: [0.46, 0.58, 0.76],
        start: 50.0,
        density: 0.0025,
        max_opacity: 0.4,
        height: None,
        sun_scatter: 0.3,
        affect_sky: false,
        ..Fog::default()
    };
    let mut post = day_look();
    post.vignette.enabled = false;
    // Soft contact occlusion: strong settings band the 0.2 m risers.
    post.ambient_occlusion.radius = 0.35;
    post.ambient_occlusion.intensity = 0.6;
    post.ambient_occlusion.power = 1.0;
    post.ambient_occlusion.samples = 16;
    post.bloom.intensity *= 0.6;
    post.grading.saturation = 1.16;
    post.grading.contrast = 1.14;
    post.grading.temperature = 0.06;
    post.depth_of_field.enabled = true;
    post.depth_of_field.focus_distance = focus;
    post.depth_of_field.focal_length = 40.0;
    post.depth_of_field.aperture = 4.0;
    frame.post = Some(post);
}
