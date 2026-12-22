//! Who moves in the platformer: the runner, steered by a fixed script
//! of runs and jumps, and two creatures run by one behaviour tree. All
//! of them are kinematic capsules moved by `renew-rigid2d`'s character
//! mover, in fixed point, once per tick.

use renew_ai::{
    AbortMode, BehaviorTree, BlackboardSchema, Blackboards, BoardId, BtInstance, Condition,
    ConditionId, Conditions, Context, Key, KeyCondition, Notify, Scope, Status, TaskCall, TaskId,
    Tasks, TreeBuilder,
};
use renew_app::{AppError, ErrorContext};
use renew_fixed::{Digest, Fixed, Vec2};
use renew_rigid2d::{BodyKind, Capsule, CharacterMover, MoverConfig, QueryFilter, ShapeHit, World};
use renew_rng::{Rng, Seed, StreamId};

use super::level::{GROUND_LAYER, PROP_LAYER};

/// A fixed-point value from thousandths.
const fn milli(v: i32) -> Fixed {
    Fixed::from_milli(v)
}

/// `value` moved toward `target` by at most `step`.
fn approach(value: Fixed, target: Fixed, step: Fixed) -> Fixed {
    value.approach(target, step)
}

// ---- the runner --------------------------------------------------------

/// How the runner moves.
const RUN_SPEED: Fixed = milli(6_800);
const PUSH_SPEED: Fixed = milli(2_600);
const GROUND_ACCEL: Fixed = milli(48_000);
const AIR_ACCEL: Fixed = milli(30_000);
const JUMP_SPEED: Fixed = milli(15_500);
const RISE_GRAVITY: Fixed = milli(36_000);
const FALL_GRAVITY: Fixed = milli(62_000);
const MAX_FALL: Fixed = milli(24_000);
/// Newtons the runner pushes a crate with.
const PUSH_FORCE: Fixed = milli(900_000);
/// Newtons of weight the runner puts on a loose floor (the bridge).
const WEIGHT: Fixed = milli(700_000);

/// One beat of the script: from `x` metres on, jump holding the button
/// for `hold` seconds.
struct Jump {
    x: Fixed,
    hold: Fixed,
}

/// The run's jumps, in the order they come. Where the way is blocked
/// (crates against a wall) the runner also jumps on its own.
fn script() -> [Jump; 3] {
    let at = |x: i32, hold: i32| Jump {
        x: Fixed::from_ratio(x, 10),
        hold: milli(hold),
    };
    [at(198, 280), at(237, 180), at(522, 280)]
}

/// The runner's state. Positions are its feet, in world metres.
#[derive(Clone)]
pub(crate) struct Runner {
    pub(crate) mover: CharacterMover,
    pub(crate) velocity: Vec2,
    /// +1 facing right, -1 left.
    pub(crate) facing: i32,
    pub(crate) grounded: bool,
    /// Whether it pushed a crate this tick.
    pub(crate) pushing: bool,
    /// Metres run along the ground: the run cycle's clock.
    pub(crate) stride: Fixed,
    /// The tick and place of the last landing, for the dust puff.
    pub(crate) landed: Option<(u64, Vec2)>,
    next_jump: usize,
    /// Seconds the jump button is still held.
    hold: Fixed,
    /// Seconds it has been running into something without moving.
    blocked: Fixed,
    hits: Vec<ShapeHit>,
}

/// Seconds of being blocked before the runner jumps.
const BLOCKED_JUMP: Fixed = milli(120);

/// Seconds the runner stands still before it sets off.
const START_DELAY: Fixed = milli(400);
/// Where the run ends.
const FINISH_X: Fixed = Fixed::from_int(101);

impl Runner {
    pub(crate) fn new(feet: Vec2) -> Self {
        let capsule = Capsule::new(
            Vec2::new(Fixed::ZERO, milli(320)),
            Vec2::new(Fixed::ZERO, milli(1_020)),
            milli(320),
        );
        let mut config = MoverConfig::new(capsule);
        config.snap_distance = milli(200);
        config.filter = QueryFilter::new(GROUND_LAYER | PROP_LAYER);
        Self {
            mover: CharacterMover::new(config, feet),
            velocity: Vec2::ZERO,
            facing: 1,
            grounded: false,
            pushing: false,
            stride: Fixed::ZERO,
            landed: None,
            next_jump: 0,
            hold: Fixed::ZERO,
            blocked: Fixed::ZERO,
            hits: Vec::new(),
        }
    }

    pub(crate) fn position(&self) -> Vec2 {
        self.mover.position()
    }

