//! Every public entry point answers for any argument: an error or a stated
//! result, in bounded time and memory. One test per module feeds each the
//! worst numbers there are.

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
    AgentId, AgentParams, AreaFilter, BakeConfig, Cell, Connectivity, Corner, Crowd, CrowdConfig,
    DistanceField, FlowField, Grid, GridSurface, JumpSearch, NavError, NavMesh, NavMeshConfig,
    NavMeshSurface, Neighbour, NextHopTable, OpenPlane, OrcaAgent, OrcaLine, PathQuery,
    PathScratch, PathService, PathTicket, PolygonInput, Search, Surface, WaypointGraph, alignment,
    approach_velocity, arrive, bake_polygons, cohesion, evade, flee, orca_agent_line,
    orca_segment_line, orca_solve, pursue, seek, separation, wander,
};
use renew_rng::{Rng, Seed, StreamId};

const WORST: [Fixed; 7] = [
    Fixed::MIN,
    Fixed::MAX,
    Fixed::ZERO,
    Fixed::EPSILON,
    Fixed::from_int(-1),
    Fixed::from_int(1),
    Fixed::from_int(1_000_000),
];

fn worst_points() -> Vec<Vec2> {
    WORST
        .iter()
        .flat_map(|&x| WORST.iter().map(move |&y| Vec2::new(x, y)))
        .collect()
}

const WORST_CELLS: [Cell; 6] = [
    Cell::new(i32::MIN, i32::MIN),
    Cell::new(i32::MAX, i32::MAX),
    Cell::new(-1, 0),
    Cell::new(0, i32::MAX),
    Cell::new(i32::MIN, 3),
    Cell::new(3, 3),
];

#[test]
fn search_and_service() {
    let grid = Grid::new(6, 6);
    let graph = grid.graph(Connectivity::Eight);
    let empty = Grid::new(0, 0);
    let mut search = Search::new();
    let mut path = Vec::new();
    for (start, goal) in [(u32::MAX, 0), (0, u32::MAX), (36, 2), (3, 3)] {
        let found = search.find_path(&graph, start, goal, &mut path);
        assert_eq!(found.is_some(), start == goal);
        let _ = search.find_path_bidirectional(&graph, start, goal, &mut path);
        let _ = search.find_path(&empty.graph(Connectivity::Four), start, goal, &mut path);
        assert!(search.path_to(u32::MAX, &mut path).is_none());
    }
    search.begin(&graph, 0, 35);
    assert_eq!(
        search.advance(&graph, 0),
        renew_nav::SearchStatus::InProgress
    );
    let mut field = DistanceField::new();
    field.build(&graph, &[u32::MAX, 99, 5], Some(Fixed::MIN));
    field.build(&graph, &[], Some(Fixed::MAX));
    assert_eq!(field.distance(u32::MAX), None);
    assert_eq!(field.next_hop(u32::MAX), None);

    let mut service = PathService::new();
    service.set_max_expansions_per_request(u32::MAX);
    let ticket = service.request(u32::MAX, u32::MAX, i32::MIN);
    let other = service.request(0, 35, i32::MAX);
    assert_eq!(service.update(&graph, u64::MAX, 0), 0);
    service.update(&graph, 0, u32::MAX);
    assert!(service.take(ticket).is_some() && service.take(other).is_some());
    assert!(!service.cancel(PathTicket(u32::MAX)));
    let _ = service.digest();
}

#[test]
fn grids() {
    // Absurd sizes are cut down, not allocated.
    let huge = Grid::new(u32::MAX, u32::MAX);
    assert!(u64::from(huge.width()) * u64::from(huge.height()) <= 1 << 24);
    drop(huge);

    let mut search = Search::new();
    let mut jumps = JumpSearch::new();
    let mut cells = Vec::new();
    let mut rng = Rng::new(Seed::from_u64(1), StreamId::from_name("hostile"));
    for cell_size in WORST {
        let mut grid = Grid::new(9, 7).with_layout(Vec2::new(Fixed::MAX, Fixed::MIN), cell_size);
        for cell in WORST_CELLS {
            for cost in WORST {
                grid.set_cost(cell, cost);
            }
            grid.set_blocked(cell, true);
            grid.set_blocked(cell, false);
            let _ = (
                grid.cost(cell),
                grid.is_walkable(cell),
                grid.node(cell),
                grid.cell_centre(cell),
            );
            for other in WORST_CELLS {
                grid.stamp_obstacle(cell, other);
                grid.unstamp_obstacle(cell, other);
                let _ = grid.find_path(&mut search, cell, other, Connectivity::Eight, &mut cells);
                let _ = jumps.find_path(&grid, cell, other, &mut cells);
                let _ = (grid.line_of_sight(cell, other), grid.line_cost(cell, other));
            }
            let _ = grid.nearest_walkable(cell, u32::MAX);
        }
        for point in worst_points() {
            let _ = grid.cell_at(point);
            for radius in WORST {
                grid.stamp_circle(point, radius, true);
                grid.stamp_circle(point, radius, false);
            }
        }
        let _ = (
            grid.cell(u32::MAX),
            grid.random_walkable(&mut rng),
            grid.digest(),
        );
        let mut field = FlowField::new();
        field.build(&grid, &WORST_CELLS, Connectivity::Four);
        for cell in WORST_CELLS {
            let _ = (
                field.distance(cell),
                field.next_cell(cell),
                field.direction(cell),
            );
        }
        let mut path = WORST_CELLS.to_vec();
        grid.smooth_path(&mut path);
        let _ = grid.first_blocked(&WORST_CELLS);
    }
}

