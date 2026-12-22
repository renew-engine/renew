//! Tunable settings of the collision core and the description a character is built from.

use crate::shape::CharacterShape;
use renew_fixed::{Angle, Digest, Fixed, Vec3};
use renew_rigid::Filter;

/// What happens to the velocity of a moving ground when the character leaves it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlatformLeave {
    /// The ground's velocity at the support point is added to the character's.
    AddVelocity,
    /// As `AddVelocity`, but a downward part is dropped, so jumping off a descending
    /// platform keeps the full jump height.
    AddUpwardVelocity,
    /// The character keeps only its own velocity.
    Ignore,
}

/// Settings of the collision core. Replace them between moves with
/// [`crate::Character::set_config`], which clamps every number to its range (see
/// [`CharacterConfig::sanitized`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CharacterConfig {
    /// Gap kept between the shape and every surface, metres. Default 0.01; at least 0.002.
    pub skin_width: Fixed,
    /// Most slide iterations in one move, default 6, 1 to 16.
    pub max_iterations: u32,
    /// Steepest ground the character can stand and walk on, default 45 degrees.
    pub max_slope: Angle,
    /// Highest step the character climbs without jumping, metres. Default 0.35; 0 turns
    /// stepping off.
    pub max_step_height: Fixed,
    /// How far the character is pulled down onto ground below it while walking (down steps
    /// and over the crest of a ramp), metres. Default 0.35; 0 turns snapping off.
    pub snap_distance: Fixed,
    /// How far, horizontally, the character's axis may hang past the edge it stands on before
    /// it slides off, metres, unless there is ground under the axis within a step. Default 0.15.
    pub perch_radius: Fixed,
    /// Collision layers that block the character (a rigid collider blocks it when the
    /// collider's layer shares a bit with this mask). Default: all.
    pub collision_mask: u32,
    /// Mass of the character, kg, used when pushing and being pushed. Default 80.
    pub mass: Fixed,
    /// Most force the character pushes a dynamic body with, newtons. Default 400; 0 turns
    /// pushing off.
    pub push_force: Fixed,
    /// Where a push is applied: 0 at the contact point, 1 at the height of the body's centre
    /// of mass (keeps tall bodies from toppling). Default 1.
    pub push_height: Fixed,
    /// Multiplier of the weight (mass times gravity) the character presses onto a dynamic
    /// body it stands on. Default 1; 0 turns it off.
    pub weight_scale: Fixed,
    /// Whether the character steps up onto dynamic bodies. Default false: it pushes them.
    pub step_on_dynamic: bool,
    /// What happens to a moving ground's velocity when the character leaves it.
    pub platform_leave: PlatformLeave,
    /// Whether a rotating ground turns the character's facing with it. Default true.
    pub rotate_with_platform: bool,
    /// On a walkable slope: false keeps the horizontal speed (the character covers ground
    /// as on the flat), true keeps the speed along the slope. Default false.
    pub constant_slope_speed: bool,
    /// Most the character is pushed out of overlaps in one move, metres. Default 0.5.
    pub max_depenetration: Fixed,
}

impl Default for CharacterConfig {
    fn default() -> Self {
        Self {
            skin_width: Fixed::from_milli(10),
            max_iterations: 6,
            max_slope: Angle::from_degrees(45),
            max_step_height: Fixed::from_milli(350),
            snap_distance: Fixed::from_milli(350),
            perch_radius: Fixed::from_milli(150),
            collision_mask: u32::MAX,
            mass: Fixed::from_int(80),
            push_force: Fixed::from_int(400),
            push_height: Fixed::ONE,
            weight_scale: Fixed::ONE,
            step_on_dynamic: false,
            platform_leave: PlatformLeave::AddVelocity,
            rotate_with_platform: true,
            constant_slope_speed: false,
            max_depenetration: Fixed::from_milli(500),
        }
    }
}

