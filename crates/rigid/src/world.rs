//! The world: bodies, colliders and joints, and everything that edits them.

use crate::body::{
    AxisLocks, Body, BodyDesc, BodyKind, MassProperties, POSITION_LIMIT, VELOCITY_LIMIT,
    clamp_components,
};
use crate::bvh::Bvh;
use crate::collider::{Collider, ColliderDesc, Material};
use crate::contact::{ContactEvent, ContactPair, Manifold, TriggerEvent};
use crate::handle::{Arena, BodyHandle, ColliderHandle, JointHandle};
use crate::joint::{Joint, JointDesc};
use crate::math::{Fnv, Hi, HiMat3, bits, sat, shr_round};
use crate::step::StepScratch;
use crate::{Aabb, Filter, RigidError};
use renew_fixed::{Fixed, Quat, Transform3, Vec3};

/// Tunables of a [`World`]. The defaults suit a 60 Hz tick in metres and kilograms.
///
/// Any values may be written here; a step uses [`WorldConfig::sanitized`], which brings
/// each one into a workable range.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorldConfig {
    /// Gravity, m/s².
    pub gravity: Vec3,
    /// Minimum solver substeps per step (default 4). More substeps make joints and stacks
    /// stiffer at proportional cost. Within the step length bound, motors and drives
    /// keep this rate. Independent ball-joint chains with short links or large mass
    /// ratios can use up to 32 substeps, and high-contrast stacks at least 8.
    pub substeps: u32,
    /// Rounds per substep of solving the joints and then the contacts in turn (default 2;
    /// values below 1 act as 1, above 16 as 16). The joints of a connected group are solved
    /// exactly each round; the rounds let joint limits and motors, and contacts under jointed
    /// bodies (a figure standing on its feet), settle against them.
    pub joint_iterations: u32,
    /// Contact stiffness as a frequency, Hz. Capped at a quarter of the substep rate.
    /// Multiplied by three before capping on supported stacks with mass ratio at least 17:1.
    pub contact_hertz: Fixed,
    /// Contact damping ratio (large values remove bounce from position correction).
    pub contact_damping_ratio: Fixed,
    /// Fastest speed at which overlapping shapes are pushed apart, m/s.
    pub contact_push_velocity: Fixed,
    /// Stiffness of the rows that hold joints together, as a frequency, Hz (default 1000):
    /// each row acts as a spring-damper of this frequency on its own effective mass, so the
    /// joints of a heavy load on a light link stretch by `load / (m ω²)`. The joint rows of
    /// a connected group are solved as one implicit system. Whatever the value, each row
    /// keeps a compliance of at least 2⁻¹² of its own diagonal (so redundant joints share their
    /// load); joint limits use the same value capped at a quarter of the substep rate. Zero
    /// makes the rows as stiff as that floor allows, with no drift correction.
    pub joint_hertz: Fixed,
    /// Damping ratio of rigid joint rows.
    pub joint_damping_ratio: Fixed,
    /// Approach speed below which restitution is ignored, m/s.
    pub restitution_threshold: Fixed,
    /// Overlap the solver leaves uncorrected so resting contacts stay alive, metres.
    pub linear_slop: Fixed,
    /// Distance at which contact points are created ahead of touching, metres.
    pub speculative_margin: Fixed,
    /// How much further ahead contact points are created for a pair that is closing: the
    /// margin of a pair is `speculative_margin` plus the distance its two bodies can close
    /// in one step, that distance capped at this many metres (default 1, which covers
    /// 60 m/s at 60 Hz), so a fast body is stopped at the surface instead of being found
    /// beyond it. Broadphase boxes are swept by the same capped travel. Bodies that outrun
    /// it need `ccd`; a larger value costs more pairs around fast bodies, and the reach can
    /// stop a fast body on the extension of a face it passes within that distance of its
    /// edge (a ghost contact; see the crate README). Zero turns the
    /// extra reach off.
    pub max_speculative_travel: Fixed,
    /// Linear speed below which a body counts as resting, m/s.
    pub sleep_linear: Fixed,
    /// Angular speed below which a body counts as resting, rad/s.
    pub sleep_angular: Fixed,
    /// How long an island must rest before it sleeps, seconds.
    pub time_to_sleep: Fixed,
    /// Whether bodies may sleep at all.
    pub allow_sleep: bool,
    /// Linear speed cap, m/s.
    pub max_linear_velocity: Fixed,
    /// Angular speed cap, rad/s.
    pub max_angular_velocity: Fixed,
}

impl Default for WorldConfig {
    fn default() -> Self {
        Self {
            gravity: Vec3::new(Fixed::ZERO, Fixed::from_ratio(-981, 100), Fixed::ZERO),
            substeps: 4,
            joint_iterations: 2,
            contact_hertz: Fixed::from_int(30),
            contact_damping_ratio: Fixed::from_int(10),
            contact_push_velocity: Fixed::from_int(3),
            joint_hertz: Fixed::from_int(1000),
            joint_damping_ratio: Fixed::from_int(2),
            restitution_threshold: Fixed::ONE,
            linear_slop: Fixed::from_ratio(5, 1000),
            speculative_margin: Fixed::from_ratio(2, 100),
            max_speculative_travel: Fixed::ONE,
            sleep_linear: Fixed::from_ratio(5, 100),
            sleep_angular: Fixed::from_ratio(5, 100),
            time_to_sleep: Fixed::HALF,
            allow_sleep: true,
            max_linear_velocity: Fixed::from_int(400),
            max_angular_velocity: Fixed::from_int(100),
        }
    }
}

impl WorldConfig {
    /// The values a step actually uses: this configuration with every field brought into
    /// the range the simulation can work with. [`World::step`] applies it by itself and
    /// leaves the stored configuration as written.
    ///
    /// Gravity is clamped to ±100,000 m/s² per axis; `substeps` to 1..=64;
    /// `joint_iterations` to 1..=16; the two frequencies to 0..=10,000 Hz and the two
    /// damping ratios to 0..=1,000 (negative values become zero); `contact_push_velocity`
    /// and the two sleep speeds to 0..=10,000; `restitution_threshold` and `time_to_sleep`
    /// to 0..=1,000,000; `linear_slop` to 0..=1 m; `speculative_margin` to 0..=10 m;
    /// `max_speculative_travel` to 0..=1,000 m; `max_linear_velocity` to 0..=1,000,000 m/s
    /// and `max_angular_velocity` to 0..=10,000 rad/s.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let range =
            |v: Fixed, lo: i32, hi: i32| v.max(Fixed::from_int(lo)).min(Fixed::from_int(hi));
        Self {
            gravity: clamp_components(self.gravity, Fixed::from_int(100_000)),
            substeps: self.substeps.clamp(1, 64),
            joint_iterations: self.joint_iterations.clamp(1, 16),
            contact_hertz: range(self.contact_hertz, 0, 10_000),
            contact_damping_ratio: range(self.contact_damping_ratio, 0, 1000),
            contact_push_velocity: range(self.contact_push_velocity, 0, 10_000),
            joint_hertz: range(self.joint_hertz, 0, 10_000),
            joint_damping_ratio: range(self.joint_damping_ratio, 0, 1000),
            restitution_threshold: range(self.restitution_threshold, 0, 1_000_000),
            linear_slop: range(self.linear_slop, 0, 1),
            speculative_margin: range(self.speculative_margin, 0, 10),
            max_speculative_travel: range(self.max_speculative_travel, 0, 1000),
            sleep_linear: range(self.sleep_linear, 0, 10_000),
            sleep_angular: range(self.sleep_angular, 0, 10_000),
            time_to_sleep: range(self.time_to_sleep, 0, 1_000_000),
            allow_sleep: self.allow_sleep,
            max_linear_velocity: range(self.max_linear_velocity, 0, 1_000_000),
            max_angular_velocity: range(self.max_angular_velocity, 0, 10_000),
        }
    }

    fn digest(&self, h: &mut Fnv) {
        h.vec3(self.gravity);
        h.u32(self.substeps);
        h.u32(self.joint_iterations);
        for v in [
            self.contact_hertz,
            self.contact_damping_ratio,
            self.contact_push_velocity,
            self.joint_hertz,
            self.joint_damping_ratio,
            self.restitution_threshold,
            self.linear_slop,
            self.speculative_margin,
            self.max_speculative_travel,
            self.sleep_linear,
            self.sleep_angular,
            self.time_to_sleep,
            self.max_linear_velocity,
            self.max_angular_velocity,
        ] {
            h.fixed(v);
        }
        h.bool(self.allow_sleep);
    }
}

