//! Scenarios that once went wrong, kept as they were found.

// Test code: small index conversions and long scenario functions are the
// nature of it, and a helper that builds a fixture may unwrap.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    clippy::unwrap_used
)]

use renew_fixed::{Angle, Fixed, Vec2, Vec3};
use renew_nav::{
    AgentParams, AgentState, AreaFilter, BakeConfig, Cell, Connectivity, Corner, Crowd,
    CrowdConfig, DistanceField, FlowField, Grid, GridSurface, NavMesh, NavMeshConfig,
    NavMeshSurface, NextHopTable, OpenPlane, PathOutcome, PathQuery, PathScratch, PathService,
    PathStep, PolygonInput, Search, Surface, WaypointGraph,
};

fn dt() -> Fixed {
    Fixed::from_ratio(1, 60)
}

fn quad(x0: i32, z0: i32, x1: i32, z1: i32, y: i32) -> [Vec3; 4] {
    [
        Vec3::from_ints(x0, y, z0),
        Vec3::from_ints(x1, y, z0),
        Vec3::from_ints(x1, y, z1),
        Vec3::from_ints(x0, y, z1),
    ]
}

fn unmerged() -> NavMeshConfig {
    NavMeshConfig {
        merge_convex: false,
        ..NavMeshConfig::default()
    }
}

#[test]
fn a_crowd_walks_a_mesh_floor_at_any_height() {
    for y in [0, 3, 10, -25] {
        let outline = quad(0, 0, 20, 6, y);
        let mesh = NavMesh::from_polygons(
            &[PolygonInput {
                vertices: &outline[..],
                area: 0,
                region: 0,
            }],
            &NavMeshConfig::default(),
        )
        .unwrap();
        let mut surface = NavMeshSurface::new(&mesh, AreaFilter::new(), Fixed::ZERO);
        let mut crowd = Crowd::new(CrowdConfig::default());
        let walker = crowd.add_agent(Vec2::from_ints(2, 3), AgentParams::default());
        let driven = crowd.add_agent(Vec2::from_ints(2, 1), AgentParams::default());
        crowd.set_destination(walker, Vec2::from_ints(18, 3));
        crowd.set_desired_velocity(driven, Vec2::from_ints(1, 0));
        for _ in 0..600 {
            crowd.step(dt(), &mut surface);
        }
        assert_eq!(
            crowd.state(walker),
            Some(AgentState::Arrived),
            "floor at y = {y}"
        );
        assert!(
            crowd.position(driven).unwrap().x > Fixed::from_int(10),
            "floor at y = {y}"
        );
    }
}

#[test]
fn agents_keep_to_their_own_storey() {
    // Two floors one above the other, four units apart, not connected.
    let (ground, upper) = (quad(0, 0, 20, 6, 0), quad(0, 0, 20, 6, 4));
    let floors = [&ground[..], &upper[..]].map(|vertices| PolygonInput {
        vertices,
        area: 0,
        region: 0,
    });
    let mesh = NavMesh::from_polygons(&floors, &unmerged()).unwrap();
    let storey = |y: i32| mesh.locate(Vec3::from_ints(5, y, 3)).unwrap();
    assert_ne!(storey(0), storey(4));

    let mut surface = NavMeshSurface::new(&mesh, AreaFilter::new(), Fixed::ZERO);
    let mut crowd = Crowd::new(CrowdConfig::default());
    let below = crowd.add_agent_at(Vec3::from_ints(2, 0, 3), AgentParams::default());
    let above = crowd.add_agent_at(Vec3::from_ints(2, 4, 3), AgentParams::default());
    // No height given: the lowest floor.
    let unplaced = crowd.add_agent(Vec2::from_ints(2, 1), AgentParams::default());
    crowd.set_destination(below, Vec2::from_ints(18, 3));
    crowd.set_destination(above, Vec2::from_ints(18, 3));
    crowd.set_destination_at(unplaced, Vec3::from_ints(18, 0, 1));
    for _ in 0..600 {
        crowd.step(dt(), &mut surface);
        assert_eq!(crowd.hint(below), Some(storey(0)));
        assert_eq!(crowd.hint(above), Some(storey(4)));
        assert_eq!(crowd.hint(unplaced), Some(storey(0)));
    }
    for id in [below, above, unplaced] {
        assert_eq!(crowd.state(id), Some(AgentState::Arrived));
    }
    assert_eq!(crowd.height(below), Some(Fixed::ZERO));
    assert_eq!(crowd.height(above), Some(Fixed::from_int(4)));
    assert_eq!(crowd.world_position(above).unwrap().y, Fixed::from_int(4));

    // Moved upstairs by hand, and found there without being told a polygon.
    crowd.teleport_to(below, Vec3::from_ints(10, 4, 3));
    crowd.step(dt(), &mut surface);
    assert_eq!(crowd.hint(below), Some(storey(4)));
    // A plain teleport keeps the storey the agent was on.
    crowd.teleport(below, Vec2::from_ints(4, 2));
    crowd.step(dt(), &mut surface);
    assert_eq!(crowd.hint(below), Some(storey(4)));
}

/// A surface that passes everything on and counts the search work asked of
/// it between two calls of `take`.
struct Counting<S> {
    inner: S,
    spent: u32,
    largest_budget: u32,
}

impl<S: Surface> Surface for Counting<S> {
    fn move_along(&mut self, hint: u32, from: Vec2, to: Vec2) -> (Vec2, u32) {
        self.inner.move_along(hint, from, to)
    }
    fn can_skip(&mut self, hint: u32, from: Vec2, via: Vec2, to: Vec2) -> bool {
        self.inner.can_skip(hint, from, via, to)
    }
    fn start_path(&mut self, query: &PathQuery, scratch: &mut PathScratch) {
        self.inner.start_path(query, scratch);
    }
    fn advance_path(
        &mut self,
        query: &PathQuery,
        budget: u32,
        scratch: &mut PathScratch,
        out: &mut Vec<Corner>,
    ) -> PathStep {
        let step = self.inner.advance_path(query, budget, scratch, out);
        self.spent += step.used;
        self.largest_budget = self.largest_budget.max(budget);
        step
    }
}