impl CharacterConfig {
    /// The configuration with every number clamped to its documented range; this is what a
    /// move uses.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let non_negative = |v: Fixed| v.max(Fixed::ZERO);
        let slope = self
            .max_slope
            .signed_bits()
            .clamp(0, Angle::from_degrees(89).signed_bits());
        Self {
            skin_width: self
                .skin_width
                .clamp(Fixed::from_milli(2), Fixed::from_milli(250)),
            max_iterations: self.max_iterations.clamp(1, 16),
            max_slope: Angle::from_signed_bits(slope),
            max_step_height: non_negative(self.max_step_height),
            snap_distance: non_negative(self.snap_distance),
            perch_radius: non_negative(self.perch_radius),
            collision_mask: self.collision_mask,
            mass: self.mass.max(Fixed::from_milli(1)),
            push_force: non_negative(self.push_force),
            push_height: self.push_height.clamp(Fixed::ZERO, Fixed::ONE),
            weight_scale: non_negative(self.weight_scale),
            step_on_dynamic: self.step_on_dynamic,
            platform_leave: self.platform_leave,
            rotate_with_platform: self.rotate_with_platform,
            constant_slope_speed: self.constant_slope_speed,
            max_depenetration: non_negative(self.max_depenetration),
        }
    }

    pub(crate) fn write_digest(&self, d: &mut Digest) {
        d.write_fixed(self.skin_width);
        d.write_u32(self.max_iterations);
        d.write_angle(self.max_slope);
        d.write_fixed(self.max_step_height);
        d.write_fixed(self.snap_distance);
        d.write_fixed(self.perch_radius);
        d.write_u32(self.collision_mask);
        d.write_fixed(self.mass);
        d.write_fixed(self.push_force);
        d.write_fixed(self.push_height);
        d.write_fixed(self.weight_scale);
        d.write_bool(self.step_on_dynamic);
        d.write_u8(match self.platform_leave {
            PlatformLeave::AddVelocity => 0,
            PlatformLeave::AddUpwardVelocity => 1,
            PlatformLeave::Ignore => 2,
        });
        d.write_bool(self.rotate_with_platform);
        d.write_bool(self.constant_slope_speed);
        d.write_fixed(self.max_depenetration);
    }
}

/// The default collision layer of a character's proxy body: bit 31.
pub const PROXY_LAYER: u32 = 1 << 31;

/// The kinematic body a character keeps in the rigid world so that other bodies collide with
/// it, queries see it and its contacts can push it.
///
/// The proxy's layer should be bits that only character proxies use: a character's own
/// sweeps leave its proxy out by body, and a sweep that must also leave out a moving ground
/// splits the query along these bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ProxyDesc {
    /// Layer and mask of the proxy collider. Default: layer [`PROXY_LAYER`], mask all.
    pub filter: Filter,
    /// How much smaller than the character shape the proxy is on every side, metres.
    /// Bodies may enter this margin before they meet the proxy, which lets the controller
    /// handle slow contact itself. Default 0.02.
    pub inset: Fixed,
}

impl Default for ProxyDesc {
    fn default() -> Self {
        Self {
            filter: Filter::new(PROXY_LAYER, u32::MAX),
            inset: Fixed::from_milli(20),
        }
    }
}

/// Everything needed to create a [`crate::Character`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct CharacterDesc {
    /// The collision shape.
    pub shape: CharacterShape,
    /// Where the feet start, world space.
    pub position: Vec3,
    /// Starting yaw about the up direction (local +Z is forward).
    pub facing: Angle,
    /// Unit up direction. Default +Y.
    pub up: Vec3,
    /// Core settings.
    pub config: CharacterConfig,
    /// The kinematic proxy body, or `None` for a character the rigid world does not see.
    pub proxy: Option<ProxyDesc>,
}

impl CharacterDesc {
    /// A character of `shape` with its feet at `position`, default settings and a proxy.
    #[must_use]
    pub fn new(shape: CharacterShape, position: Vec3) -> Self {
        Self {
            shape,
            position,
            facing: Angle::ZERO,
            up: Vec3::Y,
            config: CharacterConfig::default(),
            proxy: Some(ProxyDesc::default()),
        }
    }

    /// The same description with `config`.
    #[must_use]
    pub fn with_config(mut self, config: CharacterConfig) -> Self {
        self.config = config;
        self
    }

    /// The same description with `proxy` (or none).
    #[must_use]
    pub fn with_proxy(mut self, proxy: Option<ProxyDesc>) -> Self {
        self.proxy = proxy;
        self
    }

    /// The same description facing `facing`.
    #[must_use]
    pub fn with_facing(mut self, facing: Angle) -> Self {
        self.facing = facing;
        self
    }

    /// The same description with the unit up direction `up`.
    #[must_use]
    pub fn with_up(mut self, up: Vec3) -> Self {
        self.up = up;
        self
    }
}