/// Counters of work done, for spotting costs that should not be there (a static collider
/// edited every step, a broadphase gone quadratic). Not simulation state: none of it is
/// part of [`World::digest`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Diagnostics {
    /// Times the tree over static colliders has been rebuilt since the world was made.
    pub static_tree_rebuilds: u64,
    /// Whether that tree is out of date because a static collider was added, removed or
    /// moved since the last step. Until the next step, queries test every static collider
    /// one by one; colliders on moving bodies never cause this.
    pub static_tree_stale: bool,
    /// Box-against-box tests the broadphase has made between moving colliders, in total.
    pub broadphase_tests: u64,
    /// Pairs the narrowphase has examined, in total.
    pub narrowphase_tests: u64,
}

/// Largest component kept of a force, torque or impulse handed to the world (2⁴⁴ in its
/// unit); anything beyond is clamped, which keeps every product downstream inside 128 bits.
const LOAD_LIMIT: Fixed = Fixed::from_bits(1 << 60);

/// `value * mass >> 32` at full width, rounded to nearest: a Q32 quantity scaled by a
/// Q31.32 mass. Saturates far above anything a body can hold, so sums of a few of these
/// cannot overflow.
fn times_mass(value: i128, mass: i128) -> i128 {
    const CEILING: i128 = 1 << 120;
    const HALF: i128 = 1 << 31;
    match value.checked_mul(mass) {
        Some(product) if product >= 0 => (product.saturating_add(HALF) >> 32).min(CEILING),
        Some(product) => -((product.saturating_neg().saturating_add(HALF) >> 32).min(CEILING)),
        None if (value < 0) != (mass < 0) => -CEILING,
        None => CEILING,
    }
}

/// A deterministic rigid-body world.
///
/// Holds every body, collider, joint and persistent contact. Cloning it
/// clones the whole simulation state (shared geometry is reference-counted),
/// which is how rollback is done: keep a clone, restore it, re-step.
#[derive(Clone, Debug)]
pub struct World {
    pub(crate) config: WorldConfig,
    pub(crate) bodies: Arena<Body>,
    pub(crate) colliders: Arena<Collider>,
    pub(crate) joints: Arena<Joint>,
    /// Live pairs, sorted by `(collider a index, collider b index)`.
    pub(crate) pairs: Vec<ContactPair>,
    /// `(body slot, pair position)` for both bodies of every pair, sorted, so
    /// [`World::body_contacts`] finds a body's pairs without scanning all of them. Derived
    /// from `pairs` and rebuilt whenever that list changes; not state.
    pub(crate) body_pairs: Vec<(u32, u32)>,
    pub(crate) tick: u64,
    /// Tree over the colliders of static bodies; rebuilt when they change.
    pub(crate) static_tree: Bvh,
    /// Collider index for each item of `static_tree`.
    pub(crate) static_list: Vec<u32>,
    /// Collider indices on kinematic and dynamic bodies, ascending; kept current by every edit.
    pub(crate) moving_list: Vec<u32>,
    /// Whether `static_tree` and `static_list` no longer match the static colliders.
    pub(crate) static_dirty: bool,
    /// Diagnostics: rebuilds of `static_tree`, broadphase box tests, narrowphase pair tests.
    pub(crate) tree_rebuilds: u64,
    pub(crate) broadphase_tests: u64,
    pub(crate) narrowphase_tests: u64,
    pub(crate) contact_events: Vec<ContactEvent>,
    pub(crate) trigger_events: Vec<TriggerEvent>,
    pub(crate) joint_breaks: Vec<JointHandle>,
    /// Reused working memory; never read across steps.
    pub(crate) scratch: StepScratch,
    /// Emptied manifold lists kept for reuse.
    pub(crate) manifold_pool: Vec<Vec<Manifold>>,
    /// The last no-collision group handed out.
    pub(crate) last_group: u32,
    /// Pairs of body indices (low, high) told not to collide, sorted.
    pub(crate) ignored_pairs: Vec<(u32, u32)>,
    /// End events raised by removals since the last step, delivered with the next one.
    pub(crate) pending_contact_events: Vec<ContactEvent>,
    pub(crate) pending_trigger_events: Vec<TriggerEvent>,
}

impl Default for World {
    fn default() -> Self {
        Self::new(WorldConfig::default())
    }
}

fn body_handle(index: u32, generation: u32) -> BodyHandle {
    BodyHandle::from_parts(index, generation)
}

impl World {
    /// An empty world.
    #[must_use]
    pub fn new(config: WorldConfig) -> Self {
        Self {
            config,
            bodies: Arena::default(),
            colliders: Arena::default(),
            joints: Arena::default(),
            pairs: Vec::new(),
            body_pairs: Vec::new(),
            tick: 0,
            static_tree: Bvh::default(),
            static_list: Vec::new(),
            moving_list: Vec::new(),
            static_dirty: false,
            tree_rebuilds: 0,
            broadphase_tests: 0,
            narrowphase_tests: 0,
            contact_events: Vec::new(),
            trigger_events: Vec::new(),
            joint_breaks: Vec::new(),
            scratch: StepScratch::default(),
            manifold_pool: Vec::new(),
            last_group: 0,
            ignored_pairs: Vec::new(),
            pending_contact_events: Vec::new(),
            pending_trigger_events: Vec::new(),
        }
    }

    /// A fresh no-collision group: colliders created with it (see
    /// [`ColliderDesc::with_group`]) never collide with each other.
    pub fn new_collision_group(&mut self) -> u32 {
        self.last_group = self.last_group.wrapping_add(1).max(1);
        self.last_group
    }

    /// The tunables.
    #[must_use]
    pub fn config(&self) -> &WorldConfig {
        &self.config
    }

    /// Work counters; see [`Diagnostics`].
    #[must_use]
    pub fn diagnostics(&self) -> Diagnostics {
        Diagnostics {
            static_tree_rebuilds: self.tree_rebuilds,
            static_tree_stale: self.static_dirty,
            broadphase_tests: self.broadphase_tests,
            narrowphase_tests: self.narrowphase_tests,
        }
    }

    /// The tunables, for editing between steps. Any values are accepted; see
    /// [`WorldConfig::sanitized`] for what a step makes of them.
    pub fn config_mut(&mut self) -> &mut WorldConfig {
        &mut self.config
    }

    /// Gravity, m/s².
    #[must_use]
    pub fn gravity(&self) -> Vec3 {
        self.config.gravity
    }

    /// Sets gravity and wakes every body.
    pub fn set_gravity(&mut self, gravity: Vec3) {
        self.config.gravity = gravity;
        for (_, _, body) in self.bodies.iter_mut() {
            body.sleeping = false;
            body.sleep_time = Fixed::ZERO;
        }
    }

    /// Number of steps taken.
    #[must_use]
    pub fn tick(&self) -> u64 {
        self.tick
    }

    // ---- bodies ----

    /// Creates a body with no colliders. A dynamic body starts as a 1 kg point with the
    /// inertia of a small ball and takes its real mass from the colliders attached to it.
    /// Any description is accepted; see [`BodyDesc`] for how extreme values are treated.
    pub fn create_body(&mut self, desc: &BodyDesc) -> BodyHandle {
        let mut body = Body::new(desc);
        if body.kind == BodyKind::Dynamic {
            Self::apply_default_mass(&mut body);
        }
        let (index, generation) = self.bodies.insert(body);
        body_handle(index, generation)
    }