#[test]
fn path_searches_are_spread_over_steps_and_give_up_in_bounded_work() {
    // A large open grid with the destination sealed inside a box: the search
    // would flood every reachable cell before it could say "no way in".
    let mut grid = Grid::new(256, 256);
    for k in 200..=210 {
        for cell in [(k, 200), (k, 210), (200, k), (210, k)] {
            grid.set_blocked(Cell::new(cell.0, cell.1), true);
        }
    }
    let config = CrowdConfig {
        path_budget_per_step: 1500,
        max_path_expansions: 6000,
        ..CrowdConfig::default()
    };
    let mut surface = Counting {
        inner: GridSurface::new(&grid, Connectivity::Eight),
        spent: 0,
        largest_budget: 0,
    };
    let mut crowd = Crowd::new(config);
    let half = Fixed::from_ratio(1, 2);
    let ids: Vec<_> = (0..6)
        .map(|k| {
            let at = Vec2::new(
                Fixed::from_int(10 + 3 * k) + half,
                Fixed::from_int(10) + half,
            );
            let id = crowd.add_agent(at, AgentParams::default());
            crowd.set_destination(
                id,
                Vec2::new(Fixed::from_int(205) + half, Fixed::from_int(205) + half),
            );
            id
        })
        .collect();
    let mut steps_with_work = 0;
    for _ in 0..60 {
        crowd.step(dt(), &mut surface);
        assert!(
            surface.spent <= 1500,
            "{} expansions in one step",
            surface.spent
        );
        assert!(surface.largest_budget <= 1500);
        steps_with_work += u32::from(surface.spent > 0);
        surface.spent = 0;
    }
    // Six searches of 6000 expansions at 1500 a step: about 24 steps of work.
    assert!(
        (20..=30).contains(&steps_with_work),
        "{steps_with_work} steps did search work"
    );
    // Each agent was given the way to the nearest place the search found.
    for id in ids {
        assert_eq!(crowd.state(id), Some(AgentState::Moving));
        assert_ne!(crowd.remaining_path(id).len(), 0);
    }
}

/// A 12 x 4 floor of six quads; the middle quad of the near row is costly.
fn costly_middle() -> NavMesh {
    let quads = [
        (quad(0, 0, 4, 2, 0), 0),
        (quad(4, 0, 8, 2, 0), 1),
        (quad(8, 0, 12, 2, 0), 0),
        (quad(0, 2, 4, 4, 0), 0),
        (quad(4, 2, 8, 4, 0), 0),
        (quad(8, 2, 12, 4, 0), 0),
    ];
    let inputs: Vec<PolygonInput<'_>> = quads
        .iter()
        .map(|(vertices, area)| PolygonInput {
            vertices: &vertices[..],
            area: *area,
            region: 0,
        })
        .collect();
    NavMesh::from_polygons(&inputs, &unmerged()).unwrap()
}

fn inside_costly(p: Vec2, margin: Fixed) -> bool {
    p.x > Fixed::from_int(4) + margin
        && p.x < Fixed::from_int(8) - margin
        && p.y < Fixed::from_int(2) - margin
}

#[test]
fn a_straightened_path_does_not_cross_an_area_the_search_went_round() {
    let mesh = costly_middle();
    let mut filter = AreaFilter::new();
    filter.set_cost(1, Fixed::from_int(10));
    let mut search = Search::new();
    let mut path = Vec::new();
    let (start, end) = (Vec3::from_ints(1, 0, 1), Vec3::from_ints(11, 0, 1));
    for radius in [Fixed::ZERO, Fixed::from_ratio(2, 5)] {
        assert!(mesh.find_path(&mut search, &filter, start, end, radius, &mut path));
        // Walk the path in small steps: no sample may be inside the costly quad.
        let mut from = start;
        for point in &path {
            for k in 0..=20 {
                let t = Fixed::from_ratio(k, 20);
                let at = from + (point.position - from) * t;
                assert!(
                    !inside_costly(Vec2::new(at.x, at.z), Fixed::from_ratio(1, 100)),
                    "radius {radius:?}: the path crosses the costly quad at {at:?}"
                );
            }
            from = point.position;
        }
    }
    // With equal costs the straight line is right.
    assert!(mesh.find_path(
        &mut search,
        &AreaFilter::new(),
        start,
        end,
        Fixed::ZERO,
        &mut path
    ));
    assert_eq!(path.len(), 1);

    // An agent following that path stays out of it too.
    let mut surface = NavMeshSurface::new(&mesh, filter, Fixed::from_ratio(2, 5));
    let mut crowd = Crowd::new(CrowdConfig::default());
    let id = crowd.add_agent(Vec2::from_ints(1, 1), AgentParams::default());
    crowd.set_destination(id, Vec2::from_ints(11, 1));
    let mut ticks_inside = 0;
    for _ in 0..900 {
        crowd.step(dt(), &mut surface);
        if inside_costly(crowd.position(id).unwrap(), Fixed::from_ratio(1, 4)) {
            ticks_inside += 1;
        }
    }
    assert_eq!(crowd.state(id), Some(AgentState::Arrived));
    assert_eq!(ticks_inside, 0);
}

