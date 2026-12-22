//! The movement layer: how a character accelerates, brakes, steers in the air, falls, jumps
//! and crouches. Built only on the public API of [`Character`]; a game that wants another
//! feel drives [`Character::move_and_slide`] itself instead.

use crate::character::Character;
use crate::report::{GroundState, HitKind, MoveReport};
use crate::shape::{CharacterShape, ShapeAnchor};
use renew_fixed::{Angle, Digest, Fixed, Vec3};
use renew_rigid::World;

/// Tunables of the movement layer. Speeds in m/s, accelerations in m/s², times in seconds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MovementSettings {
    /// Top speed walking on the ground. Default 5.
    pub walk_speed: Fixed,
    /// Top speed while crouched. Default 2.5.
    pub crouch_speed: Fixed,
    /// Horizontal speed air control steers toward; momentum above it is kept. Default 5.
    pub air_speed: Fixed,
    /// Acceleration toward the input on the ground. Default 40.
    pub ground_acceleration: Fixed,
    /// Deceleration on the ground with no input (or above top speed). Default 30.
    pub braking: Fixed,
    /// Speed-proportional ground friction, 1/s: adds to braking and turns the velocity
    /// toward the input direction. Default 8.
    pub ground_friction: Fixed,
    /// Fraction of the ground acceleration available in the air and while sliding. Default 0.35.
    pub air_control: Fixed,
    /// Horizontal deceleration in the air with no input. Default 0.
    pub air_braking: Fixed,
    /// Speed-proportional horizontal drag in the air, 1/s. Default 0.
    pub air_drag: Fixed,
    /// Multiplier of the world's gravity. Default 1.
    pub gravity_scale: Fixed,
    /// Extra multiplier of gravity while falling (above 1 for a snappier fall). Default 1.
    pub fall_gravity_scale: Fixed,
    /// Terminal falling speed; zero or less for none. Default 50.
    pub max_fall_speed: Fixed,
    /// Upward speed of a jump (see [`MovementSettings::jump_speed_for_height`]). Default 5.5.
    pub jump_speed: Fixed,
    /// How long holding jump keeps the upward speed at `jump_speed`, for a higher jump the
    /// longer it is held. Default 0 (off).
    pub jump_hold_time: Fixed,
    /// Upward speed is multiplied by this when jump is released while still rising, for a
    /// lower jump on a tap. Default 0.5; 1 turns it off.
    pub jump_release_factor: Fixed,
    /// How long after walking off an edge a jump is still allowed. Default 0.1.
    pub coyote_time: Fixed,
    /// How long a jump pressed too early (in the air) waits to fire on landing. Default 0.1.
    pub jump_buffer_time: Fixed,
    /// Extra jumps allowed in the air before landing again. Default 0.
    pub air_jumps: u32,
    /// Whether the character can jump off ground too steep to stand on. Default false.
    pub jump_while_sliding: bool,
    /// Speed-proportional drag while sliding down steep ground, 1/s. Default 0.
    pub slide_friction: Fixed,
    /// The shape used while crouched, or `None` for no crouching.
    pub crouch_shape: Option<CharacterShape>,
    /// What stays put when crouching or standing in the air (on the ground the feet do).
    /// Default [`ShapeAnchor::Top`]: crouching in the air tucks the legs up.
    pub crouch_anchor_in_air: ShapeAnchor,
    /// Fastest turn toward the wanted facing, radians per second. Default 4 pi.
    pub turn_rate: Fixed,
    /// Turn to face the direction of the input when no facing is given. Default true.
    pub orient_to_movement: bool,
    /// When positive, ground acceleration, braking and friction are multiplied by
    /// `min(1, surface friction × this)`, so slippery materials are slippery. Default 0 (the
    /// surface is ignored).
    pub surface_friction: Fixed,
}