    /// Removes a body together with its colliders and every joint attached to it.
    pub fn remove_body(&mut self, body: BodyHandle) -> bool {
        let Some(removed) = self.bodies.remove(body.index(), body.generation()) else {
            return false;
        };
        for collider in &removed.colliders {
            self.detach_collider(*collider);
        }
        let index = body.index();
        self.ignored_pairs
            .retain(|(a, b)| *a != index && *b != index);
        let attached: Vec<JointHandle> = self
            .joints
            .iter()
            .filter(|(_, _, j)| j.body_a == body || j.body_b == body)
            .map(|(i, g, _)| JointHandle::from_parts(i, g))
            .collect();
        for joint in attached {
            self.remove_joint(joint);
        }
        true
    }

    /// Whether the handle names a live body.
    #[must_use]
    pub fn contains_body(&self, body: BodyHandle) -> bool {
        self.bodies.get(body.index(), body.generation()).is_some()
    }

    /// The body, if the handle is live.
    #[must_use]
    pub fn body(&self, body: BodyHandle) -> Option<&Body> {
        self.bodies.get(body.index(), body.generation())
    }

    pub(crate) fn body_mut(&mut self, body: BodyHandle) -> Option<&mut Body> {
        self.bodies.get_mut(body.index(), body.generation())
    }

    /// Every body in ascending index order.
    pub fn bodies(&self) -> impl Iterator<Item = (BodyHandle, &Body)> {
        self.bodies.iter().map(|(i, g, b)| (body_handle(i, g), b))
    }

    /// Number of live bodies.
    #[must_use]
    pub fn body_count(&self) -> usize {
        self.bodies.len()
    }

    /// Wakes the body and marks it edited, so the next step looks at its pairs again
    /// whatever its kind.
    fn wake_body(body: &mut Body) {
        body.sleeping = false;
        body.sleep_time = Fixed::ZERO;
        body.edited = true;
    }

    /// Wakes the body if the handle is still live; a removed body has nothing to wake.
    fn wake_handle(&mut self, handle: BodyHandle) {
        if let Some(body) = self.body_mut(handle) {
            Self::wake_body(body);
        }
    }

    fn list_moving(&mut self, collider_index: u32) {
        if let Err(at) = self.moving_list.binary_search(&collider_index) {
            self.moving_list.insert(at, collider_index);
        }
    }

    /// Takes a collider out of the moving list; false if it was not there (a static one).
    fn unlist_moving(&mut self, collider_index: u32) -> bool {
        match self.moving_list.binary_search(&collider_index) {
            Ok(at) => {
                self.moving_list.remove(at);
                true
            }
            Err(_) => false,
        }
    }

    fn edit_body(&mut self, handle: BodyHandle, edit: impl FnOnce(&mut Body)) -> bool {
        let Some(body) = self.body_mut(handle) else {
            return false;
        };
        edit(body);
        Self::wake_body(body);
        true
    }

    /// Teleports the body origin to `pose`. Velocities are kept.
    ///
    /// Works on every kind of body. The next step re-examines everything the body now
    /// overlaps and wakes sleeping bodies it has been put into or taken away from. The
    /// position is clamped to ±2²⁴ m per axis and the rotation normalised.
    pub fn set_transform(&mut self, body: BodyHandle, pose: Transform3) -> bool {
        let ok = self.edit_body(body, |b| {
            b.position = clamp_components(pose.translation, POSITION_LIMIT);
            b.set_rotation(pose.rotation);
            b.sync_com();
        });
        if ok {
            self.refresh_colliders(body);
        }
        ok
    }

    /// Teleports the body origin to `position`.
    pub fn set_position(&mut self, body: BodyHandle, position: Vec3) -> bool {
        let Some(rotation) = self.body(body).map(Body::rotation) else {
            return false;
        };
        self.set_transform(body, Transform3::new(position, rotation))
    }

    /// Sets the body's orientation, pivoting about its origin.
    pub fn set_rotation(&mut self, body: BodyHandle, rotation: Quat) -> bool {
        let Some(position) = self.body(body).map(Body::position) else {
            return false;
        };
        self.set_transform(body, Transform3::new(position, rotation))
    }

    /// Sets the velocity of the centre of mass, m/s (each component clamped to ±2²⁰).
    pub fn set_linear_velocity(&mut self, body: BodyHandle, velocity: Vec3) -> bool {
        self.edit_body(body, |b| {
            if b.kind != BodyKind::Static {
                b.lin_vel = clamp_components(velocity, VELOCITY_LIMIT);
            }
        })
    }

    /// Sets the angular velocity, world rad/s (each component clamped to ±2²⁰).
    pub fn set_angular_velocity(&mut self, body: BodyHandle, velocity: Vec3) -> bool {
        self.edit_body(body, |b| {
            if b.kind != BodyKind::Static {
                b.ang_vel = clamp_components(velocity, VELOCITY_LIMIT);
            }
        })
    }

    /// Asks a kinematic body to arrive at `pose` by the end of the next step.
    ///
    /// The step derives the velocity that gets it there, so dynamic bodies in
    /// the way are pushed with the right speed. No effect on other body kinds.
    pub fn set_kinematic_target(&mut self, body: BodyHandle, pose: Transform3) -> bool {
        self.edit_body(body, |b| {
            if b.kind == BodyKind::Kinematic {
                b.kinematic_target = Some(Transform3::new(
                    clamp_components(pose.translation, POSITION_LIMIT),
                    pose.rotation.normalize(),
                ));
            }
        })
    }

    /// Changes whether the body is static, kinematic or dynamic.
    ///
    /// Refused (returns false) for a stale handle, and for making a body dynamic while it
    /// carries a mesh, height field or plane.
    pub fn set_body_kind(&mut self, body: BodyHandle, kind: BodyKind) -> bool {
        if kind == BodyKind::Dynamic {
            let convex = self
                .body_colliders(body)
                .iter()
                .all(|c| self.collider(*c).is_none_or(|c| c.shape.is_convex()));
            if !convex {
                return false;
            }
        }
        let Some(b) = self.body_mut(body) else {
            return false;
        };
        let old = b.kind;
        b.kind = kind;
        b.kinematic_target = None;
        if kind == BodyKind::Static {
            b.lin_vel = Vec3::ZERO;
            b.ang_vel = Vec3::ZERO;
        }
        Self::wake_body(b);
        if (old == BodyKind::Static) != (kind == BodyKind::Static) {
            // The body's colliders change sides between the static tree and the moving list.
            self.static_dirty = true;
            for i in 0..self.body_colliders(body).len() {
                let index = self.body_colliders(body)[i].index();
                if kind == BodyKind::Static {
                    self.unlist_moving(index);
                } else {
                    self.list_moving(index);
                }
            }
        }
        self.recompute_mass(body);
        true
    }

    /// Sets the body's gravity multiplier.
    pub fn set_gravity_scale(&mut self, body: BodyHandle, scale: Fixed) -> bool {
        self.edit_body(body, |b| b.gravity_scale = scale)
    }

    /// Sets linear and angular drag, 1/s.
    pub fn set_damping(&mut self, body: BodyHandle, linear: Fixed, angular: Fixed) -> bool {
        self.edit_body(body, |b| {
            b.lin_damping = linear.max(Fixed::ZERO);
            b.ang_damping = angular.max(Fixed::ZERO);
        })
    }

    /// Sets which world axes the body is locked on.
    pub fn set_locks(&mut self, body: BodyHandle, locks: AxisLocks) -> bool {
        self.edit_body(body, |b| b.locks = locks)
    }

    /// Turns swept collision on or off for the body.
    pub fn set_ccd(&mut self, body: BodyHandle, enabled: bool) -> bool {
        self.edit_body(body, |b| b.ccd = enabled)
    }

