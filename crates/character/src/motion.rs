//! The stages of a move (riding the ground, taking impacts, resolving overlaps, sliding,
//! stepping, finding the ground) and the queries they share.

use crate::character::{Anchor, Character, MAX_HITS, MAX_PUSHED, clamp_speed};
use crate::config::PlatformLeave;
use crate::report::{CharacterHit, Ground, GroundState, HitKind, MoveReport};
use crate::util::{clip_to_planes, horizontal, is_tiny, per_second, twist_angle};
use renew_fixed::{Angle, Fixed, Vec3};
use renew_rigid::{
    BodyHandle, BodyKind, ColliderHandle, QueryFilter, ShapeContact, ShapeHit, World,
};

/// Most blocking planes one move slides along before it stops.
const MAX_PLANES: usize = 4;

/// Most step-ups in one move.
const MAX_STEPS: u32 = 2;

/// Normal-dot-up below which a surface does not face up at all.
const MIN_UP: Fixed = Fixed::from_ratio(1, 20);

/// Speed along up, m/s, above which a character moves away from its ground.
const LEAVE_SPEED: Fixed = Fixed::from_ratio(1, 100);

/// Smallest cosine between a motion and the surface it hits for which the skin is restored
/// by backing off along the motion (below it the whole step is given back).
const MIN_BACKOFF_COS: Fixed = Fixed::from_ratio(1, 64);

/// Relaxation passes over the overlapping contacts.
const DEPENETRATION_PASSES: usize = 6;

/// Normals this little below the walkable limit still count as walkable, so that ground
/// authored at exactly the limit reads the same through sweeps, contacts and rays.
const WALK_TOLERANCE: Fixed = Fixed::from_ratio(1, 1024);

/// Rounding allowance on the step height, metres.
const STEP_TOLERANCE: Fixed = Fixed::from_milli(1);

/// Body kinds as stored beside the contacts.
const STATIC: u8 = 0;
const KINEMATIC: u8 = 1;
const DYNAMIC: u8 = 2;

/// A surface the current move slides along.
#[derive(Clone, Copy, Debug)]
struct Plane {
    /// Unit normal facing the character.
    normal: Vec3,
    /// Speed of the surface along its normal relative to the character's frame, m/s.
    speed: Fixed,
}

/// A successful step-up.
struct Step {
    feet: Vec3,
    height: Fixed,
    normal: Vec3,
    progress: Fixed,
}

/// The running state of one collide-and-slide.
struct Slide {
    motion: Vec3,
    walking: bool,
    ground_normal: Vec3,
    normals: [Vec3; MAX_PLANES],
    count: usize,
    steps: u32,
}

impl Slide {
    fn add_plane(&mut self, normal: Vec3) {
        if self.count < MAX_PLANES {
            self.normals[self.count] = normal;
            self.count += 1;
        }
    }

    fn planes(&self) -> &[Vec3] {
        &self.normals[..self.count]
    }
}

/// One surface met during a slide.
struct Contact {
    hit: ShapeHit,
    /// The part of the motion not yet travelled.
    left: Vec3,
    /// Feet at the stop before the surface.
    feet: Vec3,
    kind: HitKind,
    body_kind: BodyKind,
    /// Velocity of the frame the own velocity is measured in.
    frame: Vec3,
    /// Velocity of the surface at the contact.
    theirs: Vec3,
    /// Closing speed into the surface, m/s.
    closing: Fixed,
}

/// What a slide does after a hit.
enum Flow {
    /// Stop sliding.
    Stop,
    /// The motion was turned along a new ground; carry on.
    Redirected,
    /// The motion was clipped by a blocking plane; carry on unless it now runs backwards.
    Clipped,
}

/// Raises `have`'s component along `normal` to `target` when it is below.
fn relax(have: &mut Vec3, normal: Vec3, target: Fixed) {
    let along = have.dot(normal);
    if target > along {
        *have += normal * (target - along);
    }
}

impl Character {
    /// Moves the character for one tick of `dt` seconds wanting `velocity` (own velocity, see
    /// [`Character::velocity`]), and returns what happened. The velocity afterwards is the
    /// requested one with every blocked part removed, converted between frames when the ground
    /// changes.
    ///
    /// In order: ride the ground's motion since the last move, take the push of bodies that
    /// struck the proxy, resolve overlaps (never into static geometry: a character pressed
    /// against it by a moving body is reported `squeezed` instead), slide (stepping up,
    /// following slopes, pushing dynamic bodies), find the ground (snapping down onto it
    /// while walking), press on a dynamic ground with the character's weight, and send the
    /// proxy to the new pose.
    pub fn move_and_slide(&mut self, world: &mut World, velocity: Vec3, dt: Fixed) -> MoveReport {
        self.hits.clear();
        self.pushed_len = 0;
        self.report = MoveReport::default();
        self.velocity = clamp_speed(velocity);
        if dt <= Fixed::ZERO {
            return self.report;
        }
        let start = self.position;
        self.ride_ground(world, dt);
        self.absorb_impacts(world);
        self.depenetrate(world);

        let up = self.up;
        let mut walking = self.ground.state == GroundState::Grounded;
        if walking && self.velocity.dot(up) > LEAVE_SPEED {
            self.velocity += self.leave_bonus(self.ground.velocity);
            self.ground = Ground::airborne(up);
            self.anchor = None;
            self.report.left_ground = true;
            walking = false;
        }
        let motion = if walking {
            let flat = horizontal(self.velocity, up);
            self.velocity = flat;
            self.along_ground(flat, self.ground.normal) * dt
        } else {
            self.velocity * dt
        };
        let before = self.ground;
        let walking = self.slide(world, motion, walking, dt);
        let after = self.probe_ground(world, walking);
        self.change_ground(before, after);
        self.press_on_ground(world);
        self.keep_anchor(world);
        self.sync_proxy(world);
        self.report.displacement = self.position - start;
        self.report
    }

    // ---- shared queries and measures ----

    fn proxy_inset(&self) -> Fixed {
        self.proxy.map_or(Fixed::ZERO, |p| p.desc.inset)
    }

    /// The gap kept to `collider`: the skin width, plus the proxy inset for another
    /// character's proxy (a collider of a kinematic body whose layer is exactly this
    /// character's proxy layer), so that two characters' shapes keep a skin width between
    /// them rather than overlapping by the inset.
    fn wanted_gap(&self, world: &World, collider: ColliderHandle) -> Fixed {
        let skin = self.config.skin_width;
        let Some(p) = self.proxy else {
            return skin;
        };
        let is_proxy = world.collider(collider).is_some_and(|c| {
            c.filter().layer == p.desc.filter.layer
                && Self::body_kind(world, c.body()) == BodyKind::Kinematic
        });
        if is_proxy { skin + p.desc.inset } else { skin }
    }

    /// The vertical gap above ground of normal `normal` that leaves `gap` along the normal
    /// (at most twice `gap`).
    fn rest_gap(&self, normal: Vec3, gap: Fixed) -> Fixed {
        let n_up = normal.dot(self.up);
        if n_up <= MIN_UP {
            gap
        } else {
            gap.div_or(n_up, gap).min(gap * Fixed::TWO)
        }
    }

    /// Whether ground of this normal can be stood on.
    fn is_walkable(&self, normal: Vec3) -> bool {
        normal.dot(self.up) >= self.walkable_cos() - WALK_TOLERANCE
    }

