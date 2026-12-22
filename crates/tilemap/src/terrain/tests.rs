use super::*;
use crate::{Direction, TileTransform};
use crate::{Grid, Layer, LayerId, Tile, TileCoord, TileLayer, TileMap, TileRect, TileSet};
use renew_fixed::Fixed;

fn terrain(name: &str) -> Terrain {
    Terrain {
        name: name.to_owned(),
        ..Terrain::default()
    }
}

fn map_with(tiles: TileSet) -> (TileMap, LayerId) {
    let mut map = TileMap::new(Grid::orthogonal(16, 16).expect("grid"));
    map.add_tile_set(tiles).expect("tile set");
    let layer = map
        .add_layer(Layer::Tiles(TileLayer::new("ground")))
        .expect("layer");
    (map, layer)
}

/// A full blob set: tile `i` has mask `BLOB47_MASKS[i]`.
fn blob_map() -> (TileMap, LayerId) {
    let mut tiles = TileSet::new("blob", 16, 16, 47).expect("tiles");
    let mut set = TerrainSet::new("ground", TerrainMode::CornersAndSides);
    set.terrains.push(terrain("rock"));
    let s = tiles.add_terrain_set(set).expect("set");
    let ids: [u32; 47] = core::array::from_fn(|i| i as u32);
    assign_blob47(&mut tiles, s, 1, &ids).expect("assign");
    map_with(tiles)
}

fn c(x: i32, y: i32) -> TileCoord {
    TileCoord::new(x, y)
}

fn block(x0: i32, y0: i32, w: i32, h: i32) -> Vec<TileCoord> {
    TileRect::from_size(c(x0, y0), w as u32, h as u32)
        .cells()
        .collect()
}

fn blob_at(map: &TileMap, layer: LayerId, cell: TileCoord) -> Option<u8> {
    map.get(layer, cell).map(|t| BLOB47_MASKS[t.id() as usize])
}

fn cells(map: &TileMap, layer: LayerId) -> Vec<(TileCoord, Tile)> {
    map.tile_layer(layer).expect("layer").cells().collect()
}

#[test]
fn blob47_masks_are_the_reduced_ones() {
    assert_eq!(BLOB47_MASKS.len(), 47);
    for w in BLOB47_MASKS.windows(2) {
        assert!(w[0] < w[1], "ascending and distinct");
    }
    for (i, &m) in BLOB47_MASKS.iter().enumerate() {
        assert_eq!(reduce_blob(m), m);
        assert_eq!(usize::from(blob47_index(m)), i);
    }
    for m in 0..=255u8 {
        assert_eq!(reduce_blob(reduce_blob(m)), reduce_blob(m));
        assert_eq!(BLOB47_MASKS[usize::from(blob47_index(m))], reduce_blob(m));
    }
    // A corner needs both of its sides.
    assert_eq!(reduce_blob(0b0000_0011), 1);
    assert_eq!(blob_mask(|_| true), 255);
    assert_eq!(blob47_index(255), 46);
    assert_eq!(
        blob_mask(|d| matches!(d, Direction::North | Direction::NorthEast)),
        1
    );
    assert_eq!(side_mask(|_| true), SIDE_BITS);
    assert_eq!(side16_index(SIDE_BITS | CORNER_BITS), 15);
    for i in 0..16u8 {
        assert_eq!(side16_index(SIDE16_MASKS[usize::from(i)]), i);
        assert_eq!(corner16_index(CORNER16_MASKS[usize::from(i)]), i);
    }
}

#[test]
fn transforms_move_peering_values() {
    let t = TileTerrain::from_mask(0, 1, TerrainMode::CornersAndSides, 1 | 2 | 4); // N, NE, E
    let r = t.transformed(TileTransform::ROTATE_90);
    assert_eq!(
        r.mask_of(1),
        4 | 8 | 16,
        "a quarter turn clockwise takes N to E"
    );
    let h = t.transformed(TileTransform::FLIP_H);
    assert_eq!(h.mask_of(1), 1 | 128 | 64);
    // On an isometric grid a screen mirror swaps the tile-space axes.
    let iso = t.transformed_isometric(TileTransform::FLIP_H);
    assert_eq!(iso.mask_of(1), 64 | 32 | 16, "N -> W, NE -> SW, E -> S");
    let iso_v = t.transformed_isometric(TileTransform::FLIP_V);
    assert_eq!(iso_v.mask_of(1), 4 | 2 | 1, "N <-> E, NE fixed");
    assert_eq!(
        t.transformed_isometric(TileTransform::ROTATE_90).mask_of(1),
        r.mask_of(1)
    );
    let w = TileTerrain::wang_corners(0, [1, 1, 2, 2]);
    assert_eq!(w.center, 1, "ties go to the lowest non-zero terrain");
    assert_eq!(TileTerrain::wang_corners(0, [0, 0, 0, 2]).center, 0);
}

