//! The figure: an artist's wooden mannequin, posed every frame by
//! procedural animation from the character controller's state.
//!
//! What has history (the stride phase, the lean, the landing dip, the
//! blend into the air and into a push) advances once per tick in fixed
//! point, from the controller's own numbers: the stride phase from the
//! distance walked over the ground, the lean from the acceleration, the
//! dip from the landing's impact speed. The pose itself is a pure
//! function of that state and the tick: feet planted on the ground
//! under them (found by ray casts into the rigid world), legs solved by
//! two-bone inverse kinematics, the rest by forward kinematics.

use core::f32::consts::{PI, TAU};

use renew_character::{Character, MovementEvents};
use renew_fixed::{Fixed, Vec3 as SimVec3};
use renew_geom::primitives;
use renew_geom::sweep::lathe;
use renew_math::{Mat4, Quat, Vec2, Vec3};
use renew_mesh::MeshData;

use super::layout::to_f32;
use super::route::SHUTTLE_PERIOD;

/// Height of the hip joints above the soles when standing, metres.
const HIP_HEIGHT: f32 = 0.9;
/// Half the distance between the hip joints.
const HIP_HALF: f32 = 0.095;
const THIGH: f32 = 0.43;
const SHIN: f32 = 0.42;
/// Ankle joint above the sole.
const ANKLE: f32 = 0.075;
/// From the hips to the waist joint, and from the waist to the
/// shoulders' line and to the base of the neck (torso frame).
const WAIST: f32 = 0.11;
const SHOULDER_Y: f32 = 0.33;
const SHOULDER_HALF: f32 = 0.185;
const NECK_Y: f32 = 0.4;
const UPPER_ARM: f32 = 0.28;
const FOREARM: f32 = 0.25;

/// The stride cycle's state and the pose's smoothed inputs, advanced
/// once per tick in fixed point.
#[derive(Clone, Debug)]
pub(super) struct Gait {
    /// Stride cycles walked, wrapped to [0, 1).
    phase: Fixed,
    /// Forward lean, radians.
    pitch: Fixed,
    /// Sideways lean, radians, positive toward the figure's right.
    roll: Fixed,
    /// Landing dip, metres (negative is down), and its speed.
    dip: Fixed,
    dip_speed: Fixed,
    /// 0 standing on something, 1 in the air.
    air: Fixed,
    /// 0 free, 1 pushing a body.
    push: Fixed,
    /// How far ahead of the feet the pushed face is, metres.
    push_reach: Fixed,
    /// Visual offset of the hips after a step up or a snap down, metres.
    settle: Fixed,
    velocity: SimVec3,
    ground_velocity: SimVec3,
}

/// Length of a whole stride cycle (two steps), metres, at `speed` over
/// the ground while rising or sinking at `climb` m/s.
fn stride_length(speed: Fixed, climb: Fixed) -> Fixed {
    let ms = Fixed::from_milli;
    (ms(1100) + speed * ms(380) - climb * ms(520)).clamp(ms(1000), ms(2500))
}

/// Moves `value` toward `target` by `rate` of the way (0..1).
fn approach(value: Fixed, target: Fixed, rate: Fixed) -> Fixed {
    value + (target - value) * rate
}

impl Gait {
    pub(super) fn new() -> Self {
        Self {
            phase: Fixed::ZERO,
            pitch: Fixed::ZERO,
            roll: Fixed::ZERO,
            dip: Fixed::ZERO,
            dip_speed: Fixed::ZERO,
            air: Fixed::ZERO,
            push: Fixed::ZERO,
            push_reach: Fixed::from_milli(330),
            settle: Fixed::ZERO,
            velocity: SimVec3::ZERO,
            ground_velocity: SimVec3::ZERO,
        }
    }

