//! The collision core: a kinematic character that moves and slides through a rigid world.
//! This file holds its state, construction, accessors, shape changes and digest; the stages
//! of a move are in `motion.rs`.

use crate::config::{CharacterConfig, CharacterDesc, ProxyDesc};
use crate::report::{CharacterError, CharacterHit, Ground, GroundState, MoveReport};
use crate::shape::{CharacterShape, ShapeAnchor};
use renew_fixed::{Angle, Digest, Fixed, Quat, Transform3, Vec3};
use renew_rigid::{
    BodyDesc, BodyHandle, ColliderDesc, ColliderHandle, QueryFilter, QueryScratch, Shape,
    ShapeContact, World,
};

/// Most hits kept per move; further hits are still resolved but not reported.
pub const MAX_HITS: usize = 16;

/// Most distinct bodies one move pushes.
pub(crate) const MAX_PUSHED: usize = 8;

/// Largest speed component a move accepts, m/s.
const MAX_SPEED: Fixed = Fixed::from_int(1000);

/// The kinematic body standing in for the character in the rigid world.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Proxy {
    pub(crate) body: BodyHandle,
    pub(crate) collider: ColliderHandle,
    pub(crate) desc: ProxyDesc,
}

/// Where the character stands on a moving body, in that body's frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Anchor {
    pub(crate) body: BodyHandle,
    pub(crate) local: Vec3,
    pub(crate) rotation: Quat,
}

/// A kinematic character in a rigid world: the collision core.
///
/// Each tick, after [`World::step`], call [`Character::move_and_slide`] with the velocity the
/// character wants. The core rides moving ground, is pushed out of overlaps and by bodies that
/// strike it, slides along what it meets, climbs steps, follows slopes, snaps down onto ground
/// while walking, pushes dynamic bodies, and reports what it touched. It applies no gravity:
/// a caller that wants the character to fall or to slide down steep ground adds gravity to the
/// velocity it passes (the [`crate::Movement`] layer does).
///
/// While the character has ground under it, its velocity is relative to that ground; while
/// walking, the part of the requested velocity along `up` is ignored unless it leaves the
/// ground (more than 1 cm/s upward relative to the ground), which is how a jump is made.
///
/// Cloning copies everything, the proxy's handles included: a clone and its original refer to
/// the same proxy body, which is what a rollback snapshot taken together with a clone of the
/// world wants. A character dropped without [`Character::remove`] leaves its proxy body in
/// the world.
#[derive(Clone, Debug)]
pub struct Character {
    pub(crate) shape: CharacterShape,
    pub(crate) rigid: Shape,
    pub(crate) position: Vec3,
    pub(crate) up: Vec3,
    pub(crate) facing: Angle,
    pub(crate) shape_rotation: Quat,
    pub(crate) velocity: Vec3,
    pub(crate) config: CharacterConfig,
    pub(crate) ground: Ground,
    pub(crate) anchor: Option<Anchor>,
    pub(crate) proxy: Option<Proxy>,
    // Per-move scratch, cleared or overwritten by every move.
    pub(crate) report: MoveReport,
    pub(crate) hits: Vec<CharacterHit>,
    pub(crate) contacts: Vec<ShapeContact>,
    pub(crate) targets: Vec<(Fixed, u8)>,
    pub(crate) impulses: Vec<(BodyHandle, Vec3, Vec3)>,
    pub(crate) pushed: [(BodyHandle, Fixed); MAX_PUSHED],
    pub(crate) pushed_len: usize,
    /// Working memory of the rigid world's shape queries, so that they do not allocate.
    pub(crate) scratch: QueryScratch,
}

