//! A kinematic character mover for platformers: a capsule moved through a
//! world by move-and-slide, with footing, slope limits, one-way platforms
//! and ground snapping.
//!
//! The mover is not a body. It reads the world through the same kernels the
//! queries use and never changes it, so a game can run it before or after
//! [`World::step`] and replay it exactly. "Up" is world +Y.
//!
//! One move:
//!
//! 1. **Clear.** Anything nearer than the skin distance pushes the mover
//!    out, deepest first, rescanning after each push (a corner takes two).
//!    The push is reported separately from the move.
//! 2. **Slide.** Cast the capsule along what is left of the displacement,
//!    grown by the skin so it stops a skin short of contact, then keep the
//!    rest of the motion that does not point into the surfaces met so far.
//!    The motion is projected onto the set of directions every surface
//!    allows at once, so a corner stops the mover instead of trading it
//!    back and forth between two walls.
//! 3. **Snap.** A mover that was on the ground and is not moving up is cast
//!    down by the snap distance and set down a skin above any walkable
//!    surface it finds, so it follows slopes and steps down instead of
//!    launching off them, and rests at the same height wherever it stands.
//! 4. **Clear again**, which keeps the skin exact however far it travelled,
//!    and **probe** for the ground.
//!
//! Surfaces whose normal is within `max_slope` of up are floors: walking on
//! one follows its slope, and downward motion does not slide the mover down
//! it. Steeper surfaces are walls the mover cannot climb; downward-facing
//! ones are ceilings.

use renew_fixed::{Angle, Fixed, Vec2};

use crate::cast::LINEAR_SLOP;
use crate::distance::SimplexCache;
use crate::geometry::{Capsule, Geometry, ShapeProxy};
use crate::handle::{BodyHandle, ShapeHandle};
use crate::manifold::{Tolerance, collide};
use crate::math::Xf;
use crate::query::{QueryFilter, ShapeHit, platform_top};
use crate::shape::Shape;
use crate::world::World;

/// Most pushes one clearing takes. Clearing converges in two or three
/// pushes even in a corner, so this guards against a mover wedged where it
/// does not fit rather than limiting ordinary work.
const CLEAR_ITERATIONS: u32 = 16;

/// A clearance this close to the skin counts as kept: about a quarter of a
/// millimetre.
const CLEAR_TOLERANCE: Fixed = Fixed::from_bits(16);

/// Most surfaces one move remembers; older ones give way to newer.
const MAX_PLANES: usize = 8;

/// The flattest a floor's normal may lean before the slope it implies is
/// meaningless: walkable floors need `normal.y` at least this (86 degrees).
const MIN_FLOOR_COSINE: Fixed = Fixed::from_ratio(1, 16);

/// How a character mover is shaped and how it behaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoverConfig {
    /// The collision shape, in the mover's frame (its position is the
    /// frame's origin).
    pub capsule: Capsule,
    /// How far short of contact the mover stops, metres; at least the linear
    /// slop. Default 0.01.
    pub skin: Fixed,
    /// Most slide steps per move. Default 5.
    pub max_iterations: u32,
    /// The steepest floor the mover walks on, from horizontal. Default 50
    /// degrees.
    pub max_slope: Angle,
    /// How far down the mover looks for ground to stay on after a move,
    /// metres. Default 0.1.
    pub snap_distance: Fixed,
    /// Which shapes block the mover. Sensors never do.
    pub filter: QueryFilter,
}

impl MoverConfig {
    /// A mover of the given capsule with the default settings.
    #[must_use]
    pub fn new(capsule: Capsule) -> Self {
        Self {
            capsule,
            skin: Fixed::from_ratio(1, 100),
            max_iterations: 5,
            max_slope: Angle::from_degrees(50),
            snap_distance: Fixed::from_ratio(1, 10),
            filter: QueryFilter::ALL,
        }
    }
}