impl Default for MovementSettings {
    fn default() -> Self {
        Self {
            walk_speed: Fixed::from_int(5),
            crouch_speed: Fixed::from_milli(2500),
            air_speed: Fixed::from_int(5),
            ground_acceleration: Fixed::from_int(40),
            braking: Fixed::from_int(30),
            ground_friction: Fixed::from_int(8),
            air_control: Fixed::from_milli(350),
            air_braking: Fixed::ZERO,
            air_drag: Fixed::ZERO,
            gravity_scale: Fixed::ONE,
            fall_gravity_scale: Fixed::ONE,
            max_fall_speed: Fixed::from_int(50),
            jump_speed: Fixed::from_milli(5500),
            jump_hold_time: Fixed::ZERO,
            jump_release_factor: Fixed::HALF,
            coyote_time: Fixed::from_ratio(1, 10),
            jump_buffer_time: Fixed::from_ratio(1, 10),
            air_jumps: 0,
            jump_while_sliding: false,
            slide_friction: Fixed::ZERO,
            crouch_shape: None,
            crouch_anchor_in_air: ShapeAnchor::Top,
            turn_rate: Fixed::PI * Fixed::from_int(4),
            orient_to_movement: true,
            surface_friction: Fixed::ZERO,
        }
    }
}

impl MovementSettings {
    /// The settings with every number clamped to its range: speeds, accelerations, drags,
    /// scales, times and the turn rate at least zero (a terminal speed of zero means none),
    /// the release factor within 0 to 1. [`Movement::update`] uses this.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let p = |v: Fixed| v.max(Fixed::ZERO);
        Self {
            walk_speed: p(self.walk_speed),
            crouch_speed: p(self.crouch_speed),
            air_speed: p(self.air_speed),
            ground_acceleration: p(self.ground_acceleration),
            braking: p(self.braking),
            ground_friction: p(self.ground_friction),
            air_control: p(self.air_control),
            air_braking: p(self.air_braking),
            air_drag: p(self.air_drag),
            gravity_scale: p(self.gravity_scale),
            fall_gravity_scale: p(self.fall_gravity_scale),
            max_fall_speed: p(self.max_fall_speed),
            jump_speed: p(self.jump_speed),
            jump_hold_time: p(self.jump_hold_time),
            jump_release_factor: self.jump_release_factor.clamp(Fixed::ZERO, Fixed::ONE),
            coyote_time: p(self.coyote_time),
            jump_buffer_time: p(self.jump_buffer_time),
            air_jumps: self.air_jumps,
            jump_while_sliding: self.jump_while_sliding,
            slide_friction: p(self.slide_friction),
            crouch_shape: self.crouch_shape,
            crouch_anchor_in_air: self.crouch_anchor_in_air,
            turn_rate: p(self.turn_rate),
            orient_to_movement: self.orient_to_movement,
            surface_friction: p(self.surface_friction),
        }
    }

    /// The take-off speed that reaches `height` metres under a gravity of `gravity` m/s²
    /// (its magnitude): `sqrt(2 g h)`.
    #[must_use]
    pub fn jump_speed_for_height(height: Fixed, gravity: Fixed) -> Fixed {
        (Fixed::TWO * gravity.abs() * height.max(Fixed::ZERO)).sqrt_or_zero()
    }

    fn write_digest(&self, d: &mut Digest) {
        for v in [
            self.walk_speed,
            self.crouch_speed,
            self.air_speed,
            self.ground_acceleration,
            self.braking,
            self.ground_friction,
            self.air_control,
            self.air_braking,
            self.air_drag,
            self.gravity_scale,
            self.fall_gravity_scale,
            self.max_fall_speed,
            self.jump_speed,
            self.jump_hold_time,
            self.jump_release_factor,
            self.coyote_time,
            self.jump_buffer_time,
            self.slide_friction,
            self.turn_rate,
            self.surface_friction,
        ] {
            d.write_fixed(v);
        }
        d.write_u32(self.air_jumps);
        d.write_bool(self.jump_while_sliding);
        d.write_bool(self.orient_to_movement);
        d.write_u8(anchor_tag(self.crouch_anchor_in_air));
        write_shape(d, self.crouch_shape);
    }
}

