# renew-nav

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/nav) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Deterministic navigation: where an agent can go, how it gets there, and how a crowd keeps apart on the way.

**At a glance**

- A* (also incremental and budgeted), bidirectional Dijkstra and distance fields
- Grids with jump-point search and flow fields
- Waypoint graphs with next-hop tables
- Navigation meshes with a baker, and crowds with local avoidance
- Fixed point, index-ordered and tie-broken by id: the same inputs give the same paths

Everything is fixed-point (`renew_fixed`), iterates in index order and breaks ties by id, so the same
inputs give the same paths and the same crowd on every machine.

## What exists

**Search** (`Graph`, `ReverseGraph`, `Search`, `DistanceField`, `PathService`)
- A* over any graph that implements `Graph`; binary heap ordered by `(f, h, node id)`.
- Incremental form (`begin` / `advance(budget)`), the path to the explored node nearest the goal when
  the goal is not reached, and the set of nodes a search reached with the path to any of them.
- Bidirectional Dijkstra for graphs without a useful heuristic.
- Dijkstra maps toward a goal set, with a cost cut-off: distance and next hop per node. Following the
  hops always ends at a goal, also across edges of zero cost.
- `PathService`: a queue of requests with priorities and cancellation, worked through with a node-expansion
  budget per tick; results are collected later by ticket and carry the graph version they were computed
  under. A graph version change restarts the request in progress. An optional per-request limit yields
  partial paths.

**Grids** (`Grid`, `GridGraph`, `JumpSearch`, `FlowField`, `GridSurface`)
- Per-cell cost multiplier and blocked state; 4- or 8-connected, diagonals never cut corners.
- Dynamic obstacles as counted stamps (rectangles and circles); `version()` and `first_blocked(path)` tell
  which paths a change invalidated.
- Jump-point search for uniform-cost 8-connected grids (same path cost as A*, far fewer open nodes in mazes).
- Line of sight between cell centres, the cost of a straight line, and string-pulling path smoothing that
  never makes a path dearer: a path that went round costly ground is not pulled across it.
- Flow fields: one build per goal set, any number of agents read their cell.

**Waypoint graphs** (`WaypointGraph`, `NextHopTable`)
- Positioned nodes, weighted directed edges that can be switched off and on, 64 areas with cost multipliers.
- All-pairs next-hop table (two `u16` per pair): next node and hop count in one lookup, whole routes,
  nearest destinations by hop count; rows can be rebuilt a few at a time after a change.

**Navigation meshes** (`NavMesh`, `AreaFilter`, `NavMeshSurface`, `BakeConfig`)
- Built from convex walkable polygons or from a triangle soup with a slope limit. Equal vertex positions are
  welded; polygons sharing an edge become neighbours; neighbours of the same area and region are merged
  into larger convex polygons when they are coplanar within a tolerance.
- Baked from level geometry (`NavMesh::bake`, `bake_polygons`): triangles are voxelised into solid spans;
  span tops with a walkable slope and enough headroom become cells; cells are joined where the step
  between them can be climbed, eroded by the agent radius, cleared of small islands, and merged into
  rectangles on level floors and even ramps. Headroom and step height are measured on the geometry itself,
  not in voxels. A bake can be limited to one tile (`BakeConfig::bounds`); tiles meet vertex for vertex
  whatever the cell size, and `rebake_region` replaces one tile when the world changes.
- Point location (nearest floor in height, or only floors within a vertical reach), nearest point on the
  mesh, surface height. A coarse grid over the mesh keeps these from scanning every polygon.
- A* over polygons with per-agent area costs and forbidden areas; the funnel algorithm for the taut path,
  with turning points kept an agent radius from corners.
- `find_nearest_path`: when the target is off the mesh or cut off, the path to the reachable point
  nearest it.
- Removal of turning points that can be walked straight past, only where the straight walk costs no more
  than the legs it replaces: ground the search paid to avoid is never cut across.
- Walkability line test (`raycast`) and `move_along`, which slides along walls. The walk across polygons
  is decided by exact side tests, so a line along an edge or through a vertex is handled, not guessed.