#[test]
fn a_smoothed_grid_path_does_not_cross_dear_ground() {
    // A swamp across the middle of the map, with a causeway at the top.
    let mut grid = Grid::new(24, 12);
    for x in 8..16 {
        for y in 2..12 {
            grid.set_cost(Cell::new(x, y), Fixed::from_int(20));
        }
    }
    let (start, goal) = (Cell::new(1, 9), Cell::new(22, 9));
    let mut search = Search::new();
    let mut path = Vec::new();
    let cost = grid
        .find_path(&mut search, start, goal, Connectivity::Eight, &mut path)
        .unwrap();
    assert!(
        path.iter().all(|&c| grid.cost(c) == Fixed::ONE),
        "the search goes by the causeway"
    );
    grid.smooth_path(&mut path);
    assert!(
        path.len() > 2,
        "and smoothing does not pull it straight through the swamp"
    );
    let smoothed: Fixed = path
        .windows(2)
        .map(|leg| grid.line_cost(leg[0], leg[1]).unwrap())
        .fold(Fixed::ZERO, |a, b| a + b);
    assert!(
        smoothed <= cost,
        "smoothing made the path dearer: {smoothed:?} > {cost:?}"
    );
    for leg in path.windows(2) {
        assert!(grid.line_cost(leg[0], leg[1]).unwrap() < Fixed::from_int(40));
    }

    // An agent walking it stays off the swamp as well.
    let mut surface = GridSurface::new(&grid, Connectivity::Eight);
    let mut crowd = Crowd::new(CrowdConfig::default());
    let id = crowd.add_agent(grid.cell_centre(start), AgentParams::default());
    crowd.set_destination(id, grid.cell_centre(goal));
    for _ in 0..1200 {
        crowd.step(dt(), &mut surface);
        let cell = grid.cell_at(crowd.position(id).unwrap()).unwrap();
        assert_eq!(
            grid.cost(cell),
            Fixed::ONE,
            "the agent waded in at {cell:?}"
        );
    }
    assert_eq!(crowd.state(id), Some(AgentState::Arrived));

    // On even ground smoothing is as free as ever.
    let open = Grid::new(24, 12);
    open.find_path(
        &mut search,
        start,
        Cell::new(22, 2),
        Connectivity::Eight,
        &mut path,
    );
    open.smooth_path(&mut path);
    assert_eq!(path.len(), 2);
}

#[test]
fn polygons_keep_their_input_order() {
    // With merging off, polygon k of the mesh is polygon k of the input,
    // also when an outline repeats a corner.
    let first = quad(0, 0, 4, 4, 0);
    let mut second = quad(4, 0, 8, 4, 0).to_vec();
    second.insert(1, second[0]);
    second.push(second[4]);
    let third = quad(8, 0, 12, 4, 2);
    let inputs = [&first[..], &second[..], &third[..]].map(|vertices| PolygonInput {
        vertices,
        area: 0,
        region: 0,
    });
    let mesh = NavMesh::from_polygons(&inputs, &unmerged()).unwrap();
    assert_eq!(mesh.poly_count(), 3);
    for (k, x) in [2, 6, 10].into_iter().enumerate() {
        let y = if k == 2 { 2 } else { 0 };
        assert_eq!(mesh.locate(Vec3::from_ints(x, y, 2)), Some(k as u32));
    }
    let mut outline = Vec::new();
    mesh.poly_vertices(1, &mut outline);
    assert_eq!(outline.len(), 4, "the repeated corners are one corner");
}

#[test]
fn an_obstacle_segment_is_never_crossed() {
    // Long enough that nobody gets round an end in the time given: the
    // agents can only press on it.
    let wall = (Vec2::from_ints(5, -400), Vec2::from_ints(5, 400));
    let variants = [
        AgentParams::default(),
        AgentParams {
            max_accel: Fixed::from_int(2),
            ..AgentParams::default()
        },
        AgentParams {
            max_speed: Fixed::from_int(12),
            ..AgentParams::default()
        },
        AgentParams {
            obstacle_time_horizon: Fixed::ZERO,
            ..AgentParams::default()
        },
        AgentParams {
            avoidance: false,
            ..AgentParams::default()
        },
    ];
    for (which, params) in variants.into_iter().enumerate() {
        for hertz in [60, 10] {
            let mut crowd = Crowd::new(CrowdConfig::default());
            crowd.add_obstacle(wall.0, wall.1);
            let id = crowd.add_agent(Vec2::ZERO, params);
            crowd.set_destination(id, Vec2::from_ints(15, 0));
            let mut at = Vec2::ZERO;
            for _ in 0..(20 * hertz) {
                crowd.step(Fixed::from_ratio(1, hertz), &mut OpenPlane);
                let now = crowd.position(id).unwrap();
                assert!(
                    now.x < Fixed::from_int(5) && !passes_through(at, now, wall.0, wall.1),
                    "variant {which} at {hertz} Hz: {at:?} -> {now:?}"
                );
                at = now;
            }
        }
    }

    // A crowd pressing on the wall: nobody is squeezed through.
    let mut crowd = Crowd::new(CrowdConfig::default());
    crowd.add_obstacle(wall.0, wall.1);
    let mut ids = Vec::new();
    for k in 0..120 {
        let at = Vec2::new(
            Fixed::from_int(-2 - k / 12),
            Fixed::from_ratio((k % 12) * 9 - 50, 10),
        );
        let id = crowd.add_agent(at, AgentParams::default());
        crowd.set_destination(id, Vec2::from_ints(15, 0));
        ids.push(id);
    }
    for _ in 0..1500 {
        crowd.step(dt(), &mut OpenPlane);
    }
    for id in ids {
        assert!(crowd.position(id).unwrap().x < Fixed::from_int(5));
    }

    // Sixty agents driven into the point of a V made of two walls that meet:
    // the meeting point is no way through.
    let v = [
        (Vec2::from_ints(-200, 200), Vec2::from_ints(0, 0)),
        (Vec2::from_ints(0, 0), Vec2::from_ints(-200, -200)),
    ];
    let mut crowd = Crowd::new(CrowdConfig::default());
    for &(a, b) in &v {
        crowd.add_obstacle(a, b);
    }
    let mut ids = Vec::new();
    for k in 0..60 {
        let at = Vec2::new(
            Fixed::from_int(-9 + k / 10),
            Fixed::from_ratio((k % 10) * 8 - 36, 10),
        );
        let id = crowd.add_agent(at, AgentParams::default());
        crowd.set_destination(id, Vec2::from_ints(10, 0));
        ids.push((id, at));
    }
    for _ in 0..2400 {
        crowd.step(dt(), &mut OpenPlane);
        for (id, at) in &mut ids {
            let now = crowd.position(*id).unwrap();
            for &(a, b) in &v {
                assert!(!passes_through(*at, now, a, b), "{at:?} -> {now:?}");
            }
            assert!(now.x < Fixed::ZERO, "{now:?} is past the point of the V");
            *at = now;
        }
    }
}