impl Default for MoverConfig {
    /// A 1.8 m upright capsule of radius 0.3 centred on the mover's origin.
    fn default() -> Self {
        Self::new(Capsule::vertical(
            Fixed::from_ratio(3, 5),
            Fixed::from_ratio(3, 10),
        ))
    }
}

/// What one move did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MoveResult {
    /// Where the mover ended.
    pub position: Vec2,
    /// Whether it stands on a walkable floor.
    pub grounded: bool,
    /// The floor's unit normal; zero when not grounded.
    pub ground_normal: Vec2,
    /// The floor's shape.
    pub ground_shape: Option<ShapeHandle>,
    /// The floor's body.
    pub ground_body: Option<BodyHandle>,
    /// Whether a wall (a surface too steep to walk on) stopped it.
    pub hit_wall: bool,
    /// Whether a ceiling stopped it.
    pub hit_ceiling: bool,
    /// Slide steps taken.
    pub iterations: u32,
    /// How far the mover was pushed out of overlapping geometry before it
    /// moved.
    pub depenetrated: Vec2,
}

/// A kinematic capsule moved by [`CharacterMover::move_and_slide`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CharacterMover {
    config: MoverConfig,
    position: Vec2,
    grounded: bool,
    ground_normal: Vec2,
    ground_shape: Option<ShapeHandle>,
    ground_body: Option<BodyHandle>,
}

/// What a surface is to the mover.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Surface {
    Floor,
    Wall,
    Ceiling,
}

/// The directions the surfaces met in one move leave open.
struct Planes {
    normals: [Vec2; MAX_PLANES],
    count: usize,
    oldest: usize,
}

impl Planes {
    fn new() -> Self {
        Self {
            normals: [Vec2::ZERO; MAX_PLANES],
            count: 0,
            oldest: 0,
        }
    }

    fn push(&mut self, normal: Vec2) {
        if self.count < MAX_PLANES {
            self.normals[self.count] = normal;
            self.count += 1;
        } else {
            self.normals[self.oldest] = normal;
            self.oldest = (self.oldest + 1) % MAX_PLANES;
        }
    }

    /// Whether `d` points into none of the surfaces (except `skip`), to
    /// within rounding.
    fn allows(&self, d: Vec2, skip: usize, tolerance: Fixed) -> bool {
        self.normals[..self.count]
            .iter()
            .enumerate()
            .all(|(i, n)| i == skip || d.dot(*n) >= -tolerance)
    }

    /// The motion nearest `wish` that points into no surface: `wish` itself,
    /// or its projection onto one surface that every other allows, or
    /// nothing. In the plane the allowed directions form a wedge, and these
    /// are the only candidates for the nearest point of a wedge, so this is
    /// exact rather than iterated.
    fn solve(&self, wish: Vec2) -> Vec2 {
        let tolerance = Fixed::from_bits(4) + Fixed::from_bits(wish.length().to_bits() >> 12);
        if self.allows(wish, usize::MAX, tolerance) {
            return wish;
        }
        let mut best = Vec2::ZERO;
        let mut best_length = renew_fixed::Wide::ZERO;
        for (i, n) in self.normals[..self.count].iter().enumerate() {
            let into = wish.dot(*n);
            if into >= Fixed::ZERO {
                continue;
            }
            let p = wish - *n * into;
            let length = p.length_squared_wide();
            if length > best_length && self.allows(p, i, tolerance) {
                best = p;
                best_length = length;
            }
        }
        best
    }
}

/// `v` with the part pointing into the surface of normal `n` removed.
fn clip(v: Vec2, n: Vec2) -> Vec2 {
    let into = v.dot(n);
    if into < Fixed::ZERO { v - n * into } else { v }
}

/// The horizontal travel of `v` carried along the floor of normal `n`: the
/// same horizontal distance, rising or falling with the slope.
fn follow_slope(v: Vec2, n: Vec2) -> Vec2 {
    Vec2::new(v.x, v.x.mul_div(-n.x, n.y))
}

