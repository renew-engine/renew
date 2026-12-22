//! Many agents deciding with every structure in the crate: the same seed and inputs must give
//! the same digests on every run, and a different seed a different history.
//!
//! Fighters on two teams see (through a pillar that blocks sight) and hear each other, pick
//! targets by utility over what they perceive, take attack tokens before striking, run a mood
//! state machine, and are driven by a behaviour tree. Workers plan with goal-oriented planning to
//! fetch, chop and deliver wood while their tools break at random and force replans.

#![allow(
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::too_many_lines
)]

use std::rc::Rc;

use renew_ai::{
    AbortMode, BehaviorTree, BlackboardSchema, Blackboards, BoardId, BtInstance, Condition,
    ConditionId, Conditions, Consideration, Context, Curve, Domain, DomainBuilder, EntityId,
    EnvQuery, EventId, Fact, FactSet, Generator, Goal, GoapAction, History, Input, InputId, Inputs,
    Key, KeyCondition, MachineBuilder, MachineInstance, NoiseEvent, Notify, Observer, Perception,
    PerceptionConfig, PlanRunner, Planner, PlannerHooks, QueryContext, QueryInput, QueryPick,
    QueryScratch, QueryTest, QueryWorld, RunnerConfig, Scope, Selection, ServiceId, SightTarget,
    StateHooks, StateId, StateMachine, Status, TaskCall, TaskId, Tasks, TestKind, ThreatWeights,
    TokenConfig, Tokens, Transition, TreeBuilder, UtilityConfig, UtilitySet, UtilitySetBuilder,
    UtilityState, WorldState,
};
use renew_fixed::{Digest, Fixed, Vec3};
use renew_rng::{Rng, Seed, StreamId};

const FIGHTERS: usize = 48;
const WORKERS: usize = 8;
const TICKS: u64 = 300;

const MOVE_TO_TARGET: TaskId = TaskId(0);
const ATTACK: TaskId = TaskId(1);
const INVESTIGATE: TaskId = TaskId(2);
const WANDER: TaskId = TaskId(3);
const GET_TOOL: TaskId = TaskId(10);
const WALK_TO_TREE: TaskId = TaskId(11);
const CHOP: TaskId = TaskId(12);
const CHOP_BY_HAND: TaskId = TaskId(13);
const WALK_TO_STORE: TaskId = TaskId(14);
const DEPOSIT: TaskId = TaskId(15);
const PICK_TARGET: ServiceId = ServiceId(0);
const FLEEING: ConditionId = ConditionId(0);
const CLOSENESS: InputId = InputId(0);
const WEAKNESS: InputId = InputId(1);
const SAW_ENEMY: EventId = EventId(0);
const WAS_HURT: EventId = EventId(1);

const TREE: Vec3 = Vec3::new(Fixed::from_int(30), Fixed::ZERO, Fixed::ZERO);
const STORE: Vec3 = Vec3::new(Fixed::from_int(30), Fixed::ZERO, Fixed::from_int(12));

struct Keys {
    target: Key<EntityId>,
    alarm: Key<Vec3>,
}

struct Body {
    position: Vec3,
    health: Fixed,
    team: u8,
}

struct Facts {
    has_tool: Fact,
    at_tree: Fact,
    has_wood: Fact,
    at_store: Fact,
    delivered: Fact,
}

/// The game side: bodies, shared definitions, and the per-agent state the callbacks reach.
struct World {
    bodies: Vec<Body>,
    keys: Keys,
    facts: Facts,
    utility: Rc<UtilitySet>,
    query: EnvQuery,
    perception: PerceptionConfig,
    choices: Vec<UtilityState>,
    senses: Vec<Perception>,
    tokens: Tokens,
    worlds: Vec<WorldState>,
    delivered: u32,
    noises: Vec<NoiseEvent>,
    next_noises: Vec<NoiseEvent>,
    fleeing: Vec<bool>,
    mood_changes: u64,
    scratch: QueryScratch,
    candidates: Vec<EntityId>,
    /// Which agent the callbacks are running for.
    me: usize,
}

impl World {
    fn step_toward(&mut self, to: Vec3, speed: Fixed) -> bool {
        let at = self.bodies[self.me].position;
        let next = at.move_towards(to, speed);
        self.bodies[self.me].position = next;
        next.distance(to) <= Fixed::HALF
    }

    fn worker(&self) -> usize {
        self.me - FIGHTERS
    }
}

