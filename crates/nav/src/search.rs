//! Graph search: A*, bidirectional Dijkstra and Dijkstra maps.
//!
//! Everything here is generic over [`Graph`]. Ties are broken by node id, so
//! the same graph and the same request always produce the same path.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use renew_fixed::{Fixed, Vec3};

use crate::NONE;
use crate::math::Fnv;

/// A directed graph with non-negative edge costs and dense node ids.
pub trait Graph {
    /// The number of nodes; valid ids are `0..node_count()`.
    fn node_count(&self) -> usize;

    /// Calls `visit(to, cost)` for every edge leaving `node`, in an order that
    /// depends only on the graph.
    fn neighbours(&self, node: u32, visit: &mut impl FnMut(u32, Fixed));

    /// A lower bound on the cost of travelling from `from` to `to`. The
    /// default, zero, turns A* into Dijkstra's algorithm.
    fn heuristic(&self, from: u32, to: u32) -> Fixed {
        let _ = (from, to);
        Fixed::ZERO
    }
}

/// A graph that can also enumerate the edges arriving at a node.
pub trait ReverseGraph: Graph {
    /// Calls `visit(from, cost)` for every edge `from -> node`, with the cost
    /// of travelling that edge forwards.
    fn predecessors(&self, node: u32, visit: &mut impl FnMut(u32, Fixed));
}

/// Where a [`Search`] stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchStatus {
    /// No search has been started.
    Idle,
    /// Started and not finished; call [`Search::advance`] again.
    InProgress,
    /// The goal was reached; [`Search::path`] returns the route.
    Found,
    /// Every reachable node was explored without reaching the goal.
    NoPath,
}

type HeapEntry = Reverse<(Fixed, Fixed, u32)>;

/// Per-direction bookkeeping, stamped by generation so starting a new search
/// does not clear it.
#[derive(Default)]
struct Side {
    cost: Vec<Fixed>,
    parent: Vec<u32>,
    stamp: Vec<u32>,
    closed: Vec<u32>,
    heap: BinaryHeap<HeapEntry>,
}

impl Side {
    fn prepare(&mut self, nodes: usize) {
        if self.cost.len() < nodes {
            self.cost.resize(nodes, Fixed::MAX);
            self.parent.resize(nodes, NONE);
            self.stamp.resize(nodes, 0);
            self.closed.resize(nodes, 0);
        }
        self.heap.clear();
    }

    fn reset_stamps(&mut self) {
        self.stamp.fill(0);
        self.closed.fill(0);
    }

    fn known(&self, node: u32, generation: u32) -> Option<Fixed> {
        (self.stamp[node as usize] == generation).then(|| self.cost[node as usize])
    }

    fn set(&mut self, node: u32, generation: u32, cost: Fixed, parent: u32) {
        let i = node as usize;
        self.cost[i] = cost;
        self.parent[i] = parent;
        self.stamp[i] = generation;
        self.closed[i] = 0;
    }
}

/// Reusable A* state.
///
/// One `Search` serves any number of requests one after another; its buffers
/// grow to the largest graph seen and are then reused, so a steady stream of
/// path requests does not allocate. The open set is a binary heap ordered by
/// `(f, h, node id)`: the lowest total estimate first, then the node nearest
/// the goal, then the lowest id.
pub struct Search {
    forward: Side,
    backward: Side,
    generation: u32,
    start: u32,
    goal: u32,
    status: SearchStatus,
    expanded: u32,
    best_node: u32,
    best_estimate: Fixed,
    meet: u32,
    /// Working storage lent to mesh queries, so they reuse it from one
    /// query to the next instead of allocating.
    pub(crate) entries: EntryTable,
    pub(crate) corridor: Vec<u32>,
    pub(crate) portals: Vec<(Vec3, Vec3, u32)>,
}

/// A per-node record of the best cost offered and the point it came with,
/// cleared in constant time by moving to a new generation.
#[derive(Default)]
pub(crate) struct EntryTable {
    best: Vec<(Fixed, Vec3)>,
    stamp: Vec<u32>,
    generation: u32,
}

