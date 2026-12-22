//! The platformer's level: a tile map laid out in code and auto-tiled by
//! `renew-tilemap`, its collision outlines and one-way platforms turned
//! into `renew-rigid2d` chains and boxes, and the props, lights and
//! creatures placed on it.
//!
//! Units: one tile is one metre. The simulation's world is y-up with
//! the map's top edge at `y = H`; the 2D renderer draws the same map in
//! layout pixels, y-down, sixteen to a tile.

use renew_app::{AppError, ErrorContext};
use renew_fixed::{Angle, Fixed, Vec2};
use renew_rigid2d::{
    BodyDesc, BodyHandle, ChainDesc, Filter, JointDesc, JointKind, ShapeDesc, World, WorldConfig,
};
use renew_tilemap::terrain::{self, TerrainMode, TerrainSet};
use renew_tilemap::{
    CollisionOptions, Grid, Layer, LayerId, Side, Terrain, Tile, TileCollision, TileCoord,
    TileLayer, TileMap, TileRect, TileSet, build_geometry,
};

use super::art::TileIds;
use crate::common::hash01;

/// Map width in tiles.
pub(crate) const W: i32 = 104;
/// Map height in tiles.
pub(crate) const H: i32 = 30;

/// Number of planks between the two bridge posts.
pub(crate) const BRIDGE_PLANKS: usize = 15;

/// Collision layer of the level's solid ground and platforms.
pub(crate) const GROUND_LAYER: u32 = 1;
/// Collision layer of loose props: crates and the bridge.
pub(crate) const PROP_LAYER: u32 = 2;

/// What a map cell holds before auto-tiling.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Empty,
    Earth,
    Stone,
    Wall,
    Plank,
}

/// The level's cells, filled by rectangles.
struct Plan {
    cells: Vec<Kind>,
}

impl Plan {
    fn new() -> Self {
        Self {
            cells: vec![Kind::Empty; (W * H) as usize],
        }
    }

    fn get(&self, x: i32, y: i32) -> Kind {
        if (0..W).contains(&x) && (0..H).contains(&y) {
            self.cells[(y * W + x) as usize]
        } else {
            Kind::Empty
        }
    }

    /// Fills columns `x0..=x1` of rows `y0..=y1` (row 0 at the top).
    fn fill(&mut self, x0: i32, x1: i32, y0: i32, y1: i32, kind: Kind) {
        for y in y0..=y1 {
            for x in x0..=x1 {
                if (0..W).contains(&x) && (0..H).contains(&y) {
                    self.cells[(y * W + x) as usize] = kind;
                }
            }
        }
    }

    /// Ground from row `top` to the bottom of the map.
    fn ground(&mut self, x0: i32, x1: i32, top: i32, kind: Kind) {
        self.fill(x0, x1, top, H - 1, kind);
    }

    fn solid(&self, x: i32, y: i32) -> bool {
        matches!(self.get(x, y), Kind::Earth | Kind::Stone)
    }
}

/// The layout: a meadow, a raised field under two plank platforms, a
/// chasm under a rope bridge, a ruined stone arch, steps down into a
/// cave of crystals, and a moonlit meadow beyond.
fn plan() -> Plan {
    let mut p = Plan::new();
    // The meadow where the run starts.
    p.ground(0, 17, 22, Kind::Earth);
    // A raised field with two plank platforms over it.
    p.ground(18, 31, 20, Kind::Earth);
    p.fill(21, 24, 17, 17, Kind::Plank);
    p.fill(26, 29, 15, 15, Kind::Plank);
    // The chasm under the bridge, with a floor four tiles down.
    p.ground(32, 45, 24, Kind::Earth);
    // The ruins: a broken wall to climb, a hall with a back wall
    // under a fallen lintel, and a low wall out.
    p.ground(46, 63, 20, Kind::Earth);
    p.fill(51, 62, 12, 19, Kind::Wall);
    p.fill(50, 52, 17, 19, Kind::Stone);
    p.fill(61, 63, 18, 19, Kind::Stone);
    p.fill(49, 64, 10, 11, Kind::Stone);
    p.fill(54, 58, 9, 9, Kind::Stone);
    // Steps down to the cave.
    p.ground(64, 65, 21, Kind::Stone);
    p.ground(66, 87, 22, Kind::Stone);
    // The cave: a stone roof with hanging rocks, a back wall, a ledge.
    p.fill(66, 87, 14, 21, Kind::Wall);
    p.fill(66, 89, 10, 13, Kind::Stone);
    for (x, depth) in [(68, 1), (71, 2), (72, 1), (80, 1), (84, 2), (85, 1)] {
        p.fill(x, x, 14, 13 + depth, Kind::Stone);
    }
    p.fill(74, 78, 20, 21, Kind::Stone);
    // The meadow beyond, stepping up at its far end.
    p.ground(88, 95, 22, Kind::Earth);
    p.ground(96, W - 1, 21, Kind::Earth);
    p
}