/// A pillar of radius 3 at the origin blocks sight lines that pass through it.
fn pillar_clear(from: Vec3, to: Vec3, _: EntityId, _: EntityId) -> bool {
    let d = to - from;
    let d = Vec3::new(d.x, Fixed::ZERO, d.z);
    let f = Vec3::new(from.x, Fixed::ZERO, from.z);
    let len_sq = d.length_squared();
    let t = if len_sq == Fixed::ZERO {
        Fixed::ZERO
    } else {
        (-f.dot(d))
            .checked_div(len_sq)
            .unwrap_or(Fixed::ZERO)
            .clamp(Fixed::ZERO, Fixed::ONE)
    };
    (f + d * t).length() > Fixed::from_int(3)
}

impl Conditions for World {
    fn condition(&mut self, c: ConditionId, _: &mut Context<'_>) -> bool {
        c == FLEEING && self.fleeing[self.me]
    }
}

impl StateHooks for World {
    fn enter(&mut self, state: StateId, ctx: &mut Context<'_>) {
        self.mood_changes = self
            .mood_changes
            .wrapping_mul(31)
            .wrapping_add(u64::from(state.0) + ctx.tick);
    }
}

impl PlannerHooks for World {
    fn cost(&mut self, action: u16, base: Fixed, _: &mut Context<'_>) -> Fixed {
        // Workers far from the tree find walking there dearer.
        if action == 1 {
            base + self.bodies[self.me].position.distance(TREE) / Fixed::from_int(10)
        } else {
            base
        }
    }
}

impl Inputs for World {
    fn input(&mut self, input: InputId, target: Option<EntityId>, _: &mut Context<'_>) -> Fixed {
        let Some(t) = target else {
            return Fixed::ZERO;
        };
        let other = &self.bodies[t.0 as usize];
        match input {
            CLOSENESS => self.bodies[self.me].position.distance(other.position),
            WEAKNESS => other.health,
            _ => Fixed::ZERO,
        }
    }
}

struct Open;
impl QueryWorld for Open {}

impl World {
    fn attack(&mut self, call: &mut TaskCall, ctx: &mut Context<'_>) -> Status {
        let Some(t) = ctx.boards.get(ctx.agent, self.keys.target) else {
            return Status::Failure;
        };
        let me = EntityId(self.me as u64);
        let priority = Fixed::from_int(100)
            - self.bodies[self.me]
                .position
                .distance(self.bodies[t.0 as usize].position);
        self.tokens.pool_mut_or_insert(
            t,
            TokenConfig {
                capacity: 2,
                min_hold: 3,
                max_hold: 12,
                cooldown: 4,
                steal: true,
                idle_release: 3,
            },
        );
        // Ask every tick: a holder that stops asking (it died) lets go after three ticks.
        self.tokens
            .request(t, me, priority, ctx.tick)
            .expect("pool exists");
        if !self.tokens.holds(t, me) {
            // Wait in line for a token, a few ticks at most.
            call.memory[1] += 1;
            return if call.memory[1] > 8 {
                Status::Failure
            } else {
                Status::Running
            };
        }
        call.memory[0] += 1;
        let at = self.bodies[t.0 as usize].position;
        let team = self.bodies[self.me].team;
        let victim = &mut self.bodies[t.0 as usize];
        victim.health = (victim.health - Fixed::from_int(3)).max(Fixed::ZERO);
        let dead = victim.health == Fixed::ZERO;
        self.next_noises.push(NoiseEvent {
            source: me,
            position: at,
            loudness: Fixed::from_int(20),
            team,
            kind: 1,
            threat: Fixed::HALF,
        });
        if dead || call.memory[0] >= 4 {
            self.tokens.release(t, me, ctx.tick);
            if dead {
                ctx.boards.clear(ctx.agent, self.keys.target);
            }
            return Status::Success;
        }
        Status::Running
    }