/// Everything one move needs, fixed at its start.
struct Context<'w> {
    world: &'w World,
    capsule: Capsule,
    skin: Fixed,
    filter: QueryFilter,
    floor_cosine: Fixed,
    /// The capsule's two centres in the world at the start of the move.
    start: [Vec2; 2],
}

impl Context<'_> {
    fn classify(&self, n: Vec2) -> Surface {
        if n.y >= self.floor_cosine {
            Surface::Floor
        } else if -n.y >= self.floor_cosine {
            Surface::Ceiling
        } else {
            Surface::Wall
        }
    }

    /// The mover's lowest reach along `up` at the start of the move: a
    /// one-way platform is solid for the whole move when this is at or
    /// above its top.
    fn start_bottom(&self, up: Vec2) -> Fixed {
        self.start[0].dot(up).min(self.start[1].dot(up)) - self.capsule.radius
    }

    fn one_way_solid(&self, shape: &Shape, xf: &Xf) -> bool {
        platform_top(shape, xf)
            .is_none_or(|(up, top)| self.start_bottom(up) >= top - self.world.config.linear_slop)
    }

    /// The deepest shortfall of the skin at `at` (how far short, and the
    /// unit direction that pushes the mover away), deepest first and the
    /// lower shape index on a tie.
    fn deepest(&self, at: Vec2) -> Option<(Fixed, Vec2)> {
        let mover = Geometry::Capsule(self.capsule);
        let xf_m = Xf::new(at, Angle::ZERO);
        let tolerance = Tolerance {
            linear_slop: LINEAR_SLOP,
            speculative: self.skin + LINEAR_SLOP,
        };
        let bounds = mover.aabb_xf(&xf_m).expand(self.skin + LINEAR_SLOP);
        let mut worst: Option<(Fixed, u32, Vec2)> = None;
        self.world
            .visit_shapes(&bounds, &self.filter, |index, shape, xf| {
                if !self.one_way_solid(shape, xf) {
                    return true;
                }
                let mut cache = SimplexCache::default();
                let (manifold, sign) = if let Geometry::Circle(_) = shape.geometry {
                    (
                        collide(&mover, &xf_m, &shape.geometry, xf, &tolerance, &mut cache),
                        -Fixed::ONE,
                    )
                } else {
                    (
                        collide(&shape.geometry, xf, &mover, &xf_m, &tolerance, &mut cache),
                        Fixed::ONE,
                    )
                };
                let Some(gap) = manifold.points().iter().map(|p| p.separation).min() else {
                    return true;
                };
                if gap >= self.skin - CLEAR_TOLERANCE || manifold.normal == Vec2::ZERO {
                    return true;
                }
                let deficit = self.skin - gap;
                let deeper =
                    worst.is_none_or(|(d, i, _)| deficit > d || (deficit == d && index < i));
                if deeper {
                    worst = Some((deficit, index, manifold.normal * sign));
                }
                true
            });
        worst.map(|(deficit, _, n)| (deficit, n))
    }

    /// `at` pushed out until nothing is nearer than the skin, or as far as
    /// the push budget gets it.
    fn clear(&self, mut at: Vec2) -> Vec2 {
        for _ in 0..CLEAR_ITERATIONS {
            let Some((deficit, n)) = self.deepest(at) else {
                break;
            };
            at += n * deficit;
        }
        at
    }

    /// The first surface the capsule, grown by the skin, meets moving from
    /// `from` along `translation` and accepted by `accept`; the earliest,
    /// then the lower shape index.
    fn cast(
        &self,
        from: Vec2,
        translation: Vec2,
        can_encroach: bool,
        accept: impl Fn(Vec2) -> bool,
    ) -> Option<ShapeHit> {
        let grown = self.capsule.radius + self.skin + LINEAR_SLOP;
        let proxy = ShapeProxy::new(&[self.capsule.center1, self.capsule.center2], grown);
        let xf_b = Xf::new(from, Angle::ZERO);
        let swept = Geometry::Capsule(Capsule::new(
            self.capsule.center1,
            self.capsule.center2,
            grown,
        ))
        .aabb_xf(&xf_b)
        .swept(translation);
        let bottom = |up: Vec2| self.start_bottom(up);
        let mut best: Option<ShapeHit> = None;
        self.world
            .visit_shapes(&swept, &self.filter, |index, shape, xf_a| {
                let Some(out) = self.world.sweep_shape(
                    shape,
                    xf_a,
                    &proxy,
                    &xf_b,
                    translation,
                    can_encroach,
                    Some(&bottom),
                ) else {
                    return true;
                };
                if !accept(out.normal) {
                    return true;
                }
                if best.is_none_or(|b| (out.fraction, index) < (b.fraction, b.shape.index())) {
                    best = Some(ShapeHit {
                        shape: self.world.shape_handle(index),
                        body: shape.body,
                        point: out.point,
                        normal: out.normal,
                        fraction: out.fraction,
                    });
                }
                true
            });
        best
    }

    /// The walkable floor within two skins below `at`, if any.
    fn probe(&self, at: Vec2) -> Option<ShapeHit> {
        let down = Vec2::new(Fixed::ZERO, -(self.skin + self.skin));
        self.cast(at, down, false, |n| self.classify(n) == Surface::Floor)
    }
}