    /// Sets the caller's opaque value. Does not wake the body.
    pub fn set_user_data(&mut self, body: BodyHandle, data: u64) -> bool {
        match self.body_mut(body) {
            Some(b) => {
                b.user_data = data;
                true
            }
            None => false,
        }
    }

    /// Overrides the mass properties computed from the colliders, or restores them with `None`.
    pub fn set_mass_properties(&mut self, body: BodyHandle, props: Option<MassProperties>) -> bool {
        let ok = self.edit_body(body, |b| b.mass_override = props);
        if ok {
            self.recompute_mass(body);
        }
        ok
    }

    /// Wakes a sleeping body.
    pub fn wake(&mut self, body: BodyHandle) -> bool {
        self.edit_body(body, |_| {})
    }

    /// Puts a dynamic body to sleep now. It wakes when touched, jointed to something moving, or edited.
    pub fn put_to_sleep(&mut self, body: BodyHandle) -> bool {
        match self.body_mut(body) {
            Some(b) if b.kind == BodyKind::Dynamic => {
                b.sleeping = true;
                b.lin_vel = Vec3::ZERO;
                b.ang_vel = Vec3::ZERO;
                true
            }
            _ => false,
        }
    }

    // ---- forces ----

    /// Applies `edit` to a dynamic body and wakes it. Whatever the edit did, the accumulated
    /// force and torque are kept within ±2⁴⁴ per component and the velocities within ±2²⁰.
    fn edit_dynamic(&mut self, handle: BodyHandle, edit: impl FnOnce(&mut Body)) -> bool {
        match self.body_mut(handle) {
            Some(body) if body.kind == BodyKind::Dynamic => {
                edit(body);
                body.force = clamp_components(body.force, LOAD_LIMIT);
                body.torque = clamp_components(body.torque, LOAD_LIMIT);
                body.lin_vel = clamp_components(body.lin_vel, VELOCITY_LIMIT);
                body.ang_vel = clamp_components(body.ang_vel, VELOCITY_LIMIT);
                Self::wake_body(body);
                true
            }
            _ => false,
        }
    }

    /// Adds a force (N) at the centre of mass for the next step.
    ///
    /// Like every `apply_*` method: false (and no effect) unless the handle names a live
    /// dynamic body; any vector is accepted, components beyond ±2⁴⁴ being clamped. Forces,
    /// torques and impulses are in real units: on a body simulated scaled down (see
    /// [`Body::mass_fine`]) they are scaled with it, so they cause the velocity change the
    /// real mass would.
    pub fn apply_force(&mut self, body: BodyHandle, force: Vec3) -> bool {
        self.edit_dynamic(body, |b| b.force += b.to_simulated(force))
    }

    /// Adds a force (N) acting at a world point for the next step.
    pub fn apply_force_at_point(
        &mut self,
        body: BodyHandle,
        force: Vec3,
        world_point: Vec3,
    ) -> bool {
        self.edit_dynamic(body, |b| {
            let force = b.to_simulated(force);
            b.force += force;
            b.torque += (world_point - b.com).cross(force);
        })
    }

    /// Adds a torque (N·m) for the next step.
    pub fn apply_torque(&mut self, body: BodyHandle, torque: Vec3) -> bool {
        self.edit_dynamic(body, |b| b.torque += b.to_simulated(torque))
    }

    /// Changes the linear velocity at once by an impulse (N·s) at the centre of mass.
    pub fn apply_impulse(&mut self, body: BodyHandle, impulse: Vec3) -> bool {
        self.edit_dynamic(body, |b| {
            let impulse = b.to_simulated(impulse);
            b.lin_vel += Vec3::new(
                b.inv_mass.mul(impulse.x),
                b.inv_mass.mul(impulse.y),
                b.inv_mass.mul(impulse.z),
            );
        })
    }

    /// Changes the velocities at once by an impulse (N·s) at a world point.
    pub fn apply_impulse_at_point(
        &mut self,
        body: BodyHandle,
        impulse: Vec3,
        world_point: Vec3,
    ) -> bool {
        self.edit_dynamic(body, |b| {
            let impulse = b.to_simulated(impulse);
            b.lin_vel += Vec3::new(
                b.inv_mass.mul(impulse.x),
                b.inv_mass.mul(impulse.y),
                b.inv_mass.mul(impulse.z),
            );
            let world_inv = b.inv_inertia.rotated(&b.rotation.to_mat3());
            let angular = clamp_components((world_point - b.com).cross(impulse), LOAD_LIMIT);
            b.ang_vel += world_inv.mul_vec(angular).scale(Fixed::ONE);
        })
    }

    /// Changes the angular velocity at once by an angular impulse (N·m·s).
    pub fn apply_angular_impulse(&mut self, body: BodyHandle, impulse: Vec3) -> bool {
        self.edit_dynamic(body, |b| {
            let impulse = b.to_simulated(impulse);
            let world_inv = b.inv_inertia.rotated(&b.rotation.to_mat3());
            let impulse = clamp_components(impulse, LOAD_LIMIT);
            b.ang_vel += world_inv.mul_vec(impulse).scale(Fixed::ONE);
        })
    }

    /// Adds a force that would accelerate the body by `acceleration` (m/s²) whatever its mass.
    pub fn apply_acceleration(&mut self, body: BodyHandle, acceleration: Vec3) -> bool {
        self.edit_dynamic(body, |b| {
            let m = b.mass_fine;
            b.force += Vec3::new(
                m.mul(acceleration.x),
                m.mul(acceleration.y),
                m.mul(acceleration.z),
            );
        })
    }

    /// Adds a torque that would give the body the angular acceleration `alpha` (world rad/s²)
    /// whatever its inertia.
    pub fn apply_angular_acceleration(&mut self, body: BodyHandle, alpha: Vec3) -> bool {
        self.edit_dynamic(body, |b| {
            let world_inertia = b.inertia.rotated(&b.rotation.to_mat3());
            let alpha = clamp_components(alpha, LOAD_LIMIT);
            b.torque += world_inertia.mul_vec(alpha).scale(Fixed::ONE);
        })
    }

    /// Sets this body's own speed caps (m/s and rad/s) on top of the world's; zero removes a cap.
    pub fn set_velocity_limits(&mut self, body: BodyHandle, linear: Fixed, angular: Fixed) -> bool {
        match self.body_mut(body) {
            Some(b) => {
                b.max_linear_velocity = linear.max(Fixed::ZERO);
                b.max_angular_velocity = angular.max(Fixed::ZERO);
                true
            }
            None => false,
        }
    }

    /// Turns collision between every collider of two bodies off (`collide == false`) or back
    /// on. Independent of layers, groups and joints; forgotten when either body is removed.
    pub fn set_bodies_collide(&mut self, a: BodyHandle, b: BodyHandle, collide: bool) -> bool {
        if a == b || !self.contains_body(a) || !self.contains_body(b) {
            return false;
        }
        let key = (a.index().min(b.index()), a.index().max(b.index()));
        match (self.ignored_pairs.binary_search(&key), collide) {
            (Ok(at), true) => {
                self.ignored_pairs.remove(at);
            }
            (Err(at), false) => self.ignored_pairs.insert(at, key),
            _ => {}
        }
        for body in [a, b] {
            self.wake_handle(body);
        }
        true
    }

    // ---- colliders ----

