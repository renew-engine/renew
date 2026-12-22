//! Regression tests for review findings against the tile map crate, each written to fail on
//! the code the review read.

// A test harness: a failed step is the test failing.
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap
)]

use renew_fixed::{Fixed, Vec2};
use renew_tilemap::{
    CollisionCache, CollisionOptions, CostGrid, Grid, HexLayout, HexOrientation, Layer, LayerId,
    MapError, NavCost, Polygon, PolygonError, Ray, StaggerIndex, Tile, TileCollision, TileCoord,
    TileLayer, TileMap, TileRect, TileSet, build_geometry, cast_ray, cast_ray_collision, cost_grid,
    ray_cells,
};

fn unit_map(rows: &[&str]) -> (TileMap, LayerId) {
    let mut set = TileSet::new("s", 1, 1, 4).expect("set");
    set.set_collision(1, Some(TileCollision::full()))
        .expect("wall");
    let mut map = TileMap::new(Grid::orthogonal(1, 1).expect("grid"));
    map.add_tile_set(set).expect("set");
    let layer = map
        .add_layer(Layer::Tiles(TileLayer::new("l")))
        .expect("layer");
    for (y, row) in rows.iter().enumerate() {
        for (x, ch) in row.bytes().enumerate() {
            if ch == b'#' {
                map.put(layer, TileCoord::new(x as i32, y as i32), Tile::new(0, 1))
                    .expect("put");
            }
        }
    }
    (map, layer)
}

/// B1: a declared tile count costs nothing until tiles carry data.
#[test]
fn b1_tile_sets_store_only_tiles_with_data() {
    let mut set = TileSet::new("big", 16, 16, Tile::MAX_ID + 1).expect("set");
    assert_eq!(set.tile_count(), Tile::MAX_ID + 1);
    assert_eq!(set.tiles().count(), 0);
    assert!(set.tile(Tile::MAX_ID).is_some());
    set.tile_mut(7).expect("tile").class = "door".into();
    assert_eq!(set.tiles().map(|(id, _)| id).collect::<Vec<_>>(), [7]);
}

/// M1: a ray starting exactly on a cell corner walks like one starting a hair away.
#[test]
fn m1_rays_from_corners_walk_on() {
    // A wall column at x = 0 on rows 0..3 (one world unit per cell, +Y up). The ray starts at
    // world (4, -1), the corner shared by cells (3, 0), (4, 0), (3, 1) and (4, 1), and runs
    // left and slightly down: it meets the wall's right side at x = 1, t = 3.
    let (map, layer) = unit_map(&["#....", "#....", "#....", "#...."]);
    let grid = map.grid();
    let ray = Ray {
        origin: Vec2::new(Fixed::from_int(4), -Fixed::ONE),
        direction: Vec2::new(-Fixed::ONE, -Fixed::from_ratio(1, 4)),
    };
    let mut cells = Vec::new();
    ray_cells(grid, &ray, Fixed::from_int(10), &mut cells);
    assert!(cells.len() > 3, "{cells:?}");
    let hit = cast_ray(&map, layer, &ray, Fixed::from_int(10), |_, t| t.id() == 1)
        .expect("layer")
        .expect("reaches the wall");
    assert_eq!(hit.cell.x, 0);
    let hit = cast_ray_collision(&map, layer, &ray, Fixed::from_int(10), u32::MAX)
        .expect("layer")
        .expect("reaches the wall");
    assert_eq!(hit.t, Fixed::from_int(3));
    // Every grid kind: rays from every corner of a cell walk past their first cell.
    let grids = [
        Grid::orthogonal(16, 16).expect("g"),
        Grid::isometric(32, 16).expect("g"),
        Grid::staggered(32, 16, renew_tilemap::StaggerAxis::Y, StaggerIndex::Odd).expect("g"),
        Grid::hexagonal(
            28,
            32,
            8,
            HexOrientation::PointyTop,
            HexLayout::Offset(StaggerIndex::Odd),
        )
        .expect("g"),
        Grid::hexagonal(32, 28, 8, HexOrientation::FlatTop, HexLayout::Axial).expect("g"),
    ];
    let dirs = [
        (1, 0),
        (-1, 0),
        (0, 1),
        (0, -1),
        (3, 1),
        (-3, 1),
        (1, -3),
        (-2, -5),
        (1, 1),
        (-1, -1),
    ];
    for g in grids {
        let poly = g.tile_polygon(TileCoord::new(2, 3));
        for &corner in poly.points() {
            for (dx, dy) in dirs {
                let ray = Ray {
                    origin: corner,
                    direction: Vec2::new(Fixed::from_int(dx), Fixed::from_int(dy)),
                };
                let mut cells = Vec::new();
                ray_cells(&g, &ray, Fixed::from_int(200), &mut cells);
                assert!(
                    cells.len() > 2,
                    "{g:?} from {corner:?} along ({dx}, {dy}): {cells:?}"
                );
                for w in cells.windows(2) {
                    assert_eq!(g.distance(w[0], w[1]), 1, "{g:?}: {cells:?}");
                }
            }
        }
    }
}