- Off-mesh links (one- or two-way, with a cost and an enabled flag) that paths and agents traverse.
- Regions: `replace_region` / `remove_region` rebuild part of the mesh; `boundary_segments` exports the
  walls, straight runs joined, for a crowd.
- Uniform random points on the walkable area.

**Steering and crowds** (`Crowd`, `Surface`, ORCA and steering functions)
- `Crowd` owns agents (generational handles, index order), steps them with `dt: Fixed`, and has `digest()`.
- Agents are placed and sent in the plane (`add_agent`, `set_destination`) or in the world
  (`add_agent_at`, `set_destination_at`, `teleport_to`), where the height picks the floor. Each agent is
  located on the surface every step — its polygon from the last step while that is still under it at
  its height, then the floor nearest its height — so a mesh at any height, with storeys one above
  another, works without further help, and a rebuilt mesh whose ids now name other polygons does not
  move anyone to another storey. Agents on different storeys take no notice of each other. A destination
  given in the plane is on the floor under it nearest the agent's height.
- Path following: an agent heads for the next corner of its path and leaves it for the one after as soon
  as the surface says it may walk straight there; arrival slow-down and stop; a small keep-right lean.
- Path searches run inside the step under two budgets: node expansions per step, and expansions per
  request. Each new request first gets a quick search (64 expansions by default): short trips are
  served at once, and an agent on a long one sets off along the way to the nearest place found while a
  full search follows. Full searches run one at a time; a hard one is spread over many steps, and a
  hopeless one ends with the path to the nearest place found. The search state is kept by the crowd,
  not the surface, so a surface made afresh every step works.
- Reciprocal avoidance (ORCA) between agents, solved among the velocities each agent can reach under its
  acceleration limit; priorities (the lower priority gives way more) and avoidance layers/masks; passes
  that push apart whatever overlap is left.
