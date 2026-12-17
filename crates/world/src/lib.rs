//! The gameplay object layer: entities, components, queries, events, a 3D
//! hierarchy and an ordered schedule.
//!
//! A [`World`] holds everything a simulation is made of. Entities carry
//! components of any `'static` type; systems are plain functions over
//! `&mut World` that run queries, read and send events, and queue structural
//! changes; a [`Schedule`] runs them in a fixed, declared order.
//!
//! # Contract
//!
//! - **Everything advances per tick, never per frame.** [`Schedule::run`] is
//!   one tick — startup once per world, queued state transitions, every
//!   stage once, then [`World::end_tick`] — and [`Schedule::run_frame`] is a
//!   count of ticks and nothing else. No stage follows the frame rate, so
//!   the state after a given number of ticks, and its digest, do not depend
//!   on how those ticks were grouped into rendered frames.
//! - **Deterministic.** Every query, event read, observer call, command and
//!   system runs in a defined order: entities by ascending index, components
//!   by registration order, events and commands in the order they were sent,
//!   systems by their declared constraints and otherwise by insertion. There
//!   is no hash map, clock, thread or float in the crate.
//! - **Structure needs `&mut World`; values need `&World`.** Spawning,
//!   despawning, inserting and removing take the world exclusively, so they
//!   cannot happen under a running query — queue them with
//!   [`World::commands`]. Component values, resources and events are reached
//!   through `&World` and borrow-checked per type at run time. Borrowing one
//!   type exclusively twice at once is a contract violation: it trips a debug
//!   assertion, and in release the second access sees nothing.
//! - **Observers hold the world shared.** They queue structural changes like
//!   any other code that cannot make them; what they queue is applied as
//!   soon as the change that called them is complete, iteratively, so no
//!   change ever runs inside another.
//! - **Described state is the simulation state.** A component, resource or
//!   event type that implements [`Component`] and is registered is part of
//!   [`World::snapshot`], [`World::digest`], `Clone` and prefabs, and a world
//!   restored or copied from another has exactly its described state.
//!   Anything else is stored and queried like the rest but left out of all
//!   four; [`World::undescribed`] lists it.
//! - **Disabled subtrees are invisible to queries** unless a query asks for
//!   them, and otherwise untouched.
//! - **Every call is total.** Stored bytes are validated before anything
//!   changes; a stale handle, a zero, a reversed range or an absurd count is
//!   answered — with an error or a documented nothing — in bounded time.
//!
//! # Example
//!
//! ```
//! use renew_world::prelude::*;
//!
//! component! { pub struct Velocity(pub Vec3); }
//!
//! fn movement(world: &mut World) {
//!     let dt = world.delta();
//!     world
//!         .query::<(&mut LocalTransform, &Velocity)>()
//!         .for_each(|(transform, velocity)| transform.translation += velocity.0 * dt);
//! }
//!
//! let mut world = World::new();
//! world.register::<Velocity>().expect("the name is not taken");
//! let ball = world.spawn((LocalTransform::IDENTITY, Velocity(Vec3::from_ints(60, 0, 0))));
//!
//! let mut schedule = Schedule::new();
//! schedule.add_system(Stage::Update, movement);
//! schedule.run(&mut world).expect("the schedule has no ordering cycle");
//!
//! let x = world.get::<LocalTransform>(ball).expect("alive").translation.x;
//! assert!((x - Fixed::ONE).abs() < Fixed::from_ratio(1, 100));
//! ```

#![deny(
    clippy::float_arithmetic,
    clippy::print_stdout,
    clippy::print_stderr,
    missing_docs
)]

mod codec;
mod column;
mod commands;
mod event;
mod hierarchy;
mod prefab;
mod query;
mod schedule;
mod snapshot;
mod time;
mod transform;
mod world;

pub use codec::{Component, DecodeError, Encode, EntityMap, Reader, Writer, fnv1a_str};
pub use commands::Commands;
pub use event::{EventBatch, EventReader, Events};
pub use hierarchy::{Children, HierarchyError, Layers, Name, Parent, TagId, Tags};
pub use prefab::{NodeId, Overrides, Prefab, PrefabError};
pub use query::{Mut, Query, QueryData, QueryTerm, ReadOnlyQueryData, ReadOnlyTerm};
pub use renew_ecs::{Entities, Entity};
pub use renew_rng::{Rng, Seed, StreamId};
pub use schedule::{
    IntoSystemConfig, Schedule, ScheduleError, SetConfig, Stage, State, SystemConfig, SystemProbe,
    every, in_state, not, on_event, resource_exists,
};
pub use snapshot::{SNAPSHOT_VERSION, SnapshotError};
pub use time::{Cooldown, FixedClock, Lifetime, Timer, despawn_expired, ticks_for};
pub use transform::{GlobalTransform, LocalTransform, Propagated, propagate_transforms};
pub use world::{Bundle, ComponentId, Joined, RegisterError, World, WorldRng};

/// Everything a gameplay module usually needs, in one import.
pub mod prelude {
    pub use crate::{
        Bundle, Children, Commands, Component, Cooldown, Encode, Entity, EventReader, FixedClock,
        GlobalTransform, IntoSystemConfig, Layers, Lifetime, LocalTransform, Mut, Name, NodeId,
        Overrides, Parent, Prefab, Schedule, SetConfig, Stage, State, StreamId, TagId, Tags, Timer,
        World, component, despawn_expired, encode_enum, every, in_state, not, on_event,
        propagate_transforms, resource_exists,
    };
    pub use renew_fixed::{Angle, Fixed, Quat, Transform3, Vec2, Vec3};
}