    /// Attaches a collider to a body. Several colliders on one body form a compound.
    ///
    /// # Errors
    ///
    /// [`RigidError::StaleBody`] for a dead handle, [`RigidError::InvalidShape`] for a shape
    /// [`crate::Shape::is_valid`] refuses (non-positive or oversized),
    /// [`RigidError::ShapeNeedsStaticBody`] for a mesh, height field or plane on a dynamic
    /// body.
    ///
    /// The local pose is normalised and its translation clamped to ±2²⁴ m per axis. See
    /// [`ColliderDesc::density`] and [`ColliderDesc::mass`] for how the body's mass follows.
    pub fn create_collider(
        &mut self,
        body: BodyHandle,
        desc: &ColliderDesc,
    ) -> Result<ColliderHandle, RigidError> {
        // The body slab and the collider slab are separate fields, so the owner stays
        // borrowed while the collider is inserted and is looked up only once.
        let Some(owner) = self.bodies.get_mut(body.index(), body.generation()) else {
            return Err(RigidError::StaleBody);
        };
        if !desc.shape.is_valid() {
            return Err(RigidError::InvalidShape);
        }
        if !desc.shape.is_convex() && owner.kind == BodyKind::Dynamic {
            return Err(RigidError::ShapeNeedsStaticBody);
        }
        let is_static = owner.kind == BodyKind::Static;
        let local = Transform3::new(
            clamp_components(desc.local.translation, POSITION_LIMIT),
            desc.local.rotation.normalize(),
        );
        let pose = owner.transform() * local;
        let aabb = desc.shape.aabb(&pose);
        let collider = Collider {
            body,
            shape: desc.shape.clone(),
            local,
            density: desc.density,
            mass: desc.mass,
            material: desc.material,
            filter: desc.filter,
            sensor: desc.sensor,
            user_data: desc.user_data,
            group: desc.group,
            pose,
            aabb,
            fat: aabb,
        };
        let (index, generation) = self.colliders.insert(collider);
        let handle = ColliderHandle::from_parts(index, generation);
        owner.colliders.push(handle);
        Self::wake_body(owner);
        if is_static {
            self.static_dirty = true;
        } else {
            self.list_moving(index);
        }
        self.recompute_mass(body);
        Ok(handle)
    }

    /// Removes a collider from the world and from its body's mass.
    pub fn remove_collider(&mut self, collider: ColliderHandle) -> bool {
        let Some(body) = self.collider(collider).map(Collider::body) else {
            return false;
        };
        if let Some(owner) = self.body_mut(body) {
            owner.colliders.retain(|c| *c != collider);
            Self::wake_body(owner);
        }
        self.detach_collider(collider);
        self.recompute_mass(body);
        true
    }

    /// Drops the collider and every pair that mentions it, waking the bodies it touched.
    fn detach_collider(&mut self, collider: ColliderHandle) {
        if self.collider(collider).is_none() {
            return;
        }
        self.drop_collider_pairs(collider.index());
        self.colliders
            .remove(collider.index(), collider.generation());
        if !self.unlist_moving(collider.index()) {
            self.static_dirty = true;
        }
    }

    /// Drops every pair that mentions the collider in slot `index`. Pairs that were in
    /// contact report their end (a contact `End` or a trigger exit) with the next step's
    /// events, so begins and ends always pair up; the bodies involved are woken.
    fn drop_collider_pairs(&mut self, index: u32) {
        let mut i = 0;
        while i < self.pairs.len() {
            let pair = &self.pairs[i];
            if pair.collider_a.index() == index || pair.collider_b.index() == index {
                let removed = self.pairs.remove(i);
                if removed.contact {
                    // Report the end of the contact with the next step's events.
                    let (contacts, triggers) =
                        (self.contact_events.len(), self.trigger_events.len());
                    self.push_end_events(&removed);
                    self.pending_contact_events
                        .extend(self.contact_events.drain(contacts..));
                    self.pending_trigger_events
                        .extend(self.trigger_events.drain(triggers..));
                }
                for body in [removed.body_a, removed.body_b] {
                    self.wake_handle(body);
                }
                let mut list = removed.manifolds;
                list.clear();
                self.manifold_pool.push(list);
            } else {
                i += 1;
            }
        }
        self.index_body_pairs();
    }

    /// Rebuilds `body_pairs` from the pair list.
    pub(crate) fn index_body_pairs(&mut self) {
        self.body_pairs.clear();
        for (i, pair) in self.pairs.iter().enumerate() {
            let at = u32::try_from(i).unwrap_or(u32::MAX);
            self.body_pairs.push((pair.body_a.index(), at));
            self.body_pairs.push((pair.body_b.index(), at));
        }
        self.body_pairs.sort_unstable();
    }

    /// The collider, if the handle is live.
    #[must_use]
    pub fn collider(&self, collider: ColliderHandle) -> Option<&Collider> {
        self.colliders.get(collider.index(), collider.generation())
    }

    /// Every collider in ascending index order.
    pub fn colliders(&self) -> impl Iterator<Item = (ColliderHandle, &Collider)> {
        self.colliders
            .iter()
            .map(|(i, g, c)| (ColliderHandle::from_parts(i, g), c))
    }

    /// The colliders attached to a body, in attachment order (empty for a dead handle).
    #[must_use]
    pub fn body_colliders(&self, body: BodyHandle) -> &[ColliderHandle] {
        self.body(body).map_or(&[], |b| b.colliders.as_slice())
    }

    fn edit_collider(&mut self, handle: ColliderHandle, edit: impl FnOnce(&mut Collider)) -> bool {
        let Some(collider) = self.colliders.get_mut(handle.index(), handle.generation()) else {
            return false;
        };
        edit(collider);
        let body = collider.body;
        self.wake_handle(body);
        true
    }

    /// Replaces a collider's surface properties.
    pub fn set_collider_material(&mut self, collider: ColliderHandle, material: Material) -> bool {
        let ok = self.edit_collider(collider, |c| c.material = material);
        if ok {
            self.refresh_pair_materials(collider.index());
        }
        ok
    }

    /// Replaces a collider's layer and mask. Existing contacts are re-filtered at the next step.
    pub fn set_collider_filter(&mut self, collider: ColliderHandle, filter: Filter) -> bool {
        self.edit_collider(collider, |c| c.filter = filter)
    }

    /// Turns a collider into a sensor or back into a solid.
    ///
    /// Whatever the collider was touching ends first: the next step reports a contact `End`
    /// (or a trigger exit) for each, then the trigger entries (or contact `Begin`s) of the
    /// collider in its new role. Setting the value it already has changes nothing.
    pub fn set_collider_sensor(&mut self, collider: ColliderHandle, sensor: bool) -> bool {
        let Some((body, was)) = self.collider(collider).map(|c| (c.body, c.sensor)) else {
            return false;
        };
        if was == sensor {
            return true;
        }
        // Pairs keep their kind for life, so end this collider's pairs (while it still has
        // its old role, which decides the kind of event) and let the next step remake them.
        self.drop_collider_pairs(collider.index());
        self.edit_collider(collider, |c| c.sensor = sensor);
        self.recompute_mass(body);
        true
    }

    /// World pose of a collider.
    #[must_use]
    pub fn collider_world_pose(&self, collider: ColliderHandle) -> Option<Transform3> {
        self.collider(collider).map(|c| c.pose)
    }

    /// World bounds of a collider.
    #[must_use]
    pub fn collider_aabb(&self, collider: ColliderHandle) -> Option<Aabb> {
        self.collider(collider).map(|c| c.aabb)
    }

    /// Recomputes combined material values on the pairs of one collider.
    fn refresh_pair_materials(&mut self, collider_index: u32) {
        for i in 0..self.pairs.len() {
            let (a, b) = (self.pairs[i].collider_a, self.pairs[i].collider_b);
            if a.index() != collider_index && b.index() != collider_index {
                continue;
            }
            if let (Some(ca), Some(cb)) = (self.collider(a), self.collider(b)) {
                let (friction, restitution, rolling, spinning) =
                    combine_materials(&ca.material, &cb.material);
                let pair = &mut self.pairs[i];
                pair.friction = friction;
                pair.restitution = restitution;
                pair.rolling = rolling;
                pair.spinning = spinning;
            }
        }
    }

    /// Moves a body's colliders to follow it.
    pub(crate) fn refresh_colliders(&mut self, body: BodyHandle) {
        let Some(b) = self.bodies.get(body.index(), body.generation()) else {
            return;
        };
        let pose = Transform3::new(b.position, b.rotation);
        if b.kind == BodyKind::Static && !b.colliders.is_empty() {
            self.static_dirty = true;
        }
        for i in 0..b.colliders.len() {
            let handle = b.colliders[i];
            if let Some(c) = self.colliders.get_mut(handle.index(), handle.generation()) {
                c.pose = pose * c.local;
                c.aabb = c.shape.aabb(&c.pose);
            }
        }
    }

