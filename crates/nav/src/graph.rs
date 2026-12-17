//! Waypoint graphs and precomputed next-hop routing tables.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use renew_fixed::{Fixed, Vec3};

use crate::math::Fnv;
use crate::search::{Graph, ReverseGraph, Search};
use crate::{NONE, NavError};

/// The number of distinct areas a waypoint can belong to.
pub const WAYPOINT_AREAS: usize = 64;

struct Waypoint {
    position: Vec3,
    area: u8,
    out: Vec<u32>,
    inward: Vec<u32>,
}

struct Edge {
    from: u32,
    to: u32,
    cost: Fixed,
    enabled: bool,
}

/// A graph of positioned nodes joined by weighted, directed edges.
///
/// Edges can be switched off and on at runtime (a drawbridge, a locked
/// door). Every node belongs to an area, and each area has a cost multiplier
/// applied to edges that enter its nodes, so a road class can be made
/// attractive or as good as closed without touching the edges.
pub struct WaypointGraph {
    nodes: Vec<Waypoint>,
    edges: Vec<Edge>,
    area_cost: [Fixed; WAYPOINT_AREAS],
    min_area_cost: Fixed,
    /// True while every edge costs at least its straight-line length, which
    /// is what lets straight-line distance guide the search.
    metric: bool,
    version: u64,
}

impl Default for WaypointGraph {
    fn default() -> Self {
        Self::new()
    }
}