    /// Sweeps the shape from `feet` by `motion` with the character's filter, also leaving
    /// out `exclude` when given. Uses the character's own query scratch.
    fn sweep(
        &mut self,
        world: &World,
        feet: Vec3,
        motion: Vec3,
        filter: &QueryFilter,
        exclude: Option<BodyHandle>,
    ) -> Option<ShapeHit> {
        let pose = self.pose_at(feet);
        match exclude {
            None => world.cast_shape_with(&self.rigid, pose, motion, filter, &mut self.scratch),
            Some(skip) => world.cast_shape_where(
                &self.rigid,
                pose,
                motion,
                filter,
                &mut |body, _| body != skip,
                &mut self.scratch,
            ),
        }
    }

    /// Moves from `feet` along `motion` until blocked, stopping the wanted gap short of what
    /// it hits (leaving out `exclude` when given). Returns the new feet, the hit, and the
    /// fraction of `motion` actually moved.
    fn advance_with(
        &mut self,
        world: &World,
        feet: Vec3,
        motion: Vec3,
        filter: &QueryFilter,
        exclude: Option<BodyHandle>,
    ) -> (Vec3, Option<ShapeHit>, Fixed) {
        let Some((dir, len)) = motion.unit_and_length() else {
            return (feet, None, Fixed::ONE);
        };
        // Sweep the gap further than asked, so that a move ending just short of a surface
        // still keeps the gap to it.
        let reach = len + self.config.skin_width + self.proxy_inset();
        match self.sweep(world, feet, dir * reach, filter, exclude) {
            None => (feet + motion, None, Fixed::ONE),
            Some(hit) => {
                let travel = reach * hit.fraction;
                let cos = -dir.dot(hit.normal);
                let gap = self.wanted_gap(world, hit.collider);
                let back = if cos >= MIN_BACKOFF_COS {
                    gap.div_or(cos, travel).min(travel)
                } else {
                    travel
                };
                let moved = travel - back;
                if moved >= len {
                    return (feet + motion, None, Fixed::ONE);
                }
                let done = moved.div_or_zero(len).clamp(Fixed::ZERO, Fixed::ONE);
                (feet + dir * moved, Some(hit), done)
            }
        }
    }

    fn advance(
        &mut self,
        world: &World,
        feet: Vec3,
        motion: Vec3,
    ) -> (Vec3, Option<ShapeHit>, Fixed) {
        let filter = self.filter();
        self.advance_with(world, feet, motion, &filter, None)
    }

    /// [`Character::advance`] with `exclude` left out as well as the proxy.
    fn advance_excluding(
        &mut self,
        world: &World,
        feet: Vec3,
        motion: Vec3,
        exclude: BodyHandle,
    ) -> (Vec3, Option<ShapeHit>, Fixed) {
        let filter = self.filter();
        self.advance_with(world, feet, motion, &filter, Some(exclude))
    }

    fn body_kind(world: &World, body: BodyHandle) -> BodyKind {
        world
            .body(body)
            .map_or(BodyKind::Static, renew_rigid::Body::kind)
    }

    fn kind_tag(world: &World, body: BodyHandle) -> u8 {
        match Self::body_kind(world, body) {
            BodyKind::Static => STATIC,
            BodyKind::Kinematic => KINEMATIC,
            BodyKind::Dynamic => DYNAMIC,
        }
    }

    /// Velocity of a surface at `point`: for the ground being ridden, as measured from its
    /// motion; for a kinematic body, the velocity that carried it over the last step (a body
    /// moved to a kinematic target reads no velocity of its own once it arrived); for a
    /// dynamic body, its own.
    fn surface_velocity(&self, world: &World, body: BodyHandle, point: Vec3) -> Vec3 {
        if self.ground.is_supported() && self.ground.body == body && self.anchor.is_some() {
            return self.ground.velocity;
        }
        match world.body(body) {
            Some(b) if b.kind() == BodyKind::Kinematic => b.step_velocity_at_point(point),
            Some(b) if b.kind() == BodyKind::Dynamic => b.velocity_at_point(point),
            _ => Vec3::ZERO,
        }
    }

    fn hit_kind(&self, normal: Vec3) -> HitKind {
        let n_up = normal.dot(self.up);
        if self.is_walkable(normal) {
            HitKind::Ground
        } else if n_up > MIN_UP {
            HitKind::Slope
        } else if n_up <= -self.walkable_cos() {
            HitKind::Ceiling
        } else {
            HitKind::Wall
        }
    }

    /// The velocity of the frame the own velocity is measured in.
    fn frame_velocity(&self) -> Vec3 {
        if self.ground.is_supported() {
            self.ground.velocity
        } else {
            Vec3::ZERO
        }
    }

    fn leave_bonus(&self, ground_velocity: Vec3) -> Vec3 {
        match self.config.platform_leave {
            PlatformLeave::AddVelocity => ground_velocity,
            PlatformLeave::AddUpwardVelocity => {
                let rise = ground_velocity.dot(self.up);
                if rise < Fixed::ZERO {
                    ground_velocity - self.up * rise
                } else {
                    ground_velocity
                }
            }
            PlatformLeave::Ignore => Vec3::ZERO,
        }
    }

    /// The motion along walkable ground of normal `normal` whose horizontal part is `flat`.
    fn along_ground(&self, flat: Vec3, normal: Vec3) -> Vec3 {
        let n_up = normal.dot(self.up);
        if n_up <= MIN_UP {
            return flat;
        }
        let rise = (-flat.dot(normal)).div_or_zero(n_up);
        let along = flat + self.up * rise;
        if self.config.constant_slope_speed {
            match (along.unit(), flat.unit_and_length()) {
                (Some(dir), Some((_, speed))) => dir * speed,
                _ => along,
            }
        } else {
            along
        }
    }

    // ---- riding and impacts ----

    /// Follows the ground body's motion since the last move, and measures the ground's
    /// velocity from it.
    fn ride_ground(&mut self, world: &World, dt: Fixed) {
        let Some(anchor) = self.anchor else {
            return;
        };
        if !self.ground.is_supported() || self.ground.body != anchor.body {
            self.anchor = None;
            return;
        }
        let Some(pose) = world.body(anchor.body).map(renew_rigid::Body::transform) else {
            self.ground = Ground::airborne(self.up);
            self.anchor = None;
            return;
        };
        if self.config.rotate_with_platform {
            let turn = twist_angle(pose.rotation * anchor.rotation.conjugate(), self.up);
            if turn != Angle::ZERO {
                self.set_facing(self.facing + turn);
            }
        }
        let carry = pose.apply(anchor.local) - self.position;
        self.ground.velocity = per_second(carry, dt);
        if !is_tiny(carry) {
            let from = self.position;
            let (feet, _, _) = self.advance_excluding(world, from, carry, anchor.body);
            self.position = feet;
            self.report.carried = feet - from;
            self.ground.point += self.report.carried;
        }
    }