/// M4: long polygons are refused up front instead of taking quadratic time.
#[test]
fn m4_polygons_have_a_vertex_cap() {
    let n = renew_tilemap::MAX_POLYGON_POINTS + 1;
    let pts: Vec<[i32; 2]> = (0..n as i32).map(|i| [i, i * i % 7]).collect();
    assert_eq!(
        Polygon::new(&pts),
        Err(PolygonError::TooManyPoints { found: n })
    );
}

/// M4: properties built from many names, in any order, cost n log n.
#[test]
fn m4_properties_build_in_bulk() {
    let names: Vec<(String, renew_tilemap::PropertyValue)> = (0..50_000)
        .rev()
        .map(|i| (format!("p{i:06}"), renew_tilemap::PropertyValue::Int(i)))
        .chain([("p000003".to_owned(), renew_tilemap::PropertyValue::Int(-1))])
        .collect();
    let props = renew_tilemap::Properties::from_entries(names);
    assert_eq!(props.len(), 50_000);
    assert_eq!(
        props.int("p000003"),
        Some(-1),
        "the last of a repeated name wins"
    );
}

/// M5: an atlas whose arithmetic overflows answers `None`, not a panic.
#[test]
fn m5_atlas_rect_is_checked() {
    let mut set = TileSet::new("s", 16, 16, 4).expect("set");
    set.atlas = Some(renew_tilemap::Atlas {
        image: "a.png".into(),
        width: 64,
        height: 64,
        margin: u32::MAX,
        spacing: u32::MAX,
        columns: 2,
    });
    assert_eq!(set.atlas_rect(3), None);
}

/// M6: a whole-region build over a huge, nearly empty region costs what is stored.
#[test]
fn m6_region_builds_cost_what_is_stored() {
    let (mut map, layer) = unit_map(&["#"]);
    map.put(layer, TileCoord::new(1 << 20, 1 << 20), Tile::new(0, 1))
        .expect("far");
    let region = TileRect::new(
        TileCoord::new(0, 0),
        TileCoord::new((1 << 20) + 1, (1 << 20) + 1),
    );
    let g = build_geometry(&map, layer, region, CollisionOptions::BOTH).expect("geometry");
    assert_eq!((g.rects.len(), g.loops.len()), (2, 2));
}

/// M7: holes touching at a corner come out as separate simple loops.
#[test]
fn m7_loops_are_simple() {
    for rows in [
        &["#####", "#.###", "##.##", "#####"][..],
        &["###.", "#.#.", "##..", "...."][..],
        &["#######", "#.#.#.#", "##.#.##", "#.#.#.#", "#######"][..],
    ] {
        let (map, layer) = unit_map(rows);
        let bounds = map
            .tile_layer(layer)
            .expect("layer")
            .bounds()
            .expect("cells");
        let g = build_geometry(&map, layer, bounds, CollisionOptions::OUTLINES).expect("geometry");
        for l in &g.loops {
            let mut pts = l.points.clone();
            pts.sort_unstable_by_key(|p| (p.x, p.y));
            let before = pts.len();
            pts.dedup();
            assert_eq!(
                pts.len(),
                before,
                "{rows:?}: loop repeats a corner: {:?}",
                l.points
            );
        }
    }
}

/// m1: costs below one survive the export.
#[test]
fn m1_cost_grid_keeps_cheap_tiles() {
    let (mut map, layer) = unit_map(&["."]);
    map.tile_set_mut(0)
        .expect("set")
        .tile_mut(2)
        .expect("road")
        .nav = NavCost::Cost(Fixed::HALF);
    map.put(layer, TileCoord::new(0, 0), Tile::new(0, 2))
        .expect("road");
    let g: CostGrid = cost_grid(
        &map,
        &[layer],
        TileRect::from_size(TileCoord::new(0, 0), 1, 1),
        None,
    )
    .expect("grid");
    assert_eq!(g.cost(TileCoord::new(0, 0)), Some(Fixed::HALF));
}