    /// One tick: read the script, move, push what it walks into and
    /// weigh down what it stands on.
    pub(crate) fn tick(&mut self, world: &mut World, tick: u64, dt: Fixed) {
        let x = self.position().x;
        let elapsed = dt * Fixed::from_int(i32::try_from(tick).unwrap_or(i32::MAX));
        let running = elapsed >= START_DELAY && x < FINISH_X;
        let jumps = script();
        let mut jump_now = false;
        if let Some(jump) = jumps.get(self.next_jump)
            && self.grounded
            && x >= jump.x
        {
            jump_now = true;
            self.hold = jump.hold;
            self.next_jump += 1;
        }
        if running && self.grounded && self.blocked >= BLOCKED_JUMP {
            jump_now = true;
            self.hold = milli(320);
            self.blocked = Fixed::ZERO;
        }
        let target = if running { RUN_SPEED } else { Fixed::ZERO };
        let target = if self.pushing {
            target.min(PUSH_SPEED)
        } else {
            target
        };
        let accel = if self.grounded {
            GROUND_ACCEL
        } else {
            AIR_ACCEL
        };
        self.velocity.x = approach(self.velocity.x, target, accel * dt);
        if jump_now {
            self.velocity.y = JUMP_SPEED;
            self.grounded = false;
        }
        let holding = self.hold > Fixed::ZERO;
        self.hold = (self.hold - dt).max(Fixed::ZERO);
        let gravity = if self.velocity.y > Fixed::ZERO && holding {
            RISE_GRAVITY
        } else {
            FALL_GRAVITY
        };
        if self.grounded {
            self.velocity.y = milli(-2_000);
        } else {
            self.velocity.y = (self.velocity.y - gravity * dt).max(-MAX_FALL);
        }
        let falling = self.velocity.y;
        let was_grounded = self.grounded;
        let result = self
            .mover
            .move_and_slide(world, self.velocity * dt, &mut self.hits);
        self.grounded = result.grounded;
        if result.hit_ceiling && self.velocity.y > Fixed::ZERO {
            self.velocity.y = Fixed::ZERO;
        }
        if self.grounded {
            if !was_grounded && falling < milli(-6_000) {
                self.landed = Some((tick, result.position));
            }
            self.velocity.y = Fixed::ZERO;
            self.stride += self.velocity.x.abs() * dt;
        }
        let moved = result.position.x - x;
        if running && self.grounded && moved < milli(20) {
            self.blocked += dt;
        } else {
            self.blocked = Fixed::ZERO;
        }
        if self.velocity.x > milli(100) {
            self.facing = 1;
        } else if self.velocity.x < milli(-100) {
            self.facing = -1;
        }
        // Push the crates it runs into.
        self.pushing = false;
        for hit in &self.hits {
            let dynamic = world
                .body(hit.body)
                .is_some_and(|b| b.kind() == BodyKind::Dynamic);
            if dynamic && hit.normal.x.abs() > milli(600) {
                let push = Vec2::new(-hit.normal.x.signum() * PUSH_FORCE, Fixed::ZERO);
                world.apply_force(hit.body, push, hit.point, true);
                self.pushing = true;
            }
        }
        // Stand heavy on loose floors.
        if self.grounded
            && let Some(body) = result.ground_body
            && world
                .body(body)
                .is_some_and(|b| b.kind() == BodyKind::Dynamic)
        {
            world.apply_force(body, Vec2::new(Fixed::ZERO, -WEIGHT), result.position, true);
        }
    }

    pub(crate) fn digest(&self, d: &mut Digest) {
        let p = self.position();
        for v in [p.x, p.y, self.velocity.x, self.velocity.y, self.stride] {
            d.write_i64(v.to_bits());
        }
        d.write_i32(self.facing);
        d.write_bool(self.grounded);
        d.write_bool(self.pushing);
        d.write_len(self.next_jump);
        d.write_i64(self.hold.to_bits());
        d.write_i64(self.blocked.to_bits());
    }
}

// ---- the creatures -----------------------------------------------------

const ALERT: TaskId = TaskId(0);
const CHASE: TaskId = TaskId(1);
const PATROL_LEFT: TaskId = TaskId(2);
const PATROL_RIGHT: TaskId = TaskId(3);

/// Which creature.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Species {
    /// Hops on the spot when it notices you, then bounces after you.
    Slime,
    /// Stamps, then charges.
    Beetle,
}