    /// Takes the push of dynamic bodies that struck the proxy during the last step. The
    /// proxy is kinematic, so the step stopped each body as if the character could not move;
    /// the impulse (bounce included) is shared over the two masses instead: the character
    /// takes its share as velocity and the body gets the rest of its momentum back. The body the character
    /// stands on is ridden, not taken as a push upward.
    fn absorb_impacts(&mut self, world: &mut World) {
        let Some(p) = self.proxy else {
            return;
        };
        let up = self.up;
        let grounded = self.ground.state == GroundState::Grounded;
        // A proxy can be struck by more bodies than one move can push.
        // Gather every reaction before mutating the world, in contact order.
        self.impulses.clear();
        let mut gained = Vec3::ZERO;
        for pair in world.body_contacts(p.body) {
            let (other, toward) = if pair.body_b == p.body {
                (pair.body_a, Fixed::ONE)
            } else {
                (pair.body_b, -Fixed::ONE)
            };
            let Some(body) = world.body(other) else {
                continue;
            };
            let Some(manifold) = pair.manifolds().first() else {
                continue;
            };
            if body.kind() != BodyKind::Dynamic {
                continue;
            }
            let mass = body.mass();
            let impulse = pair.impulse();
            if impulse <= Fixed::ZERO {
                continue;
            }
            let mut dv = manifold.normal * (toward * impulse.div_or_zero(mass + self.config.mass));
            let rise = dv.dot(up);
            let riding = self.ground.is_supported() && self.ground.body == other;
            // Pressed into the ground it stands on, the character does not give way; lifted
            // by the ground it stands on, it is carried, not thrown.
            if (grounded && rise < Fixed::ZERO) || (riding && rise > Fixed::ZERO) {
                dv -= up * rise;
            }
            gained += dv;
            let point = manifold
                .points()
                .first()
                .map_or(body.center_of_mass(), |c| c.point);
            self.impulses.push((other, dv * mass, point));
        }
        for &(body, impulse, point) in &self.impulses {
            world.apply_impulse_at_point(body, impulse, point);
        }
        self.velocity = clamp_speed(self.velocity + gained);
        self.report.knocked = gained;
    }

    // ---- overlaps ----

    /// How much of an overlap with this contact the character resolves by moving: all of it
    /// against static, kinematic and supporting surfaces, its share by mass against other
    /// dynamic bodies.
    fn overlap_share(&self, world: &World, contact: &ShapeContact) -> Fixed {
        match world.body(contact.body) {
            Some(b) if b.kind() == BodyKind::Dynamic && !self.is_walkable(contact.normal) => {
                let m = b.mass();
                m.div_or(m + self.config.mass, Fixed::ONE)
            }
            _ => Fixed::ONE,
        }
    }

    /// Pushes the character out of overlaps until every surface is its wanted gap away.
    ///
    /// Static geometry comes first and is never given up: overlaps with it are resolved on
    /// their own, then moving bodies push the character only as far as a sweep against static
    /// geometry allows. Between two static surfaces closer than the gaps on both sides the
    /// character is centred. A static or kinematic surface still overlapping by more than half
    /// a skin width afterwards is reported as `squeezed`. An airborne character also takes on
    /// the speed of a body driving into it.
    pub(crate) fn depenetrate(&mut self, world: &World) {
        let skin = self.config.skin_width;
        let filter = self.filter();
        let margin = skin + self.proxy_inset();
        let pose = self.pose_at(self.position);
        world.shape_contacts_with(
            &self.rigid,
            pose,
            margin,
            &filter,
            &mut self.scratch,
            &mut self.contacts,
        );
        let n = self.contacts.len();
        self.targets.clear();
        for i in 0..n {
            let c = self.contacts[i];
            let kind = Self::kind_tag(world, c.body);
            let target = c.depth + self.wanted_gap(world, c.collider);
            let share = if kind == STATIC {
                Fixed::ONE
            } else {
                self.overlap_share(world, &c)
            };
            self.targets.push((target * share, kind));
        }
        // Centre between opposing static surfaces with less room than both gaps want.
        for i in 0..n {
            for j in i + 1..n {
                let (a, b) = (self.contacts[i], self.contacts[j]);
                if self.targets[i].1 != STATIC
                    || self.targets[j].1 != STATIC
                    || a.normal.dot(b.normal) >= -Fixed::HALF
                {
                    continue;
                }
                let room = -(a.depth + b.depth);
                let wants = (self.targets[i].0 - a.depth) + (self.targets[j].0 - b.depth);
                if room < wants {
                    let half = room * Fixed::HALF;
                    self.targets[i].0 = self.targets[i].0.min(a.depth + half);
                    self.targets[j].0 = self.targets[j].0.min(b.depth + half);
                }
            }
        }
        let mut solid = Vec3::ZERO;
        for _ in 0..DEPENETRATION_PASSES {
            for i in 0..n {
                if self.targets[i].1 == STATIC {
                    relax(&mut solid, self.contacts[i].normal, self.targets[i].0);
                }
            }
        }
        let solid = solid.clamp_length(self.config.max_depenetration);
        let mut all = solid;
        for _ in 0..DEPENETRATION_PASSES {
            for kinds in [[KINEMATIC, DYNAMIC], [STATIC, STATIC]] {
                for i in 0..n {
                    if kinds.contains(&self.targets[i].1) {
                        relax(&mut all, self.contacts[i].normal, self.targets[i].0);
                    }
                }
            }
        }
        for i in 0..n {
            if self.targets[i].1 == STATIC {
                relax(&mut all, self.contacts[i].normal, self.targets[i].0);
            }
        }
        let room = (self.config.max_depenetration - solid.length()).max(Fixed::ZERO);
        let pushed = (all - solid).clamp_length(room);
        self.position += solid;
        let mut moved = solid;
        if !is_tiny(pushed) {
            // Moving bodies may push the character only as far as static geometry allows.
            let static_only = QueryFilter {
                ignore_body: None,
                include_dynamic: false,
                ..filter
            };
            let from = self.position;
            let (feet, _, _) = self.advance_with(world, from, pushed, &static_only, None);
            moved += feet - self.position;
            self.position = feet;
        }
        let half_skin = skin * Fixed::HALF;
        let squeezed = (0..n).any(|i| {
            let c = self.contacts[i];
            self.targets[i].1 != DYNAMIC && c.depth - moved.dot(c.normal) > half_skin
        });
        if !self.ground.is_supported() {
            self.take_contact_speed(world);
        }
        self.report.pushed_out += moved;
        self.report.squeezed |= squeezed;
    }

    /// For an airborne character: bodies overlapping it and moving into it hand it their speed
    /// along the contact normal (by mass share for dynamic bodies).
    fn take_contact_speed(&mut self, world: &World) {
        for i in 0..self.contacts.len() {
            let c = self.contacts[i];
            if c.depth <= Fixed::ZERO {
                continue;
            }
            let theirs = self.surface_velocity(world, c.body, c.point).dot(c.normal);
            let mine = self.velocity.dot(c.normal);
            if theirs > mine {
                let share = self.overlap_share(world, &c);
                self.velocity += c.normal * ((theirs - mine) * share);
            }
        }
    }

    // ---- pushing and reporting ----

    /// Applies a mass-limited push to a dynamic body the character ran into. Returns the
    /// impulse and the body's speed along the push afterwards.
    fn push(&mut self, world: &mut World, hit: &ShapeHit, dir: Vec3, dt: Fixed) -> (Vec3, Fixed) {
        let Some(body) = world.body(hit.body) else {
            return (Vec3::ZERO, Fixed::ZERO);
        };
        let theirs = body.velocity_at_point(hit.point).dot(dir);
        let mass = body.mass();
        let com = body.center_of_mass();
        let closing = self.world_velocity().dot(dir) - theirs;
        let budget = self.config.push_force * dt;
        if closing <= Fixed::ZERO || mass <= Fixed::ZERO || budget <= Fixed::ZERO {
            return (Vec3::ZERO, theirs);
        }
        let slot = self.pushed[..self.pushed_len]
            .iter()
            .position(|(b, _)| *b == hit.body);
        // Never push a ninth body without a slot to charge its impulse against.
        let index = slot.unwrap_or(self.pushed_len);
        if index == MAX_PUSHED {
            return (Vec3::ZERO, theirs);
        }
        let used = slot.map_or(Fixed::ZERO, |i| self.pushed[i].1);
        let impulse = (closing * mass).min(budget - used);
        if impulse <= Fixed::ZERO {
            return (Vec3::ZERO, theirs);
        }
        let lift = (com - hit.point).dot(self.up) * self.config.push_height;
        let point = hit.point + self.up * lift;
        world.apply_impulse_at_point(hit.body, dir * impulse, point);
        self.pushed[index] = (hit.body, used + impulse);
        self.pushed_len = self.pushed_len.max(index + 1);
        (dir * impulse, theirs + impulse.div_or_zero(mass))
    }

