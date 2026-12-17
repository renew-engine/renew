//! The crowd manager: owns agents, steers them along their paths, keeps them
//! apart and steps them on a fixed tick.

use renew_fixed::{Angle, Fixed, Vec2, Vec3};

use crate::math::{Fnv, clamp_length, closest_on_segment, div_or, length, normalize, orient};
use crate::orca::{OrcaAgent, OrcaLine, orca_agent_line, orca_solve, segment_line_at};
use crate::service::PathOutcome;
use crate::steer::{approach_velocity, arrive};
use crate::surface::{Corner, PathQuery, PathScratch, Surface};
use crate::{NONE, from_plane, to_plane};

/// The most neighbours one agent ever considers.
pub const MAX_NEIGHBOURS: usize = 16;
/// The most wall segments one agent avoids at a time (the nearest ones).
const MAX_WALLS: usize = 4;
/// Each agent looks for a shortcut past its next corner once in this many
/// ticks (and every tick once the corner is within its look-ahead).
const SHORTCUT_PERIOD: u64 = 8;
/// A wall segment that would take more index entries than this is kept on a
/// short list that every agent checks instead, so one absurdly long segment
/// cannot fill memory.
const MAX_WALL_CELLS: i64 = 4096;
/// An agent that has made no headway for this many ticks starts to veer.
const DODGE_AFTER: u16 = 15;
/// The veer grows for this many more ticks, up to three times the forward
/// speed sideways.
const DODGE_FULL: u16 = 90;
/// Wider cell ranges than this are answered by scanning every entry.
const MAX_CELL_SPAN: i32 = 32;
/// The least distance an agent is kept from an obstacle segment, whatever
/// its radius: 1/256 of a unit.
const MIN_CLEARANCE: Fixed = Fixed::from_bits(256);

/// A handle to an agent. Stale handles (to a removed agent) are rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct AgentId {
    /// Slot index; agents are always processed in index order.
    pub index: u32,
    /// Distinguishes successive occupants of the slot.
    pub generation: u32,
}

/// How one agent moves and avoids. Distances in units, time in seconds.
///
/// Lengths, speeds, rates and times cannot be negative: at the start of each
/// step a crowd sets any that are to zero (`turn_rate` and `side_bias`
/// excepted, where zero and negative values have meanings of their own). A
/// time horizon of zero counts as one second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgentParams {
    /// Body radius.
    pub radius: Fixed,
    /// Body height. On a surface with heights, two agents whose feet are
    /// further apart vertically than the taller of them are on different
    /// floors and take no notice of each other.
    pub height: Fixed,
    /// Top speed.
    pub max_speed: Fixed,
    /// The largest change of velocity per second.
    pub max_accel: Fixed,
    /// How fast the agent's facing turns towards its direction of travel, in
    /// radians per second. Zero or less turns instantly.
    pub turn_rate: Fixed,
    /// How far ahead in time other agents are avoided. Longer reacts
    /// earlier and more smoothly.
    pub time_horizon: Fixed,
    /// How far ahead in time walls are avoided.
    pub obstacle_time_horizon: Fixed,
    /// Other agents further than this are ignored.
    pub neighbour_distance: Fixed,
    /// How far before a corner the agent may leave its path for the corner
    /// after, once it can walk straight there; larger rounds corners more.
    pub look_ahead: Fixed,
    /// A sideways lean added to the direction of travel, as a fraction of
    /// speed: positive keeps right, negative keeps left, zero walks dead
    /// straight. A small lean stops agents that meet head-on from mirroring
    /// each other's dodges.
    pub side_bias: Fixed,
    /// The agent slows down inside this path distance of its destination.
    pub slow_radius: Fixed,
    /// The agent has arrived within this distance of its destination.
    pub stop_distance: Fixed,
    /// The most neighbours considered (at most [`MAX_NEIGHBOURS`]).
    pub max_neighbours: u8,
    /// Higher numbers give way less: of two agents that avoid each other,
    /// the one with the lower priority makes three quarters of the effort.
    pub priority: u8,
    /// The avoidance layers this agent is on (a bit set).
    pub layer: u32,
    /// The layers this agent avoids. An agent whose layer is not in the mask
    /// is walked through.
    pub avoid_mask: u32,
    /// Strength of an extra push away from close neighbours, as a fraction
    /// of top speed. Zero leaves spacing to avoidance alone.
    pub separation_weight: Fixed,
    /// Whether the agent avoids at all. Without it the agent follows its
    /// path blindly, though others still avoid it.
    pub avoidance: bool,
}

impl AgentParams {
    /// These parameters with every length, speed, rate and time that is
    /// negative set to zero.
    #[must_use]
    pub fn sanitised(mut self) -> Self {
        for value in [
            &mut self.radius,
            &mut self.height,
            &mut self.max_speed,
            &mut self.max_accel,
            &mut self.time_horizon,
            &mut self.obstacle_time_horizon,
            &mut self.neighbour_distance,
            &mut self.look_ahead,
            &mut self.slow_radius,
            &mut self.stop_distance,
            &mut self.separation_weight,
        ] {
            *value = (*value).max(Fixed::ZERO);
        }
        self
    }
}

impl Default for AgentParams {
    /// A person on foot: 0.4 radius, 3.5 units per second.
    fn default() -> Self {
        Self {
            radius: Fixed::from_ratio(2, 5),
            height: Fixed::from_int(2),
            max_speed: Fixed::from_ratio(7, 2),
            max_accel: Fixed::from_int(10),
            turn_rate: Fixed::from_int(6),
            time_horizon: Fixed::from_int(2),
            obstacle_time_horizon: Fixed::from_ratio(1, 2),
            neighbour_distance: Fixed::from_int(5),
            look_ahead: Fixed::ONE,
            side_bias: Fixed::from_ratio(1, 16),
            slow_radius: Fixed::from_ratio(3, 2),
            stop_distance: Fixed::from_ratio(1, 10),
            max_neighbours: 8,
            priority: 128,
            layer: 1,
            avoid_mask: u32::MAX,
            separation_weight: Fixed::ZERO,
            avoidance: true,
        }
    }
}

/// What an agent is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentState {
    /// No destination.
    Idle,
    /// Heading for its destination (or waiting for its path).
    Moving,
    /// Reached the end of its path — its destination, or the nearest point
    /// to it that can be reached — and holding it: if pushed off the spot it
    /// walks back.
    Arrived,
    /// Making no progress, or no path exists. An agent with a destination
    /// asks for a new path by itself.
    Stuck,
}

/// Crowd-wide settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CrowdConfig {
    /// Edge of the neighbour-search cells. About half the usual
    /// `neighbour_distance` works well. Anything below 1/16 counts as 1/16.
    pub cell_size: Fixed,
    /// An agent that stays slower than `stuck_speed_fraction` of the speed it
    /// wants for this many ticks in a row is stuck.
    pub stuck_ticks: u16,
    /// See `stuck_ticks`. A negative fraction counts as zero: nobody is ever
    /// stuck.
    pub stuck_speed_fraction: Fixed,
    /// The most path searches started in one step; the rest wait for later
    /// steps, lowest agent index first. With a budget smaller than the
    /// number of agents waiting, which agents are served first — and so the
    /// whole run — depends on their slot order.
    pub max_repaths_per_step: u16,
    /// The most search nodes expanded for paths in one step. A search that
    /// needs more carries on in the next step, so a hard request costs many
    /// ticks rather than one long one. Zero stops all planning.
    pub path_budget_per_step: u32,
    /// The most nodes one path search may expand before the agent is given
    /// the path to the nearest place found so far; it asks again from there
    /// if it gets stuck. Zero means no limit.
    pub max_path_expansions: u32,
    /// The size of the quick search each new request gets first. One that
    /// finishes within it is served at once; otherwise the agent sets off
    /// along the way to the nearest place found and a full search follows.
    /// Zero queues every request for a full search, one at a time.
    pub quick_path_expansions: u32,
    /// How many times per step agents that still overlap are pushed apart.
    pub separation_passes: u8,
}

impl Default for CrowdConfig {
    fn default() -> Self {
        Self {
            cell_size: Fixed::from_int(3),
            stuck_ticks: 90,
            stuck_speed_fraction: Fixed::from_ratio(1, 10),
            max_repaths_per_step: 8,
            path_budget_per_step: 1024,
            max_path_expansions: 65_536,
            quick_path_expansions: 64,
            separation_passes: 2,
        }
    }
}

struct Agent {
    position: Vec2,
    velocity: Vec2,
    preferred: Vec2,
    params: AgentParams,
    state: AgentState,
    hint: u32,
    goal: Vec2,
    has_goal: bool,
    /// A path has been asked for and no search has begun on it.
    needs_path: bool,
    /// Waiting for a full search: the corners, if any, are only the first
    /// stretch a quick search found.
    awaiting: bool,
    corners: Vec<Corner>,
    next: usize,
    slow_ticks: u16,
    /// Where the agent came to rest: the end of its path, which is short of
    /// the goal when the goal could not be reached.
    rest: Vec2,
    /// A velocity commanded from outside, used instead of path following.
    driven: Option<Vec2>,
    facing: Vec2,
    /// The height of the surface under the agent as last reported by the
    /// surface, or as given when the agent was placed.
    height: Option<Fixed>,
    /// The height of the destination, to choose between overlapping floors.
    goal_height: Option<Fixed>,
    /// Ticks without headway, counted up while blocked and down while
    /// moving; past a threshold the agent veers to get round whatever is in
    /// its way.
    dodge: u16,
}

impl Agent {
    /// Turns the facing towards the direction of travel, no faster than the
    /// turn rate. An agent that is all but standing keeps its facing.
    fn turn(&mut self, dt: Fixed) {
        let slowest = Fixed::from_ratio(1, 20);
        if self.velocity.length_squared_wide() < slowest.wide_mul(slowest) {
            return;
        }
        let Some(heading) = normalize(self.velocity) else {
            return;
        };
        let angle = self.params.turn_rate * dt;
        if angle <= Fixed::ZERO || angle >= Fixed::from_int(3) {
            self.facing = heading;
            return;
        }
        let step = Angle::from_radians(angle);
        if self.facing.dot(heading) >= step.cos() {
            self.facing = heading;
            return;
        }
        let turned = if self.facing.cross(heading) >= Fixed::ZERO {
            self.facing.rotate(step)
        } else {
            self.facing.rotate(-step)
        };
        self.facing = normalize(turned).unwrap_or(heading);
    }

    /// Feeds everything about the agent that can affect what it does next
    /// into `hash`.
    fn hash(&self, hash: &mut Fnv) {
        hash.vec2(self.position);
        hash.vec2(self.velocity);
        hash.vec2(self.preferred);
        hash.vec2(self.goal);
        hash.vec2(self.rest);
        hash.vec2(self.facing);
        hash.word(
            u64::from(self.height.is_some()) << 17
                | u64::from(self.goal_height.is_some()) << 16
                | u64::from(self.dodge),
        );
        hash.fixed(self.height.unwrap_or(Fixed::ZERO));
        hash.fixed(self.goal_height.unwrap_or(Fixed::ZERO));
        hash.word(u64::from(self.driven.is_some()));
        hash.vec2(self.driven.unwrap_or(Vec2::ZERO));
        hash.word(self.state as u64);
        hash.word(u64::from(self.hint));
        hash.word(
            u64::from(self.awaiting) << 18
                | u64::from(self.has_goal) << 17
                | u64::from(self.needs_path) << 16
                | u64::from(self.slow_ticks),
        );
        hash.word(self.next as u64);
        hash.word(self.corners.len() as u64);
        for corner in &self.corners {
            hash.vec2(corner.position);
            hash.word(
                u64::from(corner.hint) << 9 | u64::from(corner.link) << 8 | u64::from(corner.tag),
            );
        }
        let p = &self.params;
        for value in [
            p.radius,
            p.height,
            p.max_speed,
            p.max_accel,
            p.time_horizon,
            p.obstacle_time_horizon,
            p.neighbour_distance,
            p.look_ahead,
            p.slow_radius,
            p.stop_distance,
            p.separation_weight,
            p.turn_rate,
            p.side_bias,
        ] {
            hash.fixed(value);
        }
        hash.word(u64::from(p.layer) << 32 | u64::from(p.avoid_mask));
        hash.word(
            u64::from(p.avoidance) << 16 | u64::from(p.priority) << 8 | u64::from(p.max_neighbours),
        );
    }