#[test]
fn next_hops_reach_the_goal_through_free_edges() {
    let mut graph = WaypointGraph::new();
    for x in 0..3 {
        graph.add_node(Vec3::from_ints(x, 0, 0), 0);
    }
    graph.add_edge(0, 1, Some(Fixed::ZERO)).unwrap();
    graph.add_edge(1, 0, Some(Fixed::ZERO)).unwrap();
    graph.add_edge(1, 2, Some(Fixed::ONE)).unwrap();
    let mut field = DistanceField::new();
    field.build(&graph, &[2], None);
    let mut node = 0;
    let mut hops = 0;
    while let Some(next) = field.next_hop(node) {
        node = next;
        hops += 1;
        assert!(hops <= 3, "the hops go round in a circle");
    }
    assert_eq!(node, 2);
}

#[test]
fn a_ring_of_agents_swapping_sides_does_not_freeze() {
    // With no sideways lean at all nothing breaks the symmetry but the veer
    // of agents that are held up: without it these rings stand still.
    for side_bias in [AgentParams::default().side_bias, Fixed::ZERO] {
        for radius in [4, 6] {
            let params = AgentParams {
                side_bias,
                ..AgentParams::default()
            };
            let mut crowd = Crowd::new(CrowdConfig::default());
            let ids: Vec<_> = (0..8)
                .map(|k| {
                    let at = Vec2::X.rotate(Angle::from_turn_ratio(k, 8)) * Fixed::from_int(radius);
                    let id = crowd.add_agent(at, params);
                    crowd.set_destination(id, -at);
                    id
                })
                .collect();
            for _ in 0..2400 {
                crowd.step(dt(), &mut OpenPlane);
            }
            let arrived = ids
                .iter()
                .filter(|&&id| crowd.state(id) == Some(AgentState::Arrived))
                .count();
            assert_eq!(arrived, 8, "ring of radius {radius}, lean {side_bias:?}");
        }
    }
}

#[test]
fn agents_sent_to_one_spot_settle_round_it() {
    for count in [5, 20] {
        let mut crowd = Crowd::new(CrowdConfig::default());
        let ids: Vec<_> = (0..count)
            .map(|k| {
                let at = Vec2::X.rotate(Angle::from_turn_ratio(k, count)) * Fixed::from_int(8);
                let id = crowd.add_agent(at, AgentParams::default());
                crowd.set_destination(id, Vec2::ZERO);
                id
            })
            .collect();
        for _ in 0..1800 {
            crowd.step(dt(), &mut OpenPlane);
        }
        // Then ten more seconds: everyone has arrived and stays put.
        let mut walked = Fixed::ZERO;
        for _ in 0..600 {
            let before: Vec<Vec2> = ids.iter().map(|&id| crowd.position(id).unwrap()).collect();
            crowd.step(dt(), &mut OpenPlane);
            for (&id, &was) in ids.iter().zip(&before) {
                walked += crowd.position(id).unwrap().distance(was);
            }
        }
        for &id in &ids {
            assert_eq!(crowd.state(id), Some(AgentState::Arrived), "{count} agents");
            let off = crowd.position(id).unwrap().length();
            assert!(
                off < Fixed::from_int(4),
                "{count} agents: one stands {off:?} off"
            );
        }
        assert!(
            walked < Fixed::from_int(10),
            "{count} agents walked {walked:?} in all"
        );
    }
}

#[test]
fn tiles_join_on_the_default_cell_size() {
    let (mut vertices, mut indices) = (Vec::new(), Vec::new());
    vertices.extend(quad(0, 0, 24, 6, 0));
    // Facing up: counter-clockwise seen from above.
    indices.extend([0u32, 3, 2, 0, 2, 1]);
    // The default cell, and cells that whole numbers are not multiples of.
    for cell in [
        BakeConfig::default().cell_size,
        Fixed::from_ratio(3, 10),
        Fixed::from_ratio(7, 20),
    ] {
        let tile = |region: u32, x0: i32, x1: i32| BakeConfig {
            cell_size: cell,
            region,
            bounds: Some((Vec2::from_ints(x0, 0), Vec2::from_ints(x1, 6))),
            ..BakeConfig::default()
        };
        let mut mesh = NavMesh::bake(&vertices, &indices, &tile(1, 0, 12)).unwrap();
        mesh.rebake_region(&vertices, &indices, &tile(2, 12, 24))
            .unwrap();
        let mut search = Search::new();
        let mut path = Vec::new();
        assert!(
            mesh.find_path(
                &mut search,
                &AreaFilter::new(),
                Vec3::from_ints(2, 0, 3),
                Vec3::from_ints(22, 0, 3),
                Fixed::ZERO,
                &mut path
            ),
            "cell {cell:?}: no way across the seam"
        );
        assert_eq!(
            path.len(),
            1,
            "cell {cell:?}: one straight walk across the seam"
        );
    }
}

/// An axis-aligned box as twelve triangles facing outwards.
fn add_box(
    vertices: &mut Vec<Vec3>,
    indices: &mut Vec<u32>,
    low: (i32, i32, i32),
    high: (i32, i32, i32),
) {
    let base = vertices.len() as u32;
    for i in 0..8 {
        vertices.push(Vec3::from_ints(
            if i & 1 == 0 { low.0 } else { high.0 },
            if i & 2 == 0 { low.1 } else { high.1 },
            if i & 4 == 0 { low.2 } else { high.2 },
        ));
    }
    let faces = [
        [2, 6, 7, 3],
        [0, 1, 5, 4],
        [0, 4, 6, 2],
        [1, 3, 7, 5],
        [0, 2, 3, 1],
        [4, 5, 7, 6],
    ];
    for face in faces {
        for corner in [0, 1, 2, 0, 2, 3] {
            indices.push(base + face[corner]);
        }
    }
}