impl WaypointGraph {
    /// An empty graph with every area at cost 1.
    #[must_use]
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            area_cost: [Fixed::ONE; WAYPOINT_AREAS],
            min_area_cost: Fixed::ONE,
            metric: true,
            version: 0,
        }
    }

    /// Adds a node and returns its id. `area` is taken modulo
    /// [`WAYPOINT_AREAS`].
    pub fn add_node(&mut self, position: Vec3, area: u8) -> u32 {
        let id = self.nodes.len() as u32;
        self.nodes.push(Waypoint {
            position,
            area: area % WAYPOINT_AREAS as u8,
            out: Vec::new(),
            inward: Vec::new(),
        });
        self.version += 1;
        id
    }

    /// Adds a directed edge and returns its id. `cost` of `None` uses the
    /// straight-line distance between the nodes; a negative cost is treated
    /// as zero.
    ///
    /// # Errors
    ///
    /// [`NavError::IndexOutOfRange`] when either node does not exist.
    pub fn add_edge(&mut self, from: u32, to: u32, cost: Option<Fixed>) -> Result<u32, NavError> {
        let (Some(a), Some(b)) = (self.position(from), self.position(to)) else {
            return Err(NavError::IndexOutOfRange);
        };
        let length = a.distance(b);
        let cost = cost.map_or(length, |c| c.max(Fixed::ZERO));
        if cost < length {
            self.metric = false;
        }
        let id = self.edges.len() as u32;
        self.edges.push(Edge {
            from,
            to,
            cost,
            enabled: true,
        });
        self.nodes[from as usize].out.push(id);
        self.nodes[to as usize].inward.push(id);
        self.version += 1;
        Ok(id)
    }

    /// Adds an edge in each direction and returns both ids.
    ///
    /// # Errors
    ///
    /// [`NavError::IndexOutOfRange`] when either node does not exist.
    pub fn add_edge_pair(
        &mut self,
        a: u32,
        b: u32,
        cost: Option<Fixed>,
    ) -> Result<(u32, u32), NavError> {
        Ok((self.add_edge(a, b, cost)?, self.add_edge(b, a, cost)?))
    }

    /// Switches an edge on or off. A disabled edge does not exist as far as
    /// searches and tables are concerned.
    pub fn set_edge_enabled(&mut self, edge: u32, enabled: bool) {
        if let Some(e) = self.edges.get_mut(edge as usize)
            && e.enabled != enabled
        {
            e.enabled = enabled;
            self.version += 1;
        }
    }

    /// Whether an edge exists and is switched on.
    #[must_use]
    pub fn edge_enabled(&self, edge: u32) -> bool {
        self.edges.get(edge as usize).is_some_and(|e| e.enabled)
    }

    /// The `(from, to)` nodes of an edge.
    #[must_use]
    pub fn edge_nodes(&self, edge: u32) -> Option<(u32, u32)> {
        self.edges.get(edge as usize).map(|e| (e.from, e.to))
    }

    /// Sets the cost multiplier of an area (negative values become zero).
    /// It applies to every edge that enters a node of that area.
    pub fn set_area_cost(&mut self, area: u8, multiplier: Fixed) {
        let slot = &mut self.area_cost[area as usize % WAYPOINT_AREAS];
        let multiplier = multiplier.max(Fixed::ZERO);
        if *slot != multiplier {
            *slot = multiplier;
            self.min_area_cost = self.area_cost.iter().copied().fold(Fixed::MAX, Fixed::min);
            self.version += 1;
        }
    }

    /// The cost multiplier of an area.
    #[must_use]
    pub fn area_cost(&self, area: u8) -> Fixed {
        self.area_cost[area as usize % WAYPOINT_AREAS]
    }

    /// A node's position.
    #[must_use]
    pub fn position(&self, node: u32) -> Option<Vec3> {
        self.nodes.get(node as usize).map(|n| n.position)
    }

    /// A node's area.
    #[must_use]
    pub fn area(&self, node: u32) -> Option<u8> {
        self.nodes.get(node as usize).map(|n| n.area)
    }

    /// The number of edges, enabled or not.
    #[must_use]
    pub fn edge_count(&self) -> usize {
        self.edges.len()
    }

    /// The node closest to `point` in a straight line; the lowest id among
    /// equals. `None` for an empty graph.
    #[must_use]
    pub fn nearest_node(&self, point: Vec3) -> Option<u32> {
        let mut best = None;
        for (id, node) in self.nodes.iter().enumerate() {
            let key = (node.position - point).length_squared_wide();
            if best.is_none_or(|(k, _)| key < k) {
                best = Some((key, id as u32));
            }
        }
        best.map(|(_, id)| id)
    }

    /// Finds the cheapest route between two nodes; see
    /// [`Search::find_path`].
    pub fn find_path(
        &self,
        search: &mut Search,
        from: u32,
        to: u32,
        out: &mut Vec<u32>,
    ) -> Option<Fixed> {
        search.find_path(self, from, to, out)
    }

    /// A counter that advances whenever nodes, edges, edge states or area
    /// costs change. Tables built under an older version are stale.
    #[must_use]
    pub fn version(&self) -> u64 {
        self.version
    }

    /// A digest of the nodes, edges, edge states and area costs.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut hash = Fnv::new();
        hash.word(self.nodes.len() as u64);
        for node in &self.nodes {
            hash.vec3(node.position);
            hash.word(u64::from(node.area));
        }
        hash.word(self.edges.len() as u64);
        for edge in &self.edges {
            hash.word(u64::from(edge.from) << 32 | u64::from(edge.to));
            hash.fixed(edge.cost);
            hash.word(u64::from(edge.enabled));
        }
        for &cost in &self.area_cost {
            hash.fixed(cost);
        }
        hash.finish()
    }

    fn edge_cost(&self, edge: &Edge) -> Fixed {
        edge.cost * self.area_cost[self.nodes[edge.to as usize].area as usize]
    }
}

impl Graph for WaypointGraph {
    fn node_count(&self) -> usize {
        self.nodes.len()
    }

    fn neighbours(&self, node: u32, visit: &mut impl FnMut(u32, Fixed)) {
        let Some(waypoint) = self.nodes.get(node as usize) else {
            return;
        };
        for &id in &waypoint.out {
            let edge = &self.edges[id as usize];
            if edge.enabled {
                visit(edge.to, self.edge_cost(edge));
            }
        }
    }

    fn heuristic(&self, from: u32, to: u32) -> Fixed {
        if !self.metric || self.min_area_cost == Fixed::ZERO {
            return Fixed::ZERO;
        }
        match (self.position(from), self.position(to)) {
            (Some(a), Some(b)) => a.distance(b) * self.min_area_cost,
            _ => Fixed::ZERO,
        }
    }
}

impl ReverseGraph for WaypointGraph {
    fn predecessors(&self, node: u32, visit: &mut impl FnMut(u32, Fixed)) {
        let Some(waypoint) = self.nodes.get(node as usize) else {
            return;
        };
        for &id in &waypoint.inward {
            let edge = &self.edges[id as usize];
            if edge.enabled {
                visit(edge.from, self.edge_cost(edge));
            }
        }
    }
}