    fn record(&mut self, hit: &ShapeHit, kind: HitKind, speed: Fixed, impulse: Vec3) {
        if self.hits.len() < MAX_HITS {
            self.hits.push(CharacterHit {
                body: hit.body,
                collider: hit.collider,
                point: hit.point,
                normal: hit.normal,
                kind,
                speed,
                impulse,
            });
        }
    }

    /// Removes from the velocity what runs into a plane moving at `speed` along its normal.
    fn clip_velocity(&mut self, plane: Plane) {
        let into = self.velocity.dot(plane.normal);
        if into < plane.speed {
            self.velocity += plane.normal * (plane.speed - into);
        }
    }

    // ---- collide and slide ----

    /// Whether a sweep that met `hit` at its very start can go past it: the motion leaves the
    /// surface (by the hit's normal, or by the normal of an overlap found at the start of the
    /// move) and the collider is one convex piece or a plane, so leaving it at one point
    /// cannot run into another part of it.
    fn leaving(&self, world: &World, hit: &ShapeHit, motion: Vec3) -> bool {
        let single = world.collider(hit.collider).is_some_and(|c| {
            c.shape().is_convex() || matches!(c.shape(), renew_rigid::Shape::Plane)
        });
        let away = motion.dot(hit.normal) >= Fixed::ZERO
            || self
                .contacts
                .iter()
                .any(|c| c.collider == hit.collider && motion.dot(c.normal) >= Fixed::ZERO);
        single && away
    }

    /// Collide-and-slide. Returns whether the character ends the slide walking.
    fn slide(&mut self, world: &mut World, motion: Vec3, walking: bool, dt: Fixed) -> bool {
        let original = motion;
        let mut s = Slide {
            motion,
            walking,
            ground_normal: self.ground.normal,
            normals: [Vec3::ZERO; MAX_PLANES],
            count: 0,
            steps: 0,
        };
        for _ in 0..self.config.max_iterations {
            if is_tiny(s.motion) {
                break;
            }
            let (mut feet, mut hit, mut done) = self.advance(world, self.position, s.motion);
            if let Some(h) = hit
                && h.fraction == Fixed::ZERO
                && self.leaving(world, &h, s.motion)
            {
                // Touching (or overlapping) something it moves away from or along: sweep
                // past that body, still stopping at anything else.
                (feet, hit, done) = self.advance_excluding(world, self.position, s.motion, h.body);
            }
            self.position = feet;
            let Some(hit) = hit else {
                break;
            };
            // Everything not actually travelled, the gap given back included.
            let left = s.motion * (Fixed::ONE - done);
            let theirs = self.surface_velocity(world, hit.body, hit.point);
            let contact = Contact {
                hit,
                left,
                feet,
                kind: self.hit_kind(hit.normal),
                body_kind: Self::body_kind(world, hit.body),
                frame: self.frame_velocity(),
                theirs,
                closing: (self.world_velocity() - theirs)
                    .dot(-hit.normal)
                    .max(Fixed::ZERO),
            };
            let flow = if s.walking {
                self.walking_hit(world, &mut s, &contact, dt)
            } else {
                self.falling_hit(world, &mut s, &contact, dt)
            };
            match flow {
                Flow::Stop => break,
                Flow::Redirected => {}
                Flow::Clipped => {
                    if s.motion.dot(original) <= Fixed::ZERO {
                        break;
                    }
                }
            }
        }
        s.walking
    }

    /// A hit while walking: a walkable slope redirects the motion along it, a low obstacle
    /// is stepped onto, anything else blocks with its horizontal part only.
    fn walking_hit(&mut self, world: &mut World, s: &mut Slide, c: &Contact, dt: Fixed) -> Flow {
        let up = self.up;
        let flat = horizontal(c.left, up);
        if c.kind == HitKind::Ground {
            s.ground_normal = c.hit.normal;
            self.record(&c.hit, c.kind, c.closing, Vec3::ZERO);
            s.motion = self.along_ground(clip_to_planes(flat, s.planes()), s.ground_normal);
            return Flow::Redirected;
        }
        if s.steps < MAX_STEPS
            && self.can_step(&c.hit, c.kind, c.body_kind)
            && let Some(step) = self.step_up(world, flat)
        {
            s.steps += 1;
            self.record(&c.hit, c.kind, c.closing, Vec3::ZERO);
            self.position = step.feet;
            s.ground_normal = step.normal;
            self.report.stepped_up += step.height;
            let rest = flat.unit_and_length().map_or(Vec3::ZERO, |(d, len)| {
                d * (len - step.progress).max(Fixed::ZERO)
            });
            s.motion = self.along_ground(clip_to_planes(rest, s.planes()), s.ground_normal);
            return Flow::Redirected;
        }
        let Some(wall) = horizontal(c.hit.normal, up).unit() else {
            self.record(&c.hit, c.kind, c.closing, Vec3::ZERO);
            return Flow::Stop;
        };
        let (impulse, speed) = self.block(world, c, wall, dt);
        self.record(&c.hit, c.kind, c.closing, impulse);
        s.add_plane(wall);
        self.clip_velocity(Plane {
            normal: wall,
            speed,
        });
        s.motion = self.along_ground(clip_to_planes(flat, s.planes()), s.ground_normal);
        Flow::Clipped
    }

    /// A hit while airborne or sliding: walkable ground lands the character, ground too steep
    /// blocks the horizontal approach and lets the rest slide down (never turning speed into
    /// lift), anything else is slid along.
    fn falling_hit(&mut self, world: &mut World, s: &mut Slide, c: &Contact, dt: Fixed) -> Flow {
        let up = self.up;
        let mut left = c.left;
        let mut normal = c.hit.normal;
        let mut steep = false;
        if normal.dot(up) > MIN_UP && c.kind != HitKind::Ceiling {
            let support = self.classify(world, c.feet, &c.hit, true);
            let rising = (self.world_velocity() - support.velocity).dot(up);
            if support.state == GroundState::Grounded && rising <= LEAVE_SPEED {
                self.record(&c.hit, HitKind::Ground, c.closing, Vec3::ZERO);
                s.walking = true;
                s.ground_normal = support.normal;
                s.count = 0;
                s.motion = self.along_ground(horizontal(left, up), s.ground_normal);
                return Flow::Redirected;
            }
            if support.state == GroundState::Sliding && support.on_edge {
                return self.slide_off_edge(world, s, c, &support, dt);
            }
            if support.state == GroundState::Sliding {
                steep = true;
                normal = support.normal;
                // A zero projection leaves both vectors unchanged.
                let wall = horizontal(normal, up).unit_or(Vec3::ZERO);
                let into = left.dot(wall);
                if into < Fixed::ZERO {
                    left -= wall * into;
                }
                let v_into = self.velocity.dot(wall);
                if v_into < Fixed::ZERO {
                    self.velocity -= wall * v_into;
                }
            }
        }
        let rise_before = self.velocity.dot(up);
        let (impulse, speed) = self.block(world, c, normal, dt);
        self.record(&c.hit, c.kind, c.closing, impulse);
        s.add_plane(normal);
        self.clip_velocity(Plane { normal, speed });
        if steep {
            let cap = rise_before.max(Fixed::ZERO) + speed.max(Fixed::ZERO) * normal.dot(up);
            let rise = self.velocity.dot(up);
            if rise > cap {
                self.velocity -= up * (rise - cap);
            }
        }
        s.motion = clip_to_planes(left, s.planes());
        Flow::Clipped
    }