    fn on_link(&self) -> bool {
        self.corners.get(self.next).is_some_and(|c| c.link)
    }

    /// Drops the corners the agent is done with: one it has reached, and an
    /// ordinary corner within look-ahead range once the agent can walk
    /// straight to the corner after it. Cutting a corner only when the way
    /// past it is clear is what rounds corners without steering into them.
    ///
    /// `look_far` extends the second rule to any distance for this tick; the
    /// crowd grants it to each agent in turn, so a path is straightened as
    /// soon as the way opens without every agent testing every tick.
    fn advance<S: Surface>(
        &mut self,
        surface: &mut S,
        obstacles: &[(Vec2, Vec2, bool)],
        look_far: bool,
    ) {
        if self.driven.is_some() || !matches!(self.state, AgentState::Moving | AgentState::Stuck) {
            return;
        }
        let params = self.params;
        while let Some(&corner) = self.corners.get(self.next) {
            let following = self.corners.get(self.next + 1).copied();
            let gap = (corner.position - self.position).length_squared_wide();
            let within = |limit: Fixed| gap <= limit.wide_mul(limit);
            // The end of the path and the far end of a link are stood on
            // exactly; a link is entered from anywhere within the agent's
            // own radius of its near end, so that agents queueing for it do
            // not have to fight over one point.
            let entering = following.is_some_and(|c| c.link);
            let exact = corner.link || following.is_none() || entering;
            let reached = within(params.stop_distance)
                || (entering && !corner.link && within(params.radius))
                || (!exact
                    && (look_far || within(params.look_ahead))
                    && following.is_some_and(|c| {
                        !crosses_obstacle(obstacles, self.position, c.position)
                            && surface.can_skip(
                                self.hint,
                                self.position,
                                corner.position,
                                c.position,
                            )
                    }));
            if !reached {
                break;
            }
            if corner.link {
                // Land exactly on the far end of the link, on the surface.
                self.position = corner.position;
                self.hint = corner.hint;
            }
            if following.is_none() && self.awaiting {
                // The end of a quick search's stretch: wait there for the
                // full path.
                self.corners.clear();
                self.next = 0;
                return;
            }
            if following.is_none() {
                self.state = AgentState::Arrived;
                self.rest = corner.position;
                self.corners.clear();
                self.next = 0;
                return;
            }
            self.next += 1;
        }
    }

    /// The velocity the agent would like to have.
    fn desire(&self) -> Vec2 {
        let params = &self.params;
        if let Some(velocity) = self.driven {
            return velocity;
        }
        if self.state == AgentState::Arrived {
            // Hold the spot: an agent shoved off its destination by passers-by
            // walks back once there is room.
            let offset = self.rest - self.position;
            return if offset.length_squared_wide()
                > params.stop_distance.wide_mul(params.stop_distance)
            {
                arrive(
                    self.position,
                    self.rest,
                    params.max_speed,
                    params.slow_radius,
                )
            } else {
                Vec2::ZERO
            };
        }
        if !matches!(self.state, AgentState::Moving | AgentState::Stuck) {
            return Vec2::ZERO;
        }
        let Some(rest) = self.corners.get(self.next..).filter(|r| !r.is_empty()) else {
            return Vec2::ZERO;
        };
        // How much path is left before the agent has to stand still, for
        // slowing down: measured to the end, or to where a link starts.
        let mut cursor = self.position;
        let mut remaining = Fixed::ZERO;
        let mut stops_here = true;
        for (k, corner) in rest.iter().enumerate() {
            remaining += length(corner.position - cursor);
            cursor = corner.position;
            if corner.link || rest.get(k + 1).is_some_and(|c| c.link) {
                // A link's far end is not a stop unless the path ends there.
                stops_here = !corner.link || k + 1 == rest.len();
                break;
            }
            if remaining >= params.slow_radius {
                break;
            }
        }
        let speed = if stops_here && remaining < params.slow_radius {
            params.max_speed * div_or(remaining, params.slow_radius, Fixed::ONE)
        } else {
            params.max_speed
        };
        let Some(direction) = normalize(rest[0].position - self.position) else {
            return Vec2::ZERO;
        };
        // Lean a little to one side, so two agents meeting head-on both give
        // way the same way round instead of mirroring each other. An agent
        // that has been held up for a while leans harder and harder the same
        // way: a ring of agents blocking each other then turns like a
        // roundabout and comes apart, where pushing straight on would hold
        // it still for good.
        let held = self.dodge.saturating_sub(DODGE_AFTER);
        let veer = Fixed::from_ratio(i32::from(held) * 3, i32::from(DODGE_FULL));
        let lean = if params.side_bias < Fixed::ZERO {
            params.side_bias - veer
        } else {
            params.side_bias + veer
        };
        let sideways = Vec2::new(direction.y, -direction.x) * lean;
        if held == 0 {
            (direction + sideways) * speed
        } else {
            normalize(direction + sideways).map_or(Vec2::ZERO, |d| d * speed)
        }
    }
}

/// The foot of the perpendicular from `p` on the line through `a` and `b`.
fn closest_on_line(p: Vec2, a: Vec2, b: Vec2) -> Vec2 {
    let ab = b - a;
    let t = div_or((p - a).dot(ab), ab.length_squared(), Fixed::ZERO);
    a + ab * t
}

/// Whether the move `from -> to` passes through the segment `a..b` or ends
/// on it: `from` lies strictly on one side of the segment's line, `to` on
/// the line or beyond it, and the move meets the segment itself rather than
/// the line past its ends. Exact; a start on the line itself is never held.
fn passes_through(from: Vec2, to: Vec2, a: Vec2, b: Vec2) -> bool {
    let side = orient(a, b, from);
    side != 0 && orient(a, b, to) != side && orient(from, to, a) * orient(from, to, b) <= 0
}

/// Whether the straight walk `from..to` meets an obstacle segment (touching
/// counts). Boundaries are not looked at: they belong to the surface, which
/// answers for them itself.
fn crosses_obstacle(obstacles: &[(Vec2, Vec2, bool)], from: Vec2, to: Vec2) -> bool {
    obstacles.iter().any(|&(a, b, inflate)| {
        inflate
            && from.x.min(to.x) <= a.x.max(b.x)
            && from.x.max(to.x) >= a.x.min(b.x)
            && from.y.min(to.y) <= a.y.max(b.y)
            && from.y.max(to.y) >= a.y.min(b.y)
            && orient(from, to, a) * orient(from, to, b) <= 0
            && orient(a, b, from) * orient(a, b, to) <= 0
    })
}

struct Slot {
    generation: u32,
    agent: Option<Agent>,
}

/// One agent in the neighbour index: what the nearest-neighbour test reads,
/// packed together so the scan does not touch the agents themselves.
#[derive(Clone, Copy)]
struct Entry {
    cell: (i32, i32),
    id: u32,
    layer: u32,
    position: Vec2,
    /// The agent's height and body height, when its height is known.
    level: Option<(Fixed, Fixed)>,
}

/// Owns a set of agents and moves them: path following with look-ahead,
/// arrival, reciprocal avoidance of each other and of wall segments, stuck
/// detection and replanning.
///
/// Agents live in a plane ([`Vec2`]); the [`Surface`] passed to
/// [`Crowd::step`] decides where they can walk and supplies their paths.
/// Everything is processed in slot-index order and every tie is broken by
/// index, so a crowd given the same calls produces the same digest.
pub struct Crowd {
    config: CrowdConfig,
    slots: Vec<Slot>,
    free: Vec<u32>,
    live: usize,
    /// Wall segments; the flag says whether agents keep their radius away
    /// (an obstacle) or only their centre behind it (a boundary).
    obstacles: Vec<(Vec2, Vec2, bool)>,
    tick: u64,
    // Everything below is derived from the state above and rebuilt as
    // needed; none of it enters the digest.
    inverse_cell: Fixed,
    index: Vec<Entry>,
    index_dirty: bool,
    walls: Vec<(i32, i32, u32)>,
    /// Segments too long to index, checked by every agent.
    long_walls: Vec<u32>,
    /// Whether any segment is an obstacle (rather than a boundary).
    solid: bool,
    walls_dirty: bool,
    /// The agent whose path the surface is searching for, as slot index and
    /// generation, and the request as it was made.
    planning: Option<(u32, u32, PathQuery)>,
    /// The state of that search. It lives here, not in the surface, so that
    /// a surface made afresh each step still finishes a long search.
    search: PathScratch,
    /// Working state for quick searches, which end within one call.
    quick: PathScratch,
    work: Work,
}

/// Per-step working storage, kept between steps so a step does not allocate.
#[derive(Default)]
struct Work {
    /// The velocity chosen for each slot (later reused for the push that
    /// separates overlapping agents).
    planned: Vec<Vec2>,
    /// Each slot's neighbour indices, `MAX_NEIGHBOURS` per slot, `NONE` padded.
    near: Vec<u32>,
    candidates: Vec<(i64, u32)>,
    /// Per wall, the stamp of the last agent that looked at it.
    seen: Vec<u32>,
    stamp: u32,
    nearest_walls: Vec<((renew_fixed::Wide, u32), OrcaLine)>,
    lines: Vec<OrcaLine>,
    solver: Vec<OrcaLine>,
    /// Where a finished path lands before it is handed to its agent.
    path: Vec<Corner>,
    /// Agents found this step to have come as near their destination as the
    /// agents already standing there allow.
    settling: Vec<u32>,
}

impl Crowd {
    /// An empty crowd.
    #[must_use]
    pub fn new(config: CrowdConfig) -> Self {
        let cell = config.cell_size.max(Fixed::from_ratio(1, 16));
        Self {
            config,
            slots: Vec::new(),
            free: Vec::new(),
            live: 0,
            obstacles: Vec::new(),
            tick: 0,
            inverse_cell: div_or(Fixed::ONE, cell, Fixed::ONE),
            index: Vec::new(),
            index_dirty: true,
            walls: Vec::new(),
            long_walls: Vec::new(),
            solid: false,
            walls_dirty: true,
            planning: None,
            search: PathScratch::new(),
            quick: PathScratch::new(),
            work: Work::default(),
        }
    }

    /// Adds an agent standing at `position` in the navigation plane and
    /// returns its handle. On a surface with floors one above another the
    /// agent starts on the lowest floor under that point; use
    /// [`Crowd::add_agent_at`] to say which.
    pub fn add_agent(&mut self, position: Vec2, params: AgentParams) -> AgentId {
        self.insert(position, None, params)
    }

    /// Adds an agent standing at a world position (`y` up) and returns its
    /// handle. The height picks the floor: the agent is put on the floor
    /// nearest to it under that point.
    pub fn add_agent_at(&mut self, position: Vec3, params: AgentParams) -> AgentId {
        self.insert(to_plane(position), Some(position.y), params)
    }