    fn work(&mut self, task: TaskId, call: &mut TaskCall) -> Status {
        let w = self.worker();
        match task {
            GET_TOOL => {
                self.worlds[w].set(self.facts.has_tool, true);
                Status::Success
            }
            WALK_TO_TREE | WALK_TO_STORE => {
                let (to, fact, other) = if task == WALK_TO_TREE {
                    (TREE, self.facts.at_tree, self.facts.at_store)
                } else {
                    (STORE, self.facts.at_store, self.facts.at_tree)
                };
                self.worlds[w].set(other, false);
                if self.step_toward(to, Fixed::from_milli(400)) {
                    self.worlds[w].set(fact, true);
                    Status::Success
                } else {
                    Status::Running
                }
            }
            CHOP | CHOP_BY_HAND => {
                let needed = if task == CHOP { 3 } else { 7 };
                call.memory[0] += 1;
                if call.memory[0] < needed {
                    return Status::Running;
                }
                self.worlds[w].set(self.facts.has_wood, true);
                Status::Success
            }
            DEPOSIT => {
                self.worlds[w].set(self.facts.has_wood, false);
                self.worlds[w].set(self.facts.delivered, true);
                self.delivered += 1;
                Status::Success
            }
            _ => Status::Failure,
        }
    }
}

impl Tasks for World {
    fn run(&mut self, task: TaskId, call: &mut TaskCall, ctx: &mut Context<'_>) -> Status {
        match task {
            MOVE_TO_TARGET => {
                let Some(t) = ctx.boards.get(ctx.agent, self.keys.target) else {
                    return Status::Failure;
                };
                let to = self.bodies[t.0 as usize].position;
                if self.bodies[self.me].position.distance(to) < Fixed::from_int(2) {
                    return Status::Success;
                }
                self.step_toward(to, Fixed::from_milli(300));
                Status::Running
            }
            ATTACK => self.attack(call, ctx),
            INVESTIGATE => {
                let Some(spot) = ctx.boards.get(ctx.agent, self.keys.alarm) else {
                    return Status::Failure;
                };
                if self.step_toward(spot, Fixed::from_milli(250)) {
                    ctx.boards.clear(ctx.agent, self.keys.alarm);
                    return Status::Success;
                }
                Status::Running
            }
            WANDER => {
                if call.first {
                    let input = QueryInput {
                        querier: self.bodies[self.me].position,
                        forward: Vec3::Z,
                        target: Some(Vec3::ZERO),
                        items: &[],
                    };
                    let spot = self
                        .query
                        .run(&input, &mut Open, &mut self.scratch, ctx.rng)
                        .map_or(Vec3::ZERO, |i| i.position);
                    call.memory[0] = spot.x.to_bits();
                    call.memory[1] = spot.z.to_bits();
                }
                let spot = Vec3::new(
                    Fixed::from_bits(call.memory[0]),
                    Fixed::ZERO,
                    Fixed::from_bits(call.memory[1]),
                );
                if self.step_toward(spot, Fixed::from_milli(200)) {
                    Status::Success
                } else {
                    Status::Running
                }
            }
            other => self.work(other, call),
        }
    }

    fn abort(&mut self, task: TaskId, _: &mut TaskCall, ctx: &mut Context<'_>) {
        if task == ATTACK
            && let Some(t) = ctx.boards.get(ctx.agent, self.keys.target)
        {
            self.tokens.release(t, EntityId(self.me as u64), ctx.tick);
        }
    }

    fn service(&mut self, service: ServiceId, ctx: &mut Context<'_>) {
        if service != PICK_TARGET {
            return;
        }
        // Targets: hostile percepts this fighter is aware enough of.
        self.candidates.clear();
        let team = self.bodies[self.me].team;
        for p in self.senses[self.me].known() {
            if p.team != team && p.detected && self.bodies[p.id.0 as usize].health > Fixed::ZERO {
                self.candidates.push(p.id);
            }
        }
        let candidates = core::mem::take(&mut self.candidates);
        let mut state = core::mem::replace(&mut self.choices[self.me], self.utility.state());
        let utility = Rc::clone(&self.utility);
        let decision = utility.update(&mut state, &candidates, self, ctx);
        self.choices[self.me] = state;
        self.candidates = candidates;
        if let Some(t) = decision.and_then(|d| d.target) {
            ctx.boards.set(ctx.agent, self.keys.target, t);
            let at = self.bodies[t.0 as usize].position;
            ctx.boards.set(ctx.agent, self.keys.alarm, at);
        } else {
            ctx.boards.clear(ctx.agent, self.keys.target);
        }
    }
}