#[test]
fn painting_a_block_gives_blob_tiles() {
    let (mut map, layer) = blob_map();
    let changes = paint(&mut map, layer, 0, 0, &block(0, 0, 3, 3), 1, 7).expect("paint");
    assert_eq!(changes.len(), 9);
    let expected = [[28, 124, 112], [31, 255, 241], [7, 199, 193]];
    for (y, row) in expected.iter().enumerate() {
        for (x, &m) in row.iter().enumerate() {
            assert_eq!(
                blob_at(&map, layer, c(x as i32, y as i32)),
                Some(m),
                "({x}, {y})"
            );
        }
    }

    // Erasing the middle turns the ring inwards, with the inner corners cut.
    paint(&mut map, layer, 0, 0, &[c(1, 1)], 0, 7).expect("erase");
    let ring = [[20, 68, 80], [17, 0, 17], [5, 68, 65]];
    for (y, row) in ring.iter().enumerate() {
        for (x, &m) in row.iter().enumerate() {
            let want = (x, y) != (1, 1);
            let got = blob_at(&map, layer, c(x as i32, y as i32));
            assert_eq!(got, want.then_some(m), "({x}, {y})");
        }
    }
}

#[test]
fn painting_one_cell_at_a_time_matches_painting_together() {
    let mut shape = block(2, 1, 4, 3);
    shape.extend([c(6, 2), c(1, 1), c(3, 4), c(7, 3)]);

    let (mut together, layer) = blob_map();
    paint(&mut together, layer, 0, 0, &shape, 1, 3).expect("paint");

    let (mut single, _) = blob_map();
    let mut order = shape.clone();
    order.reverse();
    order.swap(0, 5);
    for cell in order {
        paint(&mut single, layer, 0, 0, &[cell], 1, 3).expect("paint");
    }
    assert_eq!(cells(&together, layer), cells(&single, layer));
    assert_eq!(together.digest(), single.digest());

    // Retiling a map that already fits changes nothing.
    let region = TileRect::from_size(c(-5, -5), 20, 20);
    let changes = retile(&mut together, layer, 0, 0, region, 3).expect("retile");
    assert!(changes.is_empty());
}

#[test]
fn retile_rebuilds_from_centres() {
    let (mut map, layer) = blob_map();
    let full = Tile::new(0, 46).expect("tile");
    map.fill_rect(layer, TileRect::from_size(c(0, 0), 3, 3), Some(full))
        .expect("fill");
    retile(&mut map, layer, 0, 0, TileRect::from_size(c(0, 0), 3, 3), 0).expect("retile");
    let (mut painted, _) = blob_map();
    paint(&mut painted, layer, 0, 0, &block(0, 0, 3, 3), 1, 0).expect("paint");
    assert_eq!(cells(&map, layer), cells(&painted, layer));
}

#[test]
fn side_set_on_a_plus() {
    let mut tiles = TileSet::new("pipes", 16, 16, 16).expect("tiles");
    let mut set = TerrainSet::new("pipes", TerrainMode::Sides);
    set.terrains.push(terrain("pipe"));
    let s = tiles.add_terrain_set(set).expect("set");
    let ids: [u32; 16] = core::array::from_fn(|i| i as u32);
    assign_side16(&mut tiles, s, 1, &ids).expect("assign");
    let (mut map, layer) = map_with(tiles);

    let plus = [c(1, 0), c(0, 1), c(1, 1), c(2, 1), c(1, 2)];
    paint(&mut map, layer, 0, 0, &plus, 1, 0).expect("paint");
    let id = |x, y| map.get(layer, c(x, y)).map(Tile::id);
    assert_eq!(id(1, 0), Some(4)); // South
    assert_eq!(id(0, 1), Some(2)); // East
    assert_eq!(id(1, 1), Some(15));
    assert_eq!(id(2, 1), Some(8)); // West
    assert_eq!(id(1, 2), Some(1)); // North
    for corner in [(0, 0), (2, 0), (0, 2), (2, 2)] {
        assert_eq!(id(corner.0, corner.1), None);
    }
}