    fn insert(&mut self, position: Vec2, height: Option<Fixed>, params: AgentParams) -> AgentId {
        let agent = Agent {
            position,
            velocity: Vec2::ZERO,
            preferred: Vec2::ZERO,
            params,
            state: AgentState::Idle,
            hint: NONE,
            goal: position,
            has_goal: false,
            needs_path: false,
            awaiting: false,
            corners: Vec::new(),
            next: 0,
            slow_ticks: 0,
            rest: position,
            driven: None,
            facing: Vec2::X,
            height,
            goal_height: None,
            dodge: 0,
        };
        self.live += 1;
        self.index_dirty = true;
        if let Some(index) = self.free.pop() {
            let slot = &mut self.slots[index as usize];
            slot.agent = Some(agent);
            AgentId {
                index,
                generation: slot.generation,
            }
        } else {
            self.slots.push(Slot {
                generation: 0,
                agent: Some(agent),
            });
            AgentId {
                index: self.slots.len() as u32 - 1,
                generation: 0,
            }
        }
    }

    /// Removes an agent. Returns `false` for a stale handle.
    pub fn remove_agent(&mut self, id: AgentId) -> bool {
        let Some(slot) = self.slots.get_mut(id.index as usize) else {
            return false;
        };
        if slot.generation != id.generation || slot.agent.is_none() {
            return false;
        }
        slot.agent = None;
        slot.generation = slot.generation.wrapping_add(1);
        self.free.push(id.index);
        self.live -= 1;
        self.index_dirty = true;
        self.forget_plan(id);
        true
    }

    /// Drops the path search in progress if it is for this agent: whatever
    /// it finds would answer a question the agent no longer asks.
    fn forget_plan(&mut self, id: AgentId) {
        if self
            .planning
            .is_some_and(|(index, generation, _)| index == id.index && generation == id.generation)
        {
            self.planning = None;
            self.search.clear();
        }
    }

    fn agent(&self, id: AgentId) -> Option<&Agent> {
        let slot = self.slots.get(id.index as usize)?;
        slot.agent
            .as_ref()
            .filter(|_| slot.generation == id.generation)
    }

    fn agent_mut(&mut self, id: AgentId) -> Option<&mut Agent> {
        let slot = self.slots.get_mut(id.index as usize)?;
        let generation = slot.generation;
        slot.agent.as_mut().filter(|_| generation == id.generation)
    }

    /// Sends an agent to `target` in the navigation plane. The path is
    /// searched for by the surface during later [`Crowd::step`]s, within the
    /// per-step budgets. The target is on the floor under it — where floors
    /// overlap, the one nearest the agent's own height; use
    /// [`Crowd::set_destination_at`] to name another.
    pub fn set_destination(&mut self, id: AgentId, target: Vec2) -> bool {
        self.send(id, target, None)
    }

    /// Sends an agent to a world position (`y` up); the height picks the
    /// floor the destination is on.
    pub fn set_destination_at(&mut self, id: AgentId, target: Vec3) -> bool {
        self.send(id, to_plane(target), Some(target.y))
    }

    fn send(&mut self, id: AgentId, target: Vec2, height: Option<Fixed>) -> bool {
        self.forget_plan(id);
        let Some(agent) = self.agent_mut(id) else {
            return false;
        };
        agent.goal = target;
        agent.goal_height = height;
        agent.has_goal = true;
        agent.needs_path = true;
        agent.state = AgentState::Moving;
        agent.slow_ticks = 0;
        agent.dodge = 0;
        agent.driven = None;
        true
    }

    /// Drives an agent with a velocity chosen by the caller instead of a
    /// path — the way to follow a flow field or a formation slot. The crowd
    /// still limits speed and acceleration, avoids, and keeps the agent on
    /// the surface. The command stands until it is replaced or the agent is
    /// stopped; any path or destination is dropped.
    pub fn set_desired_velocity(&mut self, id: AgentId, velocity: Vec2) -> bool {
        self.forget_plan(id);
        let Some(agent) = self.agent_mut(id) else {
            return false;
        };
        agent.corners.clear();
        agent.next = 0;
        agent.has_goal = false;
        agent.needs_path = false;
        agent.awaiting = false;
        agent.slow_ticks = 0;
        agent.state = AgentState::Moving;
        agent.driven = Some(velocity);
        true
    }

    /// Asks for a new path for an agent that has a destination, for example
    /// after the world changed under its old one.
    pub fn request_repath(&mut self, id: AgentId) -> bool {
        self.agent_mut(id)
            .filter(|a| a.has_goal)
            .map(|a| a.needs_path = true)
            .is_some()
    }

    /// Asks for a new path for every agent that has a destination. They are
    /// served over the following steps within the per-step budget.
    pub fn invalidate_paths(&mut self) {
        for slot in &mut self.slots {
            if let Some(agent) = &mut slot.agent
                && agent.has_goal
            {
                agent.needs_path = true;
            }
        }
    }

    /// Gives an agent a ready-made path: the turning points after its
    /// current position, ending at its destination. The crowd will not
    /// replan it; a stuck agent on such a path only reports
    /// [`AgentState::Stuck`].
    pub fn set_path(&mut self, id: AgentId, corners: &[Corner]) -> bool {
        self.forget_plan(id);
        let Some(agent) = self.agent_mut(id) else {
            return false;
        };
        agent.corners.clear();
        agent.corners.extend_from_slice(corners);
        agent.next = 0;
        agent.has_goal = false;
        agent.needs_path = false;
        agent.awaiting = false;
        agent.slow_ticks = 0;
        agent.driven = None;
        agent.goal = corners.last().map_or(agent.position, |c| c.position);
        agent.state = if corners.is_empty() {
            AgentState::Idle
        } else {
            AgentState::Moving
        };
        true
    }

    /// Cancels an agent's destination; it brakes to a halt.
    pub fn stop(&mut self, id: AgentId) -> bool {
        self.forget_plan(id);
        let Some(agent) = self.agent_mut(id) else {
            return false;
        };
        agent.corners.clear();
        agent.next = 0;
        agent.has_goal = false;
        agent.needs_path = false;
        agent.awaiting = false;
        agent.driven = None;
        agent.state = AgentState::Idle;
        true
    }

    /// Places an agent somewhere else in the navigation plane, at rest. A
    /// destination it had is kept and replanned from the new place. Where
    /// floors overlap it lands on the one nearest the height it was at
    /// (however far that is, when no floor there is within reach of it); use
    /// [`Crowd::teleport_to`] to name another.
    pub fn teleport(&mut self, id: AgentId, position: Vec2) -> bool {
        let height = self.agent(id).and_then(|a| a.height);
        self.place(id, position, height)
    }

    /// Places an agent at a world position (`y` up), at rest; the height
    /// picks the floor.
    pub fn teleport_to(&mut self, id: AgentId, position: Vec3) -> bool {
        self.place(id, to_plane(position), Some(position.y))
    }

    fn place(&mut self, id: AgentId, position: Vec2, height: Option<Fixed>) -> bool {
        self.forget_plan(id);
        let Some(agent) = self.agent_mut(id) else {
            return false;
        };
        agent.position = position;
        agent.height = height;
        agent.velocity = Vec2::ZERO;
        agent.hint = NONE;
        agent.corners.clear();
        agent.next = 0;
        agent.needs_path = agent.has_goal;
        if !agent.has_goal {
            agent.state = AgentState::Idle;
        }
        self.index_dirty = true;
        true
    }

    /// An agent's position.
    #[must_use]
    pub fn position(&self, id: AgentId) -> Option<Vec2> {
        self.agent(id).map(|a| a.position)
    }

    /// An agent's velocity, in units per second.
    #[must_use]
    pub fn velocity(&self, id: AgentId) -> Option<Vec2> {
        self.agent(id).map(|a| a.velocity)
    }

    /// The unit direction an agent faces: its direction of travel, followed
    /// at the agent's turn rate.
    #[must_use]
    pub fn facing(&self, id: AgentId) -> Option<Vec2> {
        self.agent(id).map(|a| a.facing)
    }

    /// The velocity an agent wanted on the last step, before avoidance.
    #[must_use]
    pub fn preferred_velocity(&self, id: AgentId) -> Option<Vec2> {
        self.agent(id).map(|a| a.preferred)
    }

    /// What an agent is doing.
    #[must_use]
    pub fn state(&self, id: AgentId) -> Option<AgentState> {
        self.agent(id).map(|a| a.state)
    }

    /// An agent's destination, if it has one.
    #[must_use]
    pub fn destination(&self, id: AgentId) -> Option<Vec2> {
        self.agent(id)
            .filter(|a| a.has_goal || !a.corners.is_empty())
            .map(|a| a.goal)
    }

    /// The corners an agent has still to pass, nearest first.
    #[must_use]
    pub fn remaining_path(&self, id: AgentId) -> &[Corner] {
        self.agent(id)
            .map_or(&[], |a| a.corners.get(a.next..).unwrap_or(&[]))
    }

    /// An agent's parameters.
    #[must_use]
    pub fn params(&self, id: AgentId) -> Option<&AgentParams> {
        self.agent(id).map(|a| &a.params)
    }

    /// An agent's parameters, for changing. Changes take effect on the next
    /// step.
    pub fn params_mut(&mut self, id: AgentId) -> Option<&mut AgentParams> {
        // The neighbour index keeps a copy of each agent's layer.
        self.index_dirty = true;
        self.agent_mut(id).map(|a| &mut a.params)
    }

    /// The height of the surface under an agent, on the world's up axis:
    /// what the surface last reported, or what the agent was placed at.
    /// `None` for an agent that was never given one and has not yet been
    /// stepped on a surface that has heights.
    #[must_use]
    pub fn height(&self, id: AgentId) -> Option<Fixed> {
        self.agent(id).and_then(|a| a.height)
    }

    /// An agent's world position (`y` up), with height zero while none is
    /// known.
    #[must_use]
    pub fn world_position(&self, id: AgentId) -> Option<Vec3> {
        self.agent(id)
            .map(|a| from_plane(a.position, a.height.unwrap_or(Fixed::ZERO)))
    }

    /// The surface hint of an agent (on a navigation mesh, its polygon).
    #[must_use]
    pub fn hint(&self, id: AgentId) -> Option<u32> {
        self.agent(id).map(|a| a.hint)
    }

    /// Sets an agent's surface hint directly. Seldom needed: the surface
    /// finds an agent from its position and height by itself.
    pub fn set_hint(&mut self, id: AgentId, hint: u32) -> bool {
        self.agent_mut(id).map(|a| a.hint = hint).is_some()
    }

    /// Adds a wall segment that agents keep their radius away from: a real
    /// wall, on a surface that lets an agent's centre reach it. No move
    /// passes through it, whatever the pressure; past its ends, and between
    /// it and the next segment, agents walk freely. Path search does not see
    /// it. Returns its index.
    pub fn add_obstacle(&mut self, a: Vec2, b: Vec2) -> u32 {
        self.obstacles.push((a, b, true));
        self.walls_dirty = true;
        self.obstacles.len() as u32 - 1
    }

    /// Adds a boundary segment that agents' centres stay behind: the edge of
    /// a walkable area that already allows for the agents' size, such as a
    /// baked mesh. The open side is the left of `a -> b`, which is how
    /// `NavMesh::boundary_segments` orders its ends. The surface already
    /// stops agents at such an edge; telling avoidance about it lets a
    /// crowd flow along the edge instead of pressing into it. Returns its
    /// index.
    pub fn add_boundary(&mut self, a: Vec2, b: Vec2) -> u32 {
        self.obstacles.push((a, b, false));
        self.walls_dirty = true;
        self.obstacles.len() as u32 - 1
    }

    /// Removes every obstacle and boundary segment.
    pub fn clear_obstacles(&mut self) {
        self.obstacles.clear();
        self.walls_dirty = true;
    }