fn tree(keys: &Keys) -> BehaviorTree {
    TreeBuilder::new()
        .selector()
        .service(PICK_TARGET, 5, 2, true)
        .guard(
            Condition::Game(FLEEING),
            AbortMode::LowerPriority,
            Notify::ResultChange,
        )
        .wait(20, 5)
        .guard(
            Condition::Key(KeyCondition::is_set(keys.target)),
            AbortMode::Both,
            Notify::ValueChange,
        )
        .sequence()
        .task(MOVE_TO_TARGET)
        .cooldown(3, AbortMode::None)
        .task(ATTACK)
        .end()
        .guard(
            Condition::Key(KeyCondition::is_set(keys.alarm)),
            AbortMode::LowerPriority,
            Notify::ResultChange,
        )
        .timeout(60)
        .task(INVESTIGATE)
        .random_selector()
        .task(WANDER)
        .wait(4, 2)
        .end()
        .end()
        .build()
        .expect("tree builds")
}

fn mood() -> (StateMachine, StateId) {
    let mut b = MachineBuilder::new();
    let calm = b.state("calm", None);
    let alert = b.state("alert", None);
    let searching = b.state("searching", Some(alert));
    let engaging = b.state("engaging", Some(alert));
    let fleeing = b.state("fleeing", None);
    b.history(alert, History::Shallow);
    b.transition(Transition::new(calm, engaging).on(SAW_ENEMY));
    b.transition(Transition::new(searching, engaging).on(SAW_ENEMY));
    b.transition(Transition::new(engaging, searching).after(15));
    b.transition(Transition::new(alert, fleeing).on(WAS_HURT));
    b.transition(Transition::new(searching, calm).after(40));
    b.transition(Transition::new(fleeing, alert).after(25));
    (b.build().expect("machine builds"), fleeing)
}

fn utility() -> UtilitySet {
    let mut b = UtilitySetBuilder::new(UtilityConfig {
        selection: Selection::WeightedTop {
            count: 2,
            within: Fixed::from_milli(850),
        },
        momentum: Fixed::from_milli(300),
        min_commit_ticks: 10,
        interval: 0,
        ..UtilityConfig::default()
    });
    let fight = b.option("fight", ATTACK, Fixed::ONE, true);
    b.consider(
        fight,
        Consideration::new(
            Input::Game(CLOSENESS),
            Fixed::from_int(20),
            Fixed::ZERO,
            Curve::quadratic(),
        ),
    );
    b.consider(
        fight,
        Consideration::new(
            Input::Game(WEAKNESS),
            Fixed::from_int(100),
            Fixed::ZERO,
            Curve::logistic(Fixed::from_int(8), Fixed::HALF),
        ),
    );
    b.build().expect("utility builds")
}

fn query() -> EnvQuery {
    EnvQuery::new(
        Generator::Ring {
            around: QueryContext::Querier,
            radius: Fixed::from_int(4),
            count: 12,
        },
        vec![QueryTest::score(
            TestKind::Distance {
                to: QueryContext::Target,
                planar: true,
            },
            Curve::inverse(),
            Fixed::ONE,
        )],
        QueryPick::RandomTop {
            fraction: Fixed::from_milli(250),
        },
    )
    .expect("query builds")
}

fn domain() -> (Domain, Facts) {
    let mut b = DomainBuilder::new();
    let facts = Facts {
        has_tool: b.fact("has tool").expect("fact"),
        at_tree: b.fact("at tree").expect("fact"),
        has_wood: b.fact("has wood").expect("fact"),
        at_store: b.fact("at store").expect("fact"),
        delivered: b.fact("delivered").expect("fact"),
    };
    let f = &facts;
    let actions = [
        GoapAction::new("get tool", GET_TOOL, Fixed::from_int(2))
            .requires(f.has_tool, false)
            .causes(f.has_tool, true),
        GoapAction::new("walk to tree", WALK_TO_TREE, Fixed::from_int(3))
            .requires(f.at_tree, false)
            .causes(f.at_tree, true)
            .causes(f.at_store, false),
        GoapAction::new("chop", CHOP, Fixed::from_int(2))
            .requires(f.has_tool, true)
            .requires(f.at_tree, true)
            .requires(f.has_wood, false)
            .causes(f.has_wood, true),
        GoapAction::new("chop by hand", CHOP_BY_HAND, Fixed::from_int(6))
            .requires(f.at_tree, true)
            .requires(f.has_wood, false)
            .causes(f.has_wood, true),
        GoapAction::new("walk to store", WALK_TO_STORE, Fixed::from_int(3))
            .requires(f.at_store, false)
            .causes(f.at_store, true)
            .causes(f.at_tree, false),
        GoapAction::new("deposit", DEPOSIT, Fixed::ONE)
            .requires(f.has_wood, true)
            .requires(f.at_store, true)
            .causes(f.has_wood, false)
            .causes(f.delivered, true),
    ];
    for a in actions {
        b.action(a).expect("action");
    }
    b.goal(Goal::new(
        "deliver wood",
        FactSet::new().with(f.delivered, true),
        Fixed::ONE,
    ))
    .expect("goal");
    (b.build().expect("domain builds"), facts)
}