/// What the player (or an AI) asks for this tick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MovementInput {
    /// Wanted direction of travel, world space. Its part along the character's up is
    /// ignored; its length (clamped to 1) scales the top speed, for analog sticks.
    pub direction: Vec3,
    /// Jump is held. A press is the tick it becomes held.
    pub jump: bool,
    /// Crouch is held.
    pub crouch: bool,
    /// Wanted facing; `None` faces the direction of travel when
    /// [`MovementSettings::orient_to_movement`] is on.
    pub facing: Option<Angle>,
}

/// What the movement layer did in one update.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MovementEvents {
    /// A jump from the ground (or within the coyote time, or off a slope).
    pub jumped: bool,
    /// A jump in the air, using up one of the air jumps.
    pub air_jumped: bool,
    /// The character crouched.
    pub crouched: bool,
    /// The character stood up.
    pub stood_up: bool,
    /// Standing up was wanted but there was no room.
    pub stand_blocked: bool,
    /// What the collision core reported for the move.
    pub moved: MoveReport,
}

/// The movement layer's state for one character.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Movement {
    settings: MovementSettings,
    crouching: bool,
    standing_shape: Option<CharacterShape>,
    jump_was_held: bool,
    buffer_left: Fixed,
    coyote_left: Fixed,
    hold_left: Fixed,
    jumping: bool,
    air_jumps_used: u32,
}

impl Movement {
    /// A movement layer with `settings`, standing, not jumping.
    #[must_use]
    pub fn new(settings: MovementSettings) -> Self {
        Self {
            settings,
            crouching: false,
            standing_shape: None,
            jump_was_held: false,
            buffer_left: Fixed::ZERO,
            coyote_left: Fixed::ZERO,
            hold_left: Fixed::ZERO,
            jumping: false,
            air_jumps_used: 0,
        }
    }

    /// The settings.
    #[must_use]
    pub fn settings(&self) -> &MovementSettings {
        &self.settings
    }

    /// The settings, to tune between updates.
    pub fn settings_mut(&mut self) -> &mut MovementSettings {
        &mut self.settings
    }

    /// Whether the character is crouched.
    #[must_use]
    pub fn is_crouching(&self) -> bool {
        self.crouching
    }

    /// Whether a jump is still rising under the variable-height rules.
    #[must_use]
    pub fn is_jumping(&self) -> bool {
        self.jumping
    }

    /// Air jumps used since the character last stood on the ground.
    #[must_use]
    pub fn air_jumps_used(&self) -> u32 {
        self.air_jumps_used
    }