impl EntryTable {
    /// Forgets every record and makes room for `nodes` of them.
    pub(crate) fn reset(&mut self, nodes: usize) {
        if self.best.len() < nodes {
            self.best.resize(nodes, (Fixed::MAX, Vec3::ZERO));
            self.stamp.resize(nodes, 0);
        }
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.stamp.fill(0);
            self.generation = 1;
        }
    }

    /// The record of `node`: `Fixed::MAX` and the origin when it has none.
    pub(crate) fn get(&self, node: u32) -> (Fixed, Vec3) {
        match self.stamp.get(node as usize) {
            Some(&stamp) if stamp == self.generation => self.best[node as usize],
            _ => (Fixed::MAX, Vec3::ZERO),
        }
    }

    pub(crate) fn set(&mut self, node: u32, cost: Fixed, point: Vec3) {
        if let Some(stamp) = self.stamp.get_mut(node as usize) {
            *stamp = self.generation;
            self.best[node as usize] = (cost, point);
        }
    }
}

impl Default for Search {
    fn default() -> Self {
        Self::new()
    }
}

impl Search {
    /// An empty search with no buffers allocated yet.
    #[must_use]
    pub fn new() -> Self {
        Self {
            forward: Side::default(),
            backward: Side::default(),
            generation: 0,
            start: NONE,
            goal: NONE,
            status: SearchStatus::Idle,
            expanded: 0,
            best_node: NONE,
            best_estimate: Fixed::MAX,
            meet: NONE,
            entries: EntryTable::default(),
            corridor: Vec::new(),
            portals: Vec::new(),
        }
    }