    /// The number of agents.
    #[must_use]
    pub fn len(&self) -> usize {
        self.live
    }

    /// Whether the crowd has no agents.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// The number of steps taken.
    #[must_use]
    pub fn tick(&self) -> u64 {
        self.tick
    }

    /// Writes the handle of every agent to `out` (cleared first), in index
    /// order.
    pub fn ids(&self, out: &mut Vec<AgentId>) {
        out.clear();
        out.extend(self.slots.iter().enumerate().filter_map(|(index, slot)| {
            slot.agent.as_ref().map(|_| AgentId {
                index: index as u32,
                generation: slot.generation,
            })
        }));
    }

    /// Writes the agents whose centres are within `radius` of `position` to
    /// `out` (cleared first), nearest first and by index among equals.
    pub fn neighbours(&self, position: Vec2, radius: Fixed, out: &mut Vec<AgentId>) {
        out.clear();
        let limit = radius.wide_mul(radius);
        let apart = |index: u32| {
            self.slots[index as usize]
                .agent
                .as_ref()
                .map(|agent| (agent.position - position).length_squared_wide())
        };
        out.extend(self.slots.iter().enumerate().filter_map(|(index, slot)| {
            apart(index as u32)
                .is_some_and(|key| key <= limit)
                .then_some(AgentId {
                    index: index as u32,
                    generation: slot.generation,
                })
        }));
        out.sort_unstable_by_key(|id| (apart(id.index), id.index));
    }

    fn cell_of(inverse_cell: Fixed, point: Vec2) -> (i32, i32) {
        let clamp = |v: Fixed| {
            (v * inverse_cell)
                .floor_int()
                .clamp(i64::from(i32::MIN / 2), i64::from(i32::MAX / 2)) as i32
        };
        (clamp(point.x), clamp(point.y))
    }

    fn rebuild_index(&mut self) {
        self.index.clear();
        for (i, slot) in self.slots.iter().enumerate() {
            if let Some(agent) = &slot.agent {
                self.index.push(Entry {
                    cell: Self::cell_of(self.inverse_cell, agent.position),
                    id: i as u32,
                    layer: agent.params.layer,
                    position: agent.position,
                    level: agent.height.map(|h| (h, agent.params.height)),
                });
            }
        }
        self.index.sort_unstable_by_key(|e| (e.cell, e.id));
        self.index_dirty = false;
    }

    /// Lists each wall segment under the cells it passes through.
    ///
    /// The segment is followed column by column: in each column of cells it
    /// is entered under the rows between where the segment comes into the
    /// column and where it leaves, plus one row either side to stay clear of
    /// rounding. That is a few entries per cell crossed — not one per cell
    /// of the bounding box, which for a long diagonal is its square. A
    /// segment spanning more than [`MAX_WALL_CELLS`] cells is not indexed at
    /// all; it goes on a short list that every agent checks.
    fn rebuild_walls(&mut self) {
        self.walls.clear();
        self.long_walls.clear();
        self.solid = false;
        let cell = div_or(Fixed::ONE, self.inverse_cell, Fixed::ONE);
        for (i, &(a, b, inflate)) in self.obstacles.iter().enumerate() {
            self.solid |= inflate;
            let (ax, ay) = Self::cell_of(self.inverse_cell, a);
            let (bx, by) = Self::cell_of(self.inverse_cell, b);
            let span =
                (i64::from(ax) - i64::from(bx)).abs() + (i64::from(ay) - i64::from(by)).abs();
            if span > MAX_WALL_CELLS {
                self.long_walls.push(i as u32);
                continue;
            }
            let (low, high) = (a.x.min(b.x), a.x.max(b.x));
            let run = b.x - a.x;
            for x in ax.min(bx)..=ax.max(bx) {
                // The stretch of the segment inside this column.
                let left = (Fixed::from_int(x) * cell).max(low).min(high);
                let right = (Fixed::from_int(x + 1) * cell).max(low).min(high);
                let row = |at: Fixed| {
                    let along = div_or(at - a.x, run, Fixed::ZERO);
                    let y = a.y + (b.y - a.y) * crate::math::clamp(along, Fixed::ZERO, Fixed::ONE);
                    Self::cell_of(self.inverse_cell, Vec2::new(at, y)).1
                };
                let (first, last) = if run == Fixed::ZERO {
                    (ay.min(by), ay.max(by))
                } else {
                    let (p, q) = (row(left), row(right));
                    (p.min(q) - 1, p.max(q) + 1)
                };
                // Never beyond the segment's own rows.
                for y in first.max(ay.min(by))..=last.min(ay.max(by)) {
                    self.walls.push((x, y, i as u32));
                }
            }
        }
        self.walls.sort_unstable();
        self.walls_dirty = false;
    }

    /// The furthest an agent of `radius` may go from `from` towards `to`
    /// when obstacle segments are in the way.
    ///
    /// This is a rule about positions, applied after velocities are chosen,
    /// and it does not bend under pressure: the move never passes through an
    /// obstacle segment or ends on one, and where it would bring the agent
    /// closer to a segment than its radius it is pushed back out to that
    /// distance. Only the segment itself counts, not the line it lies on:
    /// an agent walks through the gap between two segments and round the
    /// end of one. Boundaries are the surface's to enforce and are not
    /// looked at.
    fn hold_back(&self, from: Vec2, to: Vec2, radius: Fixed) -> Vec2 {
        if !self.solid || from == to {
            return to;
        }
        // A body of no size is still kept a hair off the wall, so that it
        // never stands on the line where neither side is its own.
        let clearance = radius.max(MIN_CLEARANCE);
        let reach = length(to - from) + clearance;
        let mut target = to;
        // Two rounds: pushing out of one wall can bring a second into play.
        for _ in 0..2 {
            let mut moved = false;
            self.each_obstacle_near(from, reach, |a, b| {
                let side = orient(a, b, from);
                let (nearest, t) = closest_on_segment(target, a, b);
                let offset = target - nearest;
                let across = passes_through(from, target, a, b);
                if !across && offset.length_squared_wide() >= clearance.wide_mul(clearance) {
                    return;
                }
                // A move through the wall goes back to the side it came
                // from. One that only comes too close stays on the side it
                // is on: past the end of a wall, that can be the other side
                // of the wall's line from where it started.
                let at = orient(a, b, target);
                let keep = if across || at == 0 { side } else { at };
                let interior = t > Fixed::ZERO && t < Fixed::ONE;
                let normal = |sign: i32| {
                    normalize(b - a).map(|along| {
                        let normal = along.perpendicular();
                        if sign >= 0 { normal } else { -normal }
                    })
                };
                // Out along the wall's normal, or straight away from the
                // wall's end when that is nearest.
                let (foot, outward) = if interior || across {
                    (closest_on_line(target, a, b), normal(keep))
                } else {
                    let away = normalize(offset)
                        .or_else(|| normalize(from - nearest))
                        .or_else(|| normal(keep));
                    (nearest, away)
                };
                if let Some(outward) = outward {
                    target = foot + outward * clearance;
                    moved = true;
                }
            });
            if !moved {
                break;
            }
        }
        // Whatever the pushing did, the move must not pass through a wall
        // or end on one.
        if self.blocked_by_obstacle(from, target) {
            from
        } else {
            target
        }
    }

    /// Moves an agent over the surface from `from` towards `allowed`, a
    /// point obstacles already allow. A surface that slides the agent along
    /// its own edges can carry it somewhere else; should that be through an
    /// obstacle, the agent stays where it was.
    fn slide<S: Surface>(
        &self,
        surface: &mut S,
        hint: u32,
        from: Vec2,
        allowed: Vec2,
    ) -> (Vec2, u32) {
        let (reached, moved) = surface.move_along(hint, from, allowed);
        if reached != allowed && self.blocked_by_obstacle(from, reached) {
            (from, hint)
        } else {
            (reached, moved)
        }
    }

    /// Whether the move `from -> to` passes through an obstacle segment or
    /// ends on one.
    fn blocked_by_obstacle(&self, from: Vec2, to: Vec2) -> bool {
        if !self.solid || from == to {
            return false;
        }
        let mut blocked = false;
        self.each_obstacle_near(from, length(to - from), |a, b| {
            blocked |= passes_through(from, to, a, b);
        });
        blocked
    }

    /// Calls `visit` with the ends of every obstacle segment that may come
    /// within `reach` of `centre`. A segment may be visited more than once.
    fn each_obstacle_near(&self, centre: Vec2, reach: Fixed, mut visit: impl FnMut(Vec2, Vec2)) {
        let mut offer = |wall: u32| {
            let (a, b, inflate) = self.obstacles[wall as usize];
            if inflate {
                visit(a, b);
            }
        };
        Self::visit_cells(
            &self.walls,
            |&(x, y, _)| (x, y),
            self.inverse_cell,
            centre,
            reach,
            |&(_, _, wall)| offer(wall),
        );
        for &wall in &self.long_walls {
            offer(wall);
        }
    }

    /// Advances the crowd by one tick of `dt` seconds on `surface`.
    ///
    /// In order: each agent is located on the surface; path searches are
    /// started and continued within the per-step budgets; each agent picks
    /// the velocity it wants from its path; avoidance adjusts all of them
    /// together within what each can reach under its acceleration limit;
    /// agents move, held back by obstacle segments and by the surface; and
    /// overlaps left over are pushed apart under the same two constraints.
    /// A step with `dt` of zero or less does nothing.
    pub fn step<S: Surface>(&mut self, dt: Fixed, surface: &mut S) {
        if dt <= Fixed::ZERO {
            return;
        }
        self.tick += 1;
        for slot in &mut self.slots {
            if let Some(agent) = &mut slot.agent {
                agent.params = agent.params.sanitised();
                if !agent.on_link() {
                    agent.hint = surface.locate(agent.hint, agent.position, agent.height);
                }
            }
        }
        self.plan_paths(surface);
        if self.index_dirty {
            self.rebuild_index();
        }
        if self.walls_dirty {
            self.rebuild_walls();
        }
        let turn = self.tick % SHORTCUT_PERIOD;
        let obstacles = &self.obstacles;
        for (i, slot) in self.slots.iter_mut().enumerate() {
            if let Some(agent) = &mut slot.agent {
                agent.advance(surface, obstacles, i as u64 % SHORTCUT_PERIOD == turn);
                agent.preferred = agent.desire();
            }
        }
        self.avoid(dt);
        self.integrate(dt, surface);
        self.separate(surface);
        self.settle();
        for slot in &mut self.slots {
            if let Some(agent) = &mut slot.agent
                && agent.hint != NONE
                && !agent.on_link()
            {
                agent.height = Some(surface.height(agent.hint, agent.position));
            }
        }
        self.rebuild_index();
    }

    /// Starts and continues path searches within this step's budgets.
    ///
    /// A new request first gets a quick search of at most
    /// `quick_path_expansions` nodes, so that short trips are served at once
    /// and long ones start moving: when the quick search does not finish,
    /// the agent walks the path to the nearest place it found and waits for
    /// a full search. Full searches run one at a time, for the
    /// lowest-indexed agent waiting when one starts, and carry over to later
    /// steps when the budget runs out first. While a full search is under
    /// way, quick searches take at most half the step's budget.
    fn plan_paths<S: Surface>(&mut self, surface: &mut S) {
        let mut budget = self.config.path_budget_per_step;
        let mut started = 0;
        self.quick_searches(surface, &mut budget, &mut started);
        self.full_search(surface, budget, started);
    }