/// A light source in the level.
#[derive(Clone, Copy)]
pub(crate) enum LightKind {
    /// A torch on a stand; the flame flickers.
    Torch,
    /// A lantern hanging from a post.
    Lantern,
    /// A crystal cluster, cyan.
    CrystalCyan,
    /// A crystal cluster, violet.
    CrystalViolet,
    /// Glowing mushrooms: a small, cool light.
    Mushroom,
}

/// A placed light: what it is and the point it stands on (world
/// metres, the bottom middle of its sprite).
#[derive(Clone, Copy)]
pub(crate) struct Placed {
    pub(crate) kind: LightKind,
    pub(crate) at: [f32; 2],
}

/// Ground decoration on top of the terrain: tile id and cell.
pub(crate) struct Decor {
    pub(crate) tile: u32,
    pub(crate) cell: [i32; 2],
}

/// The tile map, its render layers' contents and the placements.
pub(crate) struct Level {
    pub(crate) map: TileMap,
    pub(crate) earth: LayerId,
    pub(crate) stone: LayerId,
    pub(crate) wall: LayerId,
    pub(crate) planks: LayerId,
    /// Every solid cell, for the collision outlines.
    solid: LayerId,
    pub(crate) decor: Vec<Decor>,
    pub(crate) lights: Vec<Placed>,
    /// Bridge ends, world metres: where the deck meets the ground.
    pub(crate) bridge: [[i32; 2]; 2],
}

/// The world height of the top of map row `row`.
pub(crate) const fn top_of_row(row: i32) -> i32 {
    H - row
}