#[test]
fn headroom_is_what_was_asked_for() {
    // A floor with a slab hanging over its middle, `gap` above it.
    let under = |gap: Fixed| {
        let (mut vertices, mut indices) = (Vec::new(), Vec::new());
        add_box(&mut vertices, &mut indices, (0, -1, 0), (10, 0, 10));
        add_box(&mut vertices, &mut indices, (3, 5, 3), (7, 6, 7));
        for v in &mut vertices[8..] {
            if v.y == Fixed::from_int(5) {
                v.y = gap;
            }
        }
        let mesh = NavMesh::bake(&vertices, &indices, &BakeConfig::default()).unwrap();
        mesh.find_path(
            &mut Search::new(),
            &AreaFilter::new(),
            Vec3::from_ints(1, 0, 1),
            Vec3::from_ints(5, 0, 5),
            Fixed::ZERO,
            &mut Vec::new(),
        )
    };
    // The default agent is 2 tall.
    assert!(under(Fixed::from_int(2)), "exactly enough room");
    assert!(under(Fixed::from_ratio(21, 10)));
    assert!(!under(Fixed::from_ratio(19, 10)), "a tenth too low");
}

#[test]
fn a_baked_ramp_lies_on_the_ramp() {
    // A ramp rising 4 over 8 (about 27 degrees), 6 wide.
    let vertices = [
        Vec3::from_ints(0, 0, 0),
        Vec3::from_ints(8, 4, 0),
        Vec3::from_ints(8, 4, 6),
        Vec3::from_ints(0, 0, 6),
    ];
    let indices = [0u32, 3, 2, 0, 2, 1];
    for cell in [
        Fixed::from_ratio(1, 4),
        Fixed::from_ratio(3, 10),
        Fixed::from_ratio(3, 5),
    ] {
        let config = BakeConfig {
            cell_size: cell,
            max_climb: Fixed::from_ratio(1, 2),
            ..BakeConfig::default()
        };
        let mesh = NavMesh::bake(&vertices, &indices, &config).unwrap();
        for x in 2..=6 {
            let on_ramp = Vec3::new(
                Fixed::from_int(x),
                Fixed::from_ratio(x, 2),
                Fixed::from_int(3),
            );
            let poly = mesh.locate(on_ramp).unwrap();
            let off = (mesh.height_at(poly, on_ramp) - on_ramp.y).abs();
            assert!(
                off <= Fixed::from_ratio(1, 50),
                "cell {cell:?}, x = {x}: off by {off:?}"
            );
        }
    }
}

#[test]
fn a_changed_layer_takes_effect_on_the_next_step_whatever_else_happened() {
    let build = |poke: bool| {
        let mut crowd = Crowd::new(CrowdConfig::default());
        let a = crowd.add_agent(Vec2::from_ints(0, 0), AgentParams::default());
        let b = crowd.add_agent(Vec2::from_ints(3, 0), AgentParams::default());
        crowd.set_destination(a, Vec2::from_ints(10, 0));
        crowd.set_destination(b, Vec2::from_ints(-7, 0));
        for _ in 0..5 {
            crowd.step(dt(), &mut OpenPlane);
        }
        crowd.params_mut(b).unwrap().layer = 2;
        crowd.params_mut(a).unwrap().avoid_mask = 1;
        if poke {
            let rest = crowd.add_agent(Vec2::from_ints(50, 50), AgentParams::default());
            crowd.remove_agent(rest);
        }
        crowd
    };
    let (mut plain, mut poked) = (build(false), build(true));
    plain.step(dt(), &mut OpenPlane);
    poked.step(dt(), &mut OpenPlane);
    let ids = {
        let mut ids = Vec::new();
        plain.ids(&mut ids);
        ids
    };
    for id in ids {
        assert_eq!(plain.velocity(id), poked.velocity(id));
    }
}

#[test]
fn a_path_request_from_inside_a_wall_finds_nothing() {
    let mut grid = Grid::new(8, 8);
    grid.set_blocked(Cell::new(2, 2), true);
    let node = |x, y| grid.node(Cell::new(x, y)).unwrap();
    let mut service = PathService::new();
    let ticket = service.request(node(2, 2), node(6, 6), 0);
    service.update(&grid.graph(Connectivity::Eight), grid.version(), 10_000);
    let result = service.take(ticket).unwrap();
    assert_eq!(result.outcome, PathOutcome::NoPath);
    assert_eq!(result.version, grid.version());
}

#[test]
fn extreme_cells_are_answered_not_wrapped() {
    let mut grid = Grid::new(64, 8);
    grid.set_blocked(Cell::new(3, 3), true);
    let mut field = FlowField::new();
    field.build(&grid, &[Cell::new(5, 0)], Connectivity::Eight);
    assert_eq!(field.distance(Cell::new(5, 200_000)), None);
    assert_eq!(field.distance(Cell::new(5, 8)), None);
    assert_eq!(field.next_cell(Cell::new(i32::MAX, i32::MAX)), None);
    for far in [
        Cell::new(i32::MIN, 0),
        Cell::new(i32::MAX, i32::MAX),
        Cell::new(0, i32::MIN),
    ] {
        assert_eq!(grid.nearest_walkable(far, 5), None);
        assert!(!grid.line_of_sight(Cell::new(1, 1), far));
        assert!(!grid.line_of_sight(far, Cell::new(1, 1)));
        assert!(grid.first_blocked(&[Cell::new(1, 1), far]).is_some());
        let mut path = vec![Cell::new(0, 0), Cell::new(1, 1), far];
        grid.smooth_path(&mut path);
    }
    assert_eq!(
        grid.nearest_walkable(Cell::new(3, 3), u32::MAX),
        Some(Cell::new(3, 2))
    );
}