    /// One tick: `pushing` is how far ahead of the feet a dynamic body
    /// was met this tick, if one was.
    pub(super) fn advance(
        &mut self,
        character: &Character,
        events: &MovementEvents,
        pushing: Option<Fixed>,
        dt: Fixed,
    ) {
        let ms = Fixed::from_milli;
        let supported = character.ground().is_supported();
        let own = character.velocity();
        let flat = SimVec3::new(own.x, Fixed::ZERO, own.z);
        let speed = flat.length();
        if supported {
            // Longer strides at speed, shorter ones climbing or going
            // down (two treads a step on stairs); the phase moves by the
            // distance walked over the ground, so planted feet stay
            // planted.
            let stride = stride_length(speed, own.y.abs());
            self.phase = (self.phase + speed * dt / stride).fract();
        }

        // Lean into the figure's own acceleration, and sway against the
        // acceleration of what it stands on.
        let ground = if supported {
            character.ground().velocity
        } else {
            self.ground_velocity
        };
        let accel = (flat - self.velocity) / dt;
        let carried = (ground - self.ground_velocity) / dt;
        self.velocity = flat;
        self.ground_velocity = ground;
        let forward = character.forward();
        let right = forward.cross(SimVec3::Y);
        let push = accel * ms(40) - carried * ms(30);
        let pitch_target = (push.dot(forward) + speed * ms(45)).clamp(ms(-250), ms(300));
        let roll_target = push.dot(right).clamp(ms(-220), ms(220));
        let rate = (dt / ms(150)).min(Fixed::ONE);
        self.pitch = approach(self.pitch, pitch_target, rate);
        self.roll = approach(self.roll, roll_target, rate);

        // The landing dip: a damped spring kicked by the impact.
        let report = events.moved;
        if report.landed {
            self.dip_speed -= report.impact_speed.min(Fixed::from_int(9)) * ms(220);
        }
        if events.jumped {
            self.dip_speed += ms(300);
        }
        let omega = ms(9000);
        let spring =
            -(omega * omega) * self.dip - Fixed::from_int(2) * ms(550) * omega * self.dip_speed;
        self.dip_speed += spring * dt;
        self.dip = (self.dip + self.dip_speed * dt).clamp(ms(-260), ms(120));

        // In the air or on the ground, quickly either way.
        let air_target = if supported { Fixed::ZERO } else { Fixed::ONE };
        let air_rate = (dt / ms(if supported { 50 } else { 70 })).min(Fixed::ONE);
        self.air = approach(self.air, air_target, air_rate);

        let push_rate = (dt / ms(120)).min(Fixed::ONE);
        match pushing {
            Some(reach) => {
                self.push = approach(self.push, Fixed::ONE, push_rate);
                self.push_reach = reach;
            }
            None => self.push = approach(self.push, Fixed::ZERO, push_rate * ms(600)),
        }

        // A step up lifts the capsule in a tick; the hips follow over a
        // tenth of a second instead.
        self.settle += report.snapped_down - report.stepped_up;
        self.settle = approach(self.settle, Fixed::ZERO, (dt / ms(90)).min(Fixed::ONE))
            .clamp(ms(-400), ms(400));
    }
}

/// What the pose is solved from, in presentation numbers.
pub(super) struct PoseInput {
    /// The feet (bottom of the capsule), world.
    feet: Vec3,
    /// Facing, a unit vector on the floor.
    forward: Vec3,
    /// Velocity relative to the ground, m/s.
    velocity: Vec3,
    /// Vertical velocity in the world, m/s.
    rise: f32,
    /// Seconds into the run (breathing, the idle weight shift).
    time: f32,
    /// Stride cycles walked, [0, 1).
    phase: f32,
    /// Length of the stride cycle, metres.
    stride: f32,
    /// Forward and sideways lean, radians.
    pitch: f32,
    roll: f32,
    /// Landing dip, metres.
    dip: f32,
    /// 0 on the ground, 1 in the air.
    air: f32,
    /// 0 free, 1 pushing; how far ahead the pushed face is, metres.
    push: f32,
    push_reach: f32,
    /// Hips offset after a step up or down, metres.
    settle: f32,
}