impl Character {
    /// Creates a character, and its proxy body when the description asks for one, then settles
    /// it: it is pushed out of anything it overlaps and finds the ground it touches.
    ///
    /// # Errors
    ///
    /// [`CharacterError::InvalidShape`] for a shape that is not valid or is too small for the
    /// proxy inset; [`CharacterError::Rigid`] if the world refuses the proxy collider.
    pub fn new(world: &mut World, desc: &CharacterDesc) -> Result<Self, CharacterError> {
        if !desc.shape.is_valid() {
            return Err(CharacterError::InvalidShape);
        }
        let up = desc.up.unit().unwrap_or(Vec3::Y);
        let mut character = Self {
            shape: desc.shape,
            rigid: desc.shape.to_rigid(),
            position: desc.position,
            up,
            facing: desc.facing,
            shape_rotation: Quat::IDENTITY,
            velocity: Vec3::ZERO,
            config: desc.config.sanitized(),
            ground: Ground::airborne(up),
            anchor: None,
            proxy: None,
            report: MoveReport::default(),
            hits: Vec::with_capacity(MAX_HITS),
            contacts: Vec::with_capacity(32),
            targets: Vec::with_capacity(32),
            impulses: Vec::with_capacity(MAX_PUSHED),
            pushed: [(BodyHandle::INVALID, Fixed::ZERO); MAX_PUSHED],
            pushed_len: 0,
            scratch: QueryScratch::default(),
        };
        character.shape_rotation = character.rotation_for(desc.shape);
        if let Some(proxy) = desc.proxy {
            character.proxy = Some(character.create_proxy(world, proxy)?);
        }
        character.settle(world);
        Ok(character)
    }

    /// Removes the character's proxy body from the world.
    pub fn remove(self, world: &mut World) {
        if let Some(p) = self.proxy {
            world.remove_body(p.body);
        }
    }

    fn create_proxy(&self, world: &mut World, desc: ProxyDesc) -> Result<Proxy, CharacterError> {
        let inset = desc.inset.max(Fixed::ZERO);
        let shape = self
            .shape
            .inset(inset)
            .ok_or(CharacterError::InvalidShape)?;
        let desc = ProxyDesc { inset, ..desc };
        let body = world.create_body(
            &BodyDesc::kinematic()
                .at(self.center())
                .rotated(self.shape_rotation),
        );
        match world.create_collider(
            body,
            &ColliderDesc::new(shape.to_rigid()).with_filter(desc.filter),
        ) {
            Ok(collider) => Ok(Proxy {
                body,
                collider,
                desc,
            }),
            Err(e) => {
                world.remove_body(body);
                Err(e.into())
            }
        }
    }

    // ---- reading ----

    /// The feet: bottom centre of the shape, world space.
    #[must_use]
    pub fn position(&self) -> Vec3 {
        self.position
    }

    /// The middle of the shape, world space.
    #[must_use]
    pub fn center(&self) -> Vec3 {
        self.position + self.up * self.shape.half_height()
    }

    /// Pose of the shape's middle: the rotation is the facing about `up` (for round shapes
    /// too, so it can place a model).
    #[must_use]
    pub fn pose(&self) -> Transform3 {
        Transform3::new(self.center(), self.rotation())
    }

    /// Rotation taking +Y to `up` and +Z to the facing direction.
    #[must_use]
    pub fn rotation(&self) -> Quat {
        self.tilt() * Quat::from_axis_angle(Vec3::Y, self.facing)
    }

    /// Unit forward direction (the facing, perpendicular to `up`).
    #[must_use]
    pub fn forward(&self) -> Vec3 {
        self.rotation().rotate(Vec3::Z)
    }

    /// The collision shape.
    #[must_use]
    pub fn shape(&self) -> CharacterShape {
        self.shape
    }

    /// The unit up direction.
    #[must_use]
    pub fn up(&self) -> Vec3 {
        self.up
    }

    /// The yaw about `up`.
    #[must_use]
    pub fn facing(&self) -> Angle {
        self.facing
    }

    /// The character's own velocity, m/s: relative to its ground while it has ground under
    /// it, world velocity while airborne.
    #[must_use]
    pub fn velocity(&self) -> Vec3 {
        self.velocity
    }

    /// The world velocity, m/s: own velocity plus the ground's while supported.
    #[must_use]
    pub fn world_velocity(&self) -> Vec3 {
        if self.ground.is_supported() {
            self.velocity + self.ground.velocity
        } else {
            self.velocity
        }
    }

    /// The ground under the character, as found at the end of the last move.
    #[must_use]
    pub fn ground(&self) -> &Ground {
        &self.ground
    }

    /// Whether the character stands on walkable ground.
    #[must_use]
    pub fn is_grounded(&self) -> bool {
        self.ground.state == GroundState::Grounded
    }

    /// Surfaces met during the last move, in the order they were met (at most [`MAX_HITS`]).
    #[must_use]
    pub fn hits(&self) -> &[CharacterHit] {
        &self.hits
    }

    /// What happened during the last move.
    #[must_use]
    pub fn last_report(&self) -> MoveReport {
        self.report
    }

