//! A time-sliced path service: requests queue up, a fixed budget of node
//! expansions is spent on them each tick, and results are collected later.

use std::collections::BTreeMap;

use renew_fixed::Fixed;

use crate::math::Fnv;
use crate::search::{Graph, Search, SearchStatus};

/// Identifies one path request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PathTicket(pub u32);

/// Where a request stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathStatus {
    /// Waiting for its turn.
    Queued,
    /// Being searched; part of the work is done.
    Searching,
    /// Finished; [`PathService::take`] returns the result.
    Ready,
    /// Never issued, cancelled, or already taken.
    Unknown,
}

/// How a finished request ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathOutcome {
    /// The path reaches the goal.
    Complete,
    /// The per-request expansion limit ran out; the path leads to the
    /// explored node nearest the goal.
    Partial,
    /// The goal cannot be reached; the path leads to the explored node
    /// nearest the goal (possibly only the start).
    NoPath,
}

/// The answer to a path request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathResult {
    /// How the search ended.
    pub outcome: PathOutcome,
    /// Nodes from the start onward; ends at the goal when `Complete`.
    pub nodes: Vec<u32>,
    /// The cost of travelling `nodes`.
    pub cost: Fixed,
    /// The graph version the path was computed under. A result waits to be
    /// collected for as long as the caller likes; compare this with the
    /// graph's present version to tell whether the world has changed since.
    pub version: u64,
}

#[derive(Clone, Copy)]
struct Request {
    ticket: u32,
    start: u32,
    goal: u32,
    priority: i32,
}

/// Queues path requests and works through them a bounded amount per tick.
///
/// Requests are served highest priority first and, within a priority, in the
/// order they were made. One request is searched at a time; when the graph's
/// version changes under a half-finished search, that search starts again so
/// a result never mixes two versions of the world.
pub struct PathService {
    queue: Vec<Request>,
    active: Option<(Request, u64)>,
    search: Search,
    ready: BTreeMap<u32, PathResult>,
    next_ticket: u32,
    max_expansions: u32,
    /// Node lists handed back with [`PathService::recycle`], reused for
    /// later results.
    spare: Vec<Vec<u32>>,
}

impl Default for PathService {
    fn default() -> Self {
        Self::new()
    }
}

impl PathService {
    /// An empty service with no per-request limit.
    #[must_use]
    pub fn new() -> Self {
        Self {
            queue: Vec::new(),
            active: None,
            search: Search::new(),
            ready: BTreeMap::new(),
            next_ticket: 0,
            max_expansions: 0,
            spare: Vec::new(),
        }
    }

    /// Limits how many nodes one request may expand before it is answered
    /// with a partial path. Zero removes the limit.
    pub fn set_max_expansions_per_request(&mut self, limit: u32) {
        self.max_expansions = limit;
    }

    /// Queues a request for a path from `start` to `goal`.
    pub fn request(&mut self, start: u32, goal: u32, priority: i32) -> PathTicket {
        let ticket = self.next_ticket;
        self.next_ticket = self.next_ticket.wrapping_add(1);
        self.queue.push(Request {
            ticket,
            start,
            goal,
            priority,
        });
        PathTicket(ticket)
    }

    /// Withdraws a request, whether queued, in progress or finished. Returns
    /// `false` when the ticket is not known.
    pub fn cancel(&mut self, ticket: PathTicket) -> bool {
        if let Some(position) = self.queue.iter().position(|r| r.ticket == ticket.0) {
            self.queue.remove(position);
            return true;
        }
        if self.active.is_some_and(|(r, _)| r.ticket == ticket.0) {
            self.active = None;
            return true;
        }
        self.ready.remove(&ticket.0).is_some()
    }

    /// Where a request stands.
    #[must_use]
    pub fn status(&self, ticket: PathTicket) -> PathStatus {
        if self.ready.contains_key(&ticket.0) {
            PathStatus::Ready
        } else if self.active.is_some_and(|(r, _)| r.ticket == ticket.0) {
            PathStatus::Searching
        } else if self.queue.iter().any(|r| r.ticket == ticket.0) {
            PathStatus::Queued
        } else {
            PathStatus::Unknown
        }
    }

    /// Requests that are queued or in progress.
    #[must_use]
    pub fn pending(&self) -> usize {
        self.queue.len() + usize::from(self.active.is_some())
    }

    /// Removes and returns a finished result.
    pub fn take(&mut self, ticket: PathTicket) -> Option<PathResult> {
        self.ready.remove(&ticket.0)
    }

    /// Gives a result's node list back for reuse, so that a service whose
    /// results are recycled stops allocating once it has warmed up. At most
    /// sixteen lists are kept.
    pub fn recycle(&mut self, result: PathResult) {
        if self.spare.len() < 16 {
            let mut nodes = result.nodes;
            nodes.clear();
            self.spare.push(nodes);
        }
    }