    fn next_generation(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.forward.reset_stamps();
            self.backward.reset_stamps();
            self.generation = 1;
        }
    }

    /// Finds the cheapest path from `start` to `goal`.
    ///
    /// On success `out` holds the nodes from `start` to `goal` inclusive and
    /// the path cost is returned. `None` when there is no path or an id is out
    /// of range; `out` is then empty.
    pub fn find_path<G: Graph>(
        &mut self,
        graph: &G,
        start: u32,
        goal: u32,
        out: &mut Vec<u32>,
    ) -> Option<Fixed> {
        self.begin(graph, start, goal);
        while self.advance(graph, u32::MAX) == SearchStatus::InProgress {}
        self.path(out)
    }

    /// Starts an incremental search; drive it with [`Search::advance`].
    pub fn begin<G: Graph>(&mut self, graph: &G, start: u32, goal: u32) {
        let nodes = graph.node_count();
        self.forward.prepare(nodes);
        self.next_generation();
        self.start = start;
        self.goal = goal;
        self.expanded = 0;
        self.meet = NONE;
        self.best_node = NONE;
        self.best_estimate = Fixed::MAX;
        if (start as usize) >= nodes || (goal as usize) >= nodes {
            self.status = SearchStatus::NoPath;
            return;
        }
        let estimate = graph.heuristic(start, goal);
        self.forward.set(start, self.generation, Fixed::ZERO, NONE);
        self.forward.heap.push(Reverse((estimate, estimate, start)));
        self.best_node = start;
        self.best_estimate = estimate;
        self.status = SearchStatus::InProgress;
    }

    /// Expands at most `budget` nodes and reports where the search stands.
    pub fn advance<G: Graph>(&mut self, graph: &G, budget: u32) -> SearchStatus {
        if self.status != SearchStatus::InProgress {
            return self.status;
        }
        let generation = self.generation;
        let goal = self.goal;
        let mut remaining = budget;
        while remaining > 0 {
            let Some(Reverse((total, estimate, node))) = self.forward.heap.pop() else {
                self.status = SearchStatus::NoPath;
                return self.status;
            };
            let index = node as usize;
            if self.forward.closed[index] == generation
                || total - estimate > self.forward.cost[index]
            {
                continue;
            }
            if node == goal {
                self.status = SearchStatus::Found;
                return self.status;
            }
            self.forward.closed[index] = generation;
            self.expanded = self.expanded.saturating_add(1);
            remaining -= 1;
            let base = self.forward.cost[index];
            let side = &mut self.forward;
            let best_node = &mut self.best_node;
            let best_estimate = &mut self.best_estimate;
            graph.neighbours(node, &mut |to, cost| {
                let Some(slot) = side.stamp.get(to as usize) else {
                    return;
                };
                let candidate = base + cost;
                if *slot == generation && side.cost[to as usize] <= candidate {
                    return;
                }
                side.set(to, generation, candidate, node);
                let estimate = graph.heuristic(to, goal);
                if estimate < *best_estimate {
                    *best_estimate = estimate;
                    *best_node = to;
                }
                side.heap
                    .push(Reverse((candidate + estimate, estimate, to)));
            });
        }
        self.status
    }

    /// Where the search stands.
    #[must_use]
    pub fn status(&self) -> SearchStatus {
        self.status
    }

    /// Nodes expanded since the search began.
    #[must_use]
    pub fn expanded(&self) -> u32 {
        self.expanded
    }

    /// The found path, `start` to `goal` inclusive, and its cost. `None`
    /// unless the status is [`SearchStatus::Found`]; `out` is cleared either
    /// way.
    pub fn path(&self, out: &mut Vec<u32>) -> Option<Fixed> {
        out.clear();
        if self.status != SearchStatus::Found {
            return None;
        }
        self.walk_back(self.goal, |node| out.push(node));
        out.reverse();
        Some(self.forward.cost[self.goal as usize])
    }

    /// The path to the explored node closest to the goal by the heuristic,
    /// for when the goal itself was not reached. Returns that node.
    pub fn partial_path(&self, out: &mut Vec<u32>) -> Option<u32> {
        out.clear();
        if self.best_node == NONE || self.status == SearchStatus::Idle {
            return None;
        }
        self.walk_back(self.best_node, |node| out.push(node));
        out.reverse();
        Some(self.best_node)
    }

    /// Calls `visit` for every node the current search has reached (given a
    /// cost), in ascending id order. After a search that ended in
    /// [`SearchStatus::NoPath`] these are exactly the nodes reachable from
    /// the start.
    pub fn reached(&self, mut visit: impl FnMut(u32)) {
        if self.status == SearchStatus::Idle {
            return;
        }
        for (node, &stamp) in self.forward.stamp.iter().enumerate() {
            if stamp == self.generation {
                visit(node as u32);
            }
        }
    }

    /// The path from the start to any node the current search reached, and
    /// its cost. The path is the best found so far, and the best there is
    /// once the search has finished.
    pub fn path_to(&self, node: u32, out: &mut Vec<u32>) -> Option<Fixed> {
        out.clear();
        if self.status == SearchStatus::Idle {
            return None;
        }
        let cost = self.cost_to(node)?;
        self.walk_back(node, |n| out.push(n));
        out.reverse();
        Some(cost)
    }

    /// The cost of reaching `node` in the current search, if it was reached.
    pub(crate) fn cost_to(&self, node: u32) -> Option<Fixed> {
        if (node as usize) < self.forward.stamp.len() {
            self.forward.known(node, self.generation)
        } else {
            None
        }
    }

    /// Visits the found path backwards, goal first.
    pub(crate) fn walk_back(&self, from: u32, mut visit: impl FnMut(u32)) {
        let mut node = from;
        // The parent chain is a tree rooted at the start; the bound only
        // guards against a corrupted chain.
        let mut guard = self.forward.parent.len() + 1;
        while node != NONE && guard > 0 {
            visit(node);
            node = self.forward.parent[node as usize];
            guard -= 1;
        }
    }

    /// Finds the cheapest path by searching from both ends at once.
    ///
    /// Bidirectional Dijkstra: it ignores the heuristic, and pays on graphs
    /// that have no useful one (a road network with per-area costs), where
    /// two small frontiers explore fewer nodes than one large one. The result
    /// has the same cost as [`Search::find_path`].
    pub fn find_path_bidirectional<G: ReverseGraph>(
        &mut self,
        graph: &G,
        start: u32,
        goal: u32,
        out: &mut Vec<u32>,
    ) -> Option<Fixed> {
        out.clear();
        let nodes = graph.node_count();
        self.forward.prepare(nodes);
        self.backward.prepare(nodes);
        self.next_generation();
        self.status = SearchStatus::NoPath;
        self.start = start;
        self.goal = goal;
        self.expanded = 0;
        self.best_node = NONE;
        self.meet = NONE;
        if (start as usize) >= nodes || (goal as usize) >= nodes {
            return None;
        }
        let generation = self.generation;
        self.forward.set(start, generation, Fixed::ZERO, NONE);
        self.backward.set(goal, generation, Fixed::ZERO, NONE);
        self.forward
            .heap
            .push(Reverse((Fixed::ZERO, Fixed::ZERO, start)));
        self.backward
            .heap
            .push(Reverse((Fixed::ZERO, Fixed::ZERO, goal)));
        let mut best = if start == goal {
            self.meet = start;
            Fixed::ZERO
        } else {
            Fixed::MAX
        };
        while let (Some(Reverse((front, _, _))), Some(Reverse((back, _, _)))) =
            (self.forward.heap.peek(), self.backward.heap.peek())
        {
            let (front, back) = (*front, *back);
            if self.meet != NONE && front + back >= best {
                break;
            }
            let forwards = front <= back;
            let (side, other) = if forwards {
                (&mut self.forward, &self.backward)
            } else {
                (&mut self.backward, &self.forward)
            };
            let Some(Reverse((distance, _, node))) = side.heap.pop() else {
                break;
            };
            if side.closed[node as usize] == generation || distance > side.cost[node as usize] {
                continue;
            }
            side.closed[node as usize] = generation;
            self.expanded = self.expanded.saturating_add(1);
            let meet = &mut self.meet;
            let mut relax = |to: u32, cost: Fixed| {
                if (to as usize) >= nodes {
                    return;
                }
                let candidate = distance + cost;
                if side.known(to, generation).is_none_or(|old| candidate < old) {
                    side.set(to, generation, candidate, node);
                    side.heap.push(Reverse((candidate, Fixed::ZERO, to)));
                    if let Some(rest) = other.known(to, generation) {
                        let through = candidate + rest;
                        if through < best || (through == best && to < *meet) {
                            best = through;
                            *meet = to;
                        }
                    }
                }
            };
            if forwards {
                graph.neighbours(node, &mut relax);
            } else {
                graph.predecessors(node, &mut relax);
            }
        }
        if self.meet == NONE {
            return None;
        }
        self.walk_back(self.meet, |node| out.push(node));
        out.reverse();
        let mut node = self.backward.parent[self.meet as usize];
        let mut guard = nodes + 1;
        while node != NONE && guard > 0 {
            out.push(node);
            node = self.backward.parent[node as usize];
            guard -= 1;
        }
        Some(best)
    }
}