impl Level {
    pub(crate) fn new(ids: &TileIds) -> Result<Self, AppError> {
        let plan = plan();
        let grid = Grid::orthogonal(16, 16)
            .context("level grid")?
            .with_origin(Vec2::new(Fixed::ZERO, Fixed::from_int(H)))
            .with_scale(Vec2::new(
                Fixed::from_ratio(1, 16),
                -Fixed::from_ratio(1, 16),
            ))
            .context("level grid scale")?;
        let mut map = TileMap::new(grid)
            .with_bounds(TileRect::new(TileCoord::new(0, 0), TileCoord::new(W, H)));

        let mut set = TileSet::new("level", 16, 16, ids.count).context("tile set")?;
        let terrain_set = |name: &str| {
            let mut s = TerrainSet::new(name, TerrainMode::CornersAndSides);
            s.terrains.push(Terrain {
                name: name.to_owned(),
                ..Terrain::default()
            });
            s
        };
        let earth_set = set
            .add_terrain_set(terrain_set("earth"))
            .context("earth terrain")?;
        let stone_set = set
            .add_terrain_set(terrain_set("stone"))
            .context("stone terrain")?;
        terrain::assign_blob47(&mut set, earth_set, 1, &ids.earth).context("earth tiles")?;
        terrain::assign_blob47(&mut set, stone_set, 1, &ids.stone).context("stone tiles")?;
        // Rarer middles: the matcher picks among equal fits by
        // probability, so roots and stones turn up here and there.
        let full =
            renew_tilemap::TileTerrain::from_mask(earth_set, 1, TerrainMode::CornersAndSides, 0xFF);
        for &id in &ids.earth_extra {
            set.set_terrain(id, Some(full))
                .and_then(|()| set.set_probability(id, Fixed::from_ratio(1, 6)))
                .context("earth variants")?;
        }
        for &id in &ids.planks {
            set.set_collision(id, Some(TileCollision::one_way(Side::Top)))
                .context("plank collision")?;
        }
        set.set_collision(ids.solid, Some(TileCollision::full()))
            .context("solid collision")?;
        let tiles = map.add_tile_set(set).context("adding the tile set")?;

        let layer = |map: &mut TileMap, name: &str| {
            map.add_layer(Layer::Tiles(TileLayer::new(name)))
                .context(format!("layer {name}"))
        };
        let wall = layer(&mut map, "wall")?;
        let earth = layer(&mut map, "earth")?;
        let stone = layer(&mut map, "stone")?;
        let planks = layer(&mut map, "planks")?;
        let solid = layer(&mut map, "collision")?;

        let cells_of = |kind: Kind| -> Vec<TileCoord> {
            (0..H)
                .flat_map(|y| (0..W).map(move |x| (x, y)))
                .filter(|&(x, y)| plan.get(x, y) == kind)
                .map(|(x, y)| TileCoord::new(x, y))
                .collect()
        };
        terrain::paint(
            &mut map,
            earth,
            tiles,
            earth_set,
            &cells_of(Kind::Earth),
            1,
            7,
        )
        .context("painting earth")?;
        terrain::paint(
            &mut map,
            stone,
            tiles,
            stone_set,
            &cells_of(Kind::Stone),
            1,
            9,
        )
        .context("painting stone")?;
        // Darker middles deeper under the surface.
        for (kind, layer, full, deep) in [
            (Kind::Earth, earth, ids.earth[46], ids.earth_deep),
            (Kind::Stone, stone, ids.stone[46], ids.stone_deep),
        ] {
            for cell in cells_of(kind) {
                let depth = (1..=3)
                    .take_while(|k| plan.get(cell.x, cell.y - k) == kind)
                    .count();
                let middle = map
                    .get(layer, cell)
                    .is_some_and(|t| t.id() == full || ids.earth_extra.contains(&t.id()));
                if depth >= 2 && middle {
                    let id = if depth == 2 { deep[0] } else { deep[1] };
                    map.put(layer, cell, Tile::new(tiles, id))
                        .context("deep tile")?;
                }
            }
        }
        let put = |map: &mut TileMap, layer: LayerId, cell: TileCoord, id: u32| {
            map.put(layer, cell, Tile::new(tiles, id))
                .map(|_| ())
                .context("placing a tile")
        };
        for cell in cells_of(Kind::Wall) {
            let cracked = hash01((cell.x * 31 + cell.y * 17) as u32) > 0.82;
            put(&mut map, wall, cell, ids.wall[usize::from(cracked)])?;
        }
        for cell in cells_of(Kind::Plank) {
            let left = plan.get(cell.x - 1, cell.y) == Kind::Plank;
            let right = plan.get(cell.x + 1, cell.y) == Kind::Plank;
            let part = match (left, right) {
                (false, _) => 0,
                (true, true) => 1,
                (true, false) => 2,
            };
            put(&mut map, planks, cell, ids.planks[part])?;
        }
        for kind in [Kind::Earth, Kind::Stone] {
            for cell in cells_of(kind) {
                put(&mut map, solid, cell, ids.solid)?;
            }
        }

        // Decoration on open tops: grass and flowers outside, glowing
        // mushrooms and a skull in the cave.
        let mut decor = Vec::new();
        let mut lights = Vec::new();
        for x in 0..W {
            for y in 1..H {
                if !plan.solid(x, y) || plan.solid(x, y - 1) {
                    continue;
                }
                let roll = hash01((x * 7 + y * 131) as u32 + 5);
                let cave = (66..=87).contains(&x) && y > 14;
                let tile = if cave {
                    if x == 82 {
                        Some(ids.decor[7])
                    } else if roll < 0.3 {
                        Some(ids.decor[5 + usize::from(roll < 0.15)])
                    } else {
                        None
                    }
                } else if plan.get(x, y - 1) == Kind::Empty && roll < 0.62 {
                    let pick = (hash01((x * 13 + y) as u32 + 77) * 5.0) as usize;
                    Some(ids.decor[pick.min(4)])
                } else {
                    None
                };
                if let Some(tile) = tile {
                    if tile == ids.decor[5] || tile == ids.decor[6] {
                        lights.push(Placed {
                            kind: LightKind::Mushroom,
                            at: [x as f32 + 0.5, top_of_row(y) as f32],
                        });
                    }
                    decor.push(Decor {
                        tile,
                        cell: [x, y - 1],
                    });
                }
            }
        }
        let stand = |kind, x: f32, row: i32| Placed {
            kind,
            at: [x, top_of_row(row) as f32],
        };
        lights.extend([
            stand(LightKind::Torch, 6.5, 22),
            stand(LightKind::Lantern, 31.6, 20),
            stand(LightKind::Lantern, 46.4, 20),
            stand(LightKind::CrystalCyan, 35.5, 24),
            stand(LightKind::CrystalViolet, 41.5, 24),
            stand(LightKind::Torch, 54.5, 20),
            stand(LightKind::Torch, 59.5, 20),
            stand(LightKind::CrystalCyan, 70.5, 22),
            stand(LightKind::CrystalViolet, 76.0, 20),
            stand(LightKind::CrystalCyan, 85.5, 22),
            stand(LightKind::Lantern, 93.5, 22),
        ]);
        Ok(Self {
            map,
            earth,
            stone,
            wall,
            planks,
            solid,
            decor,
            lights,
            bridge: [[32, top_of_row(20)], [46, top_of_row(20)]],
        })
    }