impl PoseInput {
    pub(super) fn new(character: &Character, gait: &Gait, time: f32) -> Self {
        let mut forward = to_f32(character.forward());
        forward.y = 0.0;
        let forward = forward.try_normalize().unwrap_or(Vec3::Z);
        Self {
            feet: to_f32(character.position()),
            forward,
            velocity: to_f32(character.velocity()),
            rise: character.world_velocity().y.to_f32(),
            time,
            phase: gait.phase.to_f32(),
            stride: {
                let own = character.velocity();
                let flat = SimVec3::new(own.x, Fixed::ZERO, own.z).length();
                stride_length(flat, own.y.abs()).to_f32()
            },
            pitch: gait.pitch.to_f32(),
            roll: gait.roll.to_f32(),
            dip: gait.dip.to_f32(),
            air: gait.air.to_f32(),
            push: gait.push.to_f32(),
            push_reach: gait.push_reach.to_f32(),
            settle: gait.settle.to_f32(),
        }
    }
}

/// The meshes a figure is drawn with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Piece {
    Ball,
    Torso,
    Pelvis,
    Head,
    Thigh,
    Shin,
    UpperArm,
    Forearm,
    Neck,
    Hand,
    Foot,
}

/// Every piece, in the order of [`Piece`].
pub(super) const PIECES: [Piece; 11] = [
    Piece::Ball,
    Piece::Torso,
    Piece::Pelvis,
    Piece::Head,
    Piece::Thigh,
    Piece::Shin,
    Piece::UpperArm,
    Piece::Forearm,
    Piece::Neck,
    Piece::Hand,
    Piece::Foot,
];

/// A limb running from its joint at the origin down -Y for `length`,
/// tapering from `top` to `bottom` radius with rounded ends.
fn limb(length: f32, top: f32, bottom: f32) -> MeshData {
    let mut profile = Vec::new();
    let arc = 6;
    for i in 0..=arc {
        let a = i as f32 / arc as f32 * PI * 0.5;
        profile.push(Vec2::new(top * a.sin(), top * a.cos()));
    }
    for i in 0..=arc {
        let a = PI * 0.5 + i as f32 / arc as f32 * PI * 0.5;
        profile.push(Vec2::new(bottom * a.sin(), -length + bottom * a.cos()));
    }
    lathe(&profile, 24, TAU)
}

/// The mesh of `piece`.
pub(super) fn piece_mesh(piece: Piece) -> MeshData {
    match piece {
        Piece::Ball => primitives::uv_sphere(1.0, 24, 12),
        Piece::Head => {
            // An egg: narrower at the chin.
            let mut profile = Vec::new();
            for i in 0..=16 {
                let a = i as f32 / 16.0 * PI;
                let r = a.sin() * (1.0 - 0.12 * a.cos().min(0.0).abs());
                profile.push(Vec2::new(r, a.cos()));
            }
            lathe(&profile, 32, TAU)
        }
        Piece::Torso => lathe(
            &[
                Vec2::new(0.0, NECK_Y - 0.02),
                Vec2::new(0.07, NECK_Y - 0.025),
                Vec2::new(0.13, NECK_Y - 0.05),
                Vec2::new(0.165, SHOULDER_Y - 0.01),
                Vec2::new(0.172, SHOULDER_Y - 0.07),
                Vec2::new(0.16, 0.2),
                Vec2::new(0.13, 0.1),
                Vec2::new(0.105, 0.03),
                Vec2::new(0.08, -0.005),
                Vec2::new(0.0, -0.01),
            ],
            32,
            TAU,
        ),
        Piece::Pelvis => lathe(
            &[
                Vec2::new(0.0, 0.1),
                Vec2::new(0.1, 0.09),
                Vec2::new(0.145, 0.04),
                Vec2::new(0.15, -0.01),
                Vec2::new(0.12, -0.06),
                Vec2::new(0.06, -0.085),
                Vec2::new(0.0, -0.09),
            ],
            32,
            TAU,
        ),
        Piece::Thigh => limb(THIGH, 0.074, 0.052),
        Piece::Shin => limb(SHIN, 0.054, 0.036),
        Piece::UpperArm => limb(UPPER_ARM, 0.05, 0.038),
        Piece::Forearm => limb(FOREARM, 0.038, 0.03),
        Piece::Neck => limb(0.1, 0.04, 0.034),
        Piece::Hand => limb(0.15, 0.034, 0.042),
        Piece::Foot => primitives::rounded_box(Vec3::new(0.095, 0.065, 0.23), 0.03, 3),
    }
}