const NO_HOP: u16 = u16::MAX;

/// The most nodes a [`NextHopTable`] is built for. At this size the table
/// takes a gigabyte; a mistaken node count cannot ask for more.
pub const MAX_TABLE_NODES: usize = 16_384;

/// An all-pairs routing table: for every (node, destination) pair, the next
/// node to step to and the number of steps left.
///
/// Building it costs one shortest-path tree per destination; reading it is
/// one array lookup, so tens of thousands of agents can each take a step for
/// the price of a memory access. The table is `4 * n²` bytes — 64 MB at 4000
/// nodes — and is refused for graphs of more than [`MAX_TABLE_NODES`] nodes,
/// or when the memory for it cannot be had.
pub struct NextHopTable {
    nodes: u32,
    next: Vec<u16>,
    hops: Vec<u16>,
    distance: Vec<Fixed>,
    heap: BinaryHeap<Reverse<(Fixed, u32)>>,
}

impl NextHopTable {
    /// Builds the table for every destination of `graph`.
    ///
    /// # Errors
    ///
    /// [`NavError::TooManyNodes`] when the graph has more than
    /// [`MAX_TABLE_NODES`] nodes or the table cannot be allocated.
    pub fn build<G: ReverseGraph>(graph: &G) -> Result<Self, NavError> {
        let nodes = graph.node_count();
        if nodes > MAX_TABLE_NODES {
            return Err(NavError::TooManyNodes);
        }
        // Ask for the memory in a way that can be refused.
        let pairs = nodes * nodes;
        let (mut next, mut hops) = (Vec::new(), Vec::new());
        if next.try_reserve_exact(pairs).is_err() || hops.try_reserve_exact(pairs).is_err() {
            return Err(NavError::TooManyNodes);
        }
        next.resize(pairs, NO_HOP);
        hops.resize(pairs, NO_HOP);
        let mut table = Self {
            nodes: nodes as u32,
            next,
            hops,
            distance: Vec::new(),
            heap: BinaryHeap::new(),
        };
        table.rebuild_destinations(graph, 0, nodes as u32);
        Ok(table)
    }

    /// Recomputes the rows of `count` destinations starting at `first`.
    ///
    /// This is how a table is brought up to date over several ticks after an
    /// edge changes: each call does a bounded amount of work, and rows not
    /// yet redone keep routing by the old graph. Returns `false`, doing
    /// nothing, when the graph no longer has the node count the table was
    /// built for.
    pub fn rebuild_destinations<G: ReverseGraph>(
        &mut self,
        graph: &G,
        first: u32,
        count: u32,
    ) -> bool {
        let nodes = self.nodes as usize;
        if graph.node_count() != nodes {
            return false;
        }
        let end = first.saturating_add(count).min(self.nodes);
        for target in first..end {
            let row = target as usize * nodes;
            let next = &mut self.next[row..row + nodes];
            let hops = &mut self.hops[row..row + nodes];
            next.fill(NO_HOP);
            hops.fill(NO_HOP);
            self.distance.clear();
            self.distance.resize(nodes, Fixed::MAX);
            self.distance[target as usize] = Fixed::ZERO;
            hops[target as usize] = 0;
            self.heap.clear();
            self.heap.push(Reverse((Fixed::ZERO, target)));
            while let Some(Reverse((distance, node))) = self.heap.pop() {
                if distance > self.distance[node as usize] {
                    continue;
                }
                let field = &mut self.distance;
                let heap = &mut self.heap;
                let through = hops[node as usize].saturating_add(1).min(NO_HOP - 1);
                graph.predecessors(node, &mut |from, cost| {
                    let Some(&old) = field.get(from as usize) else {
                        return;
                    };
                    let candidate = distance + cost;
                    // Strictly better only: among equal routes the first one
                    // found stays, and nodes are settled in (distance, id)
                    // order, so the choice is fixed by the graph alone and a
                    // settled node's hop count never changes under it.
                    if candidate < old {
                        next[from as usize] = node as u16;
                        hops[from as usize] = through;
                        field[from as usize] = candidate;
                        heap.push(Reverse((candidate, from)));
                    }
                });
            }
        }
        true
    }