impl CharacterMover {
    /// A mover at `position`, not yet on the ground.
    #[must_use]
    pub fn new(config: MoverConfig, position: Vec2) -> Self {
        Self {
            config,
            position,
            grounded: false,
            ground_normal: Vec2::ZERO,
            ground_shape: None,
            ground_body: None,
        }
    }

    /// Where the mover is: the origin of its capsule's frame.
    #[must_use]
    pub fn position(&self) -> Vec2 {
        self.position
    }

    /// Teleports the mover; it is no longer on the ground until the next
    /// move finds some.
    pub fn set_position(&mut self, position: Vec2) {
        self.position = position;
        self.grounded = false;
        self.ground_normal = Vec2::ZERO;
        self.ground_shape = None;
        self.ground_body = None;
    }

    /// The configuration.
    #[must_use]
    pub fn config(&self) -> &MoverConfig {
        &self.config
    }

    /// The configuration, to tune between moves.
    pub fn config_mut(&mut self) -> &mut MoverConfig {
        &mut self.config
    }

    /// Whether the last move ended on a walkable floor.
    #[must_use]
    pub fn is_grounded(&self) -> bool {
        self.grounded
    }

    /// The floor's unit normal after the last move; zero when not grounded.
    #[must_use]
    pub fn ground_normal(&self) -> Vec2 {
        self.ground_normal
    }

    /// The floor's body after the last move, for riding moving platforms.
    #[must_use]
    pub fn ground_body(&self) -> Option<BodyHandle> {
        self.ground_body
    }