fn wang_map() -> (TileMap, LayerId) {
    let mut tiles = TileSet::new("wang", 16, 16, 16).expect("tiles");
    let mut set = TerrainSet::new("ground", TerrainMode::Corners);
    set.terrains.push(terrain("grass"));
    set.terrains.push(terrain("water"));
    let s = tiles.add_terrain_set(set).expect("set");
    let ids: [u32; 16] = core::array::from_fn(|i| i as u32);
    assign_wang_corners(&mut tiles, s, [1, 2], &ids).expect("assign");
    map_with(tiles)
}

#[test]
fn wang_corners_pick_transitions() {
    let (mut map, layer) = wang_map();
    paint(&mut map, layer, 0, 0, &block(0, 0, 5, 5), 1, 0).expect("grass");
    assert!(cells(&map, layer).iter().all(|&(_, t)| t.id() == 0));
    let grass = map.digest();

    paint(&mut map, layer, 0, 0, &[c(2, 2)], 2, 0).expect("water");
    // Corner index bits: NE 1, SE 2, SW 4, NW 8 (set = water).
    let expected = [[2, 6, 4], [3, 15, 12], [1, 9, 8]];
    for (y, row) in expected.iter().enumerate() {
        for (x, &id) in row.iter().enumerate() {
            let cell = c(x as i32 + 1, y as i32 + 1);
            assert_eq!(map.get(layer, cell).map(Tile::id), Some(id), "{cell:?}");
        }
    }
    assert_eq!(map.get(layer, c(0, 0)).map(Tile::id), Some(0));

    // Retiling the painted map keeps it; painting grass back restores the start.
    let region = TileRect::from_size(c(0, 0), 5, 5);
    assert!(
        retile(&mut map, layer, 0, 0, region, 0)
            .expect("retile")
            .is_empty()
    );
    paint(&mut map, layer, 0, 0, &[c(2, 2)], 1, 0).expect("grass again");
    assert_eq!(map.digest(), grass);
}

#[test]
fn rotations_cover_every_side_mask() {
    // Isolated, end, straight, bend, tee, cross: six tiles, sixteen masks once turned.
    let masks = [0u8, 1, 1 | 16, 1 | 4, 1 | 4 | 16, SIDE_BITS];
    let mut tiles = TileSet::new("pipes", 16, 16, masks.len() as u32).expect("tiles");
    let mut set = TerrainSet::new("pipes", TerrainMode::Sides);
    set.terrains.push(terrain("pipe"));
    set.transforms.rotate = true;
    set.transforms.prefer_untransformed = true;
    let s = tiles.add_terrain_set(set).expect("set");
    for (id, &m) in (0u32..).zip(&masks) {
        let t = TileTerrain::from_mask(s, 1, TerrainMode::Sides, m);
        tiles.set_terrain(id, Some(t)).expect("terrain");
    }
    let (mut map, layer) = map_with(tiles);
    let matcher = TerrainMatcher::new(&map, 0, 0).expect("matcher");
    assert_eq!(matcher.len(), masks.len() * 4);
    for (i, &mask) in SIDE16_MASKS.iter().enumerate() {
        let peering = TileTerrain::from_mask(0, 1, TerrainMode::Sides, mask).peering;
        let tile = matcher
            .choose(&Wanted::hard(1, peering), None, c(0, 0), 0)
            .expect("a tile");
        let shown = matcher.shown(tile).expect("shown");
        assert_eq!(shown.mask_of(1), mask, "index {i}");
        if masks.contains(&mask) {
            assert_eq!(tile.transform(), TileTransform::IDENTITY, "index {i}");
        }
    }

    // A ring of pipes uses turned bends and straights.
    let ring: Vec<_> = block(0, 0, 3, 3)
        .into_iter()
        .filter(|&p| p != c(1, 1))
        .collect();
    paint(&mut map, layer, 0, 0, &ring, 1, 0).expect("paint");
    let mask_at = |x, y| {
        map.get(layer, c(x, y))
            .and_then(|t| matcher.shown(t))
            .map(|t| t.mask_of(1))
    };
    assert_eq!(mask_at(0, 0), Some(4 | 16));
    assert_eq!(mask_at(2, 2), Some(1 | 64));
    assert_eq!(mask_at(1, 0), Some(4 | 64));
    assert_eq!(mask_at(1, 1), None);
}