    /// Spends up to `budget` node expansions on the queue and returns how
    /// many were used.
    ///
    /// `graph_version` is any number that changes when the graph does (for
    /// example `Grid::version`). A search that was started under a different
    /// version is restarted.
    pub fn update<G: Graph>(&mut self, graph: &G, graph_version: u64, budget: u32) -> u32 {
        let mut used = 0;
        while used < budget {
            let (request, version) = if let Some(active) = self.active {
                active
            } else {
                let Some(request) = self.pop_next() else {
                    break;
                };
                self.search.begin(graph, request.start, request.goal);
                self.active = Some((request, graph_version));
                (request, graph_version)
            };
            if version != graph_version {
                self.search.begin(graph, request.start, request.goal);
                self.active = Some((request, graph_version));
            }
            let before = self.search.expanded();
            let mut step = budget - used;
            let mut limited = false;
            if self.max_expansions > 0 {
                let left = self.max_expansions.saturating_sub(before);
                if left <= step {
                    step = left;
                    limited = true;
                }
            }
            let status = self.search.advance(graph, step);
            used += self.search.expanded() - before;
            let outcome = match status {
                SearchStatus::Found => PathOutcome::Complete,
                SearchStatus::NoPath | SearchStatus::Idle => PathOutcome::NoPath,
                SearchStatus::InProgress if limited => PathOutcome::Partial,
                SearchStatus::InProgress => continue,
            };
            let mut nodes = self.spare.pop().unwrap_or_default();
            let cost = if outcome == PathOutcome::Complete {
                self.search.path(&mut nodes).unwrap_or(Fixed::ZERO)
            } else {
                self.search
                    .partial_path(&mut nodes)
                    .and_then(|node| self.search.cost_to(node))
                    .unwrap_or(Fixed::ZERO)
            };
            self.ready.insert(
                request.ticket,
                PathResult {
                    outcome,
                    nodes,
                    cost,
                    version: graph_version,
                },
            );
            self.active = None;
        }
        used
    }

    fn pop_next(&mut self) -> Option<Request> {
        let mut best: Option<usize> = None;
        for (index, request) in self.queue.iter().enumerate() {
            // Strictly greater keeps the earliest request among equals.
            if best.is_none_or(|b| request.priority > self.queue[b].priority) {
                best = Some(index);
            }
        }
        best.map(|index| self.queue.remove(index))
    }

    /// A digest of the queue, the request in progress and the uncollected
    /// results.
    ///
    /// The half-finished search is represented by its request and the number
    /// of nodes it has expanded, which determine its state for a given graph;
    /// the graph itself is digested by its owner.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut hash = Fnv::new();
        hash.word(u64::from(self.next_ticket));
        hash.word(u64::from(self.max_expansions));
        hash.word(self.queue.len() as u64);
        for request in &self.queue {
            hash_request(&mut hash, request);
        }
        if let Some((request, version)) = &self.active {
            hash.word(1);
            hash_request(&mut hash, request);
            hash.word(*version);
            hash.word(u64::from(self.search.expanded()));
        } else {
            hash.word(0);
        }
        hash.word(self.ready.len() as u64);
        for (ticket, result) in &self.ready {
            hash.word(u64::from(*ticket));
            hash.word(result.outcome as u64);
            hash.fixed(result.cost);
            hash.word(result.version);
            hash.word(result.nodes.len() as u64);
            for &node in &result.nodes {
                hash.word(u64::from(node));
            }
        }
        hash.finish()
    }
}