impl Species {
    fn walk(self) -> Fixed {
        match self {
            Self::Slime => milli(1_400),
            Self::Beetle => milli(1_200),
        }
    }
    fn chase(self) -> Fixed {
        match self {
            Self::Slime => milli(3_200),
            Self::Beetle => milli(5_600),
        }
    }
    fn hop(self) -> Fixed {
        match self {
            Self::Slime => milli(8_000),
            Self::Beetle => milli(4_000),
        }
    }
    fn size(self) -> (Fixed, Fixed) {
        match self {
            Self::Slime => (milli(330), milli(700)),
            Self::Beetle => (milli(380), milli(800)),
        }
    }
}

/// One creature's body and what its tree asked of it.
#[derive(Clone)]
pub(crate) struct Creature {
    pub(crate) species: Species,
    pub(crate) mover: CharacterMover,
    pub(crate) velocity: Vec2,
    pub(crate) facing: i32,
    pub(crate) grounded: bool,
    /// Its beat: the two ends it walks between.
    pub(crate) zone: [Fixed; 2],
    /// Metres walked: the walk cycle's clock.
    pub(crate) stride: Fixed,
    /// Ticks the alert mark still shows.
    pub(crate) alert: u32,
    /// Whether it is chasing.
    pub(crate) chasing: bool,
    /// The tick it last saw the runner.
    seen: Option<u64>,
    /// The speed its tree asks for, and a hop.
    want: Fixed,
    hop: bool,
    board: BoardId,
    /// Its place in the minds' list of tree instances.
    mind: usize,
    hits: Vec<ShapeHit>,
}

/// The tree and the shared memory every creature runs on.
pub(crate) struct Minds {
    /// Ticks a second.
    rate: u32,
    tree: BehaviorTree,
    instances: Vec<BtInstance>,
    boards: Blackboards,
    noticed: Key<bool>,
    rng: Rng,
}

/// How long a creature keeps chasing after losing sight, in seconds.
const MEMORY: Fixed = milli(900);
/// How long the alert lasts, in seconds.
const ALERT_TIME: Fixed = milli(520);
/// How long a creature waits at each end of its beat, in seconds.
const PAUSE: Fixed = milli(800);

/// `seconds` in ticks at `rate` ticks a second, at least one.
fn ticks(seconds: Fixed, rate: u32) -> u32 {
    let n = (seconds * Fixed::from_int(i32::try_from(rate).unwrap_or(i32::MAX))).round_int();
    u32::try_from(n.max(1)).unwrap_or(1)
}

impl Minds {
    /// The tree: chase when the runner has been noticed (an alert
    /// first), otherwise walk the beat with pauses at each end. The
    /// guard watches the blackboard both ways: noticing aborts the
    /// patrol, losing interest ends the chase.
    pub(crate) fn new(seed: u64, rate: u32) -> Result<Self, AppError> {
        let pause = ticks(PAUSE, rate);
        let mut schema = BlackboardSchema::new();
        let noticed = schema
            .add::<bool>("noticed", Scope::Agent)
            .context("blackboard")?;
        let tree = TreeBuilder::new()
            .selector()
            .name("root")
            .guard(
                Condition::Key(KeyCondition::equals(noticed, true)),
                AbortMode::Both,
                Notify::ResultChange,
            )
            .sequence()
            .name("hunt")
            .task(ALERT)
            .name("alert")
            .task(CHASE)
            .name("chase")
            .end()
            .sequence()
            .name("patrol")
            .task(PATROL_RIGHT)
            .name("walk right")
            .wait(pause, pause / 3)
            .task(PATROL_LEFT)
            .name("walk left")
            .wait(pause, pause / 3)
            .end()
            .end()
            .build()
            .context("behaviour tree")?;
        Ok(Self {
            rate,
            tree,
            instances: Vec::new(),
            boards: Blackboards::new(schema),
            noticed,
            rng: Rng::new(Seed::from_u64(seed), StreamId::from_name("creatures")),
        })
    }

    /// A creature of `species` standing at `feet`, walking `zone`.
    pub(crate) fn spawn(&mut self, species: Species, feet: Vec2, zone: [Fixed; 2]) -> Creature {
        let (radius, height) = species.size();
        let capsule = Capsule::new(
            Vec2::new(Fixed::ZERO, radius),
            Vec2::new(Fixed::ZERO, (height - radius).max(radius)),
            radius,
        );
        let mut config = MoverConfig::new(capsule);
        config.filter = QueryFilter::new(GROUND_LAYER | PROP_LAYER);
        self.instances.push(self.tree.instance());
        Creature {
            species,
            mover: CharacterMover::new(config, feet),
            velocity: Vec2::ZERO,
            facing: 1,
            grounded: false,
            zone,
            stride: Fixed::ZERO,
            alert: 0,
            chasing: false,
            seen: None,
            want: Fixed::ZERO,
            hop: false,
            board: self.boards.add_agent(),
            mind: self.instances.len() - 1,
            hits: Vec::new(),
        }
    }