    // ---- mass ----

    /// The mass of a dynamic body nothing gives mass to: a 1 kg point.
    fn apply_default_mass(body: &mut Body) {
        body.mass = Fixed::ONE;
        body.mass_fine = Hi::from_fixed(Fixed::ONE);
        body.inv_mass = Hi::recip_of(Fixed::ONE);
        // A point mass has no inertia; give it that of a 0.5 m ball (2/5 m r² = 0.1 kg·m²)
        // so it can still be spun.
        let unit = Hi::from_fixed(Fixed::ONE);
        body.inertia = HiMat3::diagonal(unit, unit, unit).scaled(Fixed::from_ratio(1, 10));
        body.inv_inertia = body.inertia.inverse();
        body.local_com = Vec3::ZERO;
    }

    /// Rebuilds mass, centre of mass and inertia from the body's colliders or its override.
    ///
    /// Masses are summed at 2⁻³² kg, so a collider of a few milligrams contributes its true
    /// mass. Colliders with zero or negative mass, and sensors, contribute nothing. Only a
    /// dynamic body with no contribution at all (or an override whose mass is not positive)
    /// falls back to the 1 kg default.
    ///
    /// The simulation holds mass and inertia with 31 integer bits (about 2.1e9 kg and
    /// kg·m²). A body whose colliders would exceed either is simulated scaled down as a
    /// whole, mass and inertia by the same power of two, so it keeps its proportions and
    /// stays stable: [`Body::mass`] still reports the real mass, [`Body::mass_fine`] the
    /// one the simulation uses, and the body pushes other bodies as the lighter one. The
    /// numbers of an override are taken as given and saturate at that ceiling one by one.
    /// Inertia too small for 2⁻³² kg·m² reads zero, and the body then does not respond to
    /// torques.
    pub(crate) fn recompute_mass(&mut self, handle: BodyHandle) {
        let Some(body) = self.bodies.get(handle.index(), handle.generation()) else {
            return;
        };
        let old_local_com = body.local_com;
        // The mass the simulation works with, and the real one (they differ only for a
        // body that had to be scaled down).
        let mut fine = Hi::ZERO;
        let mut real = Fixed::ZERO;
        let mut local_com = Vec3::ZERO;
        let mut inertia = HiMat3::ZERO;
        if let Some(props) = body.mass_override {
            fine = Hi::from_fixed(props.mass.max(Fixed::ZERO));
            real = fine.to_fixed();
            local_com = clamp_components(props.local_center, POSITION_LIMIT);
            inertia = HiMat3::from_mat3(&props.inertia);
        } else {
            // First pass: total mass (Q31.32 kg, full width) and its first moment (Q48 kg·m).
            let mut mass = 0i128;
            let mut moment = [0i128; 3];
            let mut parts: Vec<(i128, Vec3, HiMat3)> = Vec::with_capacity(body.colliders.len());
            for c in &body.colliders {
                let Some(col) = self.colliders.get(c.index(), c.generation()) else {
                    continue;
                };
                if col.sensor {
                    continue;
                }
                let info = col.shape.mass_info();
                // Q32 kilograms at full width: a collider may weigh more than the 2³¹ kg
                // the simulation can hold.
                let m = match col.mass {
                    Some(m) => bits(m) << 16,
                    None => (i128::from(info.volume.0) * bits(col.density) + (1 << 15)) >> 16,
                };
                if m <= 0 {
                    continue;
                }
                let center = col.local.apply(info.center);
                let unit = info.unit_inertia.rotated(&col.local.rotation.to_mat3());
                mass = mass.saturating_add(m);
                for (sum, c) in moment.iter_mut().zip([center.x, center.y, center.z]) {
                    *sum = sum.saturating_add(bits(c).saturating_mul(m));
                }
                parts.push((m, center, unit));
            }
            if mass > 0 {
                let mean = |sum: i128| {
                    let half = mass / 2;
                    let q = if sum >= 0 {
                        sum.saturating_add(half) / mass
                    } else {
                        -(sum.saturating_neg().saturating_add(half) / mass)
                    };
                    Fixed::from_bits(sat(q))
                };
                local_com = Vec3::new(mean(moment[0]), mean(moment[1]), mean(moment[2]));
                let sq = |a: i128, b: i128| a.saturating_mul(b);
                let offset = |center: Vec3| {
                    let d = center - local_com;
                    [bits(d.x), bits(d.y), bits(d.z)]
                };
                let length_sq = |d: [i128; 3]| {
                    sq(d[0], d[0])
                        .saturating_add(sq(d[1], d[1]))
                        .saturating_add(sq(d[2], d[2]))
                };
                // Second pass: a bound on every entry of the inertia about the common
                // centre, to find how far the body must be scaled down to fit 63 bits.
                let mut top = mass;
                let mut bound = 0i128;
                for (m, center, unit) in &parts {
                    let mut own = 0i128;
                    for el in unit.m.iter().flatten() {
                        own = own.max(i128::from(*el).saturating_abs());
                    }
                    let reach = own.saturating_add(length_sq(offset(*center)));
                    bound = bound.saturating_add(times_mass(reach, *m));
                }
                top = top.max(bound);
                let down = (128 - top.leading_zeros()).saturating_sub(63);
                fine = Hi(sat(mass >> down));
                real = Fixed::from_bits(shr_round(mass, 16));
                // Third pass: each part's own inertia, shifted to the common centre.
                for (m, center, unit) in &parts {
                    let m = *m >> down;
                    let d = offset(*center);
                    let square = length_sq(d);
                    let mut own = *unit;
                    let mut shift = HiMat3::ZERO;
                    for i in 0..3 {
                        for j in 0..3 {
                            own.m[i][j] = sat(times_mass(i128::from(own.m[i][j]), m));
                            // Parallel axes: m (|d|² δij - di dj).
                            let term = if i == j { square } else { 0 };
                            shift.m[i][j] = sat(times_mass(term.saturating_sub(sq(d[i], d[j])), m));
                        }
                    }
                    inertia = inertia.add(&own).add(&shift);
                }
            }
        }
        let Some(body) = self.bodies.get_mut(handle.index(), handle.generation()) else {
            return;
        };
        if body.kind != BodyKind::Dynamic {
            body.mass = real;
            body.mass_fine = fine;
            body.inv_mass = Hi::ZERO;
            body.inertia = inertia;
            body.inv_inertia = HiMat3::ZERO;
            body.local_com = local_com;
        } else if fine.0 <= 0 {
            Self::apply_default_mass(body);
        } else {
            body.mass = real;
            body.mass_fine = fine;
            body.inv_mass = Hi(sat((1i128 << 64) / i128::from(fine.0)));
            body.inertia = inertia;
            body.inv_inertia = inertia.inverse();
            body.local_com = local_com;
        }
        if body.local_com != old_local_com {
            // The centre moved within the body: keep the material velocity of the origin.
            let shift = body.rotation.rotate(body.local_com - old_local_com);
            body.lin_vel += body.ang_vel.cross(shift);
        }
        body.sync_com();
    }

    // ---- joints ----

    /// Creates a joint between two distinct live bodies.
    ///
    /// # Errors
    ///
    /// [`RigidError::StaleBody`] if either handle is dead, [`RigidError::SameBody`] if they are the same body.
    pub fn create_joint(&mut self, desc: &JointDesc) -> Result<JointHandle, RigidError> {
        if desc.body_a == desc.body_b {
            return Err(RigidError::SameBody);
        }
        if !self.contains_body(desc.body_a) || !self.contains_body(desc.body_b) {
            return Err(RigidError::StaleBody);
        }
        let mut joint = Joint::new(desc);
        joint.frame_a.rotation = joint.frame_a.rotation.normalize();
        joint.frame_b.rotation = joint.frame_b.rotation.normalize();
        let (index, generation) = self.joints.insert(joint);
        for body in [desc.body_a, desc.body_b] {
            self.wake_handle(body);
        }
        Ok(JointHandle::from_parts(index, generation))
    }