    /// The quick search each new request gets, within `budget`.
    fn quick_searches<S: Surface>(&mut self, surface: &mut S, budget: &mut u32, started: &mut u16) {
        let total = self.config.path_budget_per_step;
        let quick = self.config.quick_path_expansions;
        let longest = self.config.max_path_expansions;
        while *started < self.config.max_repaths_per_step {
            let reserve = if self.planning.is_some() {
                total / 2
            } else {
                0
            };
            if *budget <= reserve {
                break;
            }
            let waiting = self.slots.iter_mut().enumerate().find_map(|(index, slot)| {
                slot.agent
                    .as_mut()
                    .filter(|agent| agent.needs_path)
                    .map(|agent| (index, agent))
            });
            let Some((index, agent)) = waiting else {
                break;
            };
            agent.needs_path = false;
            if quick == 0 {
                // No quick searches: straight to the queue for a full one.
                agent.awaiting = true;
                continue;
            }
            *started += 1;
            let mut cap = quick.min(*budget - reserve);
            if longest > 0 {
                cap = cap.min(longest);
            }
            let query = PathQuery {
                hint: agent.hint,
                from: agent.position,
                to: agent.goal,
                from_height: agent.height,
                to_height: agent.goal_height,
                max_expansions: cap,
            };
            surface.start_path(&query, &mut self.quick);
            let step = surface.advance_path(&query, cap, &mut self.quick, &mut self.work.path);
            self.quick.clear();
            *budget = budget.saturating_sub(step.used.max(1));
            // Cut short, rather than finished: there may be a better way
            // than the one to the nearest place found so far.
            let short = match step.outcome {
                None => true,
                Some(PathOutcome::Complete) => false,
                Some(_) => step.used >= cap && (longest == 0 || cap < longest),
            };
            let Some(agent) = self.slots[index].agent.as_mut() else {
                continue;
            };
            agent.awaiting = short;
            Self::hand_over(agent, step.outcome, short, &mut self.work.path);
        }
    }

    /// The one full search, begun or carried on, within `budget`.
    fn full_search<S: Surface>(&mut self, surface: &mut S, mut budget: u32, mut started: u16) {
        let longest = self.config.max_path_expansions;
        while budget > 0 {
            let (index, generation, query) = if let Some(plan) = self.planning {
                plan
            } else {
                if started >= self.config.max_repaths_per_step {
                    break;
                }
                let waiting = self.slots.iter_mut().enumerate().find_map(|(index, slot)| {
                    let generation = slot.generation;
                    slot.agent
                        .as_mut()
                        .filter(|agent| agent.awaiting)
                        .map(|agent| (index as u32, generation, agent))
                });
                let Some((index, generation, agent)) = waiting else {
                    break;
                };
                agent.awaiting = false;
                // A newer request for the same agent is answered by this
                // search, which is made from where the agent stands now.
                agent.needs_path = false;
                let query = PathQuery {
                    hint: agent.hint,
                    from: agent.position,
                    to: agent.goal,
                    from_height: agent.height,
                    to_height: agent.goal_height,
                    max_expansions: longest,
                };
                surface.start_path(&query, &mut self.search);
                started += 1;
                self.planning = Some((index, generation, query));
                (index, generation, query)
            };
            let step = surface.advance_path(&query, budget, &mut self.search, &mut self.work.path);
            // Every call costs at least one, so the loop ends whatever the
            // surface reports.
            budget = budget.saturating_sub(step.used.max(1));
            if step.outcome.is_none() {
                break;
            }
            self.planning = None;
            let agent = self
                .slots
                .get_mut(index as usize)
                .filter(|slot| slot.generation == generation)
                .and_then(|slot| slot.agent.as_mut());
            if let Some(agent) = agent {
                Self::hand_over(agent, step.outcome, false, &mut self.work.path);
            }
        }
    }

    /// Gives an agent the path a search ended with (in `path`). `provisional`
    /// marks the path of a quick search that a full one will replace: with
    /// no path yet, the agent waits for that instead of being stuck.
    fn hand_over(
        agent: &mut Agent,
        outcome: Option<PathOutcome>,
        provisional: bool,
        path: &mut Vec<Corner>,
    ) {
        agent.next = 0;
        agent.slow_ticks = 0;
        if outcome.is_some_and(|o| o != PathOutcome::NoPath) && !path.is_empty() {
            core::mem::swap(&mut agent.corners, path);
            agent.state = AgentState::Moving;
        } else {
            agent.corners.clear();
            agent.state = if provisional {
                AgentState::Moving
            } else {
                AgentState::Stuck
            };
        }
    }

    /// Visits the entries of a list sorted by cell that fall in the cell
    /// rectangle around `centre`, in list order.
    fn visit_cells<T>(
        list: &[T],
        cell: impl Fn(&T) -> (i32, i32),
        inverse_cell: Fixed,
        centre: Vec2,
        reach: Fixed,
        mut visit: impl FnMut(&T),
    ) {
        let reach = Vec2::new(reach, reach);
        let (x0, y0) = Self::cell_of(inverse_cell, centre - reach);
        let (x1, y1) = Self::cell_of(inverse_cell, centre + reach);
        if x1 - x0 > MAX_CELL_SPAN || y1 - y0 > MAX_CELL_SPAN {
            for entry in list {
                let (x, y) = cell(entry);
                if x >= x0 && x <= x1 && y >= y0 && y <= y1 {
                    visit(entry);
                }
            }
            return;
        }
        for x in x0..=x1 {
            let first = list.partition_point(|entry| cell(entry) < (x, y0));
            for entry in &list[first..] {
                let (cx, cy) = cell(entry);
                if cx != x || cy > y1 {
                    break;
                }
                visit(entry);
            }
        }
    }

    /// Fills `out` with the nearest neighbours of agent `i` on the layers it
    /// avoids, as `(squared distance, index)` in increasing order.
    fn nearest(&self, i: usize, me: &Agent, out: &mut Vec<(i64, u32)>) {
        out.clear();
        let params = &me.params;
        let cap = usize::from(params.max_neighbours).min(MAX_NEIGHBOURS);
        if cap == 0 || !(params.avoidance || params.separation_weight > Fixed::ZERO) {
            return;
        }
        let range = params.neighbour_distance;
        // Squared distances are compared as raw integers; the range is
        // capped so a square always fits.
        let reach = range.to_bits().clamp(0, (1 << 30) - 1);
        let limit = reach * reach;
        let (mask, here) = (params.avoid_mask, me.position);
        let level = me.height.map(|h| (h, params.height));
        Self::visit_cells(
            &self.index,
            |e| e.cell,
            self.inverse_cell,
            here,
            range,
            |entry| {
                if entry.id as usize == i || mask & entry.layer == 0 {
                    return;
                }
                // Someone on another floor is not in the way.
                if let (Some((mine, tall)), Some((theirs, other))) = (level, entry.level)
                    && (mine - theirs).abs() > tall.max(other)
                {
                    return;
                }
                let dx = (entry.position.x - here.x).to_bits();
                let dy = (entry.position.y - here.y).to_bits();
                if dx.unsigned_abs() >= reach.unsigned_abs()
                    || dy.unsigned_abs() >= reach.unsigned_abs()
                {
                    return;
                }
                let key = (dx * dx + dy * dy, entry.id);
                if key.0 >= limit || (out.len() == cap && out.last().is_some_and(|w| *w <= key)) {
                    return;
                }
                let at = out.partition_point(|c| *c < key);
                out.insert(at, key);
                out.truncate(cap);
            },
        );
    }

    /// The extra push away from neighbours inside three radii, scaled by the
    /// agent's separation weight.
    fn separation_push(&self, me: &Agent, neighbours: &[(i64, u32)]) -> Vec2 {
        let params = &me.params;
        let personal = params.radius * Fixed::from_int(3);
        let push = neighbours.iter().fold(Vec2::ZERO, |push, &(_, j)| {
            let Some(other) = &self.slots[j as usize].agent else {
                return push;
            };
            let away = me.position - other.position;
            let distance = length(away);
            match normalize(away) {
                Some(direction) if distance < personal => {
                    push + direction * (Fixed::ONE - div_or(distance, personal, Fixed::ONE))
                }
                _ => push,
            }
        });
        push * (params.separation_weight * params.max_speed)
    }

    /// Appends the half-plane of every wall segment the agent could reach
    /// within its obstacle horizon.
    fn wall_lines(&self, me: &Agent, body: &OrcaAgent, work: &mut Work) {
        if self.obstacles.is_empty() {
            return;
        }
        let params = &me.params;
        let here = me.position;
        let reach = params.radius + params.max_speed * params.obstacle_time_horizon;
        let limit = reach.wide_mul(reach);
        let centre = OrcaAgent {
            radius: Fixed::ZERO,
            ..*body
        };
        // A segment is listed once per cell it crosses; the stamp makes sure
        // it is looked at once per agent.
        work.stamp = work.stamp.wrapping_add(1);
        if work.stamp == 0 || work.seen.len() != self.obstacles.len() {
            work.seen.clear();
            work.seen.resize(self.obstacles.len(), 0);
            work.stamp = 1;
        }
        let (stamp, seen) = (work.stamp, &mut work.seen);
        // Keep the few nearest walls, ordered by distance and then by index:
        // the ones further off rarely bind, and every extra half-plane costs
        // the solver.
        let nearest_walls = &mut work.nearest_walls;
        nearest_walls.clear();
        let mut consider = |wall: u32| {
            {
                if core::mem::replace(&mut seen[wall as usize], stamp) == stamp {
                    return;
                }
                let (a, b, inflate) = self.obstacles[wall as usize];
                // Cheap rejection by the segment's bounding box first.
                if here.x < a.x.min(b.x) - reach
                    || here.x > a.x.max(b.x) + reach
                    || here.y < a.y.min(b.y) - reach
                    || here.y > a.y.max(b.y) + reach
                {
                    return;
                }
                let (nearest, t) = closest_on_segment(here, a, b);
                if !inflate && (t == Fixed::ZERO || t == Fixed::ONE) {
                    // Past the end of a boundary there is nothing to stay
                    // behind; the agent may walk right by its tip.
                    return;
                }
                let key = ((nearest - here).length_squared_wide(), wall);
                if key.0 > limit
                    || (nearest_walls.len() == MAX_WALLS
                        && nearest_walls.last().is_some_and(|&(worst, _)| worst <= key))
                {
                    return;
                }
                let who = if inflate { body } else { &centre };
                let horizon = params.obstacle_time_horizon;
                let Some(line) = segment_line_at(who, a, b, nearest, t, horizon) else {
                    return;
                };
                // Two walls meeting at the corner nearest the agent give the
                // same half-plane; one is enough.
                if nearest_walls.iter().any(|&(_, other)| other == line) {
                    return;
                }
                let at = nearest_walls.partition_point(|&(k, _)| k <= key);
                nearest_walls.insert(at, (key, line));
                nearest_walls.truncate(MAX_WALLS);
            }
        };
        Self::visit_cells(
            &self.walls,
            |&(x, y, _)| (x, y),
            self.inverse_cell,
            here,
            reach,
            |&(_, _, wall)| consider(wall),
        );
        for &wall in &self.long_walls {
            consider(wall);
        }
        work.lines
            .extend(nearest_walls.iter().map(|&(_, line)| line));
    }