    /// Moves the mover by `displacement` through `world`, sliding along
    /// whatever stops it, and returns what happened. Every surface the move
    /// stopped against goes into `hits` (cleared first) in order, with the
    /// fraction of that slide step at which it was met; a ground snap adds
    /// the floor it snapped to.
    ///
    /// Gravity is the caller's: add it to the displacement each move. While
    /// the mover is grounded and not moving up, downward motion is dropped
    /// and horizontal motion follows the floor's slope; a positive vertical
    /// displacement (a jump) leaves the ground. The mover ends no nearer
    /// than the skin to anything, unless it is wedged where it does not fit.
    pub fn move_and_slide(
        &mut self,
        world: &World,
        displacement: Vec2,
        hits: &mut Vec<ShapeHit>,
    ) -> MoveResult {
        hits.clear();
        let config = &self.config;
        let capsule = config.capsule;
        let ctx = Context {
            world,
            capsule,
            skin: config.skin.max(LINEAR_SLOP),
            filter: config.filter.with_sensors(false),
            floor_cosine: config.max_slope.cos().max(MIN_FLOOR_COSINE),
            start: [
                self.position + capsule.center1,
                self.position + capsule.center2,
            ],
        };

        let start = self.position;
        let mut position = ctx.clear(start);
        let depenetrated = position - start;

        let walking = self.grounded && displacement.y <= Fixed::ZERO;
        let mut remaining = if walking {
            follow_slope(displacement, self.ground_normal)
        } else {
            displacement
        };
        let mut planes = Planes::new();
        let mut iterations = 0;
        let (mut hit_wall, mut hit_ceiling) = (false, false);
        while iterations < config.max_iterations {
            let wish = planes.solve(remaining);
            if wish.x.abs().max(wish.y.abs()) <= Fixed::from_bits(2) {
                break;
            }
            iterations += 1;
            let Some(hit) = ctx.cast(position, wish, true, |_| true) else {
                position += wish;
                break;
            };
            position += wish * hit.fraction;
            hits.push(hit);
            let n = hit.normal;
            let unspent = wish * (Fixed::ONE - hit.fraction);
            let (plane, next) = match ctx.classify(n) {
                Surface::Floor => {
                    let next = if walking || unspent.y <= Fixed::ZERO {
                        follow_slope(unspent, n)
                    } else {
                        clip(unspent, n)
                    };
                    (n, next)
                }
                Surface::Ceiling => {
                    hit_ceiling = true;
                    (n, clip(unspent, n))
                }
                Surface::Wall => {
                    hit_wall = true;
                    let slid = clip(unspent, n);
                    if slid.y > unspent.y.max(Fixed::ZERO) {
                        // Sliding would climb a surface too steep to walk
                        // on: treat it as an upright wall instead.
                        let upright = Vec2::new(n.x.signum(), Fixed::ZERO);
                        (upright, clip(unspent, upright))
                    } else {
                        (n, slid)
                    }
                }
            };
            planes.push(plane);
            remaining = next;
        }

        let snap = config.snap_distance.max(Fixed::ZERO);
        if self.grounded && displacement.y <= Fixed::ZERO && snap > Fixed::ZERO {
            let down = Vec2::new(Fixed::ZERO, -snap);
            if let Some(hit) = ctx.cast(position, down, false, |_| true) {
                if ctx.classify(hit.normal) == Surface::Floor && hit.fraction > Fixed::ZERO {
                    position += down * hit.fraction;
                    hits.push(hit);
                }
            }
        }

        position = ctx.clear(position);
        let ground = ctx.probe(position);

        self.position = position;
        self.grounded = ground.is_some();
        self.ground_normal = ground.map_or(Vec2::ZERO, |g| g.normal);
        self.ground_shape = ground.map(|g| g.shape);
        self.ground_body = ground.map(|g| g.body);
        MoveResult {
            position,
            grounded: self.grounded,
            ground_normal: self.ground_normal,
            ground_shape: self.ground_shape,
            ground_body: self.ground_body,
            hit_wall,
            hit_ceiling,
            iterations,
            depenetrated,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::BodyDesc;
    use crate::geometry::Polygon;
    use crate::shape::ShapeDesc;
    use crate::world::WorldConfig;

    fn v(x: i32, y: i32) -> Vec2 {
        Vec2::from_ints(x, y)
    }

    fn milli(x: i32, y: i32) -> Vec2 {
        Vec2::new(Fixed::from_milli(x), Fixed::from_milli(y))
    }

    fn near(a: Fixed, b: Fixed, tolerance_milli: i32) -> bool {
        (a - b).abs() <= Fixed::from_milli(tolerance_milli)
    }

    /// A capsule 1.5 m tall: the mover's position is 0.75 above its feet.
    fn mover_at(p: Vec2) -> CharacterMover {
        CharacterMover::new(
            MoverConfig::new(Capsule::vertical(Fixed::HALF, Fixed::from_ratio(1, 4))),
            p,
        )
    }

    /// Resting height of the mover's position above a flat floor at y = 0.
    fn standing() -> Fixed {
        Fixed::from_milli(760)
    }

    /// A static box one metre thick with its top edge at `top`, spanning
    /// `[x0, x1]`.
    fn slab(world: &mut World, x0: i32, x1: i32, top: Fixed) -> ShapeHandle {
        let half = Fixed::from_int(x1 - x0) * Fixed::HALF;
        let center = Vec2::new(Fixed::from_int(x0) + half, top - Fixed::HALF);
        let body = world.create_body(&BodyDesc::fixed().at(center));
        world
            .create_shape(body, &ShapeDesc::rect(half, Fixed::HALF))
            .unwrap()
    }

    fn ramp(world: &mut World, from: i32, to: i32, degrees: i32) -> ShapeHandle {
        let run = Fixed::from_int(to - from);
        let rise = run
            * Angle::from_degrees(degrees)
                .sin()
                .div_or_zero(Angle::from_degrees(degrees).cos());
        let points = [v(from, 0), v(to, 0), Vec2::new(Fixed::from_int(to), rise)];
        let body = world.create_body(&BodyDesc::fixed());
        world
            .create_shape(
                body,
                &ShapeDesc::polygon(Polygon::from_points(&points, Fixed::ZERO).unwrap()),
            )
            .unwrap()
    }

    fn run(mover: &mut CharacterMover, world: &World, step: Vec2, frames: u32) -> MoveResult {
        let mut hits = Vec::new();
        let mut last = mover.move_and_slide(world, step, &mut hits);
        for _ in 1..frames {
            last = mover.move_and_slide(world, step, &mut hits);
        }
        last
    }

    #[test]
    fn lands_on_a_floor() {
        let mut world = World::new(WorldConfig::default());
        let floor = slab(&mut world, -10, 10, Fixed::ZERO);
        let mut mover = mover_at(v(0, 3));
        let mut hits = Vec::new();
        let r = mover.move_and_slide(&world, v(0, -5), &mut hits);
        assert!(r.grounded);
        assert_eq!(r.ground_shape, Some(floor));
        assert!(near(r.position.y, standing(), 1), "{:?}", r.position);
        assert_eq!(r.position.x, Fixed::ZERO);
        assert!(near(r.ground_normal.y, Fixed::ONE, 1));
        assert_eq!(hits.first().map(|h| h.shape), Some(floor));
        assert!(!r.hit_wall && !r.hit_ceiling);
    }

    #[test]
    fn slides_along_a_wall() {
        let mut world = World::new(WorldConfig::default());
        slab(&mut world, -10, 10, Fixed::ZERO);
        let wall_body = world.create_body(&BodyDesc::fixed().at(v(3, 5)));
        world
            .create_shape(wall_body, &ShapeDesc::rect(Fixed::ONE, Fixed::from_int(5)))
            .unwrap();
        // In the air, moving up and into the wall: the climb is kept.
        let mut mover = mover_at(v(0, 3));
        let mut hits = Vec::new();
        let r = mover.move_and_slide(&world, v(5, 1), &mut hits);
        assert!(r.hit_wall);
        assert!(
            near(r.position.x, Fixed::from_milli(1740), 1),
            "{:?}",
            r.position
        );
        assert!(
            near(r.position.y, Fixed::from_int(4), 1),
            "{:?}",
            r.position
        );
        // On the floor, walking into it with gravity: stopped, still standing.
        let mut mover = mover_at(Vec2::new(Fixed::ZERO, standing()));
        let r = run(&mut mover, &world, milli(200, -50), 20);
        assert!(r.grounded);
        assert!(
            near(r.position.x, Fixed::from_milli(1740), 1),
            "{:?}",
            r.position
        );
        assert!(near(r.position.y, standing(), 1), "{:?}", r.position);
    }

    #[test]
    fn walks_up_a_gentle_ramp_and_not_a_steep_one() {
        let mut world = World::new(WorldConfig::default());
        slab(&mut world, -10, 2, Fixed::ZERO);
        ramp(&mut world, 2, 8, 30);
        let mut mover = mover_at(Vec2::new(Fixed::ZERO, standing()));
        let r = run(&mut mover, &world, milli(100, -50), 50);
        assert!(r.grounded);
        assert!(
            near(r.position.x, Fixed::from_int(5), 1),
            "{:?}",
            r.position
        );
        // Feet on the slope: the lower centre is r + skin from the surface.
        let rise = Fixed::from_milli(1732)
            + Fixed::from_milli(260) * Fixed::from_milli(1155)
            + Fixed::HALF;
        assert!(near(r.position.y, rise, 3), "{:?}", r.position);
        assert!(
            near(r.ground_normal.x, -Fixed::HALF, 2),
            "{:?}",
            r.ground_normal
        );

        let mut world = World::new(WorldConfig::default());
        slab(&mut world, -10, 10, Fixed::ZERO);
        ramp(&mut world, 2, 4, 70);
        let mut mover = mover_at(Vec2::new(Fixed::ZERO, standing()));
        let mut hits = Vec::new();
        let mut walled = false;
        for _ in 0..50 {
            walled |= mover
                .move_and_slide(&world, milli(100, -50), &mut hits)
                .hit_wall;
        }
        assert!(walled);
        assert!(mover.is_grounded());
        assert!(
            mover.position().x < Fixed::from_int(2),
            "{:?}",
            mover.position()
        );
        assert!(mover.position().y < Fixed::ONE, "{:?}", mover.position());
    }

    #[test]
    fn stands_still_on_a_walkable_slope() {
        let mut world = World::new(WorldConfig::default());
        ramp(&mut world, -5, 5, 30);
        let mut mover = mover_at(v(2, 8));
        let settled = run(&mut mover, &world, milli(0, -200), 60);
        assert!(settled.grounded);
        let after = run(&mut mover, &world, milli(0, -50), 30);
        assert!(after.grounded);
        assert!(
            near(after.position.x, settled.position.x, 1),
            "{after:?} {settled:?}"
        );
        assert!(
            near(after.position.y, settled.position.y, 1),
            "{after:?} {settled:?}"
        );
    }

    #[test]
    fn jumps_up_through_a_one_way_platform_and_lands_on_it() {
        let mut world = World::new(WorldConfig::default());
        slab(&mut world, -10, 10, Fixed::ZERO);
        let body = world.create_body(&BodyDesc::fixed().at(v(0, 2)));
        let platform = world
            .create_shape(
                body,
                &ShapeDesc::rect(Fixed::TWO, Fixed::from_ratio(1, 10)).as_one_way(),
            )
            .unwrap();
        let mut mover = mover_at(Vec2::new(Fixed::ZERO, standing()));
        run(&mut mover, &world, milli(0, -10), 2);
        assert!(mover.is_grounded());
        let up = run(&mut mover, &world, milli(0, 200), 20);
        assert!(!up.hit_ceiling);
        assert!(
            near(up.position.y, standing() + Fixed::from_int(4), 1),
            "{:?}",
            up.position
        );
        let down = run(&mut mover, &world, milli(0, -200), 30);
        assert!(down.grounded);
        assert_eq!(down.ground_shape, Some(platform));
        let on_top = Fixed::from_milli(2100) + standing();
        assert!(near(down.position.y, on_top, 1), "{:?}", down.position);
    }

    #[test]
    fn overlapping_supports_depenetrate_once_then_release_at_the_ledge() {
        let mut world = World::default();
        slab(&mut world, -10, 0, -Fixed::from_milli(50));
        slab(&mut world, -5, 0, Fixed::ZERO);
        let mut mover = mover_at(milli(-1000, 500));
        let resting = run(&mut mover, &world, Vec2::ZERO, 1);
        assert!(near(resting.position.y, standing(), 1));
        assert!(resting.grounded);
        let moved = run(&mut mover, &world, v(3, 0), 1);
        assert!(!moved.grounded);
        assert!(near(moved.position.x, Fixed::TWO, 1));
    }

    #[test]
    fn snaps_down_a_small_step() {
        let mut world = World::new(WorldConfig::default());
        slab(&mut world, -10, 0, Fixed::ZERO);
        let lower = slab(&mut world, 0, 10, -Fixed::from_milli(50));
        let mut mover = mover_at(Vec2::new(-Fixed::ONE, standing()));
        run(&mut mover, &world, milli(0, -10), 2);
        let mut hits = Vec::new();
        for _ in 0..30 {
            let r = mover.move_and_slide(&world, milli(100, 0), &mut hits);
            assert!(r.grounded, "left the ground at {:?}", r.position);
        }
        assert_eq!(mover.ground_body(), world.shape(lower).map(Shape::body));
        assert!(
            near(mover.position().y, standing() - Fixed::from_milli(50), 1),
            "{:?}",
            mover.position()
        );
        assert!(near(mover.position().x, Fixed::TWO, 1));
    }

    #[test]
    fn a_ceiling_stops_a_jump() {
        let mut world = World::new(WorldConfig::default());
        slab(&mut world, -10, 10, Fixed::ZERO);
        // A slab whose underside is at y = 3.
        let roof = slab(&mut world, -10, 10, Fixed::from_int(4));
        let mut mover = mover_at(Vec2::new(Fixed::ZERO, standing()));
        let mut hits = Vec::new();
        let mut bumped = false;
        for _ in 0..10 {
            let r = mover.move_and_slide(&world, milli(100, 300), &mut hits);
            if r.hit_ceiling {
                bumped = true;
                assert!(
                    hits.iter()
                        .any(|h| h.shape == roof && h.normal.y < Fixed::ZERO)
                );
            }
        }
        assert!(bumped);
        // The head stays a skin below the underside, and the sideways motion
        // carries on.
        let head = Fixed::from_int(3) - Fixed::from_milli(760);
        assert!(near(mover.position().y, head, 1), "{:?}", mover.position());
        assert!(
            near(mover.position().x, Fixed::ONE, 1),
            "{:?}",
            mover.position()
        );
    }

    #[test]
    fn pushes_out_of_a_ball_and_clips_a_jump_into_a_slope() {
        let mut world = World::default();
        let body = world.create_body(&BodyDesc::fixed());
        world
            .create_shape(body, &ShapeDesc::circle(Fixed::HALF))
            .unwrap();
        let mut mover = mover_at(v(0, 1));
        let mut hits = Vec::new();
        let result = mover.move_and_slide(&world, Vec2::ZERO, &mut hits);
        assert!(near(result.position.y, standing() + Fixed::HALF, 1));
        assert!(result.grounded);

        let mut world = World::default();
        let slope = ramp(&mut world, 0, 10, 30);
        let mut mover = mover_at(v(0, 2));
        let result = mover.move_and_slide(&world, milli(5000, 100), &mut hits);
        assert_eq!(hits[0].shape, slope);
        assert!(result.position.x < Fixed::from_int(5));
        assert!(result.position.y > Fixed::from_int(3));
    }

    #[test]
    fn pushes_out_of_a_floor_it_starts_inside() {
        let mut world = World::new(WorldConfig::default());
        slab(&mut world, -10, 10, Fixed::ZERO);
        let mut mover = mover_at(milli(0, 500));
        let mut hits = Vec::new();
        let r = mover.move_and_slide(&world, Vec2::ZERO, &mut hits);
        assert!(
            near(r.depenetrated.y, Fixed::from_milli(260), 1),
            "{:?}",
            r.depenetrated
        );
        assert!(near(r.position.y, standing(), 1));
        assert!(r.grounded);
    }
}

#[test]
fn corner_motion_obeys_every_plane_and_evicts_the_oldest() {
    let mut planes = Planes::new();
    planes.push(Vec2::X);
    planes.push(Vec2::Y);
    assert_eq!(planes.solve(-Vec2::X - Vec2::Y), Vec2::ZERO);
    assert_eq!(planes.solve(Vec2::X - Vec2::Y), Vec2::X);
    for _ in 0..MAX_PLANES {
        planes.push(Vec2::Y);
    }
    assert_eq!(planes.solve(-Vec2::X - Vec2::Y), -Vec2::X);
}
