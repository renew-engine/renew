//! The same seed and the same edits give the same map, history and collision digests.

// A test harness: a failed step is the test failing.
#![allow(
    clippy::expect_used,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use renew_fixed::{Fixed, Vec2};
use renew_tilemap::terrain::{BLOB47_MASKS, assign_blob47, paint};
use renew_tilemap::{
    CollisionCache, CollisionOptions, Grid, History, Layer, Ray, Stamp, StampCell, Terrain,
    TerrainMode, TerrainSet, Tile, TileCollision, TileCoord, TileLayer, TileMap, TileRect, TileSet,
    TileTransform, cast_ray_collision, cost_grid,
};

/// A small deterministic generator for the script (the crate itself takes no randomness).
struct Lcg(u64);

impl Lcg {
    fn next(&mut self, n: u32) -> i32 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) % u64::from(n)) as i32
    }
}

fn run(seed: u64) -> (u64, u64, u64, u64, Option<Fixed>) {
    let mut set = TileSet::new("ground", 16, 16, 48).expect("tile set");
    for id in 0..48 {
        set.set_collision(id, Some(TileCollision::full()))
            .expect("collision");
    }
    let mut rock = TerrainSet::new("rock", TerrainMode::CornersAndSides);
    rock.terrains.push(Terrain::default());
    set.add_terrain_set(rock).expect("terrain set");
    let ids: [u32; 47] = core::array::from_fn(|i| i as u32);
    assign_blob47(&mut set, 0, 1, &ids).expect("blob");
    assert_eq!(BLOB47_MASKS.len(), 47);

    let grid = Grid::orthogonal(16, 16)
        .expect("grid")
        .with_scale(Vec2::new(
            Fixed::from_ratio(1, 16),
            Fixed::from_ratio(-1, 16),
        ))
        .expect("scale");
    let mut map = TileMap::new(grid);
    map.add_tile_set(set).expect("set");
    let layer = map
        .add_layer(Layer::Tiles(TileLayer::new("ground")))
        .expect("layer");
    let mut history = History::new(64);
    let mut cache = CollisionCache::new(layer, CollisionOptions::BOTH);
    let mut rng = Lcg(seed);
    let mut changed = Vec::new();
    for step in 0..60 {
        let at = TileCoord::new(rng.next(80) - 20, rng.next(60) - 10);
        let list = match step % 5 {
            0 => paint(
                &mut map,
                layer,
                0,
                0,
                &[at, TileCoord::new(at.x + 1, at.y)],
                1,
                seed,
            )
            .expect("paint"),
            1 => map
                .fill_rect(layer, TileRect::from_size(at, 3, 2), Tile::new(0, 47))
                .expect("fill"),
            2 => map
                .line(
                    layer,
                    at,
                    TileCoord::new(at.x + 6, at.y + 3),
                    Tile::new(0, 5),
                )
                .expect("line"),
            3 => {
                let mut stamp = Stamp::new(2, 2);
                stamp.set(0, 0, StampCell::Tile(Tile::new(0, 7).expect("tile")));
                stamp.set(1, 1, StampCell::Clear);
                map.stamp(layer, at, &stamp.transformed(TileTransform::ROTATE_90))
                    .expect("stamp")
            }
            _ => paint(&mut map, layer, 0, 0, &[at], 0, seed).expect("erase"),
        };
        history.record(list);
        if step % 7 == 0 {
            history.undo(&mut map).expect("undo");
        }
        cache.update(&map, &mut changed).expect("cache");
    }
    // Undo all the way and redo again: the same map.
    let before = map.digest();
    while history.undo(&mut map).expect("undo") {}
    while history.redo(&mut map).expect("redo") {}
    assert_eq!(map.digest(), before);
    let last = history.digest();
    cache.update(&map, &mut changed).expect("cache");
    // Kept up to date edit by edit, the cache equals one built from scratch.
    let mut fresh = CollisionCache::new(layer, CollisionOptions::BOTH);
    fresh.update(&map, &mut Vec::new()).expect("fresh");
    assert_eq!(cache.digest(), fresh.digest());
    let ray = Ray {
        origin: Vec2::new(Fixed::from_int(-30), Fixed::from_int(-10)),
        direction: Vec2::new(Fixed::ONE, Fixed::from_ratio(1, 3)),
    };
    let hit = cast_ray_collision(&map, layer, &ray, Fixed::from_int(200), u32::MAX)
        .expect("ray")
        .map(|h| h.t);
    let costs = cost_grid(
        &map,
        &[layer],
        TileRect::from_size(TileCoord::new(-20, -10), 90, 70),
        Some(Fixed::ONE),
    )
    .expect("costs");
    (map.digest(), last, cache.digest(), costs.digest(), hit)
}

#[test]
fn same_seed_same_digests() {
    let a = run(7);
    assert_eq!(a, run(7));
    assert_ne!(a.0, run(8).0);
}