    /// Removes a joint, waking both bodies.
    pub fn remove_joint(&mut self, joint: JointHandle) -> bool {
        let Some(removed) = self.joints.remove(joint.index(), joint.generation()) else {
            return false;
        };
        for body in [removed.body_a, removed.body_b] {
            self.wake_handle(body);
        }
        true
    }

    /// The joint, if the handle is live.
    #[must_use]
    pub fn joint(&self, joint: JointHandle) -> Option<&Joint> {
        self.joints.get(joint.index(), joint.generation())
    }

    /// The joint for editing; wakes both of its bodies.
    pub fn joint_mut(&mut self, joint: JointHandle) -> Option<&mut Joint> {
        let (a, b) = self.joint(joint).map(Joint::bodies)?;
        for body in [a, b] {
            self.wake_handle(body);
        }
        self.joints.get_mut(joint.index(), joint.generation())
    }

    /// Every joint in ascending index order.
    pub fn joints(&self) -> impl Iterator<Item = (JointHandle, &Joint)> {
        self.joints
            .iter()
            .map(|(i, g, j)| (JointHandle::from_parts(i, g), j))
    }

    // ---- events and contacts ----

    /// Contact begin / persist / end events of the last step, in ascending collider-pair
    /// order (for one pair: `End` before `Begin` before `Persist`).
    ///
    /// Every `Begin` is matched by exactly one later `End`, whatever ends the contact: the
    /// colliders parting, either being removed, or either changing between solid and sensor.
    /// Ends caused by an edit arrive with the next step's events.
    ///
    /// The slice borrows the world, so the world cannot be edited while it is held. To react
    /// to an event by editing — removing the body that was hit, say — copy what is needed
    /// out first. Events are `Copy`: `let events = world.contact_events().to_vec();` works,
    /// and a `Vec` kept by the caller and refilled with `extend_from_slice` each step does
    /// it without allocating. The handles in an event can be stale by the time it is read
    /// (an `End` raised by a removal names a collider that is gone); every method of the
    /// world takes stale handles and answers `false` or `None`.
    #[must_use]
    pub fn contact_events(&self) -> &[ContactEvent] {
        &self.contact_events
    }

    /// Sensor enter / exit events of the last step, in ascending collider-pair order (for
    /// one pair: exit before enter). Every entry is matched by exactly one later exit.
    ///
    /// Borrowed from the world like [`World::contact_events`]: copy the events out before
    /// editing the world in response to them.
    #[must_use]
    pub fn trigger_events(&self) -> &[TriggerEvent] {
        &self.trigger_events
    }

    /// Joints that broke during the last step, in ascending index order.
    ///
    /// A broken joint stops acting but is not removed: it stays in the world, listed by
    /// [`World::joints`] and holding its slot, until [`World::remove_joint`] is called (or
    /// one of its bodies is removed). Copy the handles out of this slice before removing them.
    #[must_use]
    pub fn joint_break_events(&self) -> &[JointHandle] {
        &self.joint_breaks
    }

    /// Every pair of colliders whose bounds overlap, with its manifolds, in ascending pair
    /// order. Includes pairs that are only near each other; see [`ContactPair::is_touching`].
    pub fn contact_pairs(&self) -> impl Iterator<Item = &ContactPair> {
        self.pairs.iter()
    }

    /// The touching, solid contact pairs that involve `body`, in ascending pair order.
    /// The usual way to ask what a body is standing on or pressed against. Pairs that are
    /// merely close (speculative contact points, a real gap) are not listed.
    pub fn body_contacts(&self, body: BodyHandle) -> impl Iterator<Item = &ContactPair> {
        let slot = body.index();
        let lo = self.body_pairs.partition_point(|e| e.0 < slot);
        let hi = self.body_pairs.partition_point(|e| e.0 <= slot);
        self.body_pairs[lo..hi]
            .iter()
            .filter_map(move |&(_, i)| self.pairs.get(i as usize))
            .filter(move |p| p.contact && !p.sensor && (p.body_a == body || p.body_b == body))
    }

    // ---- candidate enumeration shared by the step and the queries ----

    /// Rebuilds the tree over static colliders if any of them was added, removed or moved.
    /// Colliders on moving bodies never cause a rebuild: their list is edited in place.
    pub(crate) fn rebuild_lists(&mut self) {
        if !self.static_dirty {
            return;
        }
        self.static_list.clear();
        let mut boxes = Vec::new();
        for (index, _, collider) in self.colliders.iter() {
            if self.is_static_collider(collider) {
                self.static_list.push(index);
                boxes.push(collider.aabb);
            }
        }
        self.static_tree = Bvh::build(&boxes);
        self.static_dirty = false;
        self.tree_rebuilds = self.tree_rebuilds.wrapping_add(1);
    }

    fn is_static_collider(&self, collider: &Collider) -> bool {
        self.bodies
            .get(collider.body.index(), collider.body.generation())
            .is_none_or(|b| b.kind == BodyKind::Static)
    }

    /// Calls `visit` with the index of every collider whose world bounds overlap `aabb`.
    ///
    /// Static colliders come first (tree order; ascending index while the tree is stale),
    /// then moving ones in ascending index.
    pub(crate) fn colliders_in_aabb(&self, aabb: &Aabb, mut visit: impl FnMut(u32, &Collider)) {
        if self.static_dirty {
            // A static collider changed since the last step: test the static ones one by one.
            for (index, _, collider) in self.colliders.iter() {
                if collider.aabb.overlaps(*aabb) && self.is_static_collider(collider) {
                    visit(index, collider);
                }
            }
        } else {
            self.static_tree.query(aabb, |item| {
                let index = self.static_list[item as usize];
                if let Some(collider) = self.colliders.at(index) {
                    if collider.aabb.overlaps(*aabb) {
                        visit(index, collider);
                    }
                }
            });
        }
        for &index in &self.moving_list {
            if let Some(collider) = self.colliders.at(index) {
                if collider.aabb.overlaps(*aabb) {
                    visit(index, collider);
                }
            }
        }
    }

    /// Calls `visit` with every collider whose world bounds the segment
    /// `origin + t * dir`, `t` in `[0, max_t]`, may touch. `visit` returns the new `max_t`.
    pub(crate) fn colliders_along_ray(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_t: Fixed,
        mut visit: impl FnMut(u32, &Collider, Fixed) -> Fixed,
    ) {
        let inv = |d: Fixed| {
            if d == Fixed::ZERO {
                Fixed::ZERO
            } else {
                Fixed::ONE / d
            }
        };
        let inv_dir = Vec3::new(inv(dir.x), inv(dir.y), inv(dir.z));
        let mut max_t = max_t;
        if self.static_dirty {
            // A static collider changed since the last step: test the static ones one by one.
            for (index, _, collider) in self.colliders.iter() {
                if crate::bvh::ray_hits_aabb(origin, dir, inv_dir, max_t, &collider.aabb)
                    && self.is_static_collider(collider)
                {
                    max_t = visit(index, collider, max_t);
                }
            }
        } else {
            self.static_tree.raycast(origin, dir, max_t, |item, t| {
                let index = self.static_list[item as usize];
                match self.colliders.at(index) {
                    Some(collider) => {
                        max_t = visit(index, collider, t);
                        max_t
                    }
                    None => t,
                }
            });
        }
        for &index in &self.moving_list {
            if let Some(collider) = self.colliders.at(index) {
                if crate::bvh::ray_hits_aabb(origin, dir, inv_dir, max_t, &collider.aabb) {
                    max_t = visit(index, collider, max_t);
                }
            }
        }
    }

