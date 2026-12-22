//! A car on the generated landscape's winding road. A rally buggy from
//! `renew-vehicle` stands at the start, does a burnout on the spot (a
//! line lock holds the front brakes while the rear tyres spin), launches
//! with wheelspin and drives the road under an autopilot, sliding its
//! tail through the bends. Its four coil-over struts compress and
//! stretch, its front wheels steer, and its tyres smoke and lay dark
//! marks wherever they slide, read from the vehicle's telemetry.
//!
//! The simulation is the fixed-point rigid world with the terrain as a
//! height field and the road as a triangle mesh, stepped at the run's
//! tick rate; the run ends with its digest, the same headless and in a
//! capture run. A trackside camera watches the burnout and swings in
//! behind the car as it passes, then a chase rig (`renew-camera`) follows
//! it down the road.
//!
//! `--camera bend` watches the first slide from a still camera outside
//! its bend instead; there the marks and smoke fade within about a second,
//! so the bend is empty again once the car has gone and the frames from
//! before it arrives to after it has left loop without a seam.
//! `--camera cut` follows the chase until the car nears that bend, then
//! cuts to the bend camera.
//!
//! `--pad` puts the car on a skid pad beside the road instead: it
//! launches on full lock and slides round the pad's cone for good, the
//! throttle holding its tail out. Once it has settled every lap is the
//! same, and the tyre smoke is made to repeat with it (see
//! [`TyreEffects`]), so any lap's frames loop without a seam. A still
//! camera watches the whole circle; `--camera sweep` swings it round the
//! cone and back once every [`SWEEP_LAPS`] laps.

mod car;
mod sim;
mod tyres;

use renew_app::plugins::RenderExtensions;
use renew_app::{AppError, Context, ErrorContext, Gpu};
use renew_camera::{Envelope, FollowConfig, FollowRig, FollowTarget, Shot, View as CameraView};
use renew_fixed::Fixed;
use renew_geom::terrain::Heightfield;
use renew_math::{Mat4, Quat, Vec3};
use renew_render::{Frame, Renderer, View};

use crate::common::unmirrored;
use crate::effects::Effects;
use crate::landscape::{HALF, Landscape, Look, Pad, SKID_PAD, road_path, terrain};
use renew_geom::path::Path;

use self::car::{CarModel, CarPose};
use self::sim::Sim;
use self::tyres::{TyreEffects, WheelContact};

/// What the scene is drawn with, when there is a renderer.
struct Visuals {
    world: Landscape,
    car: CarModel,
}

/// Which camera the run is seen through (`--camera`).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Lens {
    /// The trackside shot of the burnout, then the chase (the default).
    Chase,
    /// The still camera outside the first slide's bend.
    Bend,
    /// The chase, cut to the bend camera as the car nears that bend.
    Cut,
    /// On the skid pad: a still camera with the circle in view.
    Still,
    /// On the skid pad: the still camera swinging round the cone and
    /// back.
    Sweep,
}

/// The camera: a trackside shot for the burnout that hands over to a
/// chase rig, or the still camera at the bend. Updated once per tick
/// from the simulated car alone, so a given tick always frames the same
/// picture.
struct Camera {
    lens: Lens,
    rig: FollowRig,
    /// The still camera outside the first slide's bend.
    bend: Shot,
    /// The skid pad, when the car is on it.
    pad: Option<Pad>,
    /// Where the trackside camera stands, set at the start: behind the
    /// car and off to its left, low.
    trackside: Vec3,
    eye: Vec3,
    target: Vec3,
    fov_y: f32,
}

/// When the trackside camera starts handing over to the chase, seconds:
/// the car has launched and left its marks in front of the camera.
const HANDOVER: f32 = 3.5;
/// How long the handover takes, seconds.
const HANDOVER_TIME: f32 = 1.6;
/// The trackside camera's lens, radians of vertical view.
const TRACKSIDE_FOV: f32 = 0.82;
/// Where the bend camera stands: abreast of this far down the road,
/// metres, in the first slide's bend.
const BEND_EYE_AT: f32 = 32.0;
/// Where along the road it looks, metres: turned so the road to the
/// bend leaves the picture at its edge.
const BEND_LOOK_AT: f32 = 31.0;
/// When `--camera cut` cuts from the chase to the bend camera, seconds:
/// as the car nears the bend, its shadow already in the bend camera's
/// view and the car about to follow it in.
const CUT: f32 = 4.8;
/// The garden ring's turn in the bend camera's shots: held still there,
/// so a loop of them has nothing else moving.
const STILL_RING: f32 = 0.6;
/// One lap of the skid pad's circle once the slide has settled,
/// seconds: the period the tyre smoke repeats with, a whole number of
/// frames at 25 and 50 a second.
pub(crate) const PAD_LAP: f32 = 5.08;
/// Laps of the pad to one swing of the sweeping camera, there and back.
const SWEEP_LAPS: f32 = 3.0;
/// How far the sweeping camera swings round the cone, radians: toward
/// the south, so it always looks across the pad into the land, never
/// out past its western edge.
const SWEEP: f32 = 0.7;
/// Where the pad's still camera stands, from the cone: south-west, the
/// sun behind it, far enough back that the car is much the same size
/// on either side of the circle, with the road and the garden behind.
const PAD_EYE: Vec3 = Vec3::new(-15.6, 4.4, -11.4);
/// Where the pad's still camera looks, from the cone.
const PAD_LOOK: Vec3 = Vec3::new(0.2, 0.9, 0.2);
/// The pad's still camera's long lens, radians of vertical view.
const PAD_FOV: f32 = 0.39;