#[test]
fn probability_and_seed_pick_deterministically() {
    let mut tiles = TileSet::new("fill", 16, 16, 49).expect("tiles");
    let mut set = TerrainSet::new("ground", TerrainMode::CornersAndSides);
    set.terrains.push(terrain("rock"));
    set.transforms = TransformRules {
        flip_h: true,
        flip_v: true,
        rotate: true,
        prefer_untransformed: false,
    };
    let s = tiles.add_terrain_set(set).expect("set");
    let ids: [u32; 47] = core::array::from_fn(|i| i as u32);
    assign_blob47(&mut tiles, s, 1, &ids).expect("assign");
    // Two more full tiles: one never picked (zero weight), one as likely as the first.
    for id in [47, 48] {
        let t = TileTerrain::from_mask(s, 1, TerrainMode::CornersAndSides, 255);
        tiles.set_terrain(id, Some(t)).expect("terrain");
    }
    tiles.set_probability(47, Fixed::ZERO).expect("probability");

    let run = |seed: u64| {
        let (mut map, layer) = map_with(tiles.clone());
        paint(&mut map, layer, 0, 0, &block(0, 0, 12, 12), 1, seed).expect("paint");
        let inner: Vec<Tile> = TileRect::from_size(c(1, 1), 10, 10)
            .cells()
            .filter_map(|p| map.get(layer, p))
            .collect();
        (map.digest(), inner)
    };
    let (a, inner) = run(11);
    assert_eq!(a, run(11).0, "same seed, same map");
    assert_ne!(a, run(12).0, "another seed varies the fill");
    assert_eq!(inner.len(), 100);
    assert!(
        inner.iter().all(|t| t.id() != 47),
        "zero weight is never picked"
    );
    assert!(inner.iter().any(|t| t.id() == 46) && inner.iter().any(|t| t.id() == 48));
    assert!(
        inner
            .iter()
            .any(|t| t.transform() != TileTransform::IDENTITY),
        "symmetric tiles are turned for variety"
    );
}

#[test]
fn errors_name_the_problem() {
    let (mut map, layer) = blob_map();
    let cells = [c(0, 0)];
    assert_eq!(
        paint(&mut map, layer, 3, 0, &cells, 1, 0),
        Err(TerrainError::UnknownTileSet { set: 3 })
    );
    assert_eq!(
        paint(&mut map, layer, 0, 2, &cells, 1, 0),
        Err(TerrainError::UnknownTerrainSet {
            tile_set: 0,
            set: 2
        })
    );
    assert_eq!(
        paint(&mut map, layer, 0, 0, &cells, 2, 0),
        Err(TerrainError::UnknownTerrain { set: 0, terrain: 2 })
    );
    assert!(matches!(
        paint(&mut map, LayerId(9), 0, 0, &cells, 1, 0),
        Err(TerrainError::Map(_))
    ));
    let hex = Grid::hexagonal(
        16,
        16,
        8,
        crate::HexOrientation::PointyTop,
        crate::HexLayout::Axial,
    )
    .expect("grid");
    map.set_grid(hex);
    assert!(matches!(
        paint(&mut map, layer, 0, 0, &cells, 1, 0),
        Err(TerrainError::UnsupportedGrid { .. })
    ));
}

#[test]
fn isometric_flips_turn_tile_space() {
    // One end-cap tile (open to the North) on 2:1 diamonds: no quarter turns, but the two
    // screen mirrors and their product reach all four ends.
    let mut tiles = TileSet::new("iso", 32, 16, 1).expect("tiles");
    let mut set = TerrainSet::new("pipes", TerrainMode::Sides);
    set.terrains.push(terrain("pipe"));
    set.transforms.flip_h = true;
    set.transforms.flip_v = true;
    set.transforms.rotate = true;
    let s = tiles.add_terrain_set(set).expect("set");
    let end = TileTerrain::from_mask(s, 1, TerrainMode::Sides, 1);
    tiles.set_terrain(0, Some(end)).expect("terrain");
    let mut map = TileMap::new(Grid::isometric(32, 16).expect("grid"));
    map.add_tile_set(tiles).expect("tile set");
    let layer = map
        .add_layer(Layer::Tiles(TileLayer::new("pipes")))
        .expect("layer");
    let matcher = TerrainMatcher::new(&map, 0, 0).expect("matcher");
    assert_eq!(matcher.len(), 4, "quarter turns need square cells");

    paint(&mut map, layer, 0, 0, &[c(0, 0), c(1, 0)], 1, 0).expect("paint");
    let placed = |x| map.get(layer, c(x, 0)).expect("tile");
    let shown = |x| matcher.shown(placed(x)).expect("shown").mask_of(1);
    assert_eq!(shown(0), 4, "open to the East");
    assert_eq!(shown(1), 64, "open to the West");
    assert_eq!(placed(1).transform(), TileTransform::FLIP_H);
}