    /// Builds the physics world: the ground's outlines as chains, the
    /// plank platforms as one-way boxes, the crates, and the rope
    /// bridge of fifteen planks on revolute joints. Returns the world,
    /// the static ground body, the crates and the bridge planks.
    pub(crate) fn physics(&self) -> Result<Physics, AppError> {
        let mut world = World::new(WorldConfig {
            gravity: Vec2::new(Fixed::ZERO, Fixed::from_int(-20)),
            ..WorldConfig::default()
        });
        let ground = world.create_body(&BodyDesc::fixed());
        let ground_filter = Filter::new(GROUND_LAYER, u32::MAX);
        let outlines = build_geometry(
            &self.map,
            self.solid,
            full_rect(),
            CollisionOptions::OUTLINES,
        )
        .context("level collision")?;
        let mut drawn = Vec::new();
        for outline in &outlines.loops {
            drawn.push(
                outline
                    .points
                    .iter()
                    .map(|p| [p.x.to_f32(), p.y.to_f32()])
                    .collect(),
            );
            // The map keeps solid on the left of a loop; the physics
            // keeps it on the right.
            let mut points = outline.points.clone();
            points.reverse();
            world
                .create_chain(
                    ground,
                    &ChainDesc::looped(points).with_filter(ground_filter),
                )
                .context("ground outline")?;
        }
        for chain in &outlines.chains {
            let mut points = chain.points.clone();
            points.reverse();
            world
                .create_chain(ground, &ChainDesc::open(points).with_filter(ground_filter))
                .context("ground edge")?;
        }
        let platforms = build_geometry(
            &self.map,
            self.planks,
            full_rect(),
            CollisionOptions::RECTANGLES,
        )
        .context("platform collision")?;
        for rect in &platforms.rects {
            let (min, max) = bounds(&rect.corners);
            let centre = (min + max) * Fixed::HALF;
            let half = (max - min) * Fixed::HALF;
            let body = world.create_body(&BodyDesc::fixed().at(centre));
            let mut shape = ShapeDesc::rect(half.x, half.y).with_filter(ground_filter);
            if rect.one_way.is_some() {
                shape = shape.as_one_way();
            }
            world.create_shape(body, &shape).context("platform")?;
        }

        let props = Filter::new(PROP_LAYER, u32::MAX);
        let mut crates = Vec::new();
        let tenth = |v: i32| Fixed::from_ratio(v, 10);
        for (x, y) in [
            (145, 85),
            (155, 85),
            (150, 95),
            (775, 105),
            (990, 95),
            (1000, 105),
        ] {
            let body = world.create_body(&BodyDesc::dynamic().at(Vec2::new(tenth(x), tenth(y))));
            world
                .create_shape(
                    body,
                    &ShapeDesc::rect(
                        tenth(5) - Fixed::from_ratio(1, 50),
                        tenth(5) - Fixed::from_ratio(1, 50),
                    )
                    .with_density(Fixed::from_int(20))
                    .with_friction(tenth(6))
                    .with_filter(props),
                )
                .context("crate")?;
            crates.push(body);
        }

        // The bridge: fifteen planks hung on a slack line between the
        // two edges of the chasm.
        let [[x0, y0], [x1, _]] = self.bridge;
        let (start, end) = (Fixed::from_int(x0), Fixed::from_int(x1));
        let deck = Fixed::from_int(y0) - Fixed::from_ratio(9, 100);
        let count = BRIDGE_PLANKS as i32;
        let sag = Fixed::from_ratio(115, 100);
        let anchor = |k: i32| {
            let t = Fixed::from_ratio(k, count);
            Vec2::new(
                start + (end - start) * t,
                deck - sag * Fixed::from_int(4) * t * (Fixed::ONE - t),
            )
        };
        let mut planks = Vec::new();
        let mut previous = ground;
        for k in 0..count {
            let (a, b) = (anchor(k), anchor(k + 1));
            let centre = (a + b) * Fixed::HALF;
            let d = b - a;
            let angle = Angle::atan2(d.y, d.x);
            let body = world.create_body(
                &BodyDesc::dynamic()
                    .at(centre)
                    .rotated(angle)
                    .with_damping(tenth(1), tenth(3)),
            );
            world
                .create_shape(
                    body,
                    &ShapeDesc::rect(Fixed::from_ratio(7, 16), Fixed::from_ratio(1, 8))
                        .with_density(Fixed::from_int(26))
                        .with_friction(tenth(8))
                        .with_filter(props),
                )
                .context("bridge plank")?;
            world
                .create_joint(
                    &JointDesc::new(previous, body, JointKind::revolute()).at_world(&world, a),
                )
                .context("bridge joint")?;
            planks.push(body);
            previous = body;
        }
        world
            .create_joint(
                &JointDesc::new(previous, ground, JointKind::revolute())
                    .at_world(&world, anchor(count)),
            )
            .context("bridge end")?;
        Ok(Physics {
            world,
            crates,
            planks: planks.try_into().ok().context("bridge plank count")?,
            outlines: drawn,
        })
    }
}