/// The driving scene.
pub(crate) struct Drive {
    sim: Sim,
    /// The terrain in floats, for keeping the camera above ground.
    field: Heightfield,
    pose: CarPose,
    contacts: [WheelContact; 4],
    camera: Camera,
    tyres: Option<TyreEffects>,
    visuals: Option<Visuals>,
}

impl Drive {
    /// Builds the scene; the simulation always, the pictures only when
    /// the run has a GPU. The drive plays once from the start of the
    /// road, so it takes no period: `_period` (from `--loop`) is unused.
    pub(crate) fn new(ctx: &mut Context, _period: f32) -> Result<Self, AppError> {
        let pad = ctx.arg_flag("--pad").then_some(SKID_PAD);
        let lens = match (pad.is_some(), ctx.arg_value("--camera")) {
            (false, None | Some("chase")) => Lens::Chase,
            (false, Some("bend")) => Lens::Bend,
            (false, Some("cut")) => Lens::Cut,
            (true, None | Some("still")) => Lens::Still,
            (true, Some("sweep")) => Lens::Sweep,
            (false, Some(other)) => {
                return Err(AppError::msg(format!(
                    "unknown camera `{other}`: expected chase, bend or cut"
                )));
            }
            (true, Some(other)) => {
                return Err(AppError::msg(format!(
                    "unknown camera `{other}` on the pad: expected still or sweep"
                )));
            }
        };
        let road = road_path();
        let field = terrain(&road, pad);
        let bend = bend_shot(&road);
        let sim = Sim::new(&road, &field, pad)?;
        let mut visuals = None;
        let mut tyres = None;
        if let Some(gpu) = ctx.gpu.as_ref() {
            let device = &gpu.device;
            let renderer = ctx.resources.require_mut::<Renderer>()?;
            let world = match pad {
                Some(pad) => Landscape::with_pad(renderer, Look::Day, pad)?,
                None => Landscape::new(renderer, Look::Day)?,
            };
            let car = CarModel::new(renderer)?;
            let mut effects =
                Effects::new(device, renderer).context("building the effects drawer")?;
            tyres = Some(TyreEffects::new(
                &mut effects,
                lens == Lens::Bend,
                pad.is_some().then_some(PAD_LAP),
            ));
            ctx.resources.insert(effects);
            ctx.resources
                .require_mut::<RenderExtensions>()?
                .register::<Effects>();
            visuals = Some(Visuals { world, car });
        }
        let mut drive = Self {
            sim,
            field,
            pose: CarPose::default(),
            contacts: [WheelContact::default(); 4],
            camera: Camera {
                lens,
                bend,
                pad,
                rig: FollowRig::new(FollowConfig {
                    distance: Envelope::new(7.0, 9.0),
                    height: Envelope::new(2.7, 3.3),
                    look_ahead: Envelope::new(2.0, 6.0),
                    fov_y: Envelope::new(0.92, 1.04),
                    look_height: 0.4,
                    full_speed: 18.0,
                    position_lag: 0.18,
                    rotation_lag: 0.35,
                    look_lag: 0.16,
                    velocity_look: 0.5,
                    min_eye_height: 1.6,
                    ..FollowConfig::default()
                }),
                trackside: Vec3::ZERO,
                eye: Vec3::ZERO,
                target: Vec3::Z,
                fov_y: TRACKSIDE_FOV,
            },
            tyres,
            visuals,
        };
        drive.read_back();
        drive.place_trackside();
        drive.aim(0.0, 0.0);
        drive.camera.rig.cut();
        Ok(drive)
    }

    /// One simulation tick.
    pub(crate) fn fixed_update(&mut self, ctx: &mut Context) {
        let rate = ctx.time.tick_rate().max(1);
        let rate_fixed = i32::try_from(rate).unwrap_or(64);
        let tick = i32::try_from(ctx.time.tick()).unwrap_or(i32::MAX);
        let dt = Fixed::from_ratio(1, rate_fixed);
        self.sim.step(Fixed::from_ratio(tick, rate_fixed), dt);
        self.read_back();
        let seconds = (ctx.time.tick() + 1) as f32 / rate as f32;
        self.aim(1.0 / rate as f32, seconds);
    }