    /// The kinematic proxy body, if the character has one.
    #[must_use]
    pub fn proxy_body(&self) -> Option<BodyHandle> {
        self.proxy.map(|p| p.body)
    }

    /// The proxy's collider, if the character has one.
    #[must_use]
    pub fn proxy_collider(&self) -> Option<ColliderHandle> {
        self.proxy.map(|p| p.collider)
    }

    /// The core settings.
    #[must_use]
    pub fn config(&self) -> &CharacterConfig {
        &self.config
    }

    /// Cosine of the steepest walkable slope.
    #[must_use]
    pub fn walkable_cos(&self) -> Fixed {
        self.config.max_slope.cos()
    }

    // ---- writing ----

    /// Replaces the core settings (clamped to their ranges).
    pub fn set_config(&mut self, config: CharacterConfig) {
        self.config = config.sanitized();
    }

    /// Sets the own velocity without moving (see [`Character::velocity`] for its frame).
    pub fn set_velocity(&mut self, velocity: Vec3) {
        self.velocity = clamp_speed(velocity);
    }

    /// Turns the character. A box character may end up overlapping a wall; the next move
    /// pushes it out.
    pub fn set_facing(&mut self, facing: Angle) {
        self.facing = facing;
        self.shape_rotation = self.rotation_for(self.shape);
    }

    /// Changes the up direction (normalised; a zero vector is ignored). The ground is kept
    /// until the next move re-measures it.
    pub fn set_up(&mut self, up: Vec3) {
        if let Some(u) = up.unit() {
            self.up = u;
            self.shape_rotation = self.rotation_for(self.shape);
        }
    }

    /// Moves the feet to `position` without sweeping, keeps the world velocity, drops the
    /// ground and settles as [`Character::new`] does. The proxy goes there at once and stays.
    pub fn teleport(&mut self, world: &mut World, position: Vec3) {
        self.velocity = self.world_velocity();
        self.position = position;
        self.ground = Ground::airborne(self.up);
        self.anchor = None;
        self.settle(world);
    }

    /// Whether `shape`, placed with `anchor` held where it is now, would fit without
    /// touching anything (it may come no closer than half the skin width to any surface).
    /// Builds its own small query buffers per call; [`Character::try_set_shape`] reuses the
    /// character's.
    #[must_use]
    pub fn fits(&self, world: &World, shape: CharacterShape, anchor: ShapeAnchor) -> bool {
        if !shape.is_valid() {
            return false;
        }
        let feet = self
            .shape
            .anchored_feet(shape, anchor, self.position, self.up);
        self.fits_at(
            world,
            shape,
            feet,
            &mut QueryScratch::default(),
            &mut Vec::new(),
        )
    }

    /// Changes the shape (crouching, standing up, any other change), holding `anchor` where it
    /// is. Refused when the new shape would not fit.
    ///
    /// # Errors
    ///
    /// [`CharacterError::InvalidShape`] for a shape that is not valid or too small for the
    /// proxy inset, [`CharacterError::Blocked`] when it does not fit, and
    /// [`CharacterError::Rigid`] if the world refuses the new proxy collider (the character
    /// is then unchanged).
    pub fn try_set_shape(
        &mut self,
        world: &mut World,
        shape: CharacterShape,
        anchor: ShapeAnchor,
    ) -> Result<(), CharacterError> {
        if !shape.is_valid() {
            return Err(CharacterError::InvalidShape);
        }
        let proxy_shape = match self.proxy {
            Some(p) => Some(
                shape
                    .inset(p.desc.inset)
                    .ok_or(CharacterError::InvalidShape)?,
            ),
            None => None,
        };
        let feet = self
            .shape
            .anchored_feet(shape, anchor, self.position, self.up);
        let mut contacts = core::mem::take(&mut self.contacts);
        let mut scratch = core::mem::take(&mut self.scratch);
        let fits = self.fits_at(world, shape, feet, &mut scratch, &mut contacts);
        self.contacts = contacts;
        self.scratch = scratch;
        if !fits {
            return Err(CharacterError::Blocked);
        }
        if let (Some(p), Some(inner)) = (self.proxy.as_mut(), proxy_shape) {
            let collider = world.create_collider(
                p.body,
                &ColliderDesc::new(inner.to_rigid()).with_filter(p.desc.filter),
            )?;
            world.remove_collider(p.collider);
            p.collider = collider;
        }
        self.shape = shape;
        self.rigid = shape.to_rigid();
        self.position = feet;
        self.shape_rotation = self.rotation_for(shape);
        if let Some(a) = self.anchor.as_mut()
            && let Some(body) = world.body(a.body)
        {
            a.local = body.transform().inverse_apply(feet);
        }
        self.place_proxy(world);
        Ok(())
    }