    /// Advances one tick: turns the input into a velocity, moves the character with
    /// [`Character::move_and_slide`], and handles jumping and crouching.
    pub fn update(
        &mut self,
        character: &mut Character,
        world: &mut World,
        input: &MovementInput,
        dt: Fixed,
    ) -> MovementEvents {
        let mut events = MovementEvents::default();
        if dt <= Fixed::ZERO {
            return events;
        }
        let s = self.settings.sanitized();
        let up = character.up();
        let ground = *character.ground();
        let grounded = ground.state == GroundState::Grounded;
        let sliding = ground.state == GroundState::Sliding;

        if grounded {
            self.coyote_left = s.coyote_time;
            self.air_jumps_used = 0;
        } else {
            self.coyote_left = (self.coyote_left - dt).max(Fixed::ZERO);
        }
        // A press stays wanted on the tick it is made and the next one, and for the buffer
        // time after that: a press on the tick that lands fires on the next one even with no
        // buffer time.
        let pressed = input.jump && !self.jump_was_held;
        self.jump_was_held = input.jump;
        if pressed {
            self.buffer_left = s.jump_buffer_time + dt;
        }

        self.update_crouch(character, world, input.crouch, grounded, &mut events);

        let dir = horizontal(input.direction, up).clamp_length(Fixed::ONE);
        let mut v = self.steered_velocity(character, world, input, dir, dt);

        self.jump(&s, &mut v, up, grounded, sliding, &mut events);
        if self.jumping {
            let rise = v.dot(up);
            if !input.jump {
                if rise > Fixed::ZERO {
                    v -= up * (rise - rise * s.jump_release_factor);
                }
                self.jumping = false;
            } else if rise <= Fixed::ZERO && !events.jumped && !events.air_jumped {
                self.jumping = false;
            }
        }

        Self::turn(&s, character, input, dir, dt);
        events.moved = character.move_and_slide(world, v, dt);
        if character.is_grounded() && !events.jumped && !events.air_jumped {
            self.jumping = false;
        }
        if character.hits().iter().any(|h| h.kind == HitKind::Ceiling) {
            // Holding jump does not press the character against a ceiling.
            self.hold_left = Fixed::ZERO;
        }
        if !pressed {
            self.buffer_left = (self.buffer_left - dt).max(Fixed::ZERO);
        }
        events
    }

    /// The velocity the input asks for, before jumping: ground acceleration and friction,
    /// sliding under gravity, or air control and gravity.
    fn steered_velocity(
        &mut self,
        character: &Character,
        world: &World,
        input: &MovementInput,
        dir: Vec3,
        dt: Fixed,
    ) -> Vec3 {
        let s = self.settings.sanitized();
        let up = character.up();
        let ground = *character.ground();
        let grounded = ground.state == GroundState::Grounded;
        let top = if self.crouching {
            s.crouch_speed
        } else if grounded {
            s.walk_speed
        } else {
            s.air_speed
        };
        let target = dir * top;
        let gravity = world.gravity() * s.gravity_scale;
        let mut v = character.velocity();

        match ground.state {
            GroundState::Grounded => {
                let grip = Self::grip(&s, character, world);
                v = ground_velocity(
                    horizontal(v, up),
                    target,
                    s.ground_acceleration * grip,
                    s.braking * grip,
                    s.ground_friction * grip,
                    dt,
                );
            }
            GroundState::Sliding => {
                // The input may not push up into the slope.
                let mut target = target;
                if let Some(away) = horizontal(ground.normal, up).unit() {
                    let into = target.dot(away);
                    if into < Fixed::ZERO {
                        target -= away * into;
                    }
                }
                v += gravity * dt;
                v -= v * (s.slide_friction * dt).min(Fixed::ONE);
                v = steer(v, up, target, s.ground_acceleration * s.air_control, dt);
            }
            GroundState::Airborne => {
                let mut flat = horizontal(v, up);
                if dir == Vec3::ZERO {
                    flat = flat.move_towards(Vec3::ZERO, s.air_braking * dt);
                }
                flat -= flat * (s.air_drag * dt).min(Fixed::ONE);
                let mut rise = v.dot(up);
                let holding = self.jumping && input.jump && self.hold_left > Fixed::ZERO;
                if holding {
                    rise = rise.max(s.jump_speed);
                    self.hold_left -= dt;
                } else {
                    let scale = if rise < Fixed::ZERO {
                        s.fall_gravity_scale
                    } else {
                        Fixed::ONE
                    };
                    rise += gravity.dot(up) * scale * dt;
                    let sideways = horizontal(gravity, up) * (scale * dt);
                    flat += sideways;
                }
                if s.max_fall_speed > Fixed::ZERO {
                    rise = rise.max(-s.max_fall_speed);
                }
                v = steer(
                    flat + up * rise,
                    up,
                    target,
                    s.ground_acceleration * s.air_control,
                    dt,
                );
            }
        }

        v
    }