/// m2: tiles of the last tile set round-trip through their bits.
#[test]
fn m2_last_tile_set_round_trips() {
    let t = Tile::new(Tile::MAX_SET, 7).expect("tile");
    assert_eq!(Tile::from_bits(t.to_bits()), Some(t));
}

/// m3: hexagonal lookups at the edge of the fixed-point range do not overflow.
#[test]
fn m3_hex_lookup_at_extremes() {
    let g = Grid::hexagonal(
        32768,
        32768,
        32768,
        HexOrientation::PointyTop,
        HexLayout::Offset(StaggerIndex::Odd),
    )
    .expect("grid");
    for p in [
        Vec2::new(Fixed::MAX, Fixed::MAX),
        Vec2::new(Fixed::MIN, Fixed::MAX),
        Vec2::new(Fixed::MAX, Fixed::MIN),
        Vec2::new(Fixed::MIN, Fixed::MIN),
    ] {
        let _ = g.world_to_tile(p);
    }
}

/// m4: change lists are replayed only when every tile and cell is valid on the map they are
/// applied to.
#[test]
fn m4_apply_validates() {
    let (mut source, layer) = unit_map(&["."]);
    let list = source
        .set_tile(layer, TileCoord::new(100, 100), Tile::new(0, 1))
        .expect("set");
    // A bounded map with the same layer id but no tile sets.
    let mut target = TileMap::new(Grid::orthogonal(1, 1).expect("grid"))
        .with_bounds(TileRect::from_size(TileCoord::new(0, 0), 4, 4));
    target
        .add_layer(Layer::Tiles(TileLayer::new("l")))
        .expect("layer");
    let digest = target.digest();
    assert!(matches!(
        target.apply(&list, renew_tilemap::Apply::Redo),
        Err(MapError::OutOfBounds { .. } | MapError::UnknownTileSet { .. })
    ));
    assert_eq!(target.digest(), digest);
}

/// m6: reading a tile set without changing a shape does not rebuild collision.
#[test]
fn m6_tile_set_access_keeps_the_cache() {
    let (mut map, layer) = unit_map(&["#.#"]);
    let mut cache = CollisionCache::new(layer, CollisionOptions::BOTH);
    let mut changed = Vec::new();
    cache.update(&map, &mut changed).expect("update");
    let before = map.shape_revision();
    map.tile_set_mut(0)
        .expect("set")
        .tile_mut(1)
        .expect("tile")
        .class = "wall".into();
    assert_eq!(map.shape_revision(), before);
    map.tile_set_mut(0)
        .expect("set")
        .set_collision(2, Some(TileCollision::full()))
        .expect("collision");
    assert_ne!(map.shape_revision(), before);
}

/// m5: a ray skips empty space instead of walking it cell by cell (and giving up after
/// `MAX_RAY_CELLS`).
#[test]
fn m5_rays_skip_empty_space() {
    let (mut map, layer) = unit_map(&["#"]);
    let far = 10_000_000;
    map.put(layer, TileCoord::new(far, 0), Tile::new(0, 1))
        .expect("far wall");
    let ray = Ray {
        origin: Vec2::new(Fixed::from_int(2), -Fixed::HALF),
        direction: Vec2::new(Fixed::ONE, Fixed::ZERO),
    };
    let hit = cast_ray(&map, layer, &ray, Fixed::from_int(2 * far), |_, t| {
        t.id() == 1
    })
    .expect("layer")
    .expect("reaches the far wall");
    assert_eq!(hit.cell, TileCoord::new(far, 0));
    assert_eq!(hit.t, Fixed::from_int(far - 2));
    let hit = cast_ray_collision(&map, layer, &ray, Fixed::from_int(2 * far), u32::MAX)
        .expect("layer")
        .expect("reaches the far wall");
    assert_eq!(hit.point.x, Fixed::from_int(far));
    // Pointing away from everything stored: nothing, at once.
    let away = Ray {
        origin: Vec2::new(Fixed::from_int(-5), -Fixed::HALF),
        direction: Vec2::new(-Fixed::ONE, Fixed::ZERO),
    };
    assert!(
        cast_ray(&map, layer, &away, Fixed::from_int(2 * far), |_, _| true)
            .expect("layer")
            .is_none()
    );
}