    /// A hit while hanging further past an edge than the perch radius allows, with no ground
    /// within a step below: the real surface blocks, and whatever it blocks of the fall (of
    /// the motion and of the velocity) becomes a push straight away from the edge, so round and
    /// flat-bottomed shapes alike come off it. Moving back over the edge is not allowed.
    fn slide_off_edge(
        &mut self,
        world: &mut World,
        s: &mut Slide,
        c: &Contact,
        ledge: &Ground,
        dt: Fixed,
    ) -> Flow {
        let up = self.up;
        let mut left = c.left;
        // The ledge normal leans away from the edge.
        if let Some(away) = horizontal(ledge.normal, up).unit() {
            let off = |v: Vec3| {
                let mut v = v;
                let back = v.dot(away);
                if back < Fixed::ZERO {
                    v -= away * back;
                }
                let fall = -v.dot(up);
                if fall > Fixed::ZERO {
                    v += up * fall + away * fall;
                }
                v
            };
            left = off(left);
            self.velocity = off(self.velocity);
        }
        let normal = c.hit.normal;
        let (impulse, speed) = self.block(world, c, normal, dt);
        self.record(&c.hit, c.kind, c.closing, impulse);
        s.add_plane(normal);
        self.clip_velocity(Plane { normal, speed });
        s.motion = clip_to_planes(left, s.planes());
        Flow::Redirected
    }

    /// Handles running into a surface of `normal` (facing the character): pushes a dynamic
    /// body, and returns the impulse given and the surface's speed along `normal` relative to
    /// the character's frame.
    fn block(&mut self, world: &mut World, c: &Contact, normal: Vec3, dt: Fixed) -> (Vec3, Fixed) {
        let supported_by_it = self.ground.is_supported() && self.ground.body == c.hit.body;
        if c.body_kind == BodyKind::Dynamic && !supported_by_it {
            let (impulse, after) = self.push(world, &c.hit, -normal, dt);
            (impulse, -after - c.frame.dot(normal))
        } else {
            (Vec3::ZERO, (c.theirs - c.frame).dot(normal))
        }
    }

    // ---- steps ----

    fn can_step(&self, hit: &ShapeHit, kind: HitKind, body_kind: BodyKind) -> bool {
        self.config.max_step_height > Fixed::ZERO
            && matches!(kind, HitKind::Wall | HitKind::Slope)
            && (body_kind != BodyKind::Dynamic || self.config.step_on_dynamic)
            && (hit.point - self.position).dot(self.up) <= self.config.max_step_height
    }

    /// Up by the step height, forward by `forward`, down onto walkable ground. `None` when
    /// any part fails or the step is not higher than a skin width and at most the step height.
    fn step_up(&mut self, world: &World, forward: Vec3) -> Option<Step> {
        let up = self.up;
        let skin = self.config.skin_width;
        let limit = self.config.max_step_height + STEP_TOLERANCE;
        let start = self.position;
        let (dir, len) = forward.unit_and_length()?;
        let len = len.max(skin * Fixed::TWO);
        let (raised, _, _) = self.advance(world, start, up * self.config.max_step_height);
        let lift = (raised - start).dot(up);
        if lift <= skin {
            return None;
        }
        let (ahead, _, _) = self.advance(world, raised, dir * len);
        let progress = horizontal(ahead - raised, up).length();
        if progress <= skin / Fixed::from_int(4) {
            return None;
        }
        // The step is measured from the ground the character stands on (the higher of its
        // support point and the ground under its axis) to the surface landed on, so that
        // landing on a step's edge first and rolling up cannot climb more than the limit.
        let under = world
            .cast_ray(
                start + up * skin,
                -up,
                limit + skin * Fixed::TWO,
                &self.filter(),
            )
            .filter(|r| r.fraction > Fixed::ZERO)
            .map_or(start - up * skin, |r| r.point);
        let base = if self.ground.state == GroundState::Grounded
            && (self.ground.point - under).dot(up) > Fixed::ZERO
        {
            self.ground.point
        } else {
            under
        };
        let drop = lift + self.config.snap_distance.max(skin * Fixed::TWO);
        let filter = self.filter();
        let down = self.sweep(world, ahead, -up * drop, &filter, None)?;
        if down.fraction == Fixed::ZERO || (down.point - base).dot(up) > limit {
            return None;
        }
        let travel = drop * down.fraction;
        let touch = ahead - up * travel;
        let gap = self.wanted_gap(world, down.collider);
        let landed = ahead - up * (travel - self.rest_gap(down.normal, gap)).max(Fixed::ZERO);
        let ground = self.classify(world, touch, &down, false);
        if ground.state != GroundState::Grounded
            || (!self.config.step_on_dynamic
                && Self::body_kind(world, down.body) == BodyKind::Dynamic)
        {
            return None;
        }
        let height = (landed - start).dot(up);
        if height <= skin || height > limit {
            return None;
        }
        Some(Step {
            feet: landed,
            height,
            normal: ground.normal,
            progress,
        })
    }

    // ---- ground ----

    /// Judges whether the surface a downward sweep met at `hit`, with the feet at `feet`,
    /// supports the character. With `floor_beside`, steep ground right beside walkable
    /// ground under the axis counts as that ground.
    fn classify(&self, world: &World, feet: Vec3, hit: &ShapeHit, floor_beside: bool) -> Ground {
        let offset = horizontal(hit.point - feet, self.up);
        let mut normal = hit.normal;
        let mut walkable = self.is_walkable(normal);
        let mut on_edge = false;
        if !walkable {
            if let Some(face) = self.edge_face(world, hit, offset) {
                normal = face;
                walkable = true;
                on_edge = true;
            } else if floor_beside && let Some(floor) = self.floor_under(world, feet) {
                normal = floor;
                walkable = true;
            }
        }
        let mut state = if walkable {
            GroundState::Grounded
        } else {
            GroundState::Sliding
        };
        if walkable && offset.length() > self.config.perch_radius && !self.ground_below(world, feet)
        {
            state = GroundState::Sliding;
            on_edge = true;
            normal = self.ledge_normal(offset);
        }
        Ground {
            state,
            body: hit.body,
            collider: hit.collider,
            point: hit.point,
            normal,
            velocity: self.surface_velocity(world, hit.body, hit.point),
            distance: Fixed::ZERO,
            on_edge,
        }
    }

    /// When the contact at `hit` (`offset` from the axis, horizontally) is the edge of a
    /// walkable face lying beyond it, that face's normal.
    fn edge_face(&self, world: &World, hit: &ShapeHit, offset: Vec3) -> Option<Vec3> {
        let up = self.up;
        let skin = self.config.skin_width;
        let out = offset.unit()?;
        let rise = skin * Fixed::from_int(4);
        let origin = hit.point + out * skin + up * rise;
        let ray = world.cast_ray(origin, -up, rise * Fixed::TWO, &self.filter())?;
        let level = (ray.point - hit.point).dot(up).abs();
        (ray.fraction > Fixed::ZERO && self.is_walkable(ray.normal) && level <= skin * Fixed::TWO)
            .then_some(ray.normal)
    }

    /// The normal of walkable ground right under the axis, within two skin widths of the feet.
    fn floor_under(&self, world: &World, feet: Vec3) -> Option<Vec3> {
        let skin = self.config.skin_width;
        let origin = feet + self.up * skin;
        let ray = world.cast_ray(origin, -self.up, skin * Fixed::from_int(3), &self.filter())?;
        (ray.fraction > Fixed::ZERO && self.is_walkable(ray.normal)).then_some(ray.normal)
    }