struct Fighter {
    board: BoardId,
    tree: BtInstance,
    mood: MachineInstance,
    rng: Rng,
}

struct Worker {
    board: BoardId,
    runner: PlanRunner,
    rng: Rng,
}

struct Outcome {
    digest: u64,
    trail: Vec<u64>,
    hurt: usize,
    delivered: u32,
}

fn run(seed: u64) -> Outcome {
    let mut schema = BlackboardSchema::new();
    let keys = Keys {
        target: schema.add::<EntityId>("target", Scope::Agent).expect("key"),
        alarm: schema.add::<Vec3>("alarm", Scope::Group).expect("key"),
    };
    let mut boards = Blackboards::new(schema);
    let groups = [boards.add_group(), boards.add_group()];
    let tree = tree(&keys);
    let (machine, fleeing_state) = mood();
    let (domain, facts) = domain();
    let utility = utility();
    let perception = PerceptionConfig::default();
    let mut planner = Planner::new();
    let mut start = Rng::new(Seed::from_u64(seed), StreamId::from_name("placement"));
    let mut breakage = Rng::new(Seed::from_u64(seed), StreamId::from_name("breakage"));
    let mut fighters = Vec::new();
    let mut workers = Vec::new();
    let mut bodies = Vec::new();
    let mut choices = Vec::new();
    let mut senses = Vec::new();
    for i in 0..FIGHTERS {
        let team = (i % 2) as u8;
        let board = boards.add_agent();
        boards.set_group(board, Some(groups[usize::from(team)]));
        let x = Fixed::from_int((start.next_u32() % 40) as i32 - 20);
        let z = Fixed::from_int((start.next_u32() % 40) as i32 - 20);
        bodies.push(Body {
            position: Vec3::new(x, Fixed::ZERO, z),
            health: Fixed::from_int(100),
            team,
        });
        choices.push(utility.state_staggered(i as u32 % 3));
        senses.push(Perception::new(&perception).expect("perception config"));
        fighters.push(Fighter {
            board,
            tree: tree.instance(),
            mood: machine.instance(),
            rng: Rng::new(
                Seed::from_u64(seed),
                StreamId::from_name("fighter").child(i as u64),
            ),
        });
    }
    for i in 0..WORKERS {
        bodies.push(Body {
            position: Vec3::new(
                Fixed::from_int(24 + i as i32),
                Fixed::ZERO,
                Fixed::from_int(6),
            ),
            health: Fixed::from_int(100),
            team: 9,
        });
        workers.push(Worker {
            board: boards.add_agent(),
            runner: PlanRunner::new(&domain, RunnerConfig::default()),
            rng: Rng::new(
                Seed::from_u64(seed),
                StreamId::from_name("worker").child(i as u64),
            ),
        });
    }
    let mut world = World {
        bodies,
        keys,
        facts,
        utility: Rc::new(utility),
        query: query(),
        perception,
        choices,
        senses,
        tokens: Tokens::new(),
        worlds: vec![WorldState::default(); WORKERS],
        delivered: 0,
        noises: Vec::new(),
        next_noises: Vec::new(),
        fleeing: vec![false; FIGHTERS],
        mood_changes: 0,
        scratch: QueryScratch::new(),
        candidates: Vec::with_capacity(FIGHTERS),
        me: 0,
    };
    let mut sight = Vec::with_capacity(FIGHTERS);
    let mut trail = Vec::new();
    for tick in 1..=TICKS {
        core::mem::swap(&mut world.noises, &mut world.next_noises);
        world.next_noises.clear();
        sight.clear();
        for (i, b) in world.bodies.iter().enumerate().take(FIGHTERS) {
            if b.health > Fixed::ZERO {
                sight.push(SightTarget {
                    id: EntityId(i as u64),
                    position: b.position,
                    height: Fixed::TWO,
                    visibility: Fixed::ONE,
                    team: b.team,
                    threat: Fixed::HALF,
                });
            }
        }
        for (i, f) in fighters.iter_mut().enumerate() {
            let body = &world.bodies[i];
            if body.health == Fixed::ZERO {
                continue;
            }
            world.me = i;
            // Senses first.
            let observer = Observer {
                id: EntityId(i as u64),
                eye: body.position + Vec3::new(Fixed::ZERO, Fixed::from_milli(1700), Fixed::ZERO),
                forward: Vec3::Z,
                team: body.team,
            };
            let health_before = body.health;
            let sense = &mut world.senses[i];
            sense.update_sight(
                &world.perception,
                &observer,
                &sight,
                &mut pillar_clear,
                tick,
            );
            sense.hear(
                &world.perception,
                &observer,
                &world.noises,
                &mut pillar_clear,
                tick,
            );
            sense.update(&world.perception, tick);
            let weights = ThreatWeights {
                hostile_teams: 1 << (1 - body.team),
                ..ThreatWeights::default()
            };
            if sense
                .select_target(observer.eye, &weights, None, tick)
                .is_some()
            {
                f.mood.post(SAW_ENEMY);
            }
            let mut ctx = Context::new(&mut boards, f.board, &mut f.rng, tick);
            machine.tick(&mut f.mood, &mut world, &mut ctx);
            world.fleeing[i] = f.mood.is_active(fleeing_state);
            tree.tick(&mut f.tree, &mut world, &mut ctx);
            if world.bodies[i].health < health_before {
                f.mood.post(WAS_HURT);
            }
        }
        for (w, k) in workers.iter_mut().enumerate() {
            world.me = FIGHTERS + w;
            if breakage.next_u32().is_multiple_of(23) {
                world.worlds[w].set(world.facts.has_tool, false);
            }
            if world.worlds[w].get(world.facts.delivered) {
                // The store takes the wood away: deliver again.
                world.worlds[w].set(world.facts.delivered, false);
            }
            let state = world.worlds[w];
            let mut ctx = Context::new(&mut boards, k.board, &mut k.rng, tick);
            k.runner
                .tick(&domain, &mut planner, state, &mut world, &mut ctx);
        }
        world.tokens.update(tick);
        if tick % 60 == 0 {
            trail.push(digest(&boards, &fighters, &workers, &world, &planner));
        }
    }
    Outcome {
        digest: digest(&boards, &fighters, &workers, &world, &planner),
        trail,
        hurt: world
            .bodies
            .iter()
            .take(FIGHTERS)
            .filter(|b| b.health < Fixed::from_int(100))
            .count(),
        delivered: world.delivered,
    }
}