/// A Dijkstra map: for every node, the cost of reaching the nearest goal and
/// the next node on the way there.
///
/// Built once and shared by every agent heading for the same goal set, which
/// then routes in constant time per step.
#[derive(Default)]
pub struct DistanceField {
    distance: Vec<Fixed>,
    next: Vec<u32>,
    heap: BinaryHeap<Reverse<(Fixed, u32)>>,
}

impl DistanceField {
    /// An empty field.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Recomputes the field toward `goals`, reusing the buffers.
    ///
    /// Nodes further than `max_cost` from every goal are left unreachable,
    /// which bounds the work when only a neighbourhood matters. Following the
    /// hops from any reachable node always ends at a goal, also across edges
    /// of zero cost.
    pub fn build<G: ReverseGraph>(&mut self, graph: &G, goals: &[u32], max_cost: Option<Fixed>) {
        let nodes = graph.node_count();
        self.distance.clear();
        self.distance.resize(nodes, Fixed::MAX);
        self.next.clear();
        self.next.resize(nodes, NONE);
        self.heap.clear();
        for &goal in goals {
            if (goal as usize) < nodes && self.distance[goal as usize] != Fixed::ZERO {
                self.distance[goal as usize] = Fixed::ZERO;
                self.heap.push(Reverse((Fixed::ZERO, goal)));
            }
        }
        while let Some(Reverse((distance, node))) = self.heap.pop() {
            if distance > self.distance[node as usize] {
                continue;
            }
            let field = &mut self.distance;
            let next = &mut self.next;
            let heap = &mut self.heap;
            graph.predecessors(node, &mut |from, cost| {
                let Some(&old) = field.get(from as usize) else {
                    return;
                };
                let candidate = distance + cost;
                if max_cost.is_some_and(|limit| candidate > limit) {
                    return;
                }
                // Strict improvement only. A node is repointed just when a
                // cheaper way is found, never at an equal one: with edges of
                // zero cost an equal neighbour need not be nearer the goal,
                // and two nodes could end up pointing at each other. Nodes
                // settle in (distance, id) order, so the hop chosen among
                // equals is still fixed by the graph alone.
                if candidate < old {
                    field[from as usize] = candidate;
                    next[from as usize] = node;
                    heap.push(Reverse((candidate, from)));
                }
            });
        }
    }