    fn jump(
        &mut self,
        s: &MovementSettings,
        v: &mut Vec3,
        up: Vec3,
        grounded: bool,
        sliding: bool,
        events: &mut MovementEvents,
    ) {
        if self.buffer_left <= Fixed::ZERO {
            return;
        }
        let from_ground = grounded
            || (sliding && s.jump_while_sliding)
            || (self.coyote_left > Fixed::ZERO && !self.jumping);
        if from_ground {
            events.jumped = true;
        } else if !grounded && self.air_jumps_used < s.air_jumps {
            self.air_jumps_used += 1;
            events.air_jumped = true;
        } else {
            return;
        }
        *v = horizontal(*v, up) + up * s.jump_speed;
        self.jumping = true;
        self.hold_left = s.jump_hold_time;
        self.buffer_left = Fixed::ZERO;
        self.coyote_left = Fixed::ZERO;
    }

    fn update_crouch(
        &mut self,
        character: &mut Character,
        world: &mut World,
        want: bool,
        grounded: bool,
        events: &mut MovementEvents,
    ) {
        let anchor = if grounded {
            ShapeAnchor::Feet
        } else {
            self.settings.crouch_anchor_in_air
        };
        if want && !self.crouching {
            let Some(crouch) = self.settings.crouch_shape else {
                return;
            };
            let standing = character.shape();
            if character.try_set_shape(world, crouch, anchor).is_ok() {
                self.crouching = true;
                self.standing_shape = Some(standing);
                events.crouched = true;
            }
        } else if !want && self.crouching {
            let Some(standing) = self.standing_shape else {
                self.crouching = false;
                return;
            };
            let stood = character.try_set_shape(world, standing, anchor).is_ok()
                || (anchor != ShapeAnchor::Feet
                    && character
                        .try_set_shape(world, standing, ShapeAnchor::Feet)
                        .is_ok());
            if stood {
                self.crouching = false;
                self.standing_shape = None;
                events.stood_up = true;
            } else {
                events.stand_blocked = true;
            }
        }
    }

    /// How much of the ground acceleration the surface allows.
    fn grip(s: &MovementSettings, character: &Character, world: &World) -> Fixed {
        if s.surface_friction <= Fixed::ZERO {
            return Fixed::ONE;
        }
        world
            .collider(character.ground().collider)
            .map_or(Fixed::ONE, |c| {
                (c.material().friction * s.surface_friction).clamp(Fixed::ZERO, Fixed::ONE)
            })
    }

    fn turn(
        s: &MovementSettings,
        character: &mut Character,
        input: &MovementInput,
        dir: Vec3,
        dt: Fixed,
    ) {
        let wanted = input.facing.or_else(|| {
            if !s.orient_to_movement || dir == Vec3::ZERO {
                return None;
            }
            let local = character.rotation().inverse_rotate(dir);
            Some(character.facing() + Angle::atan2(local.x, local.z))
        });
        if let Some(target) = wanted {
            let step = (s.turn_rate.max(Fixed::ZERO) * dt).min(Fixed::PI);
            let facing = character
                .facing()
                .approach(target, Angle::from_radians(step));
            character.set_facing(facing);
        }
    }

    /// FNV-1a over the settings and every piece of state that affects later updates.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        self.settings.write_digest(&mut d);
        d.write_bool(self.crouching);
        write_shape(&mut d, self.standing_shape);
        d.write_bool(self.jump_was_held);
        d.write_fixed(self.buffer_left);
        d.write_fixed(self.coyote_left);
        d.write_fixed(self.hold_left);
        d.write_bool(self.jumping);
        d.write_u32(self.air_jumps_used);
        d.finish()
    }
}

/// The part of `v` perpendicular to the unit vector `up`.
fn horizontal(v: Vec3, up: Vec3) -> Vec3 {
    v - up * v.dot(up)
}