    /// The node to step to from `from` on the way to `to`. `None` when
    /// already there, when `to` cannot be reached, or for an unknown id.
    #[must_use]
    pub fn next_hop(&self, from: u32, to: u32) -> Option<u32> {
        if from >= self.nodes || to >= self.nodes {
            return None;
        }
        let hop = self.next[to as usize * self.nodes as usize + from as usize];
        (hop != NO_HOP).then_some(u32::from(hop))
    }

    /// The number of edges on the route from `from` to `to`: zero when they
    /// are the same node, `None` when `to` cannot be reached.
    #[must_use]
    pub fn hop_count(&self, from: u32, to: u32) -> Option<u32> {
        if from >= self.nodes || to >= self.nodes {
            return None;
        }
        let hops = self.hops[to as usize * self.nodes as usize + from as usize];
        (hops != NO_HOP).then_some(u32::from(hops))
    }

    /// Whether `to` can be reached from `from`.
    #[must_use]
    pub fn reachable(&self, from: u32, to: u32) -> bool {
        self.hop_count(from, to).is_some()
    }

    /// Writes the whole route from `from` to `to` (both included) into `out`
    /// and returns whether `to` is reachable.
    pub fn route(&self, from: u32, to: u32, out: &mut Vec<u32>) -> bool {
        out.clear();
        if !self.reachable(from, to) {
            return false;
        }
        let mut node = from;
        out.push(node);
        while let Some(next) = self.next_hop(node, to) {
            out.push(next);
            node = next;
        }
        node == to
    }

    /// The `count` destinations fewest steps away from `from` that satisfy
    /// `accept`, nearest first and by id among equals. `from` itself is a
    /// candidate.
    pub fn nearest_by_hops(
        &self,
        from: u32,
        count: usize,
        mut accept: impl FnMut(u32) -> bool,
        out: &mut Vec<u32>,
    ) {
        out.clear();
        if from >= self.nodes || count == 0 {
            return;
        }
        // `out` doubles as the sorted list of the best candidates so far.
        for to in 0..self.nodes {
            let Some(hops) = self.hop_count(from, to) else {
                continue;
            };
            if out.len() == count
                && out
                    .last()
                    .is_some_and(|&worst| self.hop_count(from, worst).unwrap_or(NONE) <= hops)
            {
                continue;
            }
            if !accept(to) {
                continue;
            }
            let at = out.partition_point(|&o| self.hop_count(from, o).unwrap_or(NONE) <= hops);
            out.insert(at, to);
            out.truncate(count);
        }
    }

    /// The node count the table was built for.
    #[must_use]
    pub fn node_count(&self) -> u32 {
        self.nodes
    }

    /// A digest of every next hop and hop count. A table that is being
    /// brought up to date a few rows at a time is state in its own right:
    /// which rows are new cannot be told from the graph.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut hash = Fnv::new();
        hash.word(u64::from(self.nodes));
        for (&next, &hops) in self.next.iter().zip(&self.hops) {
            hash.word(u64::from(next) << 16 | u64::from(hops));
        }
        hash.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ring of six nodes with one chord, edges both ways.
    fn ring() -> (WaypointGraph, Vec<(u32, u32)>) {
        let mut graph = WaypointGraph::new();
        let places = [(0, 0), (4, 0), (8, 0), (8, 4), (4, 4), (0, 4)];
        for (x, z) in places {
            graph.add_node(Vec3::from_ints(x, 0, z), 0);
        }
        let mut edges = Vec::new();
        for i in 0..6 {
            edges.push(graph.add_edge_pair(i, (i + 1) % 6, None).unwrap());
        }
        edges.push(graph.add_edge_pair(1, 4, None).unwrap());
        (graph, edges)
    }