/// m5: skipping empty chunks finds exactly the wall a cell-by-cell walk finds.
#[test]
fn m5_skipping_agrees_with_walking() {
    let mut seed = 0x1234_5678_u64;
    let mut next = |n: i64| {
        seed = seed
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((seed >> 33) as i64).rem_euclid(n)
    };
    for grid in [
        Grid::orthogonal(1, 1).expect("g"),
        Grid::isometric(2, 1).expect("g"),
        Grid::orthogonal(16, 8)
            .expect("g")
            .with_scale(Vec2::new(
                Fixed::from_ratio(1, 16),
                Fixed::from_ratio(1, 16),
            ))
            .expect("s"),
    ] {
        let (mut map, layer) = unit_map(&[]);
        map.set_grid(grid);
        for _ in 0..60 {
            let c = TileCoord::new((next(400) - 200) as i32, (next(400) - 200) as i32);
            map.put(layer, c, Tile::new(0, 1)).expect("wall");
        }
        for _ in 0..300 {
            let origin = Vec2::new(
                Fixed::from_bits(next(400 << 16) - (200 << 16)),
                Fixed::from_bits(next(400 << 16) - (200 << 16)),
            );
            let direction = Vec2::new(
                Fixed::from_bits(next(2 << 16) - (1 << 16)),
                Fixed::from_bits(next(2 << 16) - (1 << 16)),
            );
            let ray = Ray { origin, direction };
            let max_t = Fixed::from_int(600);
            let hit = cast_ray(&map, layer, &ray, max_t, |_, _| true).expect("layer");
            let mut cells = Vec::new();
            ray_cells(map.grid(), &ray, max_t, &mut cells);
            let first = cells.iter().copied().find(|&c| map.get(layer, c).is_some());
            assert_eq!(hit.map(|h| h.cell), first, "{grid:?} {ray:?}");
        }
    }
}

/// m8: a chunk holding a few cells keeps a short list; filling and emptying it switches form
/// without changing what it holds or the digest.
#[test]
fn m8_sparse_chunks_hold_what_dense_ones_do() {
    let (mut map, layer) = unit_map(&[]);
    let (mut other, other_layer) = unit_map(&[]);
    // Fill a whole chunk on one map (dense), and only the same final cells on the other.
    for i in 0..1024 {
        let c = TileCoord::new(i % 32, i / 32);
        map.put(layer, c, Tile::new(0, 1)).expect("fill");
    }
    for i in 0..1024 {
        if i % 97 != 0 {
            let c = TileCoord::new(i % 32, i / 32);
            map.put(layer, c, None).expect("clear");
        }
    }
    for i in (0..1024).filter(|i| i % 97 == 0) {
        let c = TileCoord::new(i % 32, i / 32);
        other.put(other_layer, c, Tile::new(0, 1)).expect("put");
    }
    assert_eq!(map.digest(), other.digest());
    let a: Vec<_> = map.tile_layer(layer).expect("l").cells().collect();
    let b: Vec<_> = other.tile_layer(other_layer).expect("l").cells().collect();
    assert_eq!(a, b);
    assert_eq!(a.len(), 11);
    let view = map
        .tile_layer(layer)
        .expect("l")
        .chunk(renew_tilemap::ChunkCoord::new(0, 0))
        .expect("chunk");
    assert_eq!(view.tiles().count(), 11);
    assert_eq!(view.get(0, 0), Tile::new(0, 1));
    assert_eq!(view.get(1, 0), None);
}

/// m8: maps holding the same cells compare equal whichever form their chunks took.
#[test]
fn m8_equal_cells_compare_equal() {
    let (mut a, la) = unit_map(&[]);
    let (mut b, lb) = unit_map(&[]);
    for i in 0..100 {
        a.put(la, TileCoord::new(i % 32, i / 32), Tile::new(0, 1))
            .expect("fill");
    }
    for i in 1..100 {
        a.put(la, TileCoord::new(i % 32, i / 32), None)
            .expect("clear");
    }
    b.put(lb, TileCoord::new(0, 0), Tile::new(0, 1))
        .expect("one");
    assert_eq!(
        a.tile_layer(la).expect("l").get(TileCoord::new(0, 0)),
        Tile::new(0, 1)
    );
    assert_eq!(a.digest(), b.digest());
    assert!(
        a.layers()[0]
            .as_tiles()
            .expect("tiles")
            .chunk(renew_tilemap::ChunkCoord::new(0, 0))
            .expect("chunk")
            .tiles()
            .eq(b.layers()[0]
                .as_tiles()
                .expect("tiles")
                .chunk(renew_tilemap::ChunkCoord::new(0, 0))
                .expect("chunk")
                .tiles())
    );
}