#[test]
fn waypoint_graphs() {
    let mut graph = WaypointGraph::new();
    assert_eq!(graph.nearest_node(Vec3::ZERO), None);
    assert!(NextHopTable::build(&graph).is_ok());
    for &x in &WORST {
        graph.add_node(Vec3::new(x, Fixed::MAX, Fixed::MIN), u8::MAX);
    }
    assert_eq!(graph.add_edge(0, 99, None), Err(NavError::IndexOutOfRange));
    assert_eq!(
        graph.add_edge_pair(u32::MAX, 0, None),
        Err(NavError::IndexOutOfRange)
    );
    for (k, &cost) in WORST.iter().enumerate() {
        let edge = graph
            .add_edge(k as u32, (k as u32 + 1) % 7, Some(cost))
            .unwrap();
        graph.add_edge(k as u32, (k as u32 + 3) % 7, None).unwrap();
        graph.set_area_cost(k as u8, cost);
        graph.set_edge_enabled(edge, k % 2 == 0);
    }
    graph.set_edge_enabled(u32::MAX, true);
    let _ = (
        graph.edge_enabled(u32::MAX),
        graph.edge_nodes(u32::MAX),
        graph.position(u32::MAX),
    );
    let mut search = Search::new();
    let mut path = Vec::new();
    for from in [0, 3, u32::MAX] {
        for to in [6, u32::MAX] {
            let _ = graph.find_path(&mut search, from, to, &mut path);
        }
    }
    let mut table = NextHopTable::build(&graph).unwrap();
    assert!(table.rebuild_destinations(&graph, u32::MAX, u32::MAX));
    assert!(table.rebuild_destinations(&graph, 3, u32::MAX));
    let _ = (
        table.next_hop(u32::MAX, 0),
        table.hop_count(0, u32::MAX),
        table.route(u32::MAX, 0, &mut path),
    );
    table.nearest_by_hops(u32::MAX, usize::MAX, |_| true, &mut path);
    table.nearest_by_hops(0, usize::MAX, |_| true, &mut path);
    let _ = (graph.digest(), table.digest());
}

fn square_mesh() -> NavMesh {
    let outline = [
        Vec3::from_ints(0, 0, 0),
        Vec3::from_ints(4, 0, 0),
        Vec3::from_ints(4, 0, 4),
        Vec3::from_ints(0, 0, 4),
    ];
    NavMesh::from_polygons(
        &[PolygonInput {
            vertices: &outline,
            area: u8::MAX,
            region: u32::MAX,
        }],
        &NavMeshConfig::default(),
    )
    .unwrap()
}