    /// Whether there is walkable ground under the axis within a step (plus the skin).
    fn ground_below(&self, world: &World, feet: Vec3) -> bool {
        let skin = self.config.skin_width;
        let origin = feet + self.up * skin;
        let reach = self.config.max_step_height + skin * Fixed::from_int(3);
        world
            .cast_ray(origin, -self.up, reach, &self.filter())
            .is_some_and(|r| r.fraction > Fixed::ZERO && self.is_walkable(r.normal))
    }

    /// A normal too steep to stand on, leaning away from an edge at `offset` from the axis.
    fn ledge_normal(&self, offset: Vec3) -> Vec3 {
        let away = (-offset).unit_or(Vec3::ZERO);
        let slope = self.config.max_slope;
        let tilt = slope + Angle::from_bits((Angle::QUARTER - slope).to_bits() / 2);
        let (sin, cos) = tilt.sin_cos();
        (self.up * cos + away * sin).unit_or(self.up)
    }

    /// Whether the shape at its current pose overlaps `collider` by more than half a skin.
    fn inside(&mut self, world: &World, collider: ColliderHandle) -> bool {
        let pose = self.pose_at(self.position);
        let filter = self.filter();
        world.shape_contacts_with(
            &self.rigid,
            pose,
            Fixed::ZERO,
            &filter,
            &mut self.scratch,
            &mut self.contacts,
        );
        let deep = self.config.skin_width * Fixed::HALF;
        self.contacts
            .iter()
            .any(|c| c.collider == collider && c.depth > deep)
    }

    /// The normal of a crevice the character rests in: two surfaces too steep to stand on,
    /// leaning against each other, whose normals together are walkable.
    fn crevice(&mut self, world: &World) -> Option<Vec3> {
        let pose = self.pose_at(self.position);
        let filter = self.filter();
        let margin = self.config.skin_width * Fixed::from_int(3);
        world.shape_contacts_with(
            &self.rigid,
            pose,
            margin,
            &filter,
            &mut self.scratch,
            &mut self.contacts,
        );
        let up = self.up;
        let steep = |n: Vec3| n.dot(up) > MIN_UP && !self.is_walkable(n);
        let mut best: Option<Vec3> = None;
        for (i, a) in self.contacts.iter().enumerate() {
            let Some(ha) = horizontal(a.normal, up).unit().filter(|_| steep(a.normal)) else {
                continue;
            };
            for b in &self.contacts[i + 1..] {
                let Some(hb) = horizontal(b.normal, up).unit().filter(|_| steep(b.normal)) else {
                    continue;
                };
                if ha.dot(hb) >= -Fixed::from_ratio(1, 4) {
                    continue;
                }
                if let Some(sum) = (a.normal + b.normal).unit()
                    && self.is_walkable(sum)
                    && best.is_none_or(|n| sum.dot(up) > n.dot(up))
                {
                    best = Some(sum);
                }
            }
        }
        best
    }

    /// Finds the ground below. While `walking`, reaches down by the snap distance and pulls
    /// the character onto walkable ground; otherwise only ground within two skin widths
    /// counts, and not while the character rises from it. A sweep that starts inside the
    /// ground finds none (and reports the character squeezed).
    pub(crate) fn probe_ground(&mut self, world: &World, walking: bool) -> Ground {
        let up = self.up;
        let skin = self.config.skin_width;
        let reach = if walking {
            skin * Fixed::TWO + self.proxy_inset() + self.config.snap_distance
        } else {
            (skin + self.proxy_inset()) * Fixed::from_int(4)
        };
        let probe = -up * reach;
        let filter = self.filter();
        let feet = self.position;
        let mut found = self.sweep(world, feet, probe, &filter, None);
        if let Some(h) = found
            && h.fraction == Fixed::ZERO
            && self.inside(world, h.collider)
        {
            if Self::body_kind(world, h.body) != BodyKind::Dynamic {
                // Started inside static or kinematic geometry: no ground to trust.
                self.report.squeezed = true;
                return Ground::airborne(up);
            }
            // A dynamic body still sharing an overlap with the character: look past it.
            found = self.sweep(world, feet, probe, &filter, Some(h.body));
        }
        let Some(hit) = found else {
            return Ground::airborne(up);
        };
        let n_up = hit.normal.dot(up);
        if n_up <= MIN_UP {
            return Ground::airborne(up);
        }
        let gap = reach * hit.fraction;
        let wanted = self.wanted_gap(world, hit.collider);
        // Within the wanted gap plus a skin width along the surface normal counts as touching.
        let near = gap * n_up <= wanted + skin;
        let touch = self.position - up * gap;
        let mut ground = self.classify(world, touch, &hit, true);
        let rising = (self.world_velocity() - ground.velocity).dot(up);
        if rising > LEAVE_SPEED {
            return Ground::airborne(up);
        }
        if ground.state == GroundState::Sliding
            && near
            && !ground.on_edge
            && let Some(normal) = self.crevice(world)
        {
            ground.state = GroundState::Grounded;
            ground.normal = normal;
        }
        match ground.state {
            GroundState::Grounded if walking || near => {
                let rest = self.rest_gap(hit.normal, wanted);
                if gap > rest {
                    let drop = gap - rest;
                    self.position -= up * drop;
                    if !near {
                        self.report.snapped_down += drop;
                    }
                }
                ground.distance = gap.min(rest);
                ground
            }
            GroundState::Sliding if near => {
                ground.distance = gap;
                ground
            }
            _ => Ground::airborne(up),
        }
    }

    /// Moves from the old ground to the new: converts the velocity between frames, applies
    /// the leave rule, and reports landing.
    fn change_ground(&mut self, before: Ground, after: Ground) {
        let up = self.up;
        let world_velocity = if before.is_supported() {
            if after.is_supported() {
                self.velocity + before.velocity
            } else {
                self.report.left_ground = true;
                self.velocity + self.leave_bonus(before.velocity)
            }
        } else {
            self.velocity
        };
        let mut v = if after.is_supported() {
            world_velocity - after.velocity
        } else {
            world_velocity
        };
        let into = v.dot(after.normal);
        match after.state {
            GroundState::Grounded => {
                // Walking keeps the horizontal velocity; the slope is followed by the move.
                if before.state != GroundState::Grounded {
                    self.report.landed = true;
                    self.report.impact_speed = (-into).max(Fixed::ZERO);
                }
                v = horizontal(v, up);
            }
            GroundState::Sliding => {
                // Only the part running into the slope goes: horizontally, as against a wall,
                // then what still runs into it; speed is never turned into lift.
                let rise_before = v.dot(up);
                if let Some(wall) = horizontal(after.normal, up).unit() {
                    let into_wall = v.dot(wall);
                    if into_wall < Fixed::ZERO {
                        v -= wall * into_wall;
                    }
                }
                let into = v.dot(after.normal);
                if into < Fixed::ZERO {
                    v -= after.normal * into;
                }
                let cap = rise_before.max(Fixed::ZERO);
                let rise = v.dot(up);
                if rise > cap {
                    v -= up * (rise - cap);
                }
            }
            GroundState::Airborne => {}
        }
        self.velocity = clamp_speed(v);
        self.ground = after;
    }

    /// Presses a dynamic ground with the character's weight.
    fn press_on_ground(&self, world: &mut World) {
        if !self.ground.is_supported() || self.config.weight_scale <= Fixed::ZERO {
            return;
        }
        if Self::body_kind(world, self.ground.body) != BodyKind::Dynamic {
            return;
        }
        let weight = world.gravity() * (self.config.mass * self.config.weight_scale);
        world.apply_force_at_point(self.ground.body, weight, self.ground.point);
    }