/// One drawn piece: which mesh, where, and whether it is a joint (the
/// darker wood).
#[derive(Clone, Copy, Debug)]
pub(super) struct Part {
    pub piece: Piece,
    pub transform: Mat4,
    pub joint: bool,
}

/// The most parts a pose draws.
pub(super) const MAX_PARTS: usize = 32;

/// A solved pose: up to [`MAX_PARTS`] parts.
pub(super) struct Pose {
    parts: [Part; MAX_PARTS],
    count: usize,
}

impl Pose {
    fn new() -> Self {
        Self {
            parts: [Part {
                piece: Piece::Ball,
                transform: Mat4::IDENTITY,
                joint: false,
            }; MAX_PARTS],
            count: 0,
        }
    }

    fn push(&mut self, piece: Piece, transform: Mat4, joint: bool) {
        if let Some(slot) = self.parts.get_mut(self.count) {
            *slot = Part {
                piece,
                transform,
                joint,
            };
            self.count += 1;
        }
    }

    fn ball(&mut self, at: Vec3, radius: f32) {
        self.push(
            Piece::Ball,
            Mat4::from_trs(at, Quat::IDENTITY, Vec3::splat(radius)),
            true,
        );
    }

    /// A limb mesh from joint `from` toward `to`.
    fn bone(&mut self, piece: Piece, from: Vec3, to: Vec3, roll: Quat) {
        let direction = (to - from).try_normalize().unwrap_or(-Vec3::Y);
        let turn = Quat::from_rotation_arc(-Vec3::Y, direction);
        self.push(
            piece,
            Mat4::from_rotation_translation(turn * roll, from),
            false,
        );
    }

    /// The parts of the pose.
    pub(super) fn parts(&self) -> &[Part] {
        &self.parts[..self.count]
    }
}