#[test]
fn a_finely_tessellated_floor_is_still_a_floor() {
    // One small right triangle, legs 0.002 long, facing up.
    let leg = Fixed::from_ratio(2, 1000);
    let vertices = [
        Vec3::ZERO,
        Vec3::new(Fixed::ZERO, Fixed::ZERO, leg),
        Vec3::new(leg, Fixed::ZERO, Fixed::ZERO),
    ];
    let mesh = NavMesh::from_triangles(&vertices, &[0, 1, 2], 0, 0, &NavMeshConfig::default());
    assert_eq!(mesh.map(|m| m.poly_count()), Ok(1));
}

#[test]
fn a_self_crossing_outline_is_refused() {
    // A five-pointed star drawn in one stroke: every turn is to the left.
    let points = [(0, 10), (6, -8), (-10, 3), (10, 3), (-6, -8)];
    let star: Vec<Vec3> = points
        .iter()
        .map(|&(x, z)| Vec3::from_ints(x, 0, z))
        .collect();
    let result = NavMesh::from_polygons(
        &[PolygonInput {
            vertices: &star,
            area: 0,
            region: 0,
        }],
        &NavMeshConfig::default(),
    );
    assert!(result.is_err());

    // A square drawn twice round: every corner is on the left of every edge,
    // but the outline is not simple.
    let twice: Vec<Vec3> = [
        (0, 0),
        (4, 0),
        (4, 4),
        (0, 4),
        (0, 0),
        (4, 0),
        (4, 4),
        (0, 4),
    ]
    .iter()
    .map(|&(x, z)| Vec3::from_ints(x, 0, z))
    .collect();
    let result = NavMesh::from_polygons(
        &[PolygonInput {
            vertices: &twice,
            area: 0,
            region: 0,
        }],
        &NavMeshConfig::default(),
    );
    assert!(result.is_err());
}

#[test]
fn a_routing_table_too_big_to_hold_is_refused() {
    let mut graph = WaypointGraph::new();
    for _ in 0..40_000 {
        graph.add_node(Vec3::ZERO, 0);
    }
    assert!(NextHopTable::build(&graph).is_err());
}

/// Whether the move `p -> q` passes through the segment `a..b`: `p` strictly
/// on one side of its line and `q` on it or beyond, with the move meeting the
/// segment itself.
fn passes_through(from: Vec2, to: Vec2, a: Vec2, b: Vec2) -> bool {
    let side = |origin: Vec2, toward: Vec2, point: Vec2| {
        let (along, off) = (toward - origin, point - origin);
        (along.x.wide_mul(off.y) - along.y.wide_mul(off.x)).signum()
    };
    let start = side(a, b, from);
    start != 0 && side(a, b, to) != start && side(from, to, a) * side(from, to, b) <= 0
}

/// Runs one agent from `start` to `goal` among `walls` (as obstacles) on
/// `surface` for up to `seconds`, checking every move against every wall.
/// Returns the tick it arrived on.
fn walk_among<S: Surface>(
    surface: &mut S,
    walls: &[(Vec2, Vec2)],
    params: AgentParams,
    start: Vec2,
    goal: Vec2,
    seconds: u32,
) -> Option<u32> {
    let mut crowd = Crowd::new(CrowdConfig::default());
    for &(a, b) in walls {
        crowd.add_obstacle(a, b);
    }
    let id = crowd.add_agent(start, params);
    crowd.set_destination(id, goal);
    let mut at = start;
    for tick in 0..seconds * 60 {
        crowd.step(dt(), surface);
        let now = crowd.position(id).unwrap();
        for &(a, b) in walls {
            assert!(
                !passes_through(at, now, a, b),
                "{at:?} -> {now:?} went through {a:?}..{b:?}"
            );
        }
        at = now;
        if crowd.state(id) == Some(AgentState::Arrived) {
            return Some(tick);
        }
    }
    None
}

#[test]
fn an_agent_walks_through_a_gap_between_obstacles_and_round_their_ends() {
    let tenth = |n: i32| Fixed::from_ratio(n, 10);
    // A doorway in a wall at x = 5, centred on the straight way across.
    for gap in [9, 10, 15, 20, 40] {
        let half = tenth(gap) / Fixed::from_int(2);
        let walls = [
            (
                Vec2::new(Fixed::from_int(5), Fixed::from_int(-30)),
                Vec2::new(Fixed::from_int(5), -half),
            ),
            (
                Vec2::new(Fixed::from_int(5), half),
                Vec2::new(Fixed::from_int(5), Fixed::from_int(30)),
            ),
        ];
        let arrived = walk_among(
            &mut OpenPlane,
            &walls,
            AgentParams::default(),
            Vec2::ZERO,
            Vec2::from_ints(15, 0),
            30,
        );
        assert!(arrived.is_some(), "a doorway {gap}/10 wide was not passed");
    }
    // Past the end of a wall, wherever the end falls in the crowd's cells.
    for end in [-45, -30, -15, -10, 0, 7] {
        let end = tenth(end);
        let walls = [(Vec2::new(Fixed::from_int(5), end), Vec2::from_ints(5, 30))];
        for beside in [tenth(5), Fixed::ONE] {
            let lane = end - beside;
            let arrived = walk_among(
                &mut OpenPlane,
                &walls,
                AgentParams::default(),
                Vec2::new(Fixed::ZERO, lane),
                Vec2::new(Fixed::from_int(15), lane),
                30,
            );
            assert!(
                arrived.is_some(),
                "stuck at the end {end:?} of a wall, lane {lane:?}"
            );
        }
    }
}