fn digest(
    boards: &Blackboards,
    fighters: &[Fighter],
    workers: &[Worker],
    world: &World,
    planner: &Planner,
) -> u64 {
    let mut d = Digest::new();
    d.write_digest(boards.digest());
    d.write_digest(world.tokens.digest());
    d.write_digest(planner.digest());
    d.write_u64(world.mood_changes);
    d.write_u32(world.delivered);
    for (i, f) in fighters.iter().enumerate() {
        d.write_digest(f.tree.digest());
        d.write_digest(f.mood.digest());
        d.write_digest(world.choices[i].digest());
        d.write_digest(world.senses[i].digest());
        let (s, inc) = f.rng.parts();
        d.write_u64(s);
        d.write_u64(inc);
    }
    for (i, k) in workers.iter().enumerate() {
        d.write_digest(k.runner.digest());
        d.write_u64(world.worlds[i].0);
        let (s, inc) = k.rng.parts();
        d.write_u64(s);
        d.write_u64(inc);
    }
    for b in &world.bodies {
        d.write_vec3(b.position);
        d.write_fixed(b.health);
    }
    d.finish()
}

#[test]
fn same_seed_same_history_many_agents() {
    let a = run(2026);
    let b = run(2026);
    assert!(
        a.hurt > FIGHTERS / 4,
        "the scene should see fighting, {} hurt",
        a.hurt
    );
    assert!(
        a.delivered >= WORKERS as u32,
        "workers should deliver, {} delivered",
        a.delivered
    );
    assert_eq!(a.trail, b.trail);
    assert_eq!(a.digest, b.digest);
    let c = run(2027);
    assert_ne!(
        a.digest, c.digest,
        "a different seed should give a different history"
    );
}
