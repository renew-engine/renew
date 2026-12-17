//! Navigation timings: a path across a 256 x 256 grid with walls, by A*
//! and by jump-point search, and a crowd of 100 and 400 agents crossing
//! a 64 x 64 grid in two opposing streams.
//!
//! The searches reuse their scratch, as a game would. The crowd is
//! rebuilt for each sample (a `Crowd` does not clone), warmed for 16
//! ticks so every agent has a path and is moving, then stepped 32 ticks
//! inside the measurement: divide the reported time by 32 for one tick.

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use renew_fixed::{Fixed, Vec2};
use renew_nav::{
    AgentParams, Cell, Connectivity, Crowd, CrowdConfig, Grid, GridSurface, JumpSearch, Search,
};

/// Ticks a crowd sample measures.
const CROWD_TICKS: u32 = 32;

/// A 256 x 256 grid crossed by walls every 32 columns, each with one
/// gap, alternating between the top and the bottom: the path has to
/// weave, so the search cannot run straight to the goal.
fn walled_grid() -> Grid {
    let mut grid = Grid::new(256, 256);
    for wall in 1..8 {
        let x = wall * 32;
        let gap_low = if wall % 2 == 0 { 8 } else { 232 };
        for y in 0..256 {
            if !(gap_low..gap_low + 16).contains(&y) {
                grid.set_blocked(Cell::new(x, y), true);
            }
        }
    }
    grid
}

/// A 64 x 64 open grid with four pillars, and `count` agents in two
/// streams heading for each other's side, warmed until they move.
fn crossing(count: u32) -> (Grid, Crowd) {
    let mut grid = Grid::new(64, 64).with_layout(Vec2::ZERO, Fixed::ONE);
    for (x, y) in [(20, 20), (40, 20), (20, 40), (40, 40)] {
        grid.stamp_obstacle(Cell::new(x, y), Cell::new(x + 3, y + 3));
    }
    let mut crowd = Crowd::new(CrowdConfig::default());
    let per_row = 20;
    for index in 0..count {
        let lane = (index / 2) % per_row;
        let rank = (index / 2) / per_row;
        let y = Fixed::from_int(12 + i32::try_from(lane * 2).unwrap_or(0));
        let depth = Fixed::from_int(i32::try_from(rank).unwrap_or(0));
        let (from, to) = if index % 2 == 0 {
            (Fixed::from_int(2) + depth, Fixed::from_int(61))
        } else {
            (Fixed::from_int(61) - depth, Fixed::from_int(2))
        };
        let agent = crowd.add_agent(Vec2::new(from, y), AgentParams::default());
        crowd.set_destination(agent, Vec2::new(to, y));
    }
    let mut surface = GridSurface::new(&grid, Connectivity::Eight);
    for _ in 0..16 {
        crowd.step(Fixed::from_ratio(1, 64), &mut surface);
    }
    (grid, crowd)
}

fn nav(c: &mut Criterion) {
    let grid = walled_grid();
    let (start, goal) = (Cell::new(2, 128), Cell::new(253, 128));
    let mut search = Search::new();
    let mut cells = Vec::new();
    c.bench_function("nav_astar_grid_256", |b| {
        b.iter(|| {
            grid.find_path(
                &mut search,
                black_box(start),
                black_box(goal),
                Connectivity::Eight,
                &mut cells,
            )
        });
    });
    let mut jump = JumpSearch::new();
    c.bench_function("nav_jps_grid_256", |b| {
        b.iter(|| jump.find_path(&grid, black_box(start), black_box(goal), &mut cells));
    });

    for count in [100_u32, 400] {
        c.bench_function(
            &format!("nav_crowd_{count}_agents_x{CROWD_TICKS}_ticks"),
            |b| {
                b.iter_batched(
                    || crossing(count),
                    |(grid, mut crowd)| {
                        let mut surface = GridSurface::new(&grid, Connectivity::Eight);
                        for _ in 0..CROWD_TICKS {
                            crowd.step(Fixed::from_ratio(1, 64), &mut surface);
                        }
                        black_box(crowd.digest());
                        (grid, crowd)
                    },
                    BatchSize::LargeInput,
                );
            },
        );
    }
}

criterion_group!(benches, nav);
criterion_main!(benches);