    /// Appends the half-plane of every gathered neighbour.
    fn agent_lines(&self, me: &Agent, body: &OrcaAgent, dt: Fixed, work: &mut Work) {
        let params = &me.params;
        for &(_, j) in &work.candidates {
            let Some(other) = &self.slots[j as usize].agent else {
                continue;
            };
            let theirs = &other.params;
            let reciprocal =
                theirs.avoidance && theirs.avoid_mask & params.layer != 0 && !other.on_link();
            let share = if !reciprocal {
                Fixed::ONE
            } else if params.priority == theirs.priority {
                Fixed::from_ratio(1, 2)
            } else if params.priority > theirs.priority {
                Fixed::from_ratio(1, 4)
            } else {
                Fixed::from_ratio(3, 4)
            };
            let them = OrcaAgent {
                position: other.position,
                velocity: other.velocity,
                radius: theirs.radius,
            };
            work.lines
                .push(orca_agent_line(body, &them, params.time_horizon, dt, share));
        }
    }

    /// Chooses every agent's next velocity from the state at the start of
    /// the tick, so the result does not depend on processing order.
    fn avoid(&mut self, dt: Fixed) {
        let mut work = core::mem::take(&mut self.work);
        work.planned.clear();
        work.planned.resize(self.slots.len(), Vec2::ZERO);
        work.near.clear();
        work.near.resize(self.slots.len() * MAX_NEIGHBOURS, NONE);
        for i in 0..self.slots.len() {
            let Some(me) = &self.slots[i].agent else {
                continue;
            };
            let params = &me.params;
            self.nearest(i, me, &mut work.candidates);
            for (k, &(_, j)) in work.candidates.iter().enumerate() {
                work.near[i * MAX_NEIGHBOURS + k] = j;
            }
            let mut preferred = me.preferred;
            if params.separation_weight > Fixed::ZERO {
                preferred += self.separation_push(me, &work.candidates);
            }
            let preferred = clamp_length(preferred, params.max_speed);
            if !params.avoidance || me.on_link() {
                work.planned[i] = preferred;
                continue;
            }
            let body = OrcaAgent {
                position: me.position,
                velocity: me.velocity,
                radius: params.radius,
            };
            work.lines.clear();
            self.wall_lines(me, &body, &mut work);
            let hard = work.lines.len();
            self.agent_lines(me, &body, dt, &mut work);
            // Solve among the velocities the agent can actually have next
            // tick. Its acceleration limit allows a disc around its present
            // velocity; when that disc is the tighter bound the problem is
            // moved to be centred on it, so the answer honours the walls and
            // neighbours as far as the agent is able to, instead of being
            // cut back afterwards into something that honours none of them.
            let reachable = (params.max_accel * dt).max(Fixed::ZERO);
            work.planned[i] = if reachable >= params.max_speed * Fixed::from_int(2) {
                orca_solve(
                    &work.lines,
                    hard,
                    params.max_speed,
                    preferred,
                    &mut work.solver,
                )
            } else {
                for line in &mut work.lines {
                    line.point -= me.velocity;
                }
                let change = orca_solve(
                    &work.lines,
                    hard,
                    reachable,
                    preferred - me.velocity,
                    &mut work.solver,
                );
                clamp_length(me.velocity + change, params.max_speed)
            };
        }
        self.work = work;
    }

    fn integrate<S: Surface>(&mut self, dt: Fixed, surface: &mut S) {
        let inverse_dt = div_or(Fixed::ONE, dt, Fixed::ZERO);
        let slow = self.config.stuck_speed_fraction.max(Fixed::ZERO) * dt;
        let stuck_after = self.config.stuck_ticks.max(1);
        for i in 0..self.slots.len() {
            let Some(agent) = &self.slots[i].agent else {
                continue;
            };
            let old = agent.position;
            let velocity = approach_velocity(
                agent.velocity,
                self.work.planned[i],
                agent.params.max_accel,
                dt,
            );
            let wanted = old + velocity * dt;
            let (reached, hint) = if agent.on_link() {
                (wanted, agent.hint)
            } else {
                // Obstacles first, then the surface: neither gives way.
                let allowed = self.hold_back(old, wanted, agent.params.radius);
                self.slide(surface, agent.hint, old, allowed)
            };
            let Some(agent) = &mut self.slots[i].agent else {
                continue;
            };
            agent.velocity = velocity;
            agent.turn(dt);
            if reached != wanted {
                // Something took part of the move; report the velocity that
                // was actually achieved.
                agent.velocity = (reached - old) * inverse_dt;
            }
            agent.position = reached;
            agent.hint = hint;

            let following = !agent.corners.is_empty();
            if following {
                let moved = (reached - old).length_squared_wide();
                let expected = (agent.preferred * slow).length_squared_wide();
                if moved < expected {
                    agent.slow_ticks = agent.slow_ticks.saturating_add(1);
                    agent.dodge = (agent.dodge + 1).min(DODGE_AFTER + DODGE_FULL);
                } else {
                    agent.slow_ticks = 0;
                    agent.dodge = agent.dodge.saturating_sub(1);
                    if agent.state == AgentState::Stuck {
                        agent.state = AgentState::Moving;
                    }
                }
            } else {
                agent.dodge = 0;
                if agent.state == AgentState::Stuck && agent.has_goal {
                    agent.slow_ticks = agent.slow_ticks.saturating_add(1);
                }
            }
            if agent.slow_ticks >= stuck_after && (following || agent.state == AgentState::Stuck) {
                agent.slow_ticks = 0;
                agent.state = AgentState::Stuck;
                agent.needs_path = agent.has_goal;
            }
        }
    }

    /// Pushes apart agents that still overlap after moving, each by its
    /// share of the overlap, as many times as the configuration asks. The
    /// pushes obey obstacles and the surface like any other move, so a crowd
    /// pressed against a wall packs tighter rather than leaking through.
    fn separate<S: Surface>(&mut self, surface: &mut S) {
        let half = Fixed::from_ratio(1, 2);
        for _ in 0..self.config.separation_passes {
            let mut any = false;
            for i in 0..self.slots.len() {
                self.work.planned[i] = Vec2::ZERO;
                let Some(me) = &self.slots[i].agent else {
                    continue;
                };
                if !me.params.avoidance || me.on_link() {
                    continue;
                }
                let mut push = Vec2::ZERO;
                for &j in &self.work.near[i * MAX_NEIGHBOURS..][..MAX_NEIGHBOURS] {
                    if j == NONE {
                        break;
                    }
                    let Some(other) = &self.slots[j as usize].agent else {
                        continue;
                    };
                    let away = me.position - other.position;
                    let reach = me.params.radius + other.params.radius;
                    if away.length_squared_wide() >= reach.wide_mul(reach) {
                        continue;
                    }
                    let overlap = reach - length(away);
                    // Coincident centres part along x, lower index to the left.
                    let direction =
                        normalize(away).unwrap_or(if (i as u32) < j { -Vec2::X } else { Vec2::X });
                    push += direction * (overlap * half);
                }
                any |= push != Vec2::ZERO;
                self.work.planned[i] = push;
            }
            if !any {
                break;
            }
            for i in 0..self.slots.len() {
                let push = self.work.planned[i];
                let Some(agent) = &self.slots[i].agent else {
                    continue;
                };
                if push == Vec2::ZERO {
                    continue;
                }
                let from = agent.position;
                let allowed = self.hold_back(from, from + push, agent.params.radius);
                let (reached, hint) = self.slide(surface, agent.hint, from, allowed);
                if let Some(agent) = &mut self.slots[i].agent {
                    agent.position = reached;
                    agent.hint = hint;
                }
            }
        }
    }

    /// Ends the walk of agents that cannot reach their destination because
    /// others with the same destination (or one overlapping it) already
    /// stand there: an agent on the last leg of its path that has been held
    /// up for a while, and that touches such an agent which has arrived (or
    /// is at the destination and nearer it), has arrived where it stands.
    /// The ones that settle become part of the group round the destination,
    /// so the group grows outwards from it.
    /// Without this, agents sent to one spot press and circle round it for
    /// good. Decided for all agents first and then applied, so the order of
    /// the slots does not matter.
    fn settle(&mut self) {
        let mut settling = core::mem::take(&mut self.work.settling);
        settling.clear();
        for i in 0..self.slots.len() {
            let Some(me) = &self.slots[i].agent else {
                continue;
            };
            let last = me.corners.len().checked_sub(1);
            if me.state != AgentState::Moving
                || me.awaiting
                || me.driven.is_some()
                || me.dodge < DODGE_AFTER
                || last != Some(me.next)
                || me.on_link()
            {
                continue;
            }
            let goal = me.corners[me.next].position;
            let mine = (goal - me.position).length_squared_wide();
            let near = self.work.near[i * MAX_NEIGHBOURS..][..MAX_NEIGHBOURS]
                .iter()
                .take_while(|&&j| j != NONE);
            let blocked = near.into_iter().any(|&j| {
                let Some(other) = &self.slots[j as usize].agent else {
                    return false;
                };
                let touch = (me.params.radius + other.params.radius) * Fixed::from_ratio(5, 4);
                let together = me.params.radius + other.params.radius;
                // Where the other is bound: the same spot as this agent's
                // destination, or near enough that both cannot stand there.
                let theirs = match other.state {
                    AgentState::Arrived | AgentState::Moving if other.driven.is_none() => {
                        other.goal
                    }
                    _ => return false,
                };
                // Standing there already, or about to: arrived, or right at
                // the destination and nearer it than this agent. A crowd
                // jammed in a doorway on the way is neither.
                let closer = other.state == AgentState::Arrived || {
                    let gap = (goal - other.position).length_squared_wide();
                    gap <= together.wide_mul(together)
                        && (gap < mine || (gap == mine && j < i as u32))
                };
                (other.position - me.position).length_squared_wide() <= touch.wide_mul(touch)
                    && (theirs - goal).length_squared_wide() <= together.wide_mul(together)
                    && closer
            });
            if blocked {
                settling.push(i as u32);
            }
        }
        for &i in &settling {
            if let Some(agent) = &mut self.slots[i as usize].agent {
                agent.state = AgentState::Arrived;
                agent.rest = agent.position;
                agent.corners.clear();
                agent.next = 0;
                agent.dodge = 0;
                agent.slow_ticks = 0;
            }
        }
        self.work.settling = settling;
    }

    /// A digest of the whole crowd: settings, walls, tick, and every agent's
    /// parameters, motion, path and counters, in slot order. The neighbour
    /// and wall indexes are derived and left out. A path search in progress
    /// is represented by whose it is, the request, and how many nodes it has
    /// expanded: with the same surface those decide the rest of it.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut hash = Fnv::new();
        hash.fixed(self.config.cell_size);
        hash.word(u64::from(self.config.stuck_ticks));
        hash.fixed(self.config.stuck_speed_fraction);
        hash.word(u64::from(self.config.max_repaths_per_step));
        hash.word(u64::from(self.config.path_budget_per_step));
        hash.word(u64::from(self.config.max_path_expansions));
        hash.word(u64::from(self.config.quick_path_expansions));
        hash.word(u64::from(self.config.separation_passes));
        hash.word(self.tick);
        match &self.planning {
            Some((index, generation, query)) => {
                hash.word(1 | u64::from(*index) << 1);
                hash.word(u64::from(*generation) << 32 | u64::from(query.hint));
                hash.vec2(query.from);
                hash.vec2(query.to);
                hash.word(u64::from(query.to_height.is_some()));
                hash.fixed(query.to_height.unwrap_or(Fixed::ZERO));
                hash.word(u64::from(query.from_height.is_some()));
                hash.fixed(query.from_height.unwrap_or(Fixed::ZERO));
                hash.word(
                    u64::from(self.search.is_searching()) << 32 | u64::from(self.search.expanded()),
                );
            }
            None => hash.word(0),
        }
        hash.word(self.obstacles.len() as u64);
        for &(a, b, inflate) in &self.obstacles {
            hash.vec2(a);
            hash.vec2(b);
            hash.word(u64::from(inflate));
        }
        hash.word(self.free.len() as u64);
        for &index in &self.free {
            hash.word(u64::from(index));
        }
        hash.word(self.slots.len() as u64);
        for slot in &self.slots {
            hash.word(u64::from(slot.generation));
            match &slot.agent {
                Some(agent) => {
                    hash.word(1);
                    agent.hash(&mut hash);
                }
                None => hash.word(0),
            }
        }
        hash.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surface::{OpenPlane, PathStep};