#[test]
fn a_hand_made_mesh_with_its_walls_as_obstacles_can_be_walked() {
    // An L corridor three wide, and two rooms joined by a door two wide.
    let ell = [
        quad(0, 0, 9, 3, 0),
        quad(9, 0, 12, 3, 0),
        quad(9, 3, 12, 15, 0),
    ];
    let rooms = [
        quad(0, 0, 8, 3, 0),
        quad(0, 3, 8, 5, 0),
        quad(0, 5, 8, 8, 0),
        quad(8, 3, 10, 5, 0),
        quad(10, 0, 18, 3, 0),
        quad(10, 3, 18, 5, 0),
        quad(10, 5, 18, 8, 0),
    ];
    let cases: [(&[[Vec3; 4]], Vec2, Vec2); 2] = [
        (
            &ell,
            Vec2::new(Fixed::from_ratio(3, 2), Fixed::from_ratio(3, 2)),
            Vec2::new(Fixed::from_ratio(21, 2), Fixed::from_int(13)),
        ),
        (&rooms, Vec2::from_ints(2, 1), Vec2::from_ints(16, 7)),
    ];
    for (which, (quads, start, goal)) in cases.into_iter().enumerate() {
        let inputs: Vec<PolygonInput<'_>> = quads
            .iter()
            .map(|vertices| PolygonInput {
                vertices: &vertices[..],
                area: 0,
                region: 0,
            })
            .collect();
        let mesh = NavMesh::from_polygons(&inputs, &unmerged()).unwrap();
        let mut walls = Vec::new();
        mesh.boundary_segments(&mut walls);
        let radius = AgentParams::default().radius;
        let mut surface = NavMeshSurface::new(&mesh, AreaFilter::new(), radius);
        let arrived = walk_among(
            &mut surface,
            &walls,
            AgentParams::default(),
            start,
            goal,
            30,
        );
        assert!(arrived.is_some(), "case {which}: the agent never got there");
    }
}

#[test]
fn an_agent_without_a_radius_does_not_walk_through_an_obstacle() {
    let params = AgentParams {
        radius: Fixed::ZERO,
        ..AgentParams::default()
    };
    let walls = [
        (Vec2::from_ints(5, -20), Vec2::from_ints(5, 20)),
        (Vec2::from_ints(3, -20), Vec2::from_ints(9, 20)),
    ];
    for wall in walls {
        // `walk_among` fails on the first move through the wall.
        let arrived = walk_among(
            &mut OpenPlane,
            &[wall],
            params,
            Vec2::ZERO,
            Vec2::from_ints(15, 0),
            20,
        );
        assert!(arrived.is_none());
    }
}

#[test]
fn a_search_survives_a_surface_made_afresh_every_step() {
    // A long wall with the way round at its far end: the search needs many
    // steps' worth of expansions.
    let mut grid = Grid::new(256, 256);
    for y in 0..250 {
        grid.set_blocked(Cell::new(128, y), true);
    }
    for quick in [0, CrowdConfig::default().quick_path_expansions] {
        let config = CrowdConfig {
            quick_path_expansions: quick,
            ..CrowdConfig::default()
        };
        let mut crowd = Crowd::new(config);
        let id = crowd.add_agent(grid.cell_centre(Cell::new(10, 10)), AgentParams::default());
        crowd.set_destination(id, grid.cell_centre(Cell::new(240, 10)));
        let mut waited = None;
        for tick in 0..600 {
            // The way a game that keeps the grid beside the crowd has to do it.
            let mut surface = GridSurface::new(&grid, Connectivity::Eight);
            crowd.step(dt(), &mut surface);
            assert_ne!(crowd.state(id), Some(AgentState::Stuck), "tick {tick}");
            // The full path goes round the far end of the wall.
            let round = Fixed::from_int(249);
            if crowd
                .remaining_path(id)
                .iter()
                .any(|c| c.position.y > round)
            {
                waited = Some(tick);
                break;
            }
        }
        let waited = waited.expect("the path never came");
        assert!(waited > 2, "the search was meant to take several steps");
    }

    // The same on a mesh that is rebuilt while agents walk it: the search in
    // progress starts again on the new polygons instead of reading old ids.
    let floors: Vec<[Vec3; 4]> = (0..40).map(|k| quad(2 * k, 0, 2 * k + 2, 4, 0)).collect();
    let input =
        |floors: &[[Vec3; 4]]| -> Vec<Vec<Vec3>> { floors.iter().map(|q| q.to_vec()).collect() };
    let outlines = input(&floors);
    let polygons: Vec<PolygonInput<'_>> = outlines
        .iter()
        .enumerate()
        .map(|(k, vertices)| PolygonInput {
            vertices,
            area: 0,
            region: u32::from(k >= 20),
        })
        .collect();
    let mut mesh = NavMesh::from_polygons(&polygons, &unmerged()).unwrap();
    let config = CrowdConfig {
        path_budget_per_step: 4,
        ..CrowdConfig::default()
    };
    let mut crowd = Crowd::new(config);
    let id = crowd.add_agent(Vec2::from_ints(1, 2), AgentParams::default());
    crowd.set_destination(id, Vec2::from_ints(79, 2));
    for tick in 0..1800 {
        if tick == 3 {
            let region: Vec<PolygonInput<'_>> =
                polygons.iter().filter(|p| p.region == 0).copied().collect();
            mesh.replace_region(0, &region, &unmerged()).unwrap();
        }
        let mut surface = NavMeshSurface::new(&mesh, AreaFilter::new(), Fixed::ZERO);
        crowd.step(dt(), &mut surface);
    }
    assert_eq!(crowd.state(id), Some(AgentState::Arrived));
}