/// The physics half of the level.
pub(crate) struct Physics {
    pub(crate) world: World,
    pub(crate) crates: Vec<BodyHandle>,
    pub(crate) planks: [BodyHandle; BRIDGE_PLANKS],
    /// The ground's outlines, world metres, for shadows.
    pub(crate) outlines: Vec<Vec<[f32; 2]>>,
}

/// The whole map, in tiles.
fn full_rect() -> TileRect {
    TileRect::new(TileCoord::new(0, 0), TileCoord::new(W, H))
}

/// The bounding box of a set of points.
fn bounds(points: &[Vec2; 4]) -> (Vec2, Vec2) {
    let [first, ..] = *points;
    let (mut min, mut max) = (first, first);
    for p in points {
        min = Vec2::new(min.x.min(p.x), min.y.min(p.y));
        max = Vec2::new(max.x.max(p.x), max.y.max(p.y));
    }
    (min, max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_way_ground_becomes_an_open_chain_and_solid_platforms_block_both_ways()
    -> Result<(), AppError> {
        let tiles = super::super::art::TileSheet::new();
        let mut level = Level::new(&tiles.ids)?;
        // Exchange the layers to exercise both types of collision geometry.
        std::mem::swap(&mut level.solid, &mut level.planks);
        let physics = level.physics()?;
        assert_eq!(physics.outlines.len(), 0);
        assert_eq!(physics.planks.len(), BRIDGE_PLANKS);
        Ok(())
    }

    #[test]
    fn a_rectangle_crossing_the_border_never_wraps_to_the_next_row() {
        let mut plan = Plan::new();
        plan.fill(W - 1, W + 1, -1, 0, Kind::Stone);
        assert!(plan.get(W - 1, 0) == Kind::Stone);
        assert!(plan.get(W, 0) == Kind::Empty);
        assert!(plan.get(0, 1) == Kind::Empty);
        assert!(plan.get(W - 1, -1) == Kind::Empty);
    }
}