    /// One tick of one creature: look for the runner, think, move.
    pub(crate) fn tick(
        &mut self,
        creature: &mut Creature,
        world: &World,
        runner: Vec2,
        tick: u64,
        dt: Fixed,
    ) {
        if creature.sees(world, runner) {
            creature.seen = Some(tick);
        }
        let noticed = creature
            .seen
            .is_some_and(|at| tick.saturating_sub(at) <= u64::from(ticks(MEMORY, self.rate)));
        self.boards.set(creature.board, self.noticed, noticed);
        let board = creature.board;
        if let Some(instance) = self.instances.get_mut(creature.mind) {
            let mut brain = Brain {
                creature: &mut *creature,
                runner,
                alert_ticks: ticks(ALERT_TIME, self.rate),
            };
            let mut ctx = Context::new(&mut self.boards, board, &mut self.rng, tick);
            self.tree.tick(instance, &mut brain, &mut ctx);
        }
        creature.step(world, dt);
    }

    pub(crate) fn digest(&self, d: &mut Digest) {
        d.write_u64(self.boards.digest());
        for instance in &self.instances {
            d.write_u64(instance.digest());
        }
        d.write_u64(self.rng.clone().next_u64());
    }
}

impl Creature {
    pub(crate) fn position(&self) -> Vec2 {
        self.mover.position()
    }

    /// Whether the runner is in sight: near, roughly level, in front
    /// (or very near behind), and with no ground between the eyes.
    fn sees(&self, world: &World, runner: Vec2) -> bool {
        let eye = self.position() + Vec2::new(Fixed::ZERO, milli(500));
        let target = runner + Vec2::new(Fixed::ZERO, milli(800));
        let d = target - eye;
        let ahead = d.x * Fixed::from_int(self.facing);
        let near = d.x.abs() < Fixed::from_int(7) && d.y.abs() < milli(5_500);
        let facing = ahead > milli(-1_500);
        if !(near && facing) {
            return false;
        }
        world
            .cast_ray(eye, d, &QueryFilter::new(GROUND_LAYER))
            .is_none()
    }

    /// Moves toward what the tree asked for.
    fn step(&mut self, world: &World, dt: Fixed) {
        let accel = if self.grounded {
            milli(30_000)
        } else {
            milli(10_000)
        };
        self.velocity.x = approach(self.velocity.x, self.want, accel * dt);
        if self.hop && self.grounded {
            self.velocity.y = self.species.hop();
            self.grounded = false;
        }
        self.hop = false;
        if self.grounded {
            self.velocity.y = milli(-2_000);
        } else {
            self.velocity.y = (self.velocity.y - milli(40_000) * dt).max(-MAX_FALL);
        }
        let result = self
            .mover
            .move_and_slide(world, self.velocity * dt, &mut self.hits);
        self.grounded = result.grounded;
        if self.grounded {
            self.velocity.y = Fixed::ZERO;
            self.stride += self.velocity.x.abs() * dt;
        }
        if result.hit_wall {
            self.velocity.x = Fixed::ZERO;
        }
        self.alert = self.alert.saturating_sub(1);
    }

    pub(crate) fn digest(&self, d: &mut Digest) {
        let p = self.position();
        for v in [
            p.x,
            p.y,
            self.velocity.x,
            self.velocity.y,
            self.stride,
            self.want,
        ] {
            d.write_i64(v.to_bits());
        }
        d.write_i32(self.facing);
        d.write_bool(self.grounded);
        d.write_bool(self.chasing);
        d.write_u32(self.alert);
        d.write_u64(self.seen.unwrap_or(u64::MAX));
    }
}

/// The game side of the tree for one creature.
struct Brain<'a> {
    creature: &'a mut Creature,
    runner: Vec2,
    /// How many ticks the alert lasts.
    alert_ticks: u32,
}

impl Brain<'_> {
    /// Walk toward `x` at `speed`, kept inside the beat; done when there.
    fn walk_to(&mut self, x: Fixed, speed: Fixed) -> Status {
        let c = &mut *self.creature;
        let x = x.clamp(c.zone[0], c.zone[1]);
        let gap = x - c.position().x;
        if gap.abs() < milli(150) {
            c.want = Fixed::ZERO;
            return Status::Success;
        }
        c.facing = if gap > Fixed::ZERO { 1 } else { -1 };
        c.want = speed * Fixed::from_int(c.facing);
        Status::Running
    }
}

impl Conditions for Brain<'_> {
    fn condition(&mut self, _condition: ConditionId, _ctx: &mut Context) -> bool {
        false
    }
}

