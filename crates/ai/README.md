# renew-ai

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/ai) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

How an agent decides what to do next: behaviour trees, utility selection, hierarchical state
machines, goal planning, environment queries, perception and group coordination, run on a fixed tick
with defined order and seeded randomness.

**At a glance**

- Behaviour trees with observer aborts, services, parallel policies and weighted random selection
- Blackboards with typed keys, change tracking and values shared per group
- Utility selection with response curves, compensation, momentum and weighted picks among the best
- Hierarchical state machines with guarded transitions, events and history
- Goal-oriented action planning: A* over 64 facts with a node budget and replanning
- Environment queries: generated points filtered and scored by distance, direction, sight and path cost
- Perception with sight cones, hearing, memory and threat-based target selection
- Attack tokens and positional slots so a group takes turns
- Fixed point, no hashing containers, randomness from the caller: the same inputs give the same decisions

## The contract

- **Definitions are shared, instances are per agent.** A `BehaviorTree`, `UtilitySet`, `StateMachine`,
  planning `Domain` or `EnvQuery` is built once and read by every agent; each agent owns a small instance
  (`BtInstance`, `UtilityState`, `MachineInstance`, `PlanRunner`, `Perception`). Instances allocate when
  made; running them does not (scratch vectors are reused once they have grown).
- **The game supplies leaves through traits.** `Tasks` (actions, plus services), `Conditions`,
  `StateHooks`, `Inputs`, `PlannerHooks`, `RayQuery` and `QueryWorld`. Every callback receives a
  `Context`: the blackboards, the deciding agent's board, the random stream and the tick.
- **Time is the caller's tick.** Cooldowns, timeouts, waits, service intervals, commitment, memory decay
  and token leases count `Context::tick` (or the tick passed in), which must never decrease.
- **Determinism.** Fixed point throughout; containers are index-ordered or sorted by id; every tie has a
  stated rule (equal utility scores go to the current decision, then the lower option, then the lower
  target; equal query scores to the item generated first; equal threat to the lower entity id). Every
  instance has `digest()`.
- **Debug inspection.** Each structure fills a reusable `DebugSnapshot` (`inspect`): one line per node,
  option, state, plan step, percept, token or query item, with depth, active flag, last result and value.
  `Display` prints it as an indented tree.

## What exists

**Blackboards** (`BlackboardSchema`, `Key<T>`, `Blackboards`)
- Typed keys (`bool`, `i64`, `Fixed`, `Vec2`, `Vec3`, `Angle`, `EntityId`, `u32` enumerations) with
  defaults. Keys are agent-scoped or group-scoped: a group-scoped key has one value per group, and an agent
  in no group keeps a private one.
- Every change bumps a counter and stamps the slot, so an observer asks `changed_since(agent, key, epoch)`.
  Writing an equal value is not a change; joining or leaving a group changes every group key the agent sees.
- `KeyCondition` (set, unset, equal, ordered comparisons against a value), `KeyPairCondition` (two keys
  compared) and `Condition` (a key test or a game condition).
- `inspect` lists an agent's keys with their values for a debug view.

**Behaviour trees** (`TreeBuilder`, `BehaviorTree`, `BtInstance`)
- Composites: sequence, selector, parallel with success and failure policies (one, all, at least n), a
  main-and-background parallel, random sequence and selector, weighted random selector (weighted sampling
  without replacement).
- Decorators: inverter, force success or failure, repeat and retry (counted or endless, one iteration per
  tick), cooldown and timeout in ticks, and guards.
- Guards check a condition on entry and, by abort mode, keep observing it: *self* fails the running branch
  when the condition turns false; *lower priority* aborts a running later sibling under a selector when it
  turns true, and the selector restarts at the guarded branch (only if that branch can start: guards and
  cooldowns further down are checked first, and the takeover waits while they block); *both*. Blackboard
  conditions are re-checked only when their key changed, game conditions every tick.
  `Notify::ValueChange` also restarts on a new key value (a new target). A cooldown can abort lower
  priority when it ends.
- Services on composites run at an interval with random deviation while the branch is active, also on a
  branch that restarts at every tree tick and when the tree is ticked only every few simulation ticks.
- Leaves: game tasks (with two words of memory per run and a first-tick flag), wait with deviation, set a
  key, succeed, fail. Subtrees are inlined by copy. Running state persists across ticks; a finished tree
  restarts.