    #[test]
    fn table_routes_match_search_and_follow_edge_state() {
        let (mut graph, edges) = ring();
        let table = NextHopTable::build(&graph).unwrap();
        let mut search = Search::new();
        let mut path = Vec::new();
        let mut route = Vec::new();
        for from in 0..6 {
            for to in 0..6 {
                let cost = graph.find_path(&mut search, from, to, &mut path);
                assert!(table.route(from, to, &mut route));
                assert_eq!(route.len(), path.len());
                assert_eq!(table.hop_count(from, to), Some(path.len() as u32 - 1));
                let length: Fixed = route
                    .windows(2)
                    .map(|w| {
                        graph
                            .position(w[0])
                            .unwrap()
                            .distance(graph.position(w[1]).unwrap())
                    })
                    .fold(Fixed::ZERO, |a, b| a + b);
                assert_eq!(Some(length), cost);
                let mut both = Vec::new();
                assert_eq!(
                    search.find_path_bidirectional(&graph, from, to, &mut both),
                    cost
                );
            }
        }
        assert_eq!(table.next_hop(0, 4), Some(1));

        // Close the chord: 0 -> 4 now goes the other way round.
        graph.set_edge_enabled(edges[6].0, false);
        graph.set_edge_enabled(edges[6].1, false);
        let mut table = table;
        assert!(table.rebuild_destinations(&graph, 0, 6));
        assert_eq!(table.next_hop(0, 4), Some(5));
        assert_eq!(table.hop_count(0, 4), Some(2));

        // An expensive area turns the route back.
        graph.set_edge_enabled(edges[6].0, true);
        graph.set_edge_enabled(edges[6].1, true);
        let mut costly = WaypointGraph::new();
        for (i, (x, z)) in [(0, 0), (4, 0), (8, 0), (4, 6)].into_iter().enumerate() {
            costly.add_node(Vec3::from_ints(x, 0, z), u8::from(i == 1));
        }
        for (a, b) in [(0, 1), (1, 2), (0, 3), (3, 2)] {
            costly.add_edge_pair(a, b, None).unwrap();
        }
        assert_eq!(
            costly.find_path(&mut search, 0, 2, &mut path),
            Some(Fixed::from_int(8))
        );
        costly.set_area_cost(1, Fixed::from_int(10));
        costly.find_path(&mut search, 0, 2, &mut path);
        assert_eq!(path, [0, 3, 2]);

        let mut near = Vec::new();
        table.nearest_by_hops(0, 3, |n| n != 0, &mut near);
        assert_eq!(near, [1, 5, 2]);
    }

    /// A graph of `nodes` isolated nodes whose only edge claims a source
    /// beyond them.
    struct Phantom {
        nodes: usize,
    }

    impl Graph for Phantom {
        fn node_count(&self) -> usize {
            self.nodes
        }

        fn neighbours(&self, _: u32, visit: &mut impl FnMut(u32, Fixed)) {
            visit(0, Fixed::ONE);
        }
    }

    impl ReverseGraph for Phantom {
        fn predecessors(&self, _: u32, visit: &mut impl FnMut(u32, Fixed)) {
            visit(500, Fixed::ONE);
        }
    }

    #[test]
    fn a_graph_reports_what_it_holds() {
        let mut graph = WaypointGraph::default();
        assert_eq!(graph.nearest_node(Vec3::ZERO), None);
        assert_eq!(graph.edge_count(), 0);
        let a = graph.add_node(Vec3::from_ints(0, 0, 0), 2);
        let b = graph.add_node(Vec3::from_ints(10, 0, 0), 3);
        // Areas wrap round the table.
        let c = graph.add_node(Vec3::from_ints(20, 0, 0), 64 + 5);
        assert_eq!(graph.area(a), Some(2));
        assert_eq!(graph.area(c), Some(5));
        assert_eq!(graph.area(9), None);
        graph.add_edge_pair(a, b, None).unwrap();
        assert_eq!(graph.edge_count(), 2);
        assert_eq!(graph.add_edge(a, 9, None), Err(NavError::IndexOutOfRange));
        assert_eq!(graph.edge_count(), 2);
        assert_eq!(graph.nearest_node(Vec3::from_ints(8, 3, 0)), Some(b));
        assert_eq!(graph.nearest_node(Vec3::from_ints(-50, 0, 0)), Some(a));
        // Equal distances keep the lower id.
        assert_eq!(graph.nearest_node(Vec3::from_ints(5, 0, 0)), Some(a));

        let before = graph.version();
        graph.set_area_cost(2, Fixed::from_int(4));
        assert_eq!(graph.area_cost(2), Fixed::from_int(4));
        assert_eq!(graph.area_cost(64 + 2), Fixed::from_int(4));
        assert_eq!(graph.area_cost(7), Fixed::ONE);
        assert_eq!(graph.version(), before + 1);
        // Setting what is already there changes nothing.
        graph.set_area_cost(2, Fixed::from_int(4));
        assert_eq!(graph.version(), before + 1);
        // A negative multiplier is clamped to free.
        graph.set_area_cost(3, Fixed::from_int(-2));
        assert_eq!(graph.area_cost(3), Fixed::ZERO);
    }