    /// The cost from `node` to the nearest goal, or `None` when unreachable.
    #[must_use]
    pub fn distance(&self, node: u32) -> Option<Fixed> {
        self.distance
            .get(node as usize)
            .copied()
            .filter(|&d| d != Fixed::MAX)
    }

    /// The neighbour to step to from `node`; `None` at a goal and where no
    /// goal is reachable.
    #[must_use]
    pub fn next_hop(&self, node: u32) -> Option<u32> {
        self.next.get(node as usize).copied().filter(|&n| n != NONE)
    }

    /// The number of nodes the field covers.
    #[must_use]
    pub fn node_count(&self) -> usize {
        self.distance.len()
    }

    /// A digest of every distance and next hop. A field routes agents and
    /// cannot be told from the graph alone once the graph has moved on, so
    /// it is state in its own right.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut hash = Fnv::new();
        hash.word(self.distance.len() as u64);
        for (&distance, &next) in self.distance.iter().zip(&self.next) {
            hash.fixed(distance);
            hash.word(u64::from(next));
        }
        hash.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A weighted edge list. Edges may name nodes beyond `nodes`, as a graph
    /// whose data has gone stale would.
    struct Edges {
        nodes: usize,
        list: Vec<(u32, u32, i32)>,
    }

    impl Graph for Edges {
        fn node_count(&self) -> usize {
            self.nodes
        }

        fn neighbours(&self, node: u32, visit: &mut impl FnMut(u32, Fixed)) {
            for &(from, to, cost) in &self.list {
                if from == node {
                    visit(to, Fixed::from_int(cost));
                }
            }
        }
    }

    impl ReverseGraph for Edges {
        fn predecessors(&self, node: u32, visit: &mut impl FnMut(u32, Fixed)) {
            for &(from, to, cost) in &self.list {
                if to == node {
                    visit(from, Fixed::from_int(cost));
                }
            }
        }
    }

    /// Reaching 1 directly costs 10; going through 2 costs 2, so the direct
    /// entry left in the queue goes stale.
    fn diamond() -> Edges {
        Edges {
            nodes: 4,
            list: vec![(0, 1, 10), (0, 2, 1), (2, 1, 1), (1, 3, 1)],
        }
    }

    #[test]
    fn a_graph_without_a_heuristic_is_searched_exhaustively_for_the_cheapest_path() {
        let graph = diamond();
        let mut search = Search::new();
        let mut path = Vec::new();
        assert_eq!(
            search.find_path(&graph, 0, 3, &mut path),
            Some(Fixed::from_int(3))
        );
        assert_eq!(path, [0, 2, 1, 3]);
        assert_eq!(search.status(), SearchStatus::Found);
    }

    #[test]
    fn edges_to_nodes_that_do_not_exist_are_ignored() {
        let mut graph = diamond();
        graph.list.push((0, 99, 1));
        graph.list.push((99, 1, 1));
        let mut search = Search::new();
        let mut path = Vec::new();
        assert_eq!(
            search.find_path(&graph, 0, 3, &mut path),
            Some(Fixed::from_int(3))
        );
        assert_eq!(path, [0, 2, 1, 3]);
        assert_eq!(
            search.find_path_bidirectional(&graph, 0, 3, &mut path),
            Some(Fixed::from_int(3))
        );
        assert_eq!(path, [0, 2, 1, 3]);
        let mut field = DistanceField::new();
        field.build(&graph, &[3], None);
        assert_eq!(field.distance(0), Some(Fixed::from_int(3)));
        assert_eq!(field.next_hop(0), Some(2));
        assert_eq!(field.node_count(), 4);
    }

    #[test]
    fn a_bidirectional_search_reports_no_path_for_unknown_or_cut_off_nodes() {
        let graph = diamond();
        let mut search = Search::new();
        let mut path = vec![7];
        assert_eq!(
            search.find_path_bidirectional(&graph, 9, 3, &mut path),
            None
        );
        assert_eq!(path, []);
        assert_eq!(
            search.find_path_bidirectional(&graph, 0, 9, &mut path),
            None
        );
        assert_eq!(search.status(), SearchStatus::NoPath);
        // Nothing leaves node 3.
        assert_eq!(
            search.find_path_bidirectional(&graph, 3, 0, &mut path),
            None
        );
        assert_eq!(path, []);
        assert_eq!(
            search.find_path_bidirectional(&graph, 2, 2, &mut path),
            Some(Fixed::ZERO)
        );
        assert_eq!(path, [2]);
    }