/// Ground acceleration, braking and friction on the horizontal velocity `v` toward `target`.
fn ground_velocity(
    v: Vec3,
    target: Vec3,
    acceleration: Fixed,
    braking: Fixed,
    friction: Fixed,
    dt: Fixed,
) -> Vec3 {
    match target.unit_and_length() {
        Some((dir, top)) => {
            // Friction turns the existing speed toward the input direction.
            let speed = v.length();
            let grip = (friction * dt).min(Fixed::ONE);
            let v = v - (v - dir * speed) * grip;
            if v.length() > top {
                v.move_towards(target, (braking + friction * v.length()) * dt)
            } else {
                v.move_towards(target, acceleration * dt)
            }
        }
        None => v.move_towards(Vec3::ZERO, (braking + friction * v.length()) * dt),
    }
}

/// Accelerates `v` along the horizontal `target` direction by up to `acceleration` until
/// its speed that way reaches the target's, never braking momentum already above it.
fn steer(v: Vec3, up: Vec3, target: Vec3, acceleration: Fixed, dt: Fixed) -> Vec3 {
    let Some((dir, top)) = target.unit_and_length() else {
        return v;
    };
    let along = horizontal(v, up).dot(dir);
    if along >= top {
        return v;
    }
    v + dir * (acceleration * dt).min(top - along)
}

fn anchor_tag(a: ShapeAnchor) -> u8 {
    match a {
        ShapeAnchor::Feet => 0,
        ShapeAnchor::Top => 1,
        ShapeAnchor::Center => 2,
    }
}

fn write_shape(d: &mut Digest, shape: Option<CharacterShape>) {
    match shape {
        None => d.write_u8(0),
        Some(CharacterShape::Capsule { radius, height }) => {
            d.write_u8(1);
            d.write_fixed(radius);
            d.write_fixed(height);
        }
        Some(CharacterShape::Sphere { radius }) => {
            d.write_u8(2);
            d.write_fixed(radius);
        }
        Some(CharacterShape::Box { half_extents }) => {
            d.write_u8(3);
            d.write_vec3(half_extents);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ground_model_accelerates_then_brakes() {
        let dt = Fixed::from_ratio(1, 64);
        let target = Vec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::from_int(5));
        let mut v = Vec3::ZERO;
        for _ in 0..64 {
            v = ground_velocity(
                v,
                target,
                Fixed::from_int(40),
                Fixed::from_int(30),
                Fixed::from_int(8),
                dt,
            );
        }
        assert_eq!(v, target);
        let mut ticks = 0;
        while v != Vec3::ZERO && ticks < 100 {
            v = ground_velocity(
                v,
                Vec3::ZERO,
                Fixed::from_int(40),
                Fixed::from_int(30),
                Fixed::from_int(8),
                dt,
            );
            ticks += 1;
        }
        // 5 m/s against 30 m/s² plus 8/s friction stops in well under a quarter second.
        assert!(ticks < 12, "{ticks}");
    }

    #[test]
    fn steering_keeps_momentum_above_the_target() {
        let up = Vec3::Y;
        let fast = Vec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::from_int(9));
        let target = Vec3::new(Fixed::ZERO, Fixed::ZERO, Fixed::from_int(5));
        assert_eq!(
            steer(fast, up, target, Fixed::from_int(14), Fixed::ONE),
            fast
        );
        let slow = steer(
            Vec3::ZERO,
            up,
            target,
            Fixed::from_int(14),
            Fixed::from_ratio(1, 64),
        );
        assert!(slow.z > Fixed::ZERO && slow.z < Fixed::ONE);
    }

    #[test]
    fn jump_speed_matches_height() {
        let g = Fixed::from_milli(9810);
        let v = MovementSettings::jump_speed_for_height(Fixed::ONE, g);
        // sqrt(2 * 9.81) = 4.429
        assert!((v - Fixed::from_milli(4429)).abs() < Fixed::from_milli(2));
    }
}