#[test]
fn agents_keep_their_storey_when_the_mesh_is_rebuilt_and_find_a_floor_after_a_teleport() {
    let (ground, upper) = (quad(0, 0, 20, 6, 0), quad(0, 0, 20, 6, 4));
    let floors = [(&ground[..], 0), (&upper[..], 1)].map(|(vertices, region)| PolygonInput {
        vertices,
        area: 0,
        region,
    });
    let mut mesh = NavMesh::from_polygons(&floors, &unmerged()).unwrap();
    let mut crowd = Crowd::new(CrowdConfig::default());
    let below = crowd.add_agent_at(Vec3::from_ints(2, 0, 3), AgentParams::default());
    let above = crowd.add_agent_at(Vec3::from_ints(2, 4, 3), AgentParams::default());
    crowd.set_destination(below, Vec2::from_ints(18, 3));
    crowd.set_destination(above, Vec2::from_ints(18, 3));
    for tick in 0..600 {
        if tick == 60 {
            // The ground again, as it was: but its polygon gets a new id, and
            // the old ids now name the other floor.
            mesh.replace_region(0, &floors[..1], &unmerged()).unwrap();
        }
        let mut surface = NavMeshSurface::new(&mesh, AreaFilter::new(), Fixed::ZERO);
        crowd.step(dt(), &mut surface);
        assert_eq!(crowd.height(below), Some(Fixed::ZERO), "tick {tick}");
        assert_eq!(crowd.height(above), Some(Fixed::from_int(4)), "tick {tick}");
    }
    for id in [below, above] {
        assert_eq!(crowd.state(id), Some(AgentState::Arrived));
    }

    // A plateau ten up and the ground beside it: a plain teleport off the
    // plateau lands on the ground, the only floor there, and walks on.
    let (ground, plateau) = (quad(0, 0, 20, 6, 0), quad(30, 0, 40, 6, 10));
    let floors = [&ground[..], &plateau[..]].map(|vertices| PolygonInput {
        vertices,
        area: 0,
        region: 0,
    });
    let mesh = NavMesh::from_polygons(&floors, &unmerged()).unwrap();
    let mut surface = NavMeshSurface::new(&mesh, AreaFilter::new(), Fixed::ZERO);
    let mut crowd = Crowd::new(CrowdConfig::default());
    let id = crowd.add_agent_at(Vec3::from_ints(35, 10, 3), AgentParams::default());
    crowd.step(dt(), &mut surface);
    crowd.teleport(id, Vec2::from_ints(5, 3));
    crowd.set_destination(id, Vec2::from_ints(15, 3));
    for _ in 0..600 {
        crowd.step(dt(), &mut surface);
    }
    assert_eq!(crowd.state(id), Some(AgentState::Arrived));
    assert_eq!(crowd.height(id), Some(Fixed::ZERO));
}

#[test]
fn a_destination_in_the_plane_is_on_the_floor_under_it() {
    // Ground, and beside it a platform three up whose only way up is a ramp
    // at the far end, reached by a side corridor.
    let pieces = [
        quad(0, 0, 20, 6, 0),   // ground
        quad(0, 6, 20, 10, 0),  // corridor
        quad(20, 6, 40, 10, 0), // corridor
        quad(40, 6, 44, 10, 0), // corridor
        quad(40, 0, 44, 6, 0),  // foot of the ramp
        quad(20, 0, 30, 6, 3),  // platform
    ];
    let ramp = [
        Vec3::from_ints(30, 3, 0),
        Vec3::from_ints(40, 0, 0),
        Vec3::from_ints(40, 0, 6),
        Vec3::from_ints(30, 3, 6),
    ];
    let mut inputs: Vec<PolygonInput<'_>> = pieces
        .iter()
        .map(|vertices| PolygonInput {
            vertices: &vertices[..],
            area: 0,
            region: 0,
        })
        .collect();
    inputs.push(PolygonInput {
        vertices: &ramp,
        area: 0,
        region: 0,
    });
    let mesh = NavMesh::from_polygons(&inputs, &unmerged()).unwrap();
    let mut surface = NavMeshSurface::new(&mesh, AreaFilter::new(), Fixed::ZERO);
    let mut crowd = Crowd::new(CrowdConfig::default());
    let id = crowd.add_agent_at(Vec3::from_ints(5, 0, 3), AgentParams::default());
    // One unit inside the platform's edge, which is right beside the ground.
    let target = Vec2::from_ints(21, 3);
    crowd.set_destination(id, target);
    for _ in 0..1800 {
        crowd.step(dt(), &mut surface);
    }
    assert_eq!(crowd.state(id), Some(AgentState::Arrived));
    assert_eq!(crowd.height(id), Some(Fixed::from_int(3)));
    assert!(crowd.position(id).unwrap().distance(target) < Fixed::from_ratio(1, 5));
}

#[test]
fn short_trips_are_not_held_up_behind_a_long_search() {
    // The first agent asks for a point sealed in a box far away: its search
    // floods the grid for many steps. Twenty others behind it in slot order
    // ask for short trips.
    let mut grid = Grid::new(256, 256);
    for k in 200..=210 {
        for cell in [(k, 200), (k, 210), (200, k), (210, k)] {
            grid.set_blocked(Cell::new(cell.0, cell.1), true);
        }
    }
    let mut surface = GridSurface::new(&grid, Connectivity::Eight);
    let mut crowd = Crowd::new(CrowdConfig::default());
    let sealed = crowd.add_agent(grid.cell_centre(Cell::new(5, 5)), AgentParams::default());
    crowd.set_destination(sealed, grid.cell_centre(Cell::new(205, 205)));
    let short: Vec<_> = (0..20)
        .map(|k| {
            let id = crowd.add_agent(
                grid.cell_centre(Cell::new(10 + 2 * k, 20)),
                AgentParams::default(),
            );
            crowd.set_destination(id, grid.cell_centre(Cell::new(10 + 2 * k, 30)));
            id
        })
        .collect();
    for _ in 0..5 {
        crowd.step(dt(), &mut surface);
    }
    for &id in &short {
        assert_eq!(crowd.state(id), Some(AgentState::Moving));
        assert!(
            !crowd.remaining_path(id).is_empty(),
            "still waiting for a path"
        );
    }
    for _ in 0..600 {
        crowd.step(dt(), &mut surface);
    }
    for &id in &short {
        assert_eq!(crowd.state(id), Some(AgentState::Arrived));
    }
}