    /// Handle of the collider in slot `index`.
    pub(crate) fn collider_handle(&self, index: u32) -> ColliderHandle {
        ColliderHandle::from_parts(index, self.colliders.generation_at(index))
    }

    // ---- digest ----

    /// A hash of all state that can affect future steps or the handles future calls return:
    /// FNV-1a over the whole configuration, the three slabs (every slot's generation and the
    /// free lists), bodies, colliders, joints, persistent contacts and the end events still
    /// to be delivered, in index order. Two worlds built and stepped the same way have the
    /// same digest on every machine; two worlds with the same digest behave the same from
    /// here on.
    ///
    /// Left out, and why:
    /// - the event lists of the last step ([`World::contact_events`],
    ///   [`World::trigger_events`], [`World::joint_break_events`]): outputs, cleared at the
    ///   start of the next step;
    /// - each pair's [`ContactPair::impulse`] and [`ContactPair::approach_speed`] and its
    ///   began / refreshed marks: outputs of the last step, reset before they are read again;
    /// - each collider's broadphase box: rebuilt from the pose and velocity at the start of
    ///   every step before it is used;
    /// - the tree and list of static colliders and the list of moving ones: derived from the
    ///   colliders (whether the tree is stale *is* hashed, since it changes the order in
    ///   which queries report static colliders);
    /// - working memory (solver slots, scratch buffers, spare manifold lists): nothing in it
    ///   is read before it is rewritten;
    /// - the [`Diagnostics`] counters.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut h = Fnv::new();
        h.u64(self.tick);
        self.config.digest(&mut h);
        h.u32(self.last_group);
        h.bool(self.static_dirty);
        h.u64(self.ignored_pairs.len() as u64);
        for (a, b) in &self.ignored_pairs {
            h.u32(*a);
            h.u32(*b);
        }
        self.bodies.digest_slots(&mut h);
        self.colliders.digest_slots(&mut h);
        self.joints.digest_slots(&mut h);
        let mat = |h: &mut Fnv, m: &HiMat3| {
            for row in &m.m {
                for el in row {
                    h.i64(*el);
                }
            }
        };
        for (index, generation, b) in self.bodies.iter() {
            h.u32(index);
            h.u32(generation);
            h.u32(b.kind as u32);
            h.vec3(b.position);
            h.quat(b.rotation);
            for part in b.rotation_fine {
                h.i64(part);
            }
            h.vec3(b.local_com);
            h.vec3(b.com);
            h.vec3(b.lin_vel);
            h.vec3(b.ang_vel);
            h.vec3(b.force);
            h.vec3(b.torque);
            h.fixed(b.mass);
            h.i64(b.mass_fine.0);
            h.i64(b.inv_mass.0);
            mat(&mut h, &b.inertia);
            mat(&mut h, &b.inv_inertia);
            h.fixed(b.lin_damping);
            h.fixed(b.ang_damping);
            h.fixed(b.gravity_scale);
            h.u32(u32::from(b.locks.0));
            h.bool(b.can_sleep);
            h.bool(b.sleeping);
            h.fixed(b.sleep_time);
            h.bool(b.ccd);
            h.u64(b.user_data);
            h.fixed(b.max_linear_velocity);
            h.fixed(b.max_angular_velocity);
            h.bool(b.edited);
            h.u64(b.colliders.len() as u64);
            for c in &b.colliders {
                h.u32(c.index());
                h.u32(c.generation());
            }
            h.bool(b.mass_override.is_some());
            if let Some(props) = b.mass_override {
                h.fixed(props.mass);
                h.vec3(props.local_center);
                for col in props.inertia.cols {
                    h.vec3(col);
                }
            }
            h.bool(b.kinematic_target.is_some());
            if let Some(target) = b.kinematic_target {
                h.vec3(target.translation);
                h.quat(target.rotation);
            }
        }
        for (index, generation, c) in self.colliders.iter() {
            h.u32(index);
            h.u32(generation);
            h.u32(c.body.index());
            h.u32(c.body.generation());
            c.shape.digest(&mut h);
            h.vec3(c.local.translation);
            h.quat(c.local.rotation);
            h.fixed(c.material.friction);
            h.fixed(c.material.restitution);
            h.u32(c.material.friction_combine as u32);
            h.u32(c.material.restitution_combine as u32);
            h.fixed(c.material.rolling_resistance);
            h.fixed(c.material.spinning_resistance);
            h.u32(c.filter.layer);
            h.u32(c.filter.mask);
            h.bool(c.sensor);
            h.fixed(c.density);
            h.bool(c.mass.is_some());
            h.fixed(c.mass.unwrap_or(Fixed::ZERO));
            h.u64(c.user_data);
            h.u32(c.group);
            h.vec3(c.pose.translation);
            h.quat(c.pose.rotation);
            h.vec3(c.aabb.min);
            h.vec3(c.aabb.max);
        }
        for (index, generation, j) in self.joints.iter() {
            h.u32(index);
            h.u32(generation);
            h.u32(j.body_a.index());
            h.u32(j.body_a.generation());
            h.u32(j.body_b.index());
            h.u32(j.body_b.generation());
            h.vec3(j.frame_a.translation);
            h.quat(j.frame_a.rotation);
            h.vec3(j.frame_b.translation);
            h.quat(j.frame_b.rotation);
            j.digest(&mut h);
        }
        h.u64(self.pairs.len() as u64);
        for pair in &self.pairs {
            h.u32(pair.collider_a.index());
            h.u32(pair.collider_a.generation());
            h.u32(pair.collider_b.index());
            h.u32(pair.collider_b.generation());
            h.u32(pair.body_a.index());
            h.u32(pair.body_b.index());
            h.bool(pair.touching);
            h.bool(pair.contact);
            h.bool(pair.engaged);
            h.bool(pair.sensor);
            h.fixed(pair.friction);
            h.fixed(pair.restitution);
            h.fixed(pair.rolling);
            h.fixed(pair.spinning);
            h.u64(pair.manifolds.len() as u64);
            for m in &pair.manifolds {
                h.u32(m.sub);
                h.vec3(m.normal);
                h.u32(u32::from(m.count));
                h.fixed(m.tangent_impulse[0]);
                h.fixed(m.tangent_impulse[1]);
                h.fixed(m.twist_impulse);
                h.fixed(m.roll_impulse[0]);
                h.fixed(m.roll_impulse[1]);
                for p in m.points() {
                    h.vec3(p.point);
                    h.vec3(p.local_a);
                    h.fixed(p.separation);
                    h.fixed(p.normal_impulse);
                    h.u32(p.feature);
                }
            }
        }
        h.u64(self.pending_contact_events.len() as u64);
        for e in &self.pending_contact_events {
            h.u32(e.phase as u32);
            for c in [e.collider_a, e.collider_b] {
                h.u32(c.index());
                h.u32(c.generation());
            }
            for b in [e.body_a, e.body_b] {
                h.u32(b.index());
                h.u32(b.generation());
            }
            h.vec3(e.point);
            h.vec3(e.normal);
            h.fixed(e.impulse);
            h.fixed(e.approach_speed);
        }
        h.u64(self.pending_trigger_events.len() as u64);
        for e in &self.pending_trigger_events {
            h.bool(e.entered);
            for c in [e.sensor, e.other] {
                h.u32(c.index());
                h.u32(c.generation());
            }
            for b in [e.sensor_body, e.other_body] {
                h.u32(b.index());
                h.u32(b.generation());
            }
        }
        h.0
    }
}

/// Friction, restitution, rolling arm and spinning arm for a pair of surfaces.
pub(crate) fn combine_materials(a: &Material, b: &Material) -> (Fixed, Fixed, Fixed, Fixed) {
    (
        a.friction_combine
            .apply(b.friction_combine, a.friction, b.friction),
        a.restitution_combine
            .apply(b.restitution_combine, a.restitution, b.restitution),
        a.rolling_resistance.max(b.rolling_resistance),
        a.spinning_resistance.max(b.spinning_resistance),
    )
}