    fn dt() -> Fixed {
        Fixed::from_ratio(1, 60)
    }

    /// Two blocks of agents walk through each other. Returns the digest and
    /// the smallest centre distance seen, as a fraction of two radii.
    fn crossing(per_side: i32, ticks: u32) -> (u64, Fixed, Crowd, Vec<AgentId>) {
        let mut crowd = Crowd::new(CrowdConfig::default());
        let mut ids = Vec::new();
        for i in 0..per_side {
            let (row, column) = (i / 5, i % 5);
            let across = Fixed::from_ratio(column * 3 - 6, 2);
            let back = Fixed::from_int(10) + Fixed::from_ratio(row * 3, 2);
            let left = crowd.add_agent(Vec2::new(-back, across), AgentParams::default());
            let right = crowd.add_agent(Vec2::new(back, across), AgentParams::default());
            crowd.set_destination(left, Vec2::new(back, across));
            crowd.set_destination(right, Vec2::new(-back, across));
            ids.push(left);
            ids.push(right);
        }
        let diameter = AgentParams::default().radius * Fixed::from_int(2);
        let mut closest = Fixed::MAX;
        for _ in 0..ticks {
            crowd.step(dt(), &mut OpenPlane);
            for (k, &a) in ids.iter().enumerate() {
                for &b in &ids[k + 1..] {
                    let gap = crowd
                        .position(a)
                        .unwrap()
                        .distance(crowd.position(b).unwrap());
                    closest = closest.min(gap);
                }
            }
        }
        let ratio = closest / diameter;
        (crowd.digest(), ratio, crowd, ids)
    }

    #[test]
    fn two_groups_cross_without_overlapping_and_arrive() {
        let (_, closest, crowd, ids) = crossing(20, 1500);
        assert!(
            closest > Fixed::from_ratio(98, 100),
            "agents came within {closest:?} of two radii"
        );
        let arrived = ids
            .iter()
            .filter(|&&id| crowd.state(id) == Some(AgentState::Arrived))
            .count();
        assert_eq!(arrived, ids.len(), "every agent reaches the far side");
    }

    #[test]
    fn two_runs_have_the_same_digest() {
        let (first, _, _, _) = crossing(15, 400);
        let (second, _, _, _) = crossing(15, 400);
        assert_eq!(first, second);
        let (longer, _, _, _) = crossing(15, 401);
        assert_ne!(first, longer);
    }

    #[test]
    fn an_agent_arrives_and_stops_on_its_target() {
        let mut crowd = Crowd::new(CrowdConfig::default());
        let id = crowd.add_agent(Vec2::ZERO, AgentParams::default());
        let target = Vec2::from_ints(12, 5);
        crowd.set_destination(id, target);
        let mut fastest = Fixed::ZERO;
        for _ in 0..600 {
            crowd.step(dt(), &mut OpenPlane);
            fastest = fastest.max(crowd.velocity(id).unwrap().length());
        }
        assert_eq!(crowd.state(id), Some(AgentState::Arrived));
        assert!(crowd.position(id).unwrap().distance(target) <= Fixed::from_ratio(1, 5));
        assert!(crowd.velocity(id).unwrap().length() < Fixed::from_ratio(1, 20));
        assert!(fastest <= AgentParams::default().max_speed + Fixed::from_ratio(1, 100));
    }

    #[test]
    fn agents_follow_grid_and_mesh_surfaces() {
        use crate::grid::{Cell, Connectivity, Grid};
        use crate::navmesh::{AreaFilter, NavMesh, NavMeshConfig, NavMeshSurface, PolygonInput};
        use crate::surface::GridSurface;
        use renew_fixed::Vec3;

        // A grid with a wall and a gap at the bottom.
        let mut grid = Grid::new(24, 24);
        for y in 0..20 {
            grid.set_blocked(Cell::new(12, y), true);
        }
        let mut surface = GridSurface::new(&grid, Connectivity::Eight);
        let mut crowd = Crowd::new(CrowdConfig::default());
        let start = Vec2::new(Fixed::from_ratio(5, 2), Fixed::from_ratio(5, 2));
        let target = Vec2::new(Fixed::from_ratio(41, 2), Fixed::from_ratio(7, 2));
        let id = crowd.add_agent(start, AgentParams::default());
        crowd.set_destination(id, target);
        for _ in 0..1500 {
            crowd.step(dt(), &mut surface);
            let cell = grid.cell_at(crowd.position(id).unwrap()).unwrap();
            assert!(grid.is_walkable(cell), "the agent stepped into {cell:?}");
        }
        assert_eq!(crowd.state(id), Some(AgentState::Arrived));
        assert!(crowd.position(id).unwrap().distance(target) <= Fixed::from_ratio(1, 5));

        // A destination that is walled off: the agent goes as near as it
        // can and rests there instead of pushing at the wall.
        let mut sealed = Grid::new(12, 6);
        for y in 0..6 {
            sealed.set_blocked(Cell::new(8, y), true);
        }
        let mut surface = GridSurface::new(&sealed, Connectivity::Eight);
        let mut crowd = Crowd::new(CrowdConfig::default());
        let id = crowd.add_agent(
            Vec2::new(Fixed::from_ratio(3, 2), Fixed::from_ratio(5, 2)),
            AgentParams::default(),
        );
        crowd.set_destination(
            id,
            Vec2::new(Fixed::from_ratio(21, 2), Fixed::from_ratio(5, 2)),
        );
        for _ in 0..600 {
            crowd.step(dt(), &mut surface);
        }
        assert_eq!(crowd.state(id), Some(AgentState::Arrived));
        assert_eq!(
            sealed.cell_at(crowd.position(id).unwrap()),
            Some(Cell::new(7, 2))
        );
        assert!(crowd.velocity(id).unwrap().length() < Fixed::from_ratio(1, 20));

        // Two rooms joined only by an off-mesh link.
        let quad = |x0: i32, x1: i32| {
            [
                Vec3::from_ints(x0, 0, 0),
                Vec3::from_ints(x1, 0, 0),
                Vec3::from_ints(x1, 0, 4),
                Vec3::from_ints(x0, 0, 4),
            ]
        };
        let (west, east) = (quad(0, 6), quad(9, 15));
        let rooms = [&west[..], &east[..]].map(|vertices| PolygonInput {
            vertices,
            area: 0,
            region: 0,
        });
        let mut mesh = NavMesh::from_polygons(&rooms, &NavMeshConfig::default()).unwrap();
        mesh.add_link(
            Vec3::from_ints(5, 0, 2),
            Vec3::from_ints(10, 0, 2),
            false,
            0,
            None,
        )
        .unwrap();
        let mut surface = NavMeshSurface::new(&mesh, AreaFilter::new(), Fixed::from_ratio(2, 5));
        let mut crowd = Crowd::new(CrowdConfig::default());
        let mut walls = Vec::new();
        mesh.boundary_segments(&mut walls);
        assert_eq!(walls.len(), 8, "two rooms, four straight walls each");
        for &(a, b) in &walls {
            crowd.add_boundary(a, b);
        }
        let id = crowd.add_agent(Vec2::from_ints(1, 1), AgentParams::default());
        let target = Vec2::from_ints(14, 3);
        crowd.set_destination(id, target);
        let mut crossed_gap = false;
        for _ in 0..1500 {
            crowd.step(dt(), &mut surface);
            let x = crowd.position(id).unwrap().x;
            crossed_gap |= x > Fixed::from_int(7) && x < Fixed::from_int(8);
        }
        assert!(crossed_gap, "the agent used the link");
        assert_eq!(crowd.state(id), Some(AgentState::Arrived));
        assert_eq!(crowd.hint(id), mesh.locate(Vec3::from_ints(14, 0, 3)));
    }

    #[test]
    fn a_flow_field_drives_agents_and_facing_follows_travel() {
        use crate::grid::{Cell, Connectivity, FlowField, Grid};
        use crate::surface::GridSurface;

        let mut grid = Grid::new(16, 16);
        for y in 3..16 {
            grid.set_blocked(Cell::new(8, y), true);
        }
        let goal = Cell::new(14, 12);
        let mut field = FlowField::new();
        field.build(&grid, &[goal], Connectivity::Eight);
        let mut surface = GridSurface::new(&grid, Connectivity::Eight);
        let mut crowd = Crowd::new(CrowdConfig::default());
        let half = Fixed::from_ratio(1, 2);
        let ids: Vec<AgentId> = (0..6)
            .map(|k| {
                let at = Vec2::new(
                    Fixed::from_int(1 + k % 3) + half,
                    Fixed::from_int(11 + k / 3),
                );
                crowd.add_agent(at, AgentParams::default())
            })
            .collect();
        let speed = AgentParams::default().max_speed;
        let mut turned_gradually = false;
        for _ in 0..1200 {
            for &id in &ids {
                let cell = grid.cell_at(crowd.position(id).unwrap()).unwrap();
                crowd.set_desired_velocity(id, field.direction(cell) * speed);
            }
            let before = crowd.facing(ids[0]).unwrap();
            crowd.step(dt(), &mut surface);
            let after = crowd.facing(ids[0]).unwrap();
            let turn = before.dot(after);
            assert!(turn > Fixed::from_ratio(99, 100), "facing jumped: {turn:?}");
            turned_gradually |= before != after;
        }
        assert!(turned_gradually);
        for &id in &ids {
            let cell = grid.cell_at(crowd.position(id).unwrap()).unwrap();
            let gap = (cell.x - goal.x).abs().max((cell.y - goal.y).abs());
            assert!(gap <= 2, "an agent ended {gap} cells from the goal");
        }
    }

    #[test]
    fn the_wall_index_grows_with_a_walls_length_not_its_square() {
        let mut crowd = Crowd::new(CrowdConfig::default());
        // A diagonal 3000 units long on cells of 3: a thousand cells along.
        crowd.add_obstacle(Vec2::from_ints(0, 0), Vec2::from_ints(2100, 2100));
        crowd.add_obstacle(Vec2::from_ints(-40, 7), Vec2::from_ints(40, 9));
        crowd.rebuild_walls();
        assert!(crowd.walls.len() < 4000, "{} entries", crowd.walls.len());
        assert_eq!(crowd.long_walls.len(), 0);
        // Every cell a wall passes through lists it: an agent anywhere along
        // either wall finds it.
        for k in 0..=700 {
            let on_diagonal = Vec2::from_ints(3 * k, 3 * k);
            let mut seen = false;
            crowd.each_obstacle_near(on_diagonal, Fixed::ONE, |a, _| seen |= a == Vec2::ZERO);
            assert!(seen, "the diagonal is not listed near {on_diagonal:?}");
        }
        for x in -40..=40 {
            let y = Fixed::from_int(8) + Fixed::from_ratio(x, 40);
            let mut seen = false;
            crowd.each_obstacle_near(Vec2::new(Fixed::from_int(x), y), Fixed::ONE, |a, _| {
                seen |= a == Vec2::from_ints(-40, 7);
            });
            assert!(seen, "the shallow wall is not listed near x = {x}");
        }

        // A wall as long as the number line is not indexed at all, and still
        // holds an agent back.
        let mut crowd = Crowd::new(CrowdConfig::default());
        crowd.add_obstacle(
            Vec2::new(Fixed::MIN, Fixed::from_int(5)),
            Vec2::new(Fixed::MAX, Fixed::from_int(5)),
        );
        crowd.add_obstacle(
            Vec2::new(Fixed::MIN, Fixed::MIN),
            Vec2::new(Fixed::MAX, Fixed::MAX),
        );
        let id = crowd.add_agent(Vec2::from_ints(2, 0), AgentParams::default());
        crowd.set_destination(id, Vec2::from_ints(2, 20));
        for _ in 0..600 {
            crowd.step(dt(), &mut OpenPlane);
        }
        assert!(crowd.walls.len() < 16);
        assert_eq!(crowd.long_walls.len(), 2);
        assert!(crowd.position(id).unwrap().y < Fixed::from_int(5));
    }