    /// Remembers where the character stands on a moving ground, for the next ride.
    pub(crate) fn keep_anchor(&mut self, world: &World) {
        self.anchor = None;
        if !self.ground.is_supported() {
            return;
        }
        if let Some(body) = world.body(self.ground.body)
            && body.kind() != BodyKind::Static
        {
            let pose = body.transform();
            self.anchor = Some(Anchor {
                body: self.ground.body,
                local: pose.inverse_apply(self.position),
                rotation: pose.rotation,
            });
        }
    }

    /// Sends the proxy to the character's pose over the next step.
    fn sync_proxy(&self, world: &mut World) {
        if let Some(p) = self.proxy {
            let pose = renew_fixed::Transform3::new(self.center(), self.shape_rotation);
            world.set_kinematic_target(p.body, pose);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CharacterDesc, CharacterShape};
    use renew_rigid::{BodyDesc, ColliderDesc, WorldConfig};

    fn setup() -> (World, Character) {
        let mut world = World::new(WorldConfig::default());
        let c = Character::new(
            &mut world,
            &CharacterDesc::new(CharacterShape::sphere(Fixed::HALF), Vec3::ZERO),
        )
        .expect("valid character");
        (world, c)
    }

    #[test]
    fn slope_and_leave_policies_preserve_the_requested_components() {
        let (_, mut c) = setup();
        c.config.platform_leave = PlatformLeave::AddUpwardVelocity;
        assert_eq!(c.leave_bonus(Vec3::X - Vec3::Y), Vec3::X);
        assert_eq!(c.leave_bonus(Vec3::X + Vec3::Y), Vec3::X + Vec3::Y);
        c.config.platform_leave = PlatformLeave::Ignore;
        assert_eq!(c.leave_bonus(Vec3::X), Vec3::ZERO);
        c.config.constant_slope_speed = true;
        let n = (Vec3::Y - Vec3::X).unit_or(Vec3::Y);
        let uphill = c.along_ground(Vec3::X, n);
        assert!(uphill.y > Fixed::ZERO);
        assert!(uphill.dot(n).abs() < Fixed::from_bits(4));
        assert!((uphill.length() - Fixed::ONE).abs() < Fixed::from_bits(4));
        assert_eq!(c.along_ground(Vec3::ZERO, n), Vec3::ZERO);
        assert_eq!(c.along_ground(Vec3::Z, Vec3::X), Vec3::Z);
        assert_eq!(c.rest_gap(Vec3::X, Fixed::HALF), Fixed::HALF);
    }

    #[test]
    fn repeated_contacts_share_the_impulse_budget_and_stop_at_capacity() {
        let (mut w, mut c) = setup();
        let body = w.create_body(&BodyDesc::dynamic());
        let collider = w
            .create_collider(
                body,
                &ColliderDesc::cuboid(Vec3::new(Fixed::ONE, Fixed::ONE, Fixed::ONE))
                    .with_mass(Fixed::ONE),
            )
            .unwrap();
        let hit = ShapeHit {
            body,
            collider,
            normal: -Vec3::X,
            point: Vec3::ZERO,
            fraction: Fixed::HALF,
        };
        c.config.push_force = Fixed::TWO;
        for speed in [1, 3, 4] {
            c.set_velocity(Vec3::X * Fixed::from_int(speed));
            let (impulse, _) = c.push(&mut w, &hit, Vec3::X, Fixed::ONE);
            assert_eq!(impulse, if speed == 4 { Vec3::ZERO } else { Vec3::X });
        }
        assert_eq!(
            w.body(body).unwrap().linear_velocity(),
            Vec3::X * Fixed::TWO
        );
        let mut slide = Slide {
            motion: Vec3::X,
            walking: true,
            ground_normal: Vec3::Y,
            normals: [Vec3::ZERO; MAX_PLANES],
            count: 0,
            steps: 0,
        };
        for _ in 0..=MAX_HITS {
            c.record(&hit, HitKind::Wall, Fixed::ONE, Vec3::ZERO);
            slide.add_plane(hit.normal);
        }
        assert_eq!(slide.planes(), &[-Vec3::X; MAX_PLANES]);
        assert_eq!(c.hits().len(), MAX_HITS);
        for i in 1..=MAX_PUSHED {
            let other = w.create_body(&BodyDesc::dynamic());
            let collider = w
                .create_collider(
                    other,
                    &ColliderDesc::cuboid(Vec3::new(Fixed::ONE, Fixed::ONE, Fixed::ONE))
                        .with_mass(Fixed::ONE),
                )
                .unwrap();
            let next = ShapeHit {
                body: other,
                collider,
                ..hit
            };
            let (impulse, _) = c.push(&mut w, &next, Vec3::X, Fixed::ONE);
            assert_eq!(
                impulse,
                if i == MAX_PUSHED {
                    Vec3::ZERO
                } else {
                    Vec3::X * Fixed::TWO
                }
            );
        }
        w.remove_body(body);
        assert_eq!(
            c.push(&mut w, &hit, Vec3::X, Fixed::ONE),
            (Vec3::ZERO, Fixed::ZERO)
        );
    }

    #[test]
    fn steps_need_a_landing_above_the_floor_and_room_overhead() {
        let (mut w, mut c) = setup();
        let floor = w.create_body(&BodyDesc::fixed());
        w.create_collider(floor, &ColliderDesc::plane()).unwrap();
        c.teleport(&mut w, Vec3::Y * c.config.skin_width);
        assert!(c.step_up(&w, Vec3::X).is_none());
        let ceiling = w.create_body(&BodyDesc::fixed().at(Vec3::Y * Fixed::from_milli(1520)));
        w.create_collider(
            ceiling,
            &ColliderDesc::cuboid(Vec3::new(Fixed::TWO, Fixed::HALF, Fixed::TWO)),
        )
        .unwrap();
        assert!(c.step_up(&w, Vec3::X).is_none());
        let (pos, hit, done) = c.advance(&w, c.position(), Vec3::ZERO);
        assert_eq!((pos, hit, done), (c.position(), None, Fixed::ONE));
    }

    #[test]
    fn grazing_a_wall_does_not_spend_the_clearance() {
        let (mut w, mut c) = setup();
        let body = w.create_body(&BodyDesc::fixed().at(Vec3::X * Fixed::from_milli(1005)));
        w.create_collider(
            body,
            &ColliderDesc::cuboid(Vec3::new(Fixed::HALF, Fixed::ONE, Fixed::from_int(10))),
        )
        .unwrap();
        let (feet, hit, _) = c.advance(&w, Vec3::ZERO, Vec3::X * Fixed::from_milli(10) + Vec3::Z);
        assert!(hit.is_some());
        assert_eq!(feet, Vec3::ZERO);
    }

    #[test]
    fn walking_up_into_a_ceiling_cannot_redirect_into_a_wall() {
        let (mut w, mut c) = setup();
        let ceiling = w.create_body(&BodyDesc::fixed().at(Vec3::Y * Fixed::from_milli(1600)));
        w.create_collider(
            ceiling,
            &ColliderDesc::cuboid(Vec3::new(Fixed::TWO, Fixed::HALF, Fixed::TWO)),
        )
        .unwrap();
        let walked = c.slide(&mut w, Vec3::Y + Vec3::X, true, Fixed::ONE);
        assert!(walked);
        assert!(c.position().y < Fixed::from_milli(100));
        assert_eq!(c.hits()[0].kind, HitKind::Ceiling);
    }

    #[test]
    fn switching_support_discards_a_stale_platform_anchor() {
        let (mut w, mut c) = setup();
        let body = w.create_body(&BodyDesc::kinematic().at(Vec3::X));
        c.anchor = Some(Anchor {
            body,
            local: Vec3::ZERO,
            rotation: renew_fixed::Quat::IDENTITY,
        });
        c.ride_ground(&w, Fixed::ONE);
        assert!(c.anchor.is_none());
        assert_eq!(c.position(), Vec3::ZERO);
    }

    #[test]
    fn a_sliding_contact_without_a_horizontal_normal_still_clips_the_vertical_speed() {
        let (mut w, mut c) = setup();
        let ground = Ground::airborne(Vec3::Y);
        let mut ledge = ground;
        ledge.state = GroundState::Sliding;
        ledge.on_edge = true;
        ledge.normal = Vec3::Y;
        c.set_velocity(-Vec3::Y);
        c.change_ground(ground, ledge);
        assert_eq!(c.velocity(), Vec3::ZERO);
        let mut s = Slide {
            motion: -Vec3::Y,
            walking: false,
            ground_normal: Vec3::Y,
            normals: [Vec3::ZERO; MAX_PLANES],
            count: 0,
            steps: 0,
        };
        let contact = Contact {
            hit: ShapeHit {
                body: ground.body,
                collider: ground.collider,
                normal: Vec3::Y,
                point: Vec3::ZERO,
                fraction: Fixed::HALF,
            },
            left: s.motion,
            feet: c.position(),
            kind: HitKind::Ground,
            body_kind: BodyKind::Static,
            frame: Vec3::ZERO,
            theirs: Vec3::ZERO,
            closing: Fixed::ONE,
        };
        c.slide_off_edge(&mut w, &mut s, &contact, &ledge, Fixed::ONE);
        assert_eq!(s.motion, Vec3::ZERO);
        let mut m = crate::Movement::new(crate::MovementSettings::default());
        let events = m.update(
            &mut c,
            &mut w,
            &crate::MovementInput::default(),
            Fixed::from_ratio(1, 64),
        );
        assert!(events.moved.displacement.y < Fixed::ZERO);
    }

    #[test]
    fn releasing_jump_after_a_downward_impulse_does_not_brake_the_fall() {
        let (mut w, mut c) = setup();
        let mut m = crate::Movement::new(crate::MovementSettings {
            air_jumps: 1,
            ..Default::default()
        });
        let dt = Fixed::from_ratio(1, 64);
        m.update(
            &mut c,
            &mut w,
            &crate::MovementInput {
                jump: true,
                ..Default::default()
            },
            dt,
        );
        assert!(m.is_jumping());
        c.set_velocity(-Vec3::Y);
        m.update(&mut c, &mut w, &crate::MovementInput::default(), dt);
        assert!(c.velocity().y <= -Fixed::ONE);
        assert!(!m.is_jumping());
    }

    #[test]
    fn steep_contacts_do_not_convert_horizontal_speed_to_lift_even_with_rounding() {
        let (mut world, mut character) = setup();
        let before = Ground::airborne(Vec3::Y);
        for heading in 0..90 {
            let (x, z) = Angle::from_degrees(heading).sin_cos();
            let horizontal = Vec3::new(x, Fixed::ZERO, z);
            let normal = (horizontal * Fixed::TWO + Vec3::Y).unit_or(Vec3::X);
            let velocity = -horizontal * Fixed::from_int(100);
            let mut slide = Slide {
                motion: velocity,
                walking: false,
                ground_normal: Vec3::Y,
                normals: [Vec3::ZERO; MAX_PLANES],
                count: 0,
                steps: 0,
            };
            let contact = Contact {
                hit: ShapeHit {
                    body: before.body,
                    collider: before.collider,
                    normal,
                    point: Vec3::ZERO,
                    fraction: Fixed::HALF,
                },
                left: slide.motion,
                feet: character.position(),
                kind: HitKind::Slope,
                body_kind: BodyKind::Static,
                frame: Vec3::ZERO,
                theirs: Vec3::ZERO,
                closing: Fixed::ONE,
            };
            character.set_velocity(velocity);
            character.falling_hit(&mut world, &mut slide, &contact, Fixed::ONE);
            assert!(character.velocity().y <= Fixed::ZERO);
            character.set_velocity(velocity);
            character.change_ground(
                before,
                Ground {
                    state: GroundState::Sliding,
                    normal,
                    ..before
                },
            );
            assert!(character.velocity().y <= Fixed::ZERO);
        }
    }

    #[test]
    fn duplicate_slopes_and_an_adjacent_wall_do_not_distort_a_crevice() {
        use renew_fixed::Quat;
        let (mut w, mut c) = setup();
        for tilt in [60, -60, -60, 90] {
            let rotation = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(tilt));
            let origin = c.center() - rotation.rotate(Vec3::Y) * Fixed::HALF;
            let body = w.create_body(&BodyDesc::fixed().at(origin).rotated(rotation));
            w.create_collider(body, &ColliderDesc::plane()).unwrap();
        }
        let support = c.crevice(&w).unwrap();
        assert!(support.y > Fixed::from_milli(999));
    }

