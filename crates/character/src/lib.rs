//! Kinematic character movement over the rigid-body world: sweeps, sliding, steps, slopes,
//! ground snapping and moving platforms.
//!
//! Two layers:
//!
//! - [`Character`] is the collision core. It moves a capsule, sphere or box through a
//!   [`renew_rigid::World`] by collide-and-slide with a skin width, keeps track of the ground
//!   (grounded, sliding, airborne), climbs steps, follows and snaps to slopes, rides moving
//!   and rotating bodies, pushes dynamic bodies with a limited force and is pushed by them,
//!   refuses shape changes that do not fit, and reports every surface it met. It applies no
//!   gravity and no acceleration: the caller hands it the velocity it wants each tick.
//! - [`Movement`] is a movement layer on top, written only against the public API of
//!   [`Character`]: acceleration, braking and friction, air control, gravity, jumps with
//!   coyote time, buffering, variable height and air jumps, crouching and turning. A game
//!   that wants a different feel drops it and drives [`Character::move_and_slide`] itself.
//!
//! Everything is `renew_fixed` fixed point and deterministic; [`Character::digest`] and
//! [`Movement::digest`] cover all state that affects later ticks. Call the character once per
//! tick after [`renew_rigid::World::step`].
//!
//! ```
//! use renew_character::{Character, CharacterDesc, CharacterShape, Movement, MovementInput,
//!                       MovementSettings};
//! use renew_fixed::{Fixed, Vec3};
//! use renew_rigid::{BodyDesc, ColliderDesc, World, WorldConfig};
//!
//! let mut world = World::new(WorldConfig::default());
//! let ground = world.create_body(&BodyDesc::fixed());
//! world.create_collider(ground, &ColliderDesc::plane()).unwrap();
//!
//! let shape = CharacterShape::capsule(Fixed::from_milli(300), Fixed::from_milli(1800));
//! let mut character = Character::new(&mut world, &CharacterDesc::new(shape, Vec3::ZERO)).unwrap();
//! let mut movement = Movement::new(MovementSettings::default());
//! let input = MovementInput { direction: Vec3::Z, ..MovementInput::default() };
//! let dt = Fixed::from_ratio(1, 64);
//! for _ in 0..64 {
//!     world.step(dt);
//!     movement.update(&mut character, &mut world, &input, dt);
//! }
//! assert!(character.is_grounded());
//! assert!(character.position().z > Fixed::from_int(3));
//! ```

#![deny(clippy::print_stdout, clippy::print_stderr)]
#![deny(clippy::float_arithmetic)]
#![warn(missing_docs)]
#![allow(
    clippy::module_name_repetitions,
    clippy::too_many_arguments,
    clippy::struct_excessive_bools,
    clippy::similar_names
)]

mod character;
mod config;
mod motion;
mod movement;
mod report;
mod shape;
mod util;

pub use character::{Character, MAX_HITS};
pub use config::{CharacterConfig, CharacterDesc, PROXY_LAYER, PlatformLeave, ProxyDesc};
pub use movement::{Movement, MovementEvents, MovementInput, MovementSettings};
pub use report::{CharacterError, CharacterHit, Ground, GroundState, HitKind, MoveReport};
pub use shape::{CharacterShape, ShapeAnchor};