    /// Copies what drawing needs out of the simulation, as floats.
    fn read_back(&mut self) {
        let (Some(vehicle), world) = (self.sim.vehicle(), self.sim.world()) else {
            return;
        };
        let Some(body) = world.body(vehicle.chassis()) else {
            return;
        };
        let (position, rotation) = body.transform().to_f32();
        self.pose.chassis = Mat4::from_trs(
            Vec3::from_array(position),
            Quat::from_array(rotation),
            Vec3::ONE,
        );
        self.pose.braking = vehicle.input().brake.to_f32();
        let telemetry = vehicle.telemetry();
        for (index, (wheel, contact)) in self
            .pose
            .wheels
            .iter_mut()
            .zip(self.contacts.iter_mut())
            .enumerate()
        {
            if let Some(transform) = vehicle.wheel_transform(world, index) {
                let (position, rotation) = transform.to_f32();
                wheel.transform = Mat4::from_trs(
                    Vec3::from_array(position),
                    Quat::from_array(rotation),
                    Vec3::ONE,
                );
            }
            if let Some(state) = telemetry.wheels.get(index) {
                wheel.length = state.length.to_f32();
                wheel.steer = state.steer_angle.to_f32();
                // The marks and smoke come from under the middle of the
                // tyre: the contact found by the tyre-wide cast can lie
                // anywhere across its width, which would make a mark
                // wander from side to side.
                let point = Vec3::from_array(state.point.to_f32());
                let normal = Vec3::from_array(state.normal.to_f32());
                let centre = wheel.transform.transform_point(Vec3::ZERO);
                *contact = WheelContact {
                    grounded: state.grounded,
                    point: centre - normal * (centre - point).dot(normal),
                    normal,
                    skid: state.skid.to_f32(),
                };
            }
        }
    }

    /// Where the car is, which way it faces and how it moves, as floats.
    fn car_motion(&self) -> (Vec3, Vec3, Vec3) {
        let position = self.pose.chassis.transform_point(Vec3::ZERO);
        let forward = self.pose.chassis.transform_vector(Vec3::Z);
        let velocity = self
            .sim
            .vehicle()
            .and_then(|vehicle| self.sim.world().body(vehicle.chassis()))
            .map_or(Vec3::ZERO, |body| {
                Vec3::from_array(body.linear_velocity().to_f32())
            });
        (position, forward, velocity)
    }

    /// Stands the trackside camera behind the car and off to its left,
    /// low, where the burnout's smoke drifts away from it.
    fn place_trackside(&mut self) {
        let (position, forward, _) = self.car_motion();
        let left = Vec3::new(forward.z, 0.0, -forward.x);
        self.camera.trackside = position - forward * 4.6 + left * 4.2 + Vec3::new(0.0, 0.62, 0.0);
    }

    /// Advances the camera `dt` seconds to `seconds` into the run.
    fn aim(&mut self, dt: f32, seconds: f32) {
        let (position, heading, velocity) = self.car_motion();
        // The rig sits behind the direction of travel once the car is
        // moving, so a slide shows the car turned across the picture.
        let flat_velocity = Vec3::new(velocity.x, 0.0, velocity.z);
        let moving = ((flat_velocity.length() - 1.0) / 3.0).clamp(0.0, 1.0);
        let travel = flat_velocity.normalize_or(heading);
        let forward = (heading * (1.0 - moving) + travel * moving).normalize_or(heading);
        let field = &self.field;
        let blocked = |aim: Vec3, eye: Vec3| {
            (1..=12).any(|step| {
                let p = aim + (eye - aim) * (step as f32 / 12.0);
                p.y < ground(field, p) + 0.35
            })
        };
        let view = self.camera.rig.update_with_occlusion(
            dt,
            &FollowTarget {
                position,
                forward,
                velocity,
            },
            blocked,
        );
        let chase = self.camera.rig.shot(view);
        // The trackside camera stays where it stands and turns to keep
        // the car in the picture, a little ahead of it.
        let trackside = Shot::new(
            CameraView {
                eye: self.camera.trackside,
                target: position + heading * 0.9 - Vec3::new(0.0, 0.25, 0.0),
            },
            TRACKSIDE_FOV,
        );
        let t = ((seconds - HANDOVER) / HANDOVER_TIME).clamp(0.0, 1.0);
        let weight = renew_curve::ease::sine_in_out(t);
        let shot = match (self.camera.lens, self.camera.pad) {
            (Lens::Bend, _) => self.camera.bend,
            (Lens::Cut, _) if seconds >= CUT => self.camera.bend,
            (Lens::Still, Some(pad)) => pad_shot(pad),
            (Lens::Sweep, Some(pad)) => sweep_shot(pad, seconds),
            _ => Shot::blend(trackside, chase, weight),
        };
        let mut eye = shot.view.eye;
        eye.y = eye.y.max(ground(field, eye) + 0.9);
        self.camera.eye = eye;
        self.camera.target = shot.view.target;
        self.camera.fov_y = shot.fov_y;
    }