#[test]
fn navigation_meshes() {
    let config = NavMeshConfig {
        max_slope: Angle::from_degrees(-400),
        merge_convex: true,
        max_poly_verts: 0,
        max_height_error: Fixed::MIN,
    };
    assert_eq!(
        NavMesh::from_polygons(&[], &config).err(),
        Some(NavError::EmptyInput)
    );
    // Degenerate, collinear and extreme outlines are refused, not built.
    let extremes: Vec<Vec3> = WORST
        .iter()
        .map(|&x| Vec3::new(x, Fixed::MAX, Fixed::MIN))
        .collect();
    for vertices in [&extremes[..], &extremes[..2], &[]] {
        let polygon = PolygonInput {
            vertices,
            area: 0,
            region: 0,
        };
        assert!(NavMesh::from_polygons(&[polygon], &config).is_err());
    }
    let corners = [
        Vec3::new(Fixed::MIN, Fixed::MIN, Fixed::MIN),
        Vec3::new(Fixed::MAX, Fixed::MAX, Fixed::MIN),
        Vec3::new(Fixed::MAX, Fixed::MIN, Fixed::MAX),
    ];
    let _ = NavMesh::from_triangles(&corners, &[0, 1, 2, 2, 1, 0], 0, 0, &config);
    assert!(NavMesh::from_triangles(&corners, &[0, 1], 0, 0, &config).is_err());
    assert!(NavMesh::from_triangles(&corners, &[0, 1, 9], 0, 0, &config).is_err());

    let mut mesh = square_mesh();
    let mut filter = AreaFilter::new();
    for (area, &cost) in WORST.iter().enumerate() {
        filter.set_cost(area as u8 * 37, cost);
    }
    filter.set_walkable(u8::MAX, true);
    let mut search = Search::new();
    let mut path = Vec::new();
    let mut corridor = Vec::new();
    let mut rng = Rng::new(Seed::from_u64(2), StreamId::from_name("hostile"));
    for &x in &WORST {
        for &y in &WORST {
            let point = Vec3::new(x, y, Fixed::MAX);
            let other = Vec3::new(y, Fixed::MIN, x);
            let _ = (
                mesh.locate(point),
                mesh.locate_near(point, y),
                mesh.nearest_point(point, x),
            );
            for poly in [0, u32::MAX] {
                let _ = mesh.height_at(poly, point);
                let _ = mesh.raycast(poly, point, other, &filter);
                let _ = mesh.move_along(poly, point, other, &filter);
                let _ = (
                    mesh.poly_area(poly),
                    mesh.poly_region(poly),
                    mesh.poly_centre(poly),
                );
                let _ = mesh.poly_neighbour(poly, usize::MAX);
            }
            let _ = mesh.find_path(&mut search, &filter, point, other, x, &mut path);
            let _ = mesh.find_nearest_path(&mut search, &filter, other, point, y, &mut path);
            let _ = mesh.add_link(point, other, true, u8::MAX, Some(x));
        }
    }
    mesh.straight_path(
        &[u32::MAX, 0, 7],
        Vec3::ZERO,
        Vec3::ZERO,
        Fixed::MIN,
        &mut path,
    );
    mesh.straight_path(&[], Vec3::ZERO, Vec3::ZERO, Fixed::MAX, &mut path);
    let _ = mesh.find_corridor(&mut search, &filter, u32::MAX, 0, &mut corridor);
    mesh.set_link_enabled(u32::MAX, false);
    mesh.set_poly_area(u32::MAX, 3);
    let _ = (
        mesh.link(u32::MAX),
        mesh.link_ends(u32::MAX),
        mesh.random_point(&mut rng, &filter),
    );
    mesh.remove_region(12345);
    mesh.remove_region(u32::MAX);
    assert_eq!(mesh.poly_count(), 0);
    let _ = (
        mesh.locate(Vec3::ZERO),
        mesh.random_point(&mut rng, &filter),
        mesh.digest(),
    );
    assert!(!mesh.find_path(
        &mut search,
        &filter,
        Vec3::ZERO,
        Vec3::ZERO,
        Fixed::ZERO,
        &mut path
    ));
}

#[test]
fn baking() {
    let vertices = [
        Vec3::from_ints(0, 0, 0),
        Vec3::from_ints(6, 0, 0),
        Vec3::from_ints(6, 0, 6),
        Vec3::from_ints(0, 0, 6),
    ];
    let indices = [0u32, 3, 2, 0, 2, 1];
    assert!(bake_polygons(&[], &[], &BakeConfig::default()).is_err());
    assert!(bake_polygons(&vertices, &[0, 1], &BakeConfig::default()).is_err());
    assert!(bake_polygons(&vertices, &[0, 1, 99], &BakeConfig::default()).is_err());
    // Each field in turn takes each of the worst values; every bake returns.
    for &value in &WORST {
        let configs = [
            BakeConfig {
                cell_size: value,
                ..BakeConfig::default()
            },
            BakeConfig {
                cell_height: value,
                ..BakeConfig::default()
            },
            BakeConfig {
                agent_height: value,
                ..BakeConfig::default()
            },
            BakeConfig {
                agent_radius: value,
                ..BakeConfig::default()
            },
            BakeConfig {
                max_climb: value,
                ..BakeConfig::default()
            },
            BakeConfig {
                min_region_cells: u32::MAX,
                ..BakeConfig::default()
            },
            BakeConfig {
                max_slope: Angle::from_radians(value),
                ..BakeConfig::default()
            },
            BakeConfig {
                bounds: Some((Vec2::new(value, Fixed::MAX), Vec2::new(Fixed::MIN, value))),
                ..BakeConfig::default()
            },
            BakeConfig {
                bounds: Some((Vec2::new(value, value), Vec2::new(value, value))),
                agent_radius: Fixed::MAX,
                ..BakeConfig::default()
            },
        ];
        for config in &configs {
            // A cell so small that the level needs millions of columns is
            // refused rather than attempted.
            if config.cell_size > Fixed::ZERO && config.cell_size < Fixed::from_ratio(1, 64) {
                assert_eq!(
                    bake_polygons(&vertices, &indices, config).err(),
                    Some(NavError::TooManyNodes)
                );
                continue;
            }
            let _ = bake_polygons(&vertices, &indices, config);
            let _ = NavMesh::bake(&vertices, &indices, config);
        }
    }
    // Geometry at the ends of the number line.
    let far: Vec<Vec3> = WORST.iter().map(|&x| Vec3::new(x, x, Fixed::MAX)).collect();
    let _ = bake_polygons(&far, &[0, 1, 2, 3, 4, 5, 6, 0, 1], &BakeConfig::default());
}