fn hash_request(hash: &mut Fnv, request: &Request) {
    hash.word(u64::from(request.ticket));
    hash.word(u64::from(request.start));
    hash.word(u64::from(request.goal));
    hash.word(u64::from(request.priority.cast_unsigned()));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::grid::{Cell, Connectivity, Grid};

    fn walled() -> Grid {
        let mut grid = Grid::new(32, 32);
        for y in 0..28 {
            grid.set_blocked(Cell::new(16, y), true);
        }
        grid
    }

    #[test]
    fn requests_are_served_over_several_ticks_in_priority_order() {
        let grid = walled();
        let graph = grid.graph(Connectivity::Eight);
        let node = |x, y| grid.node(Cell::new(x, y)).unwrap();
        let mut service = PathService::new();
        let low = service.request(node(0, 0), node(31, 0), 0);
        let high = service.request(node(0, 5), node(31, 5), 9);
        let dropped = service.request(node(0, 9), node(31, 9), 5);
        assert!(service.cancel(dropped));
        assert_eq!(service.status(dropped), PathStatus::Unknown);

        let mut order = Vec::new();
        let mut ticks = 0;
        let mut digests = Vec::new();
        while service.pending() > 0 {
            let used = service.update(&graph, grid.version(), 40);
            assert!(used <= 40);
            ticks += 1;
            digests.push(service.digest());
            for ticket in [low, high] {
                if service.status(ticket) == PathStatus::Ready && !order.contains(&ticket) {
                    order.push(ticket);
                }
            }
            assert!(ticks < 1000);
        }
        assert!(ticks > 2, "the work is spread over ticks, not done at once");
        assert_eq!(order, [high, low]);

        let result = service.take(high).unwrap();
        let mut search = Search::new();
        let mut direct = Vec::new();
        let cost = search.find_path(&graph, node(0, 5), node(31, 5), &mut direct);
        assert_eq!(result.outcome, PathOutcome::Complete);
        assert_eq!(Some(result.cost), cost);
        assert_eq!(result.nodes, direct);
        assert!(service.take(high).is_none());

        // The same requests replayed give the same digests tick for tick.
        let mut again = PathService::new();
        again.request(node(0, 0), node(31, 0), 0);
        again.request(node(0, 5), node(31, 5), 9);
        let third = again.request(node(0, 9), node(31, 9), 5);
        again.cancel(third);
        for digest in digests {
            again.update(&graph, grid.version(), 40);
            assert_eq!(again.digest(), digest);
        }
    }

    #[test]
    fn limits_give_partial_paths_and_changes_restart_the_search() {
        let mut grid = walled();
        let node = |grid: &Grid, x, y| grid.node(Cell::new(x, y)).unwrap();
        let mut service = PathService::new();
        service.set_max_expansions_per_request(20);
        let ticket = service.request(node(&grid, 0, 0), node(&grid, 31, 0), 0);
        service.update(&grid.graph(Connectivity::Eight), grid.version(), 1000);
        let partial = service.take(ticket).unwrap();
        assert_eq!(partial.outcome, PathOutcome::Partial);
        assert_eq!(partial.nodes.first(), Some(&node(&grid, 0, 0)));

        service.set_max_expansions_per_request(0);
        let ticket = service.request(node(&grid, 0, 0), node(&grid, 31, 0), 0);
        service.update(&grid.graph(Connectivity::Eight), grid.version(), 30);
        assert_eq!(service.status(ticket), PathStatus::Searching);
        // Seal the gap: the half-finished search must not report a path
        // through cells that are now blocked.
        grid.stamp_obstacle(Cell::new(16, 28), Cell::new(16, 31));
        service.update(&grid.graph(Connectivity::Eight), grid.version(), 100_000);
        assert_eq!(service.take(ticket).unwrap().outcome, PathOutcome::NoPath);
    }

    #[test]
    fn requests_of_equal_priority_are_served_in_the_order_they_were_made() {
        let grid = walled();
        let graph = grid.graph(Connectivity::Eight);
        let node = |x, y| grid.node(Cell::new(x, y)).unwrap();
        let mut service = PathService::new();
        let first = service.request(node(0, 0), node(2, 0), 4);
        let second = service.request(node(0, 1), node(2, 1), 4);
        service.update(&graph, grid.version(), 4);
        assert_eq!(service.status(first), PathStatus::Ready);
        assert_ne!(service.status(second), PathStatus::Ready);
    }

    #[test]
    fn a_request_can_be_withdrawn_while_it_is_being_searched() {
        let grid = walled();
        let graph = grid.graph(Connectivity::Eight);
        let node = |x, y| grid.node(Cell::new(x, y)).unwrap();
        let mut service = PathService::default();
        let ticket = service.request(node(0, 0), node(31, 0), 0);
        service.update(&graph, grid.version(), 5);
        assert_eq!(service.status(ticket), PathStatus::Searching);
        assert!(service.cancel(ticket));
        assert_eq!(service.status(ticket), PathStatus::Unknown);
        assert_eq!(service.pending(), 0);
        assert!(!service.cancel(ticket));
    }

    #[test]
    fn recycled_lists_are_reused_and_at_most_sixteen_are_kept() {
        let grid = walled();
        let graph = grid.graph(Connectivity::Eight);
        let node = |x, y| grid.node(Cell::new(x, y)).unwrap();
        let mut service = PathService::new();
        let mut results = Vec::new();
        for y in 0..20 {
            let ticket = service.request(node(0, y), node(3, y), 0);
            service.update(&graph, grid.version(), 10_000);
            results.push(service.take(ticket).unwrap());
        }
        for result in results {
            service.recycle(result);
        }
        assert_eq!(service.spare.len(), 16);
        assert!(service.spare.iter().all(Vec::is_empty));
        // A recycled list carries no stale nodes into the next answer.
        let ticket = service.request(node(0, 0), node(2, 0), 0);
        service.update(&graph, grid.version(), 10_000);
        let result = service.take(ticket).unwrap();
        assert_eq!(service.spare.len(), 15);
        assert_eq!(result.nodes.first(), Some(&node(0, 0)));
        assert_eq!(result.nodes.last(), Some(&node(2, 0)));
        assert_eq!(result.nodes.len(), 3);
    }
}