/// Smooth 0..1 ramp of `x` between `low` and `high`.
fn ramp(x: f32, low: f32, high: f32) -> f32 {
    let t = ((x - low) / (high - low)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Two-bone inverse kinematics: the middle and end joints of a chain
/// from `root` of bones `first` and `second` reaching for `target`,
/// bending toward `pole`.
fn reach(root: Vec3, target: Vec3, first: f32, second: f32, pole: Vec3) -> (Vec3, Vec3) {
    let to = target - root;
    let length = to.length();
    let direction = if length > 1e-5 { to / length } else { -Vec3::Y };
    let span = length.clamp((first - second).abs() + 1e-3, first + second - 1e-4);
    let cos =
        ((first * first + span * span - second * second) / (2.0 * first * span)).clamp(-1.0, 1.0);
    let sin = (1.0 - cos * cos).max(0.0).sqrt();
    let bend = (pole - direction * pole.dot(direction))
        .try_normalize()
        .unwrap_or_else(|| direction.cross(Vec3::X).try_normalize().unwrap_or(Vec3::Z));
    let middle = root + direction * (first * cos) + bend * (first * sin);
    (middle, root + direction * span)
}

/// Where one foot goes this frame.
struct Foot {
    /// Ankle position, world.
    ankle: Vec3,
    /// Toe pitch, radians (positive lifts the toe).
    pitch: f32,
    /// How far forward of the hips the foot is, -1..1 (arm swing).
    swing: f32,
    /// The ground's normal under a planted foot (+Y in the air).
    normal: Vec3,
}

/// Solves the pose. `ground` finds the floor's height and normal under
/// a point (a ray cast into the rigid world), `None` over nothing.
pub(super) fn solve(input: &PoseInput, ground: &dyn Fn(Vec3) -> Option<(f32, Vec3)>) -> Pose {
    let mut solved = Pose::new();
    let f = input.forward;
    let up = Vec3::Y;
    // The figure's lateral (glTF: +X is lateral, +Z forward).
    let lateral = up.cross(f);
    let flat = Vec3::new(input.velocity.x, 0.0, input.velocity.z);
    let speed = flat.length();
    let moving = ramp(speed, 0.05, 1.0);
    let running = ramp(speed, 1.6, 3.0);
    let air = input.air.clamp(0.0, 1.0);
    let push = input.push.clamp(0.0, 1.0);
    let still = 1.0 - moving;
    // Breathing and the weight shift run on periods that divide the
    // shuttle's, so a run of whole shuttle periods ends in step.
    let period = SHUTTLE_PERIOD as f32 * 0.001;
    let breath = (input.time * TAU * 2.0 / period).sin() * still * (1.0 - air);

    let stride = input.stride;
    let stance = lerp(0.62, 0.45, running);
    let root = input.feet + up * input.settle;

    // Feet on the ground: planted in stance, arcing forward in swing.
    let ground_foot = |offset: f32, side: f32| -> Foot {
        let p = (input.phase + offset).rem_euclid(1.0);
        let half = stance * stride * 0.5;
        let (along, lift, pitch, swing) = if p < stance {
            let along = stride * (stance * 0.5 - p);
            // The heel rolls onto the toe at the end of the stance.
            let toe_off = ramp(p, stance * 0.7, stance) * -0.35;
            (along, 0.0, toe_off, 1.0 - 2.0 * p / stance)
        } else {
            let u = (p - stance) / (1.0 - stance);
            let eased = u * u * (3.0 - 2.0 * u);
            let along = -half + 2.0 * half * eased;
            let height = lerp(0.1, 0.24, running) * (PI * u).sin();
            let pitch = lerp(-0.45, 0.25, ramp(u, 0.0, 0.85));
            (along, height, pitch, -1.0 + 2.0 * eased)
        };
        // Standing, the weight rests a little more on the leading foot.
        let along = along * moving + still * if side > 0.0 { 0.06 } else { -0.04 };
        let lift = lift * moving;
        let base = root + f * along + lateral * (side * HIP_HALF * (1.05 + 0.3 * still));
        let floor = |point: Vec3| ground(point).map_or(root.y, |(height, _)| height);
        let (here, normal) = ground(base).unwrap_or((root.y, up));
        let under = if p < stance {
            here
        } else {
            let u = (p - stance) / (1.0 - stance);
            let from = floor(root + f * (-half * moving) + lateral * (side * HIP_HALF));
            let to = floor(root + f * (half * moving) + lateral * (side * HIP_HALF));
            here.max(lerp(from, to, u))
        };
        // Flat on the ground under it while planted, level in a swing.
        let planted = if p < stance {
            1.0
        } else {
            1.0 - (PI * (p - stance) / (1.0 - stance)).sin()
        };
        Foot {
            ankle: Vec3::new(base.x, under + ANKLE + lift, base.z),
            pitch: pitch * moving,
            swing: swing * moving,
            normal: up.lerp(normal, planted * (1.0 - lift.min(0.1) * 10.0 * moving)),
        }
    };

    // Feet in the air: tucked while rising, reaching down while falling.
    let rising = ramp(input.rise, -1.5, 1.5);
    let air_foot = |side: f32, hips: Vec3| -> Foot {
        let lead = if side > 0.0 { 1.0 } else { -1.0 };
        let tuck = Vec3::new(0.0, -0.55, 0.12 + 0.1 * lead);
        let reach_down = Vec3::new(0.0, -0.8, 0.06 + 0.14 * lead);
        let local = tuck * rising + reach_down * (1.0 - rising);
        Foot {
            ankle: hips + f * local.z + up * local.y + lateral * (side * HIP_HALF * 1.2),
            pitch: lerp(-0.4, 0.1, rising),
            swing: lead * 0.4,
            normal: up,
        }
    };

    // The hips: lower at speed and when landing, bobbing twice a stride.
    let bob = (input.phase * TAU * 2.0).cos() * (0.012 + 0.022 * running) * moving;
    let crouch = 0.035 * running + 0.08 * push;
    // Standing, the weight drifts slowly from foot to foot.
    let shift = (input.time * TAU / period).sin() * 0.018 * still * (1.0 - air);
    let mut hips =
        root + up * (HIP_HEIGHT - crouch + bob + input.dip) - f * (0.13 * push) + lateral * shift;
    let left_ground = ground_foot(0.0, 1.0);
    let right_ground = ground_foot(0.5, -1.0);
    let left_air = air_foot(1.0, hips);
    let right_air = air_foot(-1.0, hips);
    let blend = |g: Foot, a: Foot| Foot {
        ankle: g.ankle.lerp(a.ankle, air),
        pitch: lerp(g.pitch, a.pitch, air),
        swing: lerp(g.swing, a.swing, air),
        normal: g.normal.lerp(a.normal, air).try_normalize().unwrap_or(up),
    };
    let feet = [blend(left_ground, left_air), blend(right_ground, right_air)];

    // Lower the hips until both feet can be reached.
    let legs = (THIGH + SHIN) * 0.985;
    let mut drop: f32 = 0.0;
    for (foot, side) in feet.iter().zip([1.0_f32, -1.0]) {
        let joint = hips + lateral * (side * HIP_HALF);
        let offset = foot.ankle - joint;
        let across = Vec3::new(offset.x, 0.0, offset.z).length().min(legs * 0.98);
        let height = (legs * legs - across * across).sqrt();
        drop = drop.max(-offset.y - height);
    }
    hips -= up * drop.clamp(0.0, 0.35);

    // The pelvis turns with the stride; the torso turns against it and
    // leans with the gait, the push and the lean state.
    let swing_left = feet[0].swing;
    let yaw = f.x.atan2(f.z);
    let heading = Quat::from_rotation_y(yaw);
    let twist = 0.1 * swing_left * moving * (1.0 - push);
    let pelvis_turn = heading
        * Quat::from_rotation_z(input.roll * 0.4 + 0.05 * swing_left * moving)
        * Quat::from_rotation_y(twist);
    solved.push(
        Piece::Pelvis,
        Mat4::from_trs(hips + up * 0.05, pelvis_turn, Vec3::new(1.0, 1.0, 0.72)),
        false,
    );

    // Legs.
    for (foot, side) in feet.iter().zip([1.0_f32, -1.0]) {
        let joint = hips + lateral * (side * HIP_HALF);
        let pole = f + lateral * (side * 0.12);
        let (knee, ankle) = reach(joint, foot.ankle, THIGH, SHIN, pole);
        solved.ball(joint, 0.07);
        solved.bone(Piece::Thigh, joint, knee, Quat::IDENTITY);
        solved.ball(knee, 0.056);
        solved.bone(Piece::Shin, knee, ankle, Quat::IDENTITY);
        solved.ball(ankle, 0.04);
        let foot_turn =
            Quat::from_rotation_arc(up, foot.normal) * heading * Quat::from_rotation_x(-foot.pitch);
        let toe = foot_turn.rotate(Vec3::new(0.0, -0.042, 0.055));
        solved.push(
            Piece::Foot,
            Mat4::from_trs(ankle + toe, foot_turn, Vec3::ONE),
            false,
        );
    }

    // Torso.
    // Pushing, the whole body leans into the load from planted feet.
    let lean = input.pitch * (1.0 - push) + 0.48 * push + 0.03 * breath;
    let torso_turn = heading
        * Quat::from_rotation_x(lean)
        * Quat::from_rotation_z(input.roll)
        * Quat::from_rotation_y(-twist * 1.6);
    let spine = hips + up * WAIST;
    solved.ball(spine, 0.085);
    let lift = 1.0 + 0.012 * breath;
    solved.push(
        Piece::Torso,
        Mat4::from_trs(spine, torso_turn, Vec3::new(1.0, lift, 0.66)),
        false,
    );
    let neck = spine + torso_turn.rotate(Vec3::new(0.0, NECK_Y * lift - 0.03, 0.0));
    let head_turn = torso_turn
        * Quat::from_rotation_x(-lean * 0.55 + 0.12 * push - 0.02 * breath)
        * Quat::from_rotation_y(twist * 1.2);
    let head = neck + head_turn.rotate(Vec3::new(0.0, 0.19, 0.015));
    solved.bone(Piece::Neck, neck, head, Quat::IDENTITY);
    solved.push(
        Piece::Head,
        Mat4::from_trs(head, head_turn, Vec3::new(0.095, 0.125, 0.108)),
        false,
    );

    // Arms: swinging against the legs, reaching forward to push, thrown
    // up for a jump and out for balance in a fall.
    for (index, side) in [1.0_f32, -1.0].into_iter().enumerate() {
        let shoulder =
            spine + torso_turn.rotate(Vec3::new(side * SHOULDER_HALF, SHOULDER_Y * lift, -0.01));
        let swing = -feet[index].swing;
        let amplitude = lerp(0.08, 0.38, moving) + 0.26 * running;
        let mut forward_angle = swing * amplitude + 0.06 + 0.05 * breath;
        let mut spread = 0.12 + 0.03 * breath;
        let mut elbow_bend =
            lerp(0.2, 0.5, moving) + 0.75 * running + 0.3 * (swing * 0.5 + 0.5) * moving;
        // In the air.
        forward_angle = lerp(forward_angle, lerp(0.3, 1.2, rising), air);
        spread = lerp(spread, lerp(0.35, 0.9, 1.0 - rising), air);
        elbow_bend = lerp(elbow_bend, lerp(0.5, 0.9, rising), air);
        let arm_turn = torso_turn
            * Quat::from_rotation_z(side * spread)
            * Quat::from_rotation_x(forward_angle);
        let elbow = shoulder + arm_turn.rotate(Vec3::new(0.0, -UPPER_ARM, 0.0));
        let forearm_turn = arm_turn * Quat::from_rotation_x(elbow_bend);
        let wrist = elbow + forearm_turn.rotate(Vec3::new(0.0, -FOREARM, 0.0));
        // Pushing: hands flat on the face of the body ahead.
        let palm = root
            + f * (input.push_reach - 0.015)
            + up * (HIP_HEIGHT + 0.02)
            + lateral * (side * 0.16);
        let (push_elbow, push_wrist) = reach(
            shoulder,
            palm,
            UPPER_ARM,
            // To the finger tips: the hands lie flat on the face.
            FOREARM + 0.15,
            -up + lateral * (side * 0.8),
        );
        let elbow = elbow.lerp(push_elbow, push);
        let wrist = wrist.lerp(push_wrist, push);
        let elbow = shoulder + (elbow - shoulder).try_normalize().unwrap_or(-up) * UPPER_ARM;
        let wrist = elbow + (wrist - elbow).try_normalize().unwrap_or(-up) * FOREARM;
        solved.ball(shoulder, 0.056);
        solved.bone(Piece::UpperArm, shoulder, elbow, Quat::IDENTITY);
        solved.ball(elbow, 0.042);
        solved.bone(Piece::Forearm, elbow, wrist, Quat::IDENTITY);
        let hand_axis = (wrist - elbow).try_normalize().unwrap_or(-up);
        let hand_turn = Quat::from_rotation_arc(-Vec3::Y, hand_axis);
        solved.push(
            Piece::Hand,
            Mat4::from_trs(
                wrist + hand_axis * 0.01,
                hand_turn,
                Vec3::new(1.0, 1.0, 0.62),
            ),
            false,
        );
    }
    solved
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collinear_bend_poles_preserve_both_bone_lengths() {
        for axis in [Vec3::X, Vec3::Y, Vec3::Z] {
            let (middle, end) = reach(Vec3::ZERO, axis, 0.8, 0.6, axis);
            assert!((middle.length() - 0.8).abs() < 1e-5);
            assert!(((end - middle).length() - 0.6).abs() < 1e-5);
            assert!((end - axis).length() < 1e-5);
        }
    }

    #[test]
    fn a_full_pose_keeps_existing_parts() {
        let mut pose = Pose::new();
        for _ in 0..MAX_PARTS {
            pose.push(Piece::Ball, Mat4::IDENTITY, false);
        }
        pose.push(Piece::Ball, Mat4::IDENTITY, true);
        assert_eq!(pose.parts().len(), MAX_PARTS);
        assert!(pose.parts().iter().all(|part| !part.joint));
    }
}