#[test]
fn steering_and_avoidance() {
    let mut rng = Rng::new(Seed::from_u64(3), StreamId::from_name("hostile"));
    let points = worst_points();
    let neighbours: Vec<Neighbour> = points
        .iter()
        .map(|&p| Neighbour {
            position: p,
            velocity: -p,
        })
        .collect();
    let mut scratch = Vec::new();
    let mut lines: Vec<OrcaLine> = Vec::new();
    for (k, &p) in points.iter().enumerate() {
        let q = points[(k * 7 + 3) % points.len()];
        let speed = WORST[k % WORST.len()];
        let other = WORST[(k / 7) % WORST.len()];
        let _ = (
            seek(p, q, speed),
            flee(p, q, speed),
            arrive(p, q, speed, other),
        );
        let _ = (pursue(p, q, p, speed), evade(p, q, q, speed));
        let _ = approach_velocity(p, q, speed, other);
        let _ = (
            separation(p, &neighbours, speed),
            cohesion(p, &neighbours, speed),
            alignment(p, &neighbours, speed),
        );
        let _ = wander(p, Angle::from_radians(speed), &mut rng);
        let me = OrcaAgent {
            position: p,
            velocity: q,
            radius: speed,
        };
        let them = OrcaAgent {
            position: q,
            velocity: p,
            radius: other,
        };
        lines.push(orca_agent_line(&me, &them, speed, other, other));
        if let Some(line) = orca_segment_line(&me, p, q, other) {
            lines.push(line);
        }
        let _ = orca_solve(&lines, usize::MAX, speed, q, &mut scratch);
        let _ = orca_solve(&lines, k % 5, other, p, &mut scratch);
        if lines.len() > 12 {
            lines.clear();
        }
    }
    assert_eq!(
        orca_solve(&[], 3, Fixed::ONE, Vec2::ZERO, &mut scratch),
        Vec2::ZERO
    );
}