    #[test]
    fn a_bidirectional_search_passes_over_stale_queue_entries() {
        // Node 1 is first reached at 10, then at 2; the dearer entry stays in
        // the queue and must be skipped when it comes up.
        let graph = Edges {
            nodes: 5,
            list: vec![(0, 1, 10), (0, 2, 1), (2, 1, 1), (1, 3, 20), (3, 4, 20)],
        };
        let mut search = Search::new();
        let mut path = Vec::new();
        assert_eq!(
            search.find_path_bidirectional(&graph, 0, 4, &mut path),
            Some(Fixed::from_int(42))
        );
        assert_eq!(path, [0, 2, 1, 3, 4]);
        assert_eq!(
            search.find_path(&graph, 0, 4, &mut path),
            Some(Fixed::from_int(42))
        );
    }

    #[test]
    fn a_search_that_has_not_started_has_nothing_to_report() {
        let search = Search::new();
        let mut out = vec![1, 2];
        assert_eq!(search.path(&mut out), None);
        assert_eq!(out, []);
        assert_eq!(search.partial_path(&mut out), None);
        assert_eq!(search.path_to(0, &mut out), None);
        let mut visited = 0;
        search.reached(|_| visited += 1);
        assert_eq!(visited, 0);
        assert_eq!(search.status(), SearchStatus::Idle);
        assert_eq!(search.expanded(), 0);
    }

    #[test]
    fn a_distance_field_keeps_the_cheapest_way_to_a_node_reached_twice() {
        let graph = diamond();
        let mut field = DistanceField::new();
        field.build(&graph, &[1], None);
        assert_eq!(field.distance(0), Some(Fixed::from_int(2)));
        assert_eq!(field.next_hop(0), Some(2));
        assert_eq!(field.next_hop(1), None);
        assert_eq!(field.distance(3), None);
        // A bound drops everything beyond it.
        field.build(&graph, &[1], Some(Fixed::ONE));
        assert_eq!(field.distance(2), Some(Fixed::ONE));
        assert_eq!(field.distance(0), None);
    }

    #[test]
    fn a_distance_field_digest_follows_its_contents() {
        let graph = diamond();
        let mut field = DistanceField::new();
        field.build(&graph, &[1], None);
        let first = field.digest();
        let mut same = DistanceField::new();
        same.build(&graph, &[1], None);
        assert_eq!(same.digest(), first);
        same.build(&graph, &[3], None);
        assert_ne!(same.digest(), first);
    }

    #[test]
    fn a_search_still_answers_after_its_generation_counter_wraps() {
        let graph = diamond();
        let mut path = Vec::new();
        let mut fresh = Search::new();
        let expected = fresh.find_path(&graph, 0, 3, &mut path);
        let expected_path = path.clone();
        for bidirectional in [false, true] {
            let mut search = Search::new();
            search.find_path(&graph, 0, 1, &mut path);
            search.generation = u32::MAX;
            let cost = if bidirectional {
                search.find_path_bidirectional(&graph, 0, 3, &mut path)
            } else {
                search.find_path(&graph, 0, 3, &mut path)
            };
            assert_eq!(search.generation, 1);
            assert_eq!(cost, expected);
            assert_eq!(path, expected_path);
        }
    }

    #[test]
    fn the_entry_table_forgets_between_resets_and_ignores_unknown_nodes() {
        let mut table = EntryTable::default();
        table.reset(3);
        table.set(1, Fixed::from_int(5), Vec3::from_ints(1, 2, 3));
        table.set(40, Fixed::ONE, Vec3::ZERO);
        assert_eq!(table.get(1), (Fixed::from_int(5), Vec3::from_ints(1, 2, 3)));
        assert_eq!(table.get(40), (Fixed::MAX, Vec3::ZERO));
        assert_eq!(table.get(2), (Fixed::MAX, Vec3::ZERO));
        table.reset(3);
        assert_eq!(table.get(1), (Fixed::MAX, Vec3::ZERO));
        // After the counter wraps, an entry from long ago is still forgotten.
        table.set(1, Fixed::ONE, Vec3::ZERO);
        table.generation = u32::MAX;
        table.reset(3);
        assert_eq!(table.generation, 1);
        assert_eq!(table.get(1), (Fixed::MAX, Vec3::ZERO));
    }
}