    #[test]
    fn unknown_nodes_have_no_edges_and_no_distance() {
        let (graph, _) = ring();
        let mut seen = 0;
        graph.neighbours(99, &mut |_, _| seen += 1);
        graph.predecessors(99, &mut |_, _| seen += 1);
        assert_eq!(seen, 0);
        assert_eq!(graph.heuristic(0, 99), Fixed::ZERO);
        assert_eq!(graph.heuristic(99, 0), Fixed::ZERO);
        assert_eq!(graph.edge_nodes(99), None);
        assert!(graph.heuristic(0, 3) > Fixed::ZERO);
    }

    #[test]
    fn a_free_area_or_a_cheap_edge_turns_the_heuristic_off() {
        let (mut graph, _) = ring();
        graph.set_area_cost(0, Fixed::ZERO);
        assert_eq!(graph.heuristic(0, 3), Fixed::ZERO);
        let mut cheap = WaypointGraph::new();
        cheap.add_node(Vec3::ZERO, 0);
        cheap.add_node(Vec3::from_ints(10, 0, 0), 0);
        cheap.add_edge(0, 1, Some(Fixed::ONE)).unwrap();
        assert_eq!(cheap.heuristic(0, 1), Fixed::ZERO);
    }

    #[test]
    fn a_table_refuses_a_graph_too_big_to_address() {
        let big = Phantom {
            nodes: MAX_TABLE_NODES + 1,
        };
        assert_eq!(
            NextHopTable::build(&big).err(),
            Some(NavError::TooManyNodes)
        );
    }

    #[test]
    fn a_table_ignores_edges_from_nodes_that_do_not_exist() {
        let table = NextHopTable::build(&Phantom { nodes: 3 }).unwrap();
        assert_eq!(table.node_count(), 3);
        assert!(!table.reachable(0, 1));
        assert!(table.reachable(1, 1));
        let mut route = vec![9];
        assert!(!table.route(0, 1, &mut route));
        assert_eq!(route, []);
        let mut out = Vec::new();
        Phantom { nodes: 3 }.neighbours(0, &mut |to, cost| out.push((to, cost)));
        assert_eq!(out, [(0, Fixed::ONE)]);
    }

    #[test]
    fn rebuilding_for_a_different_graph_is_refused() {
        let (graph, _) = ring();
        let mut table = NextHopTable::build(&graph).unwrap();
        let digest = table.digest();
        let mut bigger = graph;
        bigger.add_node(Vec3::from_ints(50, 0, 50), 0);
        assert!(!table.rebuild_destinations(&bigger, 0, 7));
        assert_eq!(table.digest(), digest);
        assert_eq!(table.next_hop(9, 0), None);
        assert_eq!(table.hop_count(0, 9), None);
    }

    #[test]
    fn nearest_by_hops_skips_unreachable_and_declined_nodes() {
        let mut graph = WaypointGraph::new();
        for x in 0..4 {
            graph.add_node(Vec3::from_ints(x * 3, 0, 0), 0);
        }
        // 0 - 1 - 2 are joined; 3 is on its own.
        graph.add_edge_pair(0, 1, None).unwrap();
        graph.add_edge_pair(1, 2, None).unwrap();
        let table = NextHopTable::build(&graph).unwrap();
        let mut out = Vec::new();
        table.nearest_by_hops(0, 10, |_| true, &mut out);
        assert_eq!(out, [0, 1, 2]);
        table.nearest_by_hops(0, 10, |n| n != 1, &mut out);
        assert_eq!(out, [0, 2]);
        // Only the closest two are kept, however many are reachable.
        table.nearest_by_hops(0, 2, |_| true, &mut out);
        assert_eq!(out, [0, 1]);
        table.nearest_by_hops(0, 0, |_| true, &mut out);
        assert_eq!(out, []);
        table.nearest_by_hops(77, 3, |_| true, &mut out);
        assert_eq!(out, []);
    }
}