    /// Presentation-rate work: the tyre effects, `dt` seconds after the
    /// last frame.
    pub(crate) fn update(&mut self, ctx: &mut Context, seconds: f32, dt: f32) {
        let (Some(tyres), Some(effects)) =
            (self.tyres.as_mut(), ctx.resources.get_mut::<Effects>())
        else {
            return;
        };
        tyres.update(effects, &self.contacts, seconds, dt);
    }

    /// Draws the scene as it stands `seconds` into the run.
    pub(crate) fn render(&mut self, ctx: &mut Context, seconds: f32) -> Result<(), AppError> {
        let visuals = self.visuals.as_ref().context("scene visuals")?;
        let aspect = ctx.gpu.as_ref().map_or(16.0 / 9.0, Gpu::aspect);
        let frame = ctx.resources.require_mut::<Frame>()?;
        let mut view = View::new(
            unmirrored(Mat4::look_at(self.camera.eye, self.camera.target, Vec3::Y)),
            Mat4::perspective(self.camera.fov_y, aspect, 0.1, 400.0),
        );
        view.prepass = true;
        frame.views.push(view);
        Landscape::light_day(frame);
        let ring = if self.camera.lens == Lens::Chase || self.camera.lens == Lens::Cut {
            seconds * 0.6
        } else {
            STILL_RING
        };
        visuals.world.draw_world(frame, Some(ring));
        visuals.car.draw(frame, &self.pose);
        Ok(())
    }

    /// The simulation's digest.
    pub(crate) fn digest(&self) -> u64 {
        self.sim.digest()
    }
}

/// The still camera outside the first slide's bend: off the road's right
/// (the outside of that left-hand bend), looking across and down onto it,
/// so the car slides through the picture with its tail swinging toward
/// the lens. The road to the bend and on from it both lie outside the
/// picture: the bend is empty before the car arrives and after it leaves.
fn bend_shot(road: &Path) -> Shot {
    Shot::new(
        CameraView {
            eye: road.sample(BEND_EYE_AT).point(BEND_DISTANCE, 2.5),
            target: road.sample(BEND_LOOK_AT).point(0.0, 0.0),
        },
        BEND_FOV,
    )
}

/// The skid pad's still camera.
fn pad_shot(pad: Pad) -> Shot {
    Shot::new(
        CameraView {
            eye: pad.centre + PAD_EYE,
            target: pad.centre + PAD_LOOK,
        },
        PAD_FOV,
    )
}

/// The sweeping camera `seconds` into the run: the still camera swung
/// round the cone by up to [`SWEEP`] and back, easing in and out at
/// either end, once every [`SWEEP_LAPS`] laps.
fn sweep_shot(pad: Pad, seconds: f32) -> Shot {
    let phase = seconds / (PAD_LAP * SWEEP_LAPS) * core::f32::consts::TAU;
    let turn = -SWEEP * 0.5 * (1.0 - phase.cos());
    let (sin, cos) = turn.sin_cos();
    // Turned about +Y: a negative turn takes it south of the still camera.
    let eye = Vec3::new(
        PAD_EYE.x * cos + PAD_EYE.z * sin,
        PAD_EYE.y,
        -PAD_EYE.x * sin + PAD_EYE.z * cos,
    );
    Shot::new(
        CameraView {
            eye: pad.centre + eye,
            target: pad.centre + PAD_LOOK,
        },
        PAD_FOV,
    )
}

/// How far the bend camera stands from the middle of the road, metres.
const BEND_DISTANCE: f32 = 8.5;
/// The bend camera's lens, radians of vertical view.
const BEND_FOV: f32 = 0.8;

/// The terrain's height under `point` (world space), or far below when
/// it is off the terrain.
fn ground(field: &Heightfield, point: Vec3) -> f32 {
    let (x, z) = (point.x + HALF, point.z + HALF);
    if (0.0..=2.0 * HALF).contains(&x) && (0.0..=2.0 * HALF).contains(&z) {
        field.height_at(x, z)
    } else {
        -100.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_camera_can_look_past_the_edge_without_climbing_an_invisible_wall() {
        let field = terrain(&road_path(), None);
        let edge = Vec3::new(HALF, 0.0, 0.0);
        assert!(ground(&field, edge) > -100.0);
        assert!(ground(&field, edge + Vec3::X) < -90.0);
        assert!(ground(&field, Vec3::Z * (-HALF - 1.0)) < -90.0);
    }
}