    #[test]
    fn freezing_a_dynamic_body_before_the_update_cancels_the_impact() {
        let (mut w, mut c) = setup();
        let other = w.create_body(
            &BodyDesc::dynamic()
                .at(Vec3::new(Fixed::from_milli(790), Fixed::HALF, Fixed::ZERO))
                .with_velocity(-Vec3::X, Vec3::ZERO),
        );
        let side = Fixed::from_milli(300);
        w.create_collider(other, &ColliderDesc::cuboid(Vec3::new(side, side, side)))
            .unwrap();
        w.step(Fixed::from_ratio(1, 64));
        assert_eq!(w.body_contacts(c.proxy_body().unwrap()).count(), 1);
        assert!(w.set_body_kind(other, BodyKind::Static));
        c.absorb_impacts(&mut w);
        assert_eq!(c.velocity(), Vec3::ZERO);
    }

    #[test]
    fn simultaneous_proxy_impacts_return_momentum_to_every_body() {
        let mut world = World::new(WorldConfig::default());
        let side = Fixed::from_milli(300);
        let shape = CharacterShape::cuboid(Vec3::new(Fixed::from_int(5), Fixed::ONE, side));
        let mut character =
            Character::new(&mut world, &CharacterDesc::new(shape, Vec3::ZERO)).unwrap();
        let mut bodies = Vec::new();
        for x in -4..=4 {
            let at = Vec3::new(Fixed::from_int(x), Fixed::ONE, Fixed::from_milli(590));
            let handle = world.create_body(
                &BodyDesc::dynamic()
                    .at(at)
                    .with_velocity(-Vec3::Z, Vec3::ZERO),
            );
            world
                .create_collider(
                    handle,
                    &ColliderDesc::cuboid(Vec3::new(side, side, side)).with_mass(Fixed::ONE),
                )
                .unwrap();
            bodies.push(handle);
        }
        world.step(Fixed::from_ratio(1, 64));
        let before: Vec<_> = bodies
            .iter()
            .map(|&id| world.body(id).unwrap().linear_velocity().z)
            .collect();
        character.absorb_impacts(&mut world);
        let mut restored = Fixed::ZERO;
        for (body, old) in bodies.into_iter().zip(before) {
            let delta = world.body(body).unwrap().linear_velocity().z - old;
            assert!(delta < Fixed::ZERO, "no momentum returned to {body:?}");
            restored += delta;
        }
        // All the boxes have unit mass, so the velocity shares sum exactly.
        assert_eq!(restored, character.velocity().z);
    }
}