impl Tasks for Brain<'_> {
    fn run(&mut self, task: TaskId, call: &mut TaskCall, _ctx: &mut Context) -> Status {
        match task {
            ALERT => {
                let c = &mut *self.creature;
                if call.first {
                    call.memory[0] = i64::from(self.alert_ticks);
                    c.alert = self.alert_ticks + self.alert_ticks / 2;
                    c.want = Fixed::ZERO;
                    c.hop = true;
                    c.facing = if self.runner.x > c.position().x {
                        1
                    } else {
                        -1
                    };
                }
                call.memory[0] -= 1;
                if call.memory[0] > 0 {
                    Status::Running
                } else {
                    Status::Success
                }
            }
            CHASE => {
                self.creature.chasing = true;
                let speed = self.creature.species.chase();
                // Keep running at the runner; at the end of the beat,
                // stand and face it.
                match self.walk_to(self.runner.x, speed) {
                    Status::Success => {
                        let c = &mut *self.creature;
                        c.facing = if self.runner.x > c.position().x {
                            1
                        } else {
                            -1
                        };
                        Status::Running
                    }
                    other => other,
                }
            }
            PATROL_LEFT | PATROL_RIGHT => {
                self.creature.chasing = false;
                let end = self.creature.zone[usize::from(task == PATROL_RIGHT)];
                let speed = self.creature.species.walk();
                self.walk_to(end, speed)
            }
            _ => Status::Failure,
        }
    }

    fn abort(&mut self, task: TaskId, _call: &mut TaskCall, _ctx: &mut Context) {
        if task == CHASE {
            self.creature.chasing = false;
        }
        self.creature.want = Fixed::ZERO;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use renew_rigid2d::{BodyDesc, ShapeDesc, WorldConfig};

    #[test]
    fn a_low_ceiling_stops_a_rising_runner_and_a_wall_stops_the_pursuer() -> Result<(), AppError> {
        let dt = Fixed::from_ratio(1, 60);
        let mut world = World::new(WorldConfig::default());
        let ground = world.create_body(&BodyDesc::fixed());
        world
            .create_shape(
                ground,
                &ShapeDesc::segment(Vec2::from_ints(-3, 2), Vec2::from_ints(3, 2)),
            )
            .context("ceiling")?;
        world
            .create_shape(
                ground,
                &ShapeDesc::segment(Vec2::from_ints(1, -2), Vec2::from_ints(1, 2)),
            )
            .context("wall")?;
        let mut runner = Runner::new(Vec2::new(Fixed::ZERO, milli(600)));
        runner.velocity = Vec2::from_ints(-2, 10);
        runner.tick(&mut world, 0, dt);
        assert_eq!(runner.velocity.y, Fixed::ZERO);
        assert_eq!(runner.facing, -1);
        assert!(runner.position().y < milli(700));
        let mut minds = Minds::new(1, 60)?;
        let mut enemy = minds.spawn(
            Species::Slime,
            Vec2::new(milli(620), Fixed::ZERO),
            [Fixed::ZERO, Fixed::TWO],
        );
        enemy.velocity.x = Fixed::from_int(6);
        enemy.want = enemy.velocity.x;
        enemy.step(&world, dt);
        assert_eq!(enemy.velocity.x, Fixed::ZERO);
        assert!(enemy.position().x < milli(700));
        Ok(())
    }

    #[test]
    fn alert_and_chase_face_the_runner_even_inside_the_arrival_radius() -> Result<(), AppError> {
        let mut minds = Minds::new(7, 60)?;
        let mut enemy = minds.spawn(Species::Beetle, Vec2::ZERO, [-Fixed::ONE, Fixed::ONE]);
        let mut ctx = Context::new(&mut minds.boards, enemy.board, &mut minds.rng, 1);
        let mut brain = Brain {
            creature: &mut enemy,
            runner: Vec2::X,
            alert_ticks: 2,
        };
        let mut call = TaskCall {
            first: true,
            ..TaskCall::default()
        };
        assert_eq!(brain.run(ALERT, &mut call, &mut ctx), Status::Running);
        assert_eq!(brain.creature.facing, 1);
        assert!(brain.creature.hop);
        brain.runner = Vec2::new(-milli(20), Fixed::ZERO);
        assert_eq!(brain.run(CHASE, &mut call, &mut ctx), Status::Running);
        assert_eq!(brain.creature.facing, -1);
        assert_eq!(brain.creature.want, Fixed::ZERO);
        assert!(!brain.condition(ConditionId(40), &mut ctx));
        assert_eq!(brain.run(TaskId(40), &mut call, &mut ctx), Status::Failure);
        Ok(())
    }
}