- Wall segments in two kinds: obstacles, which agents keep their radius away from, and boundaries, which
  only their centres stay behind (the edge of a walkable area that already allows for the agents' size).
  Obstacles are also a hard rule on positions: no move, whatever the crowd pressure, speed or tick length,
  passes through one or ends on one; a move that would bring an agent nearer one than its radius (at
  least 1/256, for an agent with no radius) is pushed back out to that distance where there is room.
  Only the segment counts, not the line it lies on: agents walk through the gap between two segments
  and round the end of one.
- Stuck detection with automatic replanning, and a growing sideways veer for an agent held up a while,
  which turns a ring of agents blocking one another into a roundabout instead of a standstill.
- Off-mesh link traversal; a link is entered from anywhere within the agent's radius of its near end.
- Arrived agents hold their spot: pushed aside, they walk back. Agents sent to a spot that others with
  the same destination already fill settle round it, where they are held up touching that group,
  instead of pressing on.
- An agent can instead be driven by a velocity the caller supplies each tick (flow fields, formations)
  and still be kept apart from the others and on the surface.
- A facing direction that follows the direction of travel at a turn rate.
- The crowd walks on a `Surface`: `OpenPlane`, `GridSurface` or `NavMeshSurface` (or your own).
- A destination that cannot be reached is approached as nearly as possible (meshes and grids).
- Free functions for use outside a crowd: `seek`, `flee`, `arrive`, `pursue`, `evade`, `wander`,
  `approach_velocity`, `separation`, `cohesion`, `alignment`, `orca_agent_line`, `orca_segment_line`,
  `orca_solve`.

## Contract

- No floating point, no clocks, no hashing; randomness only from a `renew_rng::Rng` the caller passes.
- Every public function returns for any argument values, in time and memory bounded by its inputs.
  Out-of-range ids and cells answer `None`, `false` or nothing; lengths and costs that make no sense
  (negative radii, zero cell sizes) are replaced by the nearest sensible value, as each function's
  documentation says. Sizes that would need absurd memory are cut down or refused: a `Grid` holds at most
  16,777,216 cells, a `NextHopTable` is refused above 16,384 nodes, a bake above about four million
  columns, and a crowd wall longer than 4096 cells is checked by every agent instead of being indexed.
- Ids are dense `u32`; `NONE` (`u32::MAX`) means none. Costs are non-negative `Fixed`.
- 2D navigation is in a plane (`Vec2`). For a 3D world the plane is XZ (`to_plane`, `from_plane`); meshes
  store and return `Vec3` with `+Y` up.
- Searches use caller-owned state (`Search`, `JumpSearch`, `PathScratch`) and reuse its buffers; mesh path
  queries keep their working lists there too. A crowd step does not allocate once its buffers have
  grown. A `Surface` keeps no search state: `start_path` and `advance_path` work in a `PathScratch` the
  caller owns (a crowd has two, each sized to the largest graph it has searched), so a surface may borrow
  its grid or mesh afresh every step. A search carries on across a change to a grid; a change to a
  mesh's version or to the area filter starts it again.
- A path or table is valid for the `version()` it was computed under. Polygon ids change when a mesh
  region is replaced; a crowd finds its agents again by position and height. Paths agents are already
  following are not replanned by themselves after a change: call `invalidate_paths` when it matters.
- A crowd on a baked mesh: `NavMeshSurface` with radius zero, mesh walls added with `add_boundary`. On a
  hand-made mesh: `NavMeshSurface` with the agent radius, walls added with `add_obstacle`.
- A crowd's result depends on the order its agents were added in: agents are served in slot order, and
  when more agents wait for a path than a step's budget covers, the lower slots plan first.
- Path latency is bounded by the budget: with the defaults (1024 expansions a step, 8 new requests, quick
  searches of 64) 200 agents ordered across a 256x256 grid all had a first path within 24 steps, and
  full paths follow at about one long search per step. One hopeless request holds the full-search queue
  for up to `max_path_expansions / path_budget_per_step` steps (64 by default); new requests still get
  their quick search meanwhile.
- Heuristics are only used where they are admissible: grid costs are at least 1, and waypoint edges or
  mesh links cheaper than their length switch the heuristic off rather than give a wrong path.
- Geometry predicates on meshes (containment, funnel side tests, convexity) are exact; positions computed
  by division (ray hits, heights) round to the fixed-point grid.

## What is not here

- Hierarchical grid search. Large uniform grids use jump-point search; shared goals use flow fields.
- Shrinking a hand-made polygon mesh by the agent radius: only the baker erodes. For polygon input the
  radius is applied when the path is pulled taut and by wall segments in the crowd.
- The baker keeps surface height in its polygons, so uneven ground bakes into many small polygons. It has
  no contour simplification and no separate height detail mesh: where the ground bends (the foot of a
  ramp, a kerb) the mesh cuts the corner within one cell.
- A slope steeper than `atan(max_climb / cell_size)` does not bake as walkable even when `max_slope`
  allows it: neighbouring cells join only across a climbable step.
- Mesh polygons connect only across identical edges (no T-junction matching).
- Wall avoidance in the velocity solve uses one half-plane through the nearest point of each of the four
  nearest segments. That is exact for an agent facing a wall, but it is not the full velocity obstacle of
  a segment: an agent passing the end of an obstacle is held further off than it need be.
- A byte format for meshes, grids or tables. A mesh can be stored as its polygons and links and rebuilt
  identically (`NavMesh::link` says how); writing bytes is left to the crates that own file formats.
- Mesh paths are shortest within the corridor of polygons the search picks. `find_path` measures from
  where the path enters each polygon to the middle of the next doorway, which picks the right corridor in
  practice but is not a proof of the shortest path; `find_corridor` and `graph()` measure between polygon
  centres, which is coarser.
- A queue for off-mesh links: agents waiting for one stand around its near end and enter in whatever
  order avoidance lets them; agents on a link do not avoid each other.
- Dense crowds with opposed goals in tight spaces can still jam for a while, as with any
  reciprocal-avoidance crowd; nothing negotiates right of way beyond priorities, the keep-right lean
  and the veer. Obstacle segments are not seen by path search: on the open plane a crowd finds a gap in
  an obstacle wall only by sliding along it (40 agents bound for one point behind a 2-wide gap: 24 through
  in two minutes). Put walls with doorways into the surface (a mesh or grid) so paths lead through them.
- One `Surface`, and so one area filter and one agent radius, per `Crowd::step`.
- Agents are discs in a plane with a height; avoidance between agents on a ramp and agents under it is
  decided by their heights alone.

## Using renew-nav 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-nav = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-nav --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