**Utility selection** (`UtilitySetBuilder`, `UtilitySet`, `UtilityState`, `Curve`)
- Considerations read a blackboard key, a game input (per target for targeted options), a constant, or
  ticks since the last decision that chose the option; the raw value is clamped to `[min, max]`,
  normalised and shaped by a response curve: linear, polynomial, logistic, logit, bell, step or
  piecewise linear.
- Aggregation: product, product with compensation for the number of factors, average, minimum. Under
  every aggregation but the average a zero vetoes. Options carry weights for priority classes.
- Selection: best, weighted random among the best few within a fraction of the top score, or softmax with
  a temperature. Momentum multiplies the current decision's score; a minimum commitment holds a fresh
  decision unless it is vetoed. Decisions can run on an interval with a per-agent phase.

**Hierarchical state machines** (`MachineBuilder`, `StateMachine`, `MachineInstance`)
- Nested states with initial children, enter, exit and update hooks, guarded transitions triggered by
  events, by time in state or by conditions alone, transition actions, shallow and deep history, forced
  transitions, and a cap on transitions per tick. Inner states' transitions take priority. Each event
  runs to completion: the eventless transitions it enables settle before the next event.

**Goal-oriented action planning** (`DomainBuilder`, `Domain`, `Planner`, `PlanRunner`)
- World state of up to 64 boolean facts; actions with preconditions, effects, costs (fixed or from the
  game), and procedural preconditions checked against the real world when a plan is made.
- A* forward search with a consistent heuristic (optimal plans), a node budget, and an incremental form.
  Actions that change no fact the goal depends on are left out of the search.
- A runner that picks the most important unsatisfied goal, plans, runs steps as tasks, and replans when the
  world changes a fact the rest of the plan relies on, when a step fails (the action then rests for a
  while), or when a more important goal appears.

**Environment queries** (`EnvQuery`, `QueryWorld`, `NavMeshWorld`)
- Generators: ring, donut, grid around the querier, the target or a point, or the caller's items.
  Generated points are projected onto walkable ground (`NavMeshWorld` uses a navigation mesh).
- Tests: distance, direction (dot product), line of sight, path cost and game values; each may filter,
  score through a curve with a weight, or both. Filters run before scoring tests and cheap tests before
  line checks and path searches.
- Pick the best item or a random one among the best fraction; the full ranking stays in the scratch.

**Perception** (`Perception`, `PerceptionConfig`, `RayQuery`)
- Sight: a main cone, a wider and shorter peripheral cone, a near radius, a lose-sight range beyond the
  sight range, several line checks along the target's height through the caller's ray query, a ray
  budget per update shared out longest-unchecked first, a short-lived shortcut that keeps a target
  tracked near where a line check last confirmed it, and awareness that rises with distance, angle and
  visibility and decays unseen, with detection hysteresis. Each line check credits the ticks since that
  target's previous one, so detection speed does not depend on how often sight runs or how crowded the
  view is. Visibility lapses when the game stops running sight.
- Hearing with linear or quadratic falloff and occlusion; touch and damage.
- Memory sorted by id with decaying strength, maximum age and capacity; target selection among
  detected entries by weighted threat (distance, awareness, recency, damage taken, the target's own
  threat) with a bonus for the current target; `ThreatWeights::for_team` leaves the observer's team out.

**Coordination** (`TokenPool`, `Tokens`, `SlotRing`)
- Attack tokens per target with a capacity, priorities, leases, cooldowns and stealing after a minimum
  hold; holders that stop asking let go. Positional slots evenly round a target, claimed nearest first,
  kept by their holder, optionally freed when it stops claiming.

## What is not here

- Behaviour trees: subtrees are copied when the tree is built; there is no swapping of a subtree at run
  time. Conditions combine only by stacking guards (and); there is no or-composite of conditions. There is
  no tag cooldown shared between nodes (a cooldown key on the blackboard does the same job).
- Behaviour trees: services have no stop hook and attach only to composites; tasks take no per-node
  parameters beyond their id.
- Utility: no built-in input that reads the time an option's task finished; `inspect` shows option
  totals, not each consideration's score.
- Planning: facts are booleans; numeric facts must be bucketed into flags by the game. Planning is
  forward search; there is no regressive search and no plan sharing between agents.
- Environment queries run to completion in one call; there is no time slicing over several ticks.
- Perception has no spatial index of its own: the game passes the candidates it found near the observer.
- No editor or asset format for trees, machines or utility sets: they are built in code.

## Using renew-ai 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-ai = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-ai --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