#[test]
fn crowds_and_surfaces() {
    let points = worst_points();
    let grid = Grid::new(8, 8);
    let mesh = square_mesh();
    for (round, &value) in WORST.iter().enumerate() {
        let config = CrowdConfig {
            cell_size: value,
            stuck_ticks: if round % 2 == 0 { 0 } else { u16::MAX },
            stuck_speed_fraction: value,
            max_repaths_per_step: if round % 3 == 0 { 0 } else { u16::MAX },
            path_budget_per_step: if round % 2 == 0 { u32::MAX } else { 1 },
            max_path_expansions: u32::from(round % 3 != 1),
            quick_path_expansions: [0, 1, u32::MAX][round % 3],
            separation_passes: u8::MAX,
        };
        let params = |k: usize| {
            let pick = |n: usize| WORST[(k + n + round) % WORST.len()];
            AgentParams {
                radius: pick(0),
                height: pick(1),
                max_speed: pick(2),
                max_accel: pick(3),
                turn_rate: pick(4),
                time_horizon: pick(5),
                obstacle_time_horizon: pick(6),
                neighbour_distance: pick(7),
                look_ahead: pick(8),
                side_bias: pick(9),
                slow_radius: pick(10),
                stop_distance: pick(11),
                max_neighbours: u8::MAX,
                priority: k as u8,
                layer: u32::MAX,
                avoid_mask: u32::MAX,
                separation_weight: pick(12),
                avoidance: !k.is_multiple_of(4),
            }
        };
        let mut crowd = Crowd::new(config);
        let ids: Vec<AgentId> = (0..24)
            .map(|k| {
                let id = if k % 2 == 0 {
                    crowd.add_agent(points[(k * 5 + round) % points.len()], params(k))
                } else {
                    let p = points[(k * 3 + round) % points.len()];
                    crowd.add_agent_at(Vec3::new(p.x, WORST[k % 7], p.y), params(k))
                };
                match k % 5 {
                    0 => crowd.set_destination(id, points[(k * 11) % points.len()]),
                    1 => crowd.set_destination_at(id, Vec3::new(value, Fixed::MAX, Fixed::MIN)),
                    2 => crowd.set_desired_velocity(id, points[(k * 13) % points.len()]),
                    3 => crowd.set_path(
                        id,
                        &[
                            Corner::at(points[k]),
                            Corner {
                                position: points[k + 9],
                                hint: u32::MAX - 1,
                                link: true,
                                tag: 7,
                            },
                        ],
                    ),
                    _ => crowd.stop(id),
                };
                id
            })
            .collect();
        for k in 0..12 {
            let (a, b) = (
                points[(k * 17 + round) % points.len()],
                points[(k * 19) % points.len()],
            );
            if k % 2 == 0 {
                crowd.add_obstacle(a, b);
            } else {
                crowd.add_boundary(a, b);
            }
        }
        let mut on_grid = GridSurface::new(&grid, Connectivity::Eight).with_snap_radius(u32::MAX);
        let mut on_mesh = NavMeshSurface::new(&mesh, AreaFilter::new(), value)
            .with_snap_distance(value)
            .with_vertical_reach(value);
        for (tick, &dt) in WORST.iter().chain(&WORST).enumerate() {
            match tick % 3 {
                0 => crowd.step(dt, &mut OpenPlane),
                1 => crowd.step(dt, &mut on_grid),
                _ => crowd.step(dt, &mut on_mesh),
            }
            let id = ids[tick % ids.len()];
            crowd.teleport(id, points[(tick * 23) % points.len()]);
            crowd.teleport_to(ids[(tick + 5) % ids.len()], Vec3::new(dt, dt, dt));
            crowd.request_repath(id);
            crowd.set_hint(id, tick as u32 * 1_000_003);
            if let Some(p) = crowd.params_mut(id) {
                p.layer = tick as u32;
            }
        }
        crowd.invalidate_paths();
        let mut out = Vec::new();
        crowd.neighbours(points[round], Fixed::MAX, &mut out);
        crowd.neighbours(points[round], Fixed::MIN, &mut out);
        let stale = AgentId {
            index: u32::MAX,
            generation: 0,
        };
        assert!(!crowd.remove_agent(stale) && !crowd.teleport(stale, Vec2::ZERO));
        assert!(crowd.position(stale).is_none() && crowd.remaining_path(stale).is_empty());
        for id in ids {
            let _ = (
                crowd.world_position(id),
                crowd.height(id),
                crowd.facing(id),
                crowd.destination(id),
            );
            assert!(crowd.remove_agent(id));
        }
        crowd.clear_obstacles();
        crowd.step(Fixed::ONE, &mut OpenPlane);
        let _ = crowd.digest();
        assert!(crowd.is_empty());

        // The surfaces on their own.
        let mut corners = Vec::new();
        for &p in &points {
            let q = Vec2::new(p.y, value);
            for hint in [0, u32::MAX] {
                let _ = (
                    on_grid.move_along(hint, p, q),
                    on_grid.can_skip(hint, p, q, p),
                );
                let _ = (
                    on_mesh.move_along(hint, p, q),
                    on_mesh.can_skip(hint, p, q, p),
                );
                let _ = (
                    on_mesh.locate(hint, p, Some(value)),
                    on_mesh.locate(hint, q, None),
                );
                let _ = (on_mesh.height(hint, p), on_mesh.lift(hint, q));
                let _ = on_grid.find_corners(hint, p, q, &mut corners);
                let _ = on_mesh.find_corners(hint, q, p, &mut corners);
            }
        }
        let query = PathQuery {
            hint: 0,
            from: Vec2::ONE,
            to: Vec2::new(Fixed::MAX, Fixed::MIN),
            from_height: Some(value),
            to_height: Some(value),
            max_expansions: 1,
        };
        let mut scratch = PathScratch::new();
        // Asking to go on with a search that was never started begins it.
        let _ = on_mesh.advance_path(&query, 0, &mut scratch, &mut corners);
        on_mesh.start_path(&query, &mut scratch);
        let _ = on_mesh.advance_path(&query, 0, &mut scratch, &mut corners);
        assert!(
            on_mesh
                .advance_path(&query, u32::MAX, &mut scratch, &mut corners)
                .outcome
                .is_some()
        );
        let _ = on_grid.advance_path(&query, u32::MAX, &mut scratch, &mut corners);
    }
}