    #[test]
    fn walls_keep_an_agent_out_and_handles_go_stale() {
        let mut crowd = Crowd::new(CrowdConfig::default());
        // A wall across the straight line, with the way round to one side.
        crowd.add_obstacle(Vec2::from_ints(5, -3), Vec2::from_ints(5, 30));
        let id = crowd.add_agent(Vec2::ZERO, AgentParams::default());
        crowd.set_path(
            id,
            &[
                Corner::at(Vec2::from_ints(4, -4)),
                Corner::at(Vec2::from_ints(10, -4)),
                Corner::at(Vec2::from_ints(10, 0)),
            ],
        );
        let radius = AgentParams::default().radius;
        for _ in 0..900 {
            crowd.step(dt(), &mut OpenPlane);
            let p = crowd.position(id).unwrap();
            let (nearest, _) =
                closest_on_segment(p, Vec2::from_ints(5, -3), Vec2::from_ints(5, 30));
            assert!(p.distance(nearest) > radius * Fixed::from_ratio(9, 10));
        }
        assert_eq!(crowd.state(id), Some(AgentState::Arrived));
        assert!(crowd.remove_agent(id));
        assert!(!crowd.remove_agent(id));
        assert_eq!(crowd.position(id), None);
        let again = crowd.add_agent(Vec2::ZERO, AgentParams::default());
        assert_eq!(again.index, id.index);
        assert_ne!(again.generation, id.generation);
    }

    /// A tall wall across a grid with a gap at the bottom, so that a trip
    /// from one side to the other is a long search.
    fn walled_grid() -> crate::grid::Grid {
        use crate::grid::Cell;
        let mut grid = crate::grid::Grid::new(60, 60);
        for y in 0..56 {
            grid.set_blocked(Cell::new(30, y), true);
        }
        grid
    }

    fn centre(x: i32, y: i32) -> Vec2 {
        Vec2::new(
            Fixed::from_int(x) + Fixed::from_ratio(1, 2),
            Fixed::from_int(y) + Fixed::from_ratio(1, 2),
        )
    }

    #[test]
    fn handles_of_agents_that_are_gone_are_refused_everywhere() {
        let mut crowd = Crowd::new(CrowdConfig::default());
        let id = crowd.add_agent(Vec2::ZERO, AgentParams::default());
        let kept = crowd.add_agent(Vec2::from_ints(5, 5), AgentParams::default());
        assert_eq!(crowd.len(), 2);
        assert!(crowd.remove_agent(id));
        assert_eq!(crowd.len(), 1);
        assert!(!crowd.remove_agent(id));
        let target = Vec2::from_ints(3, 3);
        assert!(!crowd.set_destination(id, target));
        assert!(!crowd.set_desired_velocity(id, Vec2::X));
        assert!(!crowd.set_path(id, &[Corner::at(target)]));
        assert!(!crowd.stop(id));
        assert!(!crowd.teleport(id, target));
        assert_eq!(crowd.position(id), None);
        assert_eq!(crowd.preferred_velocity(id), None);
        assert!(crowd.params(id).is_none());
        assert_eq!(crowd.state(id), None);
        assert_eq!(crowd.remaining_path(id), []);
        // The slot is reused, but the old handle stays dead.
        let again = crowd.add_agent(Vec2::ZERO, AgentParams::default());
        assert_eq!(again.index, id.index);
        assert_ne!(again.generation, id.generation);
        assert_eq!(crowd.position(id), None);
        assert!(crowd.position(again).is_some());
        assert!(crowd.position(kept).is_some());
    }

    #[test]
    fn an_agent_given_an_empty_path_is_idle_and_its_state_can_be_read() {
        let mut crowd = Crowd::new(CrowdConfig::default());
        let params = AgentParams {
            max_speed: Fixed::from_int(2),
            ..AgentParams::default()
        };
        let id = crowd.add_agent(Vec2::ZERO, params);
        assert!(crowd.set_path(id, &[Corner::at(Vec2::from_ints(10, 0))]));
        assert_eq!(crowd.state(id), Some(AgentState::Moving));
        assert!(crowd.set_path(id, &[]));
        assert_eq!(crowd.state(id), Some(AgentState::Idle));
        assert_eq!(crowd.params(id).unwrap().max_speed, Fixed::from_int(2));

        assert_eq!(crowd.tick(), 0);
        assert!(crowd.set_desired_velocity(id, Vec2::from_ints(1, 0)));
        crowd.step(dt(), &mut OpenPlane);
        assert_eq!(crowd.tick(), 1);
        // What the agent wants is what it was told, within its speed limit.
        assert_eq!(crowd.preferred_velocity(id), Some(Vec2::from_ints(1, 0)));
    }

    #[test]
    fn an_agent_waiting_for_its_full_search_stands_at_the_end_of_what_it_knows() {
        use crate::grid::Connectivity;
        use crate::surface::GridSurface;
        let grid = walled_grid();
        let mut surface = GridSurface::new(&grid, Connectivity::Eight);
        let config = CrowdConfig {
            path_budget_per_step: 3,
            quick_path_expansions: 3,
            ..CrowdConfig::default()
        };
        let mut crowd = Crowd::new(config);
        // Full searches run one at a time: the second agent waits its turn.
        let first = crowd.add_agent(centre(5, 20), AgentParams::default());
        let second = crowd.add_agent(centre(5, 40), AgentParams::default());
        let (far_first, far_second) = (centre(55, 20), centre(55, 40));
        assert!(crowd.set_destination(first, far_first));
        assert!(crowd.set_destination(second, far_second));
        let mut before = crowd.digest();
        let mut digests_differ = false;
        let mut waited = false;
        for _ in 0..300 {
            crowd.step(dt(), &mut surface);
            let now = crowd.digest();
            digests_differ |= now != before;
            before = now;
            waited |= crowd.state(second) == Some(AgentState::Moving)
                && crowd.remaining_path(second).is_empty();
        }
        assert!(digests_differ);
        assert!(waited, "the second agent should be waiting, not arrived");
        assert_eq!(crowd.destination(second), Some(far_second));
        for _ in 0..9000 {
            crowd.step(dt(), &mut surface);
        }
        assert_eq!(crowd.state(first), Some(AgentState::Arrived));
        assert_eq!(crowd.state(second), Some(AgentState::Arrived));
        assert!(crowd.position(first).unwrap().distance(far_first) < Fixed::ONE);
        assert!(crowd.position(second).unwrap().distance(far_second) < Fixed::ONE);
    }

    #[test]
    fn a_new_order_or_removal_during_a_search_drops_that_search() {
        use crate::grid::Connectivity;
        use crate::surface::GridSurface;
        let grid = walled_grid();
        let mut surface = GridSurface::new(&grid, Connectivity::Eight);
        let config = CrowdConfig {
            path_budget_per_step: 12,
            quick_path_expansions: 8,
            ..CrowdConfig::default()
        };
        let mut crowd = Crowd::new(config);
        let first = crowd.add_agent(centre(5, 30), AgentParams::default());
        crowd.set_destination(first, centre(55, 30));
        for _ in 0..10 {
            crowd.step(dt(), &mut surface);
        }
        let searching = crowd.digest();
        // A new destination for the agent being planned for.
        assert!(crowd.set_destination(first, centre(8, 8)));
        assert_ne!(crowd.digest(), searching);
        for _ in 0..10 {
            crowd.step(dt(), &mut surface);
        }
        // The agent is removed while its search is under way.
        crowd.set_destination(first, centre(55, 31));
        for _ in 0..10 {
            crowd.step(dt(), &mut surface);
        }
        assert!(crowd.remove_agent(first));
        let other = crowd.add_agent(centre(5, 5), AgentParams::default());
        crowd.set_destination(other, centre(6, 6));
        for _ in 0..600 {
            crowd.step(dt(), &mut surface);
        }
        assert_eq!(crowd.state(other), Some(AgentState::Arrived));
    }

    #[test]
    fn the_digest_covers_the_walls() {
        let mut crowd = Crowd::new(CrowdConfig::default());
        crowd.add_agent(Vec2::ZERO, AgentParams::default());
        let bare = crowd.digest();
        crowd.add_obstacle(Vec2::from_ints(3, -2), Vec2::from_ints(3, 2));
        let walled = crowd.digest();
        assert_ne!(walled, bare);
        crowd.clear_obstacles();
        assert_eq!(crowd.digest(), bare);
    }

    /// A flat surface whose searches take a number of calls before they say
    /// anything, as a large mesh's would.
    struct Slow {
        calls: u32,
        delay: u32,
    }

    impl Surface for Slow {
        fn move_along(&mut self, hint: u32, _from: Vec2, to: Vec2) -> (Vec2, u32) {
            (to, hint)
        }

        fn advance_path(
            &mut self,
            query: &PathQuery,
            _budget: u32,
            _scratch: &mut PathScratch,
            out: &mut Vec<Corner>,
        ) -> PathStep {
            out.clear();
            self.calls += 1;
            if self.calls <= self.delay {
                return PathStep {
                    used: 1,
                    outcome: None,
                };
            }
            out.push(Corner::at(query.to));
            PathStep {
                used: 1,
                outcome: Some(PathOutcome::Complete),
            }
        }
    }

    #[test]
    fn a_search_that_is_not_done_in_its_quick_turn_finishes_in_a_later_step() {
        let mut surface = Slow { calls: 0, delay: 5 };
        let mut crowd = Crowd::new(CrowdConfig::default());
        let id = crowd.add_agent(Vec2::ZERO, AgentParams::default());
        let target = Vec2::from_ints(6, 0);
        crowd.set_destination(id, target);
        crowd.step(dt(), &mut surface);
        // No path yet, but the agent is waiting for one, not stuck.
        assert_eq!(crowd.state(id), Some(AgentState::Moving));
        assert_eq!(crowd.remaining_path(id), []);
        for _ in 0..600 {
            crowd.step(dt(), &mut surface);
        }
        assert_eq!(crowd.state(id), Some(AgentState::Arrived));
        assert!(crowd.position(id).unwrap().distance(target) < Fixed::from_ratio(1, 4));
    }

    #[test]
    fn agents_beside_an_empty_slot_are_still_pushed_apart() {
        let mut crowd = Crowd::new(CrowdConfig::default());
        let gone = crowd.add_agent(Vec2::from_ints(20, 20), AgentParams::default());
        let a = crowd.add_agent(Vec2::ZERO, AgentParams::default());
        let b = crowd.add_agent(
            Vec2::new(Fixed::from_ratio(1, 4), Fixed::ZERO),
            AgentParams::default(),
        );
        assert!(crowd.remove_agent(gone));
        let before = crowd
            .position(a)
            .unwrap()
            .distance(crowd.position(b).unwrap());
        for _ in 0..5 {
            crowd.step(dt(), &mut OpenPlane);
        }
        let after = crowd
            .position(a)
            .unwrap()
            .distance(crowd.position(b).unwrap());
        assert!(
            after > before * Fixed::from_int(2),
            "{before:?} -> {after:?}"
        );
    }
}