    /// Pushes the character out of overlaps and finds its ground, without moving otherwise.
    pub(crate) fn settle(&mut self, world: &mut World) {
        self.depenetrate(world);
        self.ground = self.probe_ground(world, false);
        self.keep_anchor(world);
        self.place_proxy(world);
    }

    /// Puts the proxy at the character's pose now, and leaves that pose as its kinematic
    /// target so that the next step does not drive it back to an older one.
    pub(crate) fn place_proxy(&self, world: &mut World) {
        if let Some(p) = self.proxy {
            let pose = Transform3::new(self.center(), self.shape_rotation);
            world.set_transform(p.body, pose);
            world.set_kinematic_target(p.body, pose);
        }
    }

    // ---- frames ----

    pub(crate) fn tilt(&self) -> Quat {
        if self.up == Vec3::Y {
            Quat::IDENTITY
        } else {
            Quat::from_rotation_arc(Vec3::Y, self.up)
        }
    }

    pub(crate) fn rotation_for(&self, shape: CharacterShape) -> Quat {
        if shape.is_round() {
            self.tilt()
        } else {
            self.rotation()
        }
    }

    pub(crate) fn pose_at(&self, feet: Vec3) -> Transform3 {
        Transform3::new(
            feet + self.up * self.shape.half_height(),
            self.shape_rotation,
        )
    }

    /// The query filter of the character's own queries: its collision mask, its proxy left out.
    pub(crate) fn filter(&self) -> QueryFilter {
        QueryFilter {
            mask: self.config.collision_mask,
            ignore_body: self.proxy.map(|p| p.body),
            include_sensors: false,
            include_static: true,
            include_dynamic: true,
        }
    }

    fn fits_at(
        &self,
        world: &World,
        shape: CharacterShape,
        feet: Vec3,
        scratch: &mut QueryScratch,
        contacts: &mut Vec<ShapeContact>,
    ) -> bool {
        let rigid = shape.to_rigid();
        let pose = Transform3::new(
            feet + self.up * shape.half_height(),
            self.rotation_for(shape),
        );
        let margin = self.config.skin_width / Fixed::TWO;
        world.shape_contacts_with(&rigid, pose, margin, &self.filter(), scratch, contacts);
        contacts.is_empty()
    }

    // ---- digest ----

    /// FNV-1a over everything that can affect a future move.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut d = Digest::new();
        match self.shape {
            CharacterShape::Capsule { radius, height } => {
                d.write_u8(0);
                d.write_fixed(radius);
                d.write_fixed(height);
            }
            CharacterShape::Sphere { radius } => {
                d.write_u8(1);
                d.write_fixed(radius);
            }
            CharacterShape::Box { half_extents } => {
                d.write_u8(2);
                d.write_vec3(half_extents);
            }
        }
        d.write_vec3(self.position);
        d.write_vec3(self.up);
        d.write_angle(self.facing);
        d.write_vec3(self.velocity);
        self.config.write_digest(&mut d);
        self.ground.write_digest(&mut d);
        d.write_bool(self.anchor.is_some());
        if let Some(a) = self.anchor {
            d.write_u32(a.body.index());
            d.write_u32(a.body.generation());
            d.write_vec3(a.local);
            d.write_quat(a.rotation);
        }
        d.write_bool(self.proxy.is_some());
        if let Some(p) = self.proxy {
            d.write_u32(p.body.index());
            d.write_u32(p.body.generation());
            d.write_u32(p.collider.index());
            d.write_u32(p.collider.generation());
            d.write_u32(p.desc.filter.layer);
            d.write_u32(p.desc.filter.mask);
            d.write_fixed(p.desc.inset);
        }
        d.finish()
    }
}

/// Each component of `v` limited to the largest speed a move accepts.
pub(crate) fn clamp_speed(v: Vec3) -> Vec3 {
    let c = |x: Fixed| x.clamp(-MAX_SPEED, MAX_SPEED);
    Vec3::new(c(v.x), c(v.y), c(v.z))
}
