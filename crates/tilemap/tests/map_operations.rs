//! Editing, terrain matching and converting authored cells to gameplay data.
#![allow(
    clippy::many_single_char_names,
    reason = "short coordinates and handles in test fixtures"
)]
use renew_fixed::{Fixed, Vec2};
use renew_tilemap::{
    Animation, Atlas, ChunkCoord, CollisionCache, CollisionOptions, Direction, Frame, Grid,
    HexLayout, HexOrientation, History, ImageLayer, Layer, LayerId, MapError, MapObject, NavCost,
    ObjectLayer, ObjectShape, Polygon, PolygonError, Properties, PropertyValue, Side, StaggerAxis,
    StaggerIndex, Stamp, Terrain, TerrainError, TerrainMode, TerrainSet, Tile, TileCollision,
    TileCoord, TileLayer, TileMap, TileRect, TileSet, TileTransform, cost_grid,
    terrain::{TerrainMatcher, Wanted, assign_wang_edges, paint},
};
const A: TileCoord = TileCoord::new(0, 0);
const B: TileCoord = TileCoord::new(1, 0);
#[allow(
    clippy::unwrap_used,
    reason = "a malformed test fixture must fail the test"
)]
fn map() -> (TileMap, LayerId, Tile) {
    let mut m =
        TileMap::new(Grid::orthogonal(8, 8).unwrap()).with_bounds(TileRect::from_size(A, 8, 8));
    let set = TileSet::new("road", 8, 8, 20).unwrap();
    let s = m.add_tile_set(set).unwrap();
    let l = m.add_layer(Layer::Tiles(TileLayer::new("path"))).unwrap();
    (m, l, Tile::new(s, 0).unwrap())
}
#[test]
fn editor_history_preserves_partial_conflicts_in_both_directions() {
    let (mut m, l, t) = map();
    let mut list = m.set_tile(l, A, Some(t)).unwrap();
    let first = list.digest();
    list.merge(m.set_tile(l, B, Some(t)).unwrap());
    assert_ne!(list.digest(), first);
    assert_eq!(list.changes().len(), 2);
    assert_eq!(list.bounds(l), Some(TileRect::spanning(A, B)));
    assert_eq!(list.bounds(LayerId(6)), None);
    let mut h = History::new(5);
    h.record(list);
    m.put(l, A, None).unwrap();
    let before = m.digest();
    let err = h.undo(&mut m).unwrap_err();
    assert_eq!(err, MapError::Conflict { layer: l, cell: A });
    assert!(err.to_string().contains("(0, 0)"));
    assert_eq!(before, m.digest());
    assert!(h.can_undo());
    m.put(l, A, Some(t)).unwrap();
    assert!(h.undo(&mut m).unwrap());
    m.put(l, B, Some(t)).unwrap();
    let before = m.digest();
    assert_eq!(
        h.redo(&mut m),
        Err(MapError::Conflict { layer: l, cell: B })
    );
    assert_eq!(before, m.digest());
    assert!(h.can_redo());
    m.put(l, B, None).unwrap();
    assert!(h.redo(&mut m).unwrap());
    h.clear();
    assert!(!h.can_redo() && !h.can_undo());
}
#[test]
fn bounded_edits_dirty_only_the_cells_written() {
    let (mut m, l, t) = map();
    let outside = TileCoord::new(-1, 0);
    assert_eq!(
        m.set_tile(l, outside, Some(t)),
        Err(MapError::OutOfBounds { cell: outside })
    );
    assert!(
        m.put(l, outside, None)
            .unwrap_err()
            .to_string()
            .contains("outside")
    );
    let empty = TileRect::from_size(A, 0, 1);
    let rect = TileRect::spanning(A, B);
    assert!(rect.contains_rect(empty));
    assert!(rect.contains_rect(TileRect::spanning(A, A)));
    assert!(!empty.contains_rect(rect));
    assert_eq!(rect.union(empty), rect);
    assert_eq!(empty.union(rect), rect);
    assert_eq!(m.outline_rect(l, empty, Some(t)).unwrap().len(), 0);
    assert_eq!(m.flood_fill(l, outside, Some(t), rect).unwrap().len(), 0);
    assert_eq!(m.flood_fill(l, A, None, rect).unwrap().len(), 0);
    assert_eq!(Stamp::new(1, 2).get(1, 1), None);
    assert_eq!(
        m.set_cells(l, [(outside, Some(t)), (A, Some(t))])
            .unwrap()
            .len(),
        1
    );
    assert_eq!(m.tile_at_world(l, m.grid().tile_center(A)), (A, Some(t)));
    let tiles = m.tile_layer(l).unwrap();
    assert!(tiles.has_dirty());
    let chunk = tiles.chunk(A.chunk()).unwrap();
    assert_eq!(chunk.revision(), tiles.revision());
    assert_eq!(chunk.get(-1, 0), None);
    let mut changed = Vec::new();
    m.take_dirty(l, &mut changed).unwrap();
    assert_eq!(changed, [A.chunk()]);
    assert!(!m.tile_layer(l).unwrap().has_dirty());
    let second = m
        .add_layer(Layer::Tiles(TileLayer::new("stripes")))
        .unwrap();
    let list = m.set_tile(second, A, Some(t)).unwrap();
    let (mut target, _, _) = map();
    assert!(matches!(
        target.apply(&list, renew_tilemap::Apply::Redo),
        Err(MapError::UnknownLayer { .. })
    ));
}
#[test]
fn map_layers_are_typed_and_object_shapes_are_digested() {
    let (mut m, l, t) = map();
    let image = m
        .add_layer(Layer::Image(ImageLayer::new("art", "x.png")))
        .unwrap();
    let people = m
        .add_layer(Layer::Objects(ObjectLayer::new("people")))
        .unwrap();
    for i in [image, people, l] {
        m.layer_info_mut(i).unwrap().visible = false;
    }
    assert!(m.layer(l).unwrap().as_objects().is_none());
    assert!(m.layer(people).unwrap().as_tiles().is_none());
    assert!(m.image_layer_mut(l).is_none());
    m.image_layer_mut(image).unwrap().repeat_x = true;
    let mut o = MapObject::new("runner", Vec2::ZERO);
    o.class = "person".into();
    o.shape = ObjectShape::Ellipse;
    let id = m.add_object(people, o.clone()).unwrap();
    let d = m.digest();
    let group = m.object_layer_mut(people).unwrap();
    assert_eq!(group.object(id).unwrap().name, "runner");
    assert_eq!(group.of_class("person").count(), 1);
    group.objects[0].shape = ObjectShape::Point;
    assert_ne!(m.digest(), d);
    let bad = LayerId(40);
    for wrong in [image, bad] {
        assert!(
            m.add_object(wrong, o.clone())
                .unwrap_err()
                .to_string()
                .contains("layer")
        );
        assert!(
            m.object_layer_mut(wrong)
                .unwrap_err()
                .to_string()
                .contains("layer")
        );
        assert!(
            m.tile_layer(wrong)
                .unwrap_err()
                .to_string()
                .contains("layer")
        );
        assert!(m.take_dirty(wrong, &mut Vec::new()).is_err());
    }
    for invalid in [Tile::new(1, 1).unwrap(), t.with_id(23).unwrap()] {
        assert!(
            m.put(l, A, Some(invalid))
                .unwrap_err()
                .to_string()
                .contains("tile")
        );
    }
    for _ in 1..=Tile::MAX_SET {
        m.add_tile_set(TileSet::new("", 1, 1, 1).unwrap()).unwrap();
    }
    assert!(
        m.add_tile_set(TileSet::new("", 1, 1, 1).unwrap())
            .unwrap_err()
            .to_string()
            .contains("at most")
    );
    assert!(MapError::TooManyLayers.to_string().contains("layers"));
}
#[test]
fn navigation_observes_blocking_overrides_and_extent() {
    let (mut m, l, t) = map();
    m.tile_set_mut(0).unwrap().tile_mut(0).unwrap().nav = NavCost::Blocked;
    m.put(l, A, Some(t)).unwrap();
    let g = cost_grid(&m, &[l], TileRect::spanning(A, B), Some(Fixed::ONE)).unwrap();
    assert_eq!((g.min(), g.width(), g.height()), (A, 2, 1));
    assert_eq!(
        g.cells().collect::<Vec<_>>(),
        [(A, None), (B, Some(Fixed::ONE))]
    );
    assert!(!g.is_walkable(A));
    assert!(g.is_walkable(B));
    assert!(!g.is_walkable(TileCoord::new(2, 0)));
    let err = cost_grid(&m, &[l], TileRect::from_size(A, 65536, 65536), None).unwrap_err();
    assert!(err.to_string().contains("4294967296"));
    let mut props = Properties::new();
    assert!(props.is_empty());
    props.set("width", PropertyValue::Int(7));
    let w = props.get("width").unwrap();
    assert_eq!(w.as_fixed(), Some(Fixed::from_int(7)));
    assert_eq!(w.as_bool(), None);
    assert_eq!(w.as_str(), None);
    assert_eq!(PropertyValue::Int(i64::MAX).as_fixed(), None);
    let fixed = PropertyValue::Fixed(Fixed::ONE);
    assert_eq!(fixed.as_int(), None);
    assert_eq!(fixed.as_fixed(), Some(Fixed::ONE));
    assert_eq!(PropertyValue::Bool(true).as_fixed(), None);
}
#[test]
fn packed_tiles_and_orientations_have_unambiguous_boundaries() {
    assert!(Tile::from_bits(Tile::MAX_ID).is_none());
    let t = Tile::new(Tile::MAX_SET, Tile::MAX_ID)
        .unwrap()
        .with_transform(TileTransform::FLIP_D);
    assert_eq!(t.with_id(1).unwrap().transform(), t.transform());
    assert!(t.with_id(Tile::MAX_ID + 1).is_none());
    for x in TileTransform::ALL {
        assert_eq!(x.rotated_cw().rotated_ccw(), x);
    }
    for side in [Side::Top, Side::Right, Side::Bottom, Side::Left] {
        assert_eq!(Side::from_normal(side.normal()), Some(side));
    }
    assert_eq!(Side::from_normal([1, 1]), None);
    assert_eq!(Direction::SouthWest.opposite(), Direction::NorthEast);
    assert_eq!(TileCoord::new(i32::MAX, 0).offset(1, 0), None);
    let r = TileRect::from_size(TileCoord::new(i32::MAX - 1, 0), 10, 1);
    assert_eq!(r.width(), 1);
}
#[test]
fn invalid_scales_and_layout_changes_are_visible() {
    let iso = Grid::isometric(16, 8).unwrap();
    assert_eq!(iso.from_axial([0, 0]), None);
    let rect = TileRect::spanning(A, B);
    assert!(iso.rect_polygon(rect).is_some());
    let hex = |layout| Grid::hexagonal(8, 8, 4, HexOrientation::FlatTop, layout).unwrap();
    let staggered = Grid::staggered(4, 4, StaggerAxis::Y, StaggerIndex::Odd).unwrap();
    let mut hashes = std::collections::BTreeSet::new();
    for (g, name) in [
        (iso, "isometric"),
        (hex(HexLayout::Axial), "hexagonal"),
        (hex(HexLayout::Offset(StaggerIndex::Even)), "hexagonal"),
        (staggered, "staggered"),
        (Grid::orthogonal(4, 4).unwrap(), "orthogonal"),
    ] {
        assert!(hashes.insert(TileMap::new(g).digest()));
        assert!(
            TerrainError::UnsupportedGrid { shape: g.shape() }
                .to_string()
                .contains(name)
        );
    }
    assert!(staggered.rect_polygon(rect).is_none());
    for e in [
        Grid::orthogonal(-1, 0).unwrap_err(),
        Grid::hexagonal(8, 8, 9, HexOrientation::FlatTop, HexLayout::Axial).unwrap_err(),
        iso.with_scale(Vec2::ZERO).unwrap_err(),
    ] {
        assert!(e.to_string().len() > 10);
    }
}

#[test]
fn sparse_tilesets_grow_without_losing_data_or_atlas_layout() {
    let mut tiles = TileSet::new("atlas", 8, 4, 1).unwrap();
    tiles.atlas = Some(Atlas {
        image: "a.png".into(),
        width: 64,
        height: 64,
        margin: 1,
        spacing: 2,
        columns: 3,
    });
    assert_eq!(tiles.atlas_rect(4), None);
    let before = tiles.clone();
    assert_eq!(before, tiles);
    tiles.grow(5).unwrap();
    assert_ne!(before, tiles);
    assert_ne!(tiles.digest(), before.digest());
    assert_eq!(tiles.atlas_rect(4), Some([11, 7, 8, 4]));
    assert!(tiles.grow(Tile::MAX_ID + 2).is_err());
    assert_eq!(tiles.tile_count(), 5);
    let invalid = TileSet::new("x", 1, 1, Tile::MAX_ID + 2).unwrap_err();
    assert!(invalid.to_string().contains("address"));
    assert!(
        TileSet::new("x", 0, 1, 0)
            .unwrap_err()
            .to_string()
            .contains("0x1")
    );
    let e = Animation::new(Vec::new()).unwrap_err();
    assert!(e.to_string().contains("frame"));
    let e = Animation::new(vec![Frame { tile: 0, ticks: 0 }]).unwrap_err();
    assert!(e.to_string().contains("no ticks"));
    let a = Animation::new(vec![Frame { tile: 9, ticks: 1 }]).unwrap();
    assert!(
        tiles
            .set_animation(0, Some(a))
            .unwrap_err()
            .to_string()
            .contains('9')
    );
    let e = tiles.set_probability(0, -Fixed::ONE).unwrap_err();
    assert!(e.to_string().contains("negative"));
    assert!(
        tiles
            .set_probability(5, Fixed::ONE)
            .unwrap_err()
            .to_string()
            .contains('5')
    );
}

#[test]
fn polygon_shape_and_collision_cache_digests_follow_changes() {
    let poly = Polygon::rect(0, 0, 3, 7).unwrap();
    assert!(poly.fits(8, 8));
    assert!(!poly.fits(8, 4));
    let (mut m, l, t) = map();
    let set = m.tile_set_mut(0).unwrap();
    let e = set
        .set_collision(
            0,
            Some(TileCollision::polygons(vec![
                Polygon::rect(2, 2, 8, 8).unwrap(),
            ])),
        )
        .unwrap_err();
    assert!(e.to_string().contains("outside"));
    let d = set.digest();
    set.set_collision(0, Some(TileCollision::polygons(vec![poly])))
        .unwrap();
    assert_ne!(set.digest(), d);
    for (id, side) in (1..=4).zip([Side::Top, Side::Left, Side::Right, Side::Bottom]) {
        set.set_collision(id, Some(TileCollision::one_way(side)))
            .unwrap();
    }
    let mut cache = CollisionCache::new(l, CollisionOptions::BOTH);
    assert_eq!(cache.layer(), l);
    let empty = cache.digest();
    for (x, id) in (0..5).zip(0..5) {
        m.put(
            l,
            TileCoord::new(x, 0),
            t.with_id(id)
                .map(|v| v.with_transform(TileTransform::FLIP_D)),
        )
        .unwrap();
    }
    let mut changed: Vec<ChunkCoord> = Vec::new();
    cache.update(&m, &mut changed).unwrap();
    assert_ne!(cache.digest(), empty);
    assert_eq!(cache.chunks().count(), 1);
    assert!(
        Polygon::rect(0, 0, 0, 1)
            .unwrap_err()
            .to_string()
            .contains("area")
    );
    assert!(
        Polygon::new(&[[0, 0], [1, 0]])
            .unwrap_err()
            .to_string()
            .contains("three")
    );
    assert!(
        Polygon::new(&[[0, 0], [3, 0], [2, 0], [0, 2]])
            .unwrap_err()
            .to_string()
            .contains("cross")
    );
    assert!(
        PolygonError::TooManyPoints { found: 2000 }
            .to_string()
            .contains("2000")
    );
}
#[test]
fn terrain_fallback_prefers_the_closest_edges_even_at_zero_weight() {
    use std::error::Error;
    let (mut m, l, t) = map();
    let mut terrain = TerrainSet::new("road", TerrainMode::Sides);
    terrain.terrains = vec![Terrain::default(); 2];
    let s = m.tile_set_mut(0).unwrap();
    assert!(
        s.set_terrain(0, Some(renew_tilemap::TileTerrain::wang_edges(0, [1; 4])))
            .unwrap_err()
            .to_string()
            .contains("terrain set")
    );
    s.add_terrain_set(terrain.clone()).unwrap();
    assert_eq!(s.terrain_sets(), [terrain.clone()]);
    assert!(
        s.set_terrain(0, Some(renew_tilemap::TileTerrain::wang_edges(0, [3; 4])))
            .unwrap_err()
            .to_string()
            .contains('3')
    );
    terrain.terrains = vec![Terrain::default(); 256];
    assert!(
        s.add_terrain_set(terrain)
            .unwrap_err()
            .to_string()
            .contains("256")
    );
    let empty = TerrainMatcher::new(&m, 0, 0).unwrap();
    assert!(empty.is_empty());
    assert!(empty.choose(&Wanted::hard(1, [1; 8]), None, A, 0).is_none());
    let e = paint(&mut m, l, 0, 0, &[A], 1, 0).unwrap_err();
    assert!(e.to_string().contains("no tile"));
    for e in [
        TerrainError::UnknownTileSet { set: 3 },
        TerrainError::UnknownTerrainSet {
            tile_set: 0,
            set: 3,
        },
        TerrainError::UnknownTerrain { set: 0, terrain: 3 },
    ] {
        assert!(e.to_string().contains('3') && e.source().is_none());
    }
    let e = TerrainError::Map(MapError::UnknownLayer { layer: l });
    assert_eq!(e.source().unwrap().to_string(), e.to_string());
    let s = m.tile_set_mut(0).unwrap();
    assign_wang_edges(
        s,
        0,
        [1, 2],
        &std::array::from_fn(|i| u32::try_from(i).unwrap()),
    )
    .unwrap();
    for id in 0..16 {
        s.set_probability(id, Fixed::ZERO).unwrap();
    }
    let matcher = TerrainMatcher::new(&m, 0, 0).unwrap();
    assert_eq!((matcher.tile_set(), matcher.terrain_set()), (0, 0));
    assert!(matcher.shown(Tile::new(1, 1).unwrap()).is_none());
    assert!(matcher.shown(t.with_id(16).unwrap()).is_none());
    assert_eq!(
        matcher.choose(&Wanted::soft(2, [1; 8]), None, A, 0),
        Some(t)
    );
    let mut want = Wanted::hard(2, [1; 8]);
    want.hard = Wanted::CENTER_BIT;
    let pick = matcher.choose(&want, None, A, 0).unwrap();
    assert_eq!(matcher.vote(Some(pick)), 2);
}

#[test]
fn layer_names_ids_and_nested_properties_affect_replay() {
    let (mut m, l, t) = map();
    assert_eq!(m.tile_sets().len(), 1);
    m.add_layer(Layer::Image(ImageLayer::new("sky", "blue.png")))
        .unwrap();
    let layer = m
        .add_layer(Layer::Objects(ObjectLayer::new("paths")))
        .unwrap();
    assert_eq!(m.layer_by_name("paths"), Some(layer));
    assert_eq!(m.layer_by_name("path"), Some(l));
    m.reserve_object_ids(10);
    m.reserve_object_ids(1);
    assert_eq!(m.next_object_id(), 10);
    let mut obj = MapObject::new("start", Vec2::ZERO);
    obj.id = 11;
    let id = m.add_object(layer, obj).unwrap();
    assert_eq!(id, 11);
    assert_eq!(
        m.layer(layer)
            .unwrap()
            .as_objects()
            .unwrap()
            .object(id)
            .unwrap()
            .name,
        "start"
    );
    m.background = Some([0, 5, 0, 255]);
    m.properties.set("solid", PropertyValue::Bool(true));
    m.properties
        .set("file", PropertyValue::File("x.png".into()));
    assert_eq!(m.properties.bool("solid"), Some(true));
    assert_eq!(m.properties.str("file"), Some("x.png"));
    let members = m.properties.clone();
    m.properties.set(
        "data",
        PropertyValue::Array(vec![
            PropertyValue::Class {
                class: "Item".into(),
                members,
            },
            PropertyValue::Fixed(Fixed::ONE),
            PropertyValue::ObjectRef(id),
            PropertyValue::Point(Vec2::Y),
            PropertyValue::Color([1, 2, 3, 4]),
        ]),
    );
    let mut seen = std::collections::BTreeSet::new();
    for shape in [
        ObjectShape::Rectangle,
        ObjectShape::Polygon(vec![Vec2::X, Vec2::Y, Vec2::ZERO]),
        ObjectShape::Polyline(vec![Vec2::X, Vec2::Y]),
        ObjectShape::Tile(t),
        ObjectShape::Text("item".into()),
    ] {
        m.object_layer_mut(layer).unwrap().objects[0].shape = shape;
        assert!(seen.insert(m.digest()));
    }
    assert!(cost_grid(&m, &[layer], TileRect::spanning(A, B), None).is_err());
}
#[test]
fn animation_and_navigation_affect_the_same_tile_set() {
    let (mut m, _, _) = map();
    let s = m.tile_set_mut(0).unwrap();
    let frames = vec![Frame { tile: 3, ticks: 2 }, Frame { tile: 1, ticks: 7 }];
    s.set_animation(0, Some(Animation::new(frames.clone()).unwrap()))
        .unwrap();
    assert_eq!(s.tile(0).unwrap().animation().unwrap().frames(), frames);
    let before = s.digest();
    s.tile_mut(1).unwrap().nav = NavCost::Blocked;
    let block = s.digest();
    assert_ne!(before, block);
    s.tile_mut(1).unwrap().nav = NavCost::Cost(Fixed::ONE);
    assert_ne!(block, s.digest());
    s.set_terrain(1, None).unwrap();
    let same = s.digest();
    s.tile_mut(2).unwrap().class.clear();
    assert_eq!(s.digest(), same);
    let triangle = Polygon::new(&[[0, 0], [1, 1], [0, 2], [0, 0]]).unwrap();
    assert_eq!(triangle.points().len(), 3);
    assert!(Polygon::new(&[[0, 0], [4, 0], [4, 2], [2, 0], [0, 2]]).is_err());
    let mut many = TileSet::new("", 1, 1, 1).unwrap();
    for i in 0..=u16::MAX {
        assert_eq!(
            many.add_terrain_set(TerrainSet::new("", TerrainMode::Sides)),
            Ok(i)
        );
    }
    assert!(
        many.add_terrain_set(TerrainSet::new("", TerrainMode::Sides))
            .is_err()
    );
}
#[test]
fn history_limit_drops_oldest_record_and_stamp_clips_at_the_last_column() {
    let (mut m, l, t) = map();
    let mut history = History::new(1);
    history.record(m.set_tile(l, A, Some(t)).unwrap());
    history.record(m.set_tile(l, B, Some(t)).unwrap());
    assert!(history.undo(&mut m).unwrap());
    assert!(!history.undo(&mut m).unwrap());
    assert_eq!(m.get(l, A), Some(t));
    let mut stamp = Stamp::new(2, 1);
    stamp.set(2, 0, renew_tilemap::StampCell::Clear);
    stamp.set(1, 0, renew_tilemap::StampCell::Tile(t));
    assert_eq!(
        m.stamp(l, TileCoord::new(i32::MAX, 0), &stamp)
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        m.tile_layer(l).unwrap().chunk(A.chunk()).unwrap().count(),
        1
    );
}
#[test]
fn axial_strokes_and_degenerate_rays() {
    use renew_tilemap::{Ray, build_geometry, cast_ray, line_cells, line_of_sight, ray_cells};
    let (mut m, l, t) = map();
    let mut cells = Vec::new();
    line_cells(m.grid(), A, TileCoord::new(0, 4), &mut cells);
    assert_eq!(cells.len(), 5);
    let g = Grid::hexagonal(
        8,
        8,
        0,
        HexOrientation::PointyTop,
        HexLayout::Offset(StaggerIndex::Odd),
    )
    .unwrap();
    let _ = g.tile_polygon(A);
    for y in -6..=6 {
        for x in -6..=6 {
            let b = TileCoord::new(x, y);
            cells.clear();
            line_cells(&g, A, b, &mut cells);
            assert_eq!(cells.first(), Some(&A));
            assert_eq!(cells.last(), Some(&b));
            assert!(
                cells
                    .windows(2)
                    .all(|p| g.neighbours(p[0]).all().contains(&p[1]))
            );
        }
    }
    m.set_grid(g);
    m.put(l, A, Some(t)).unwrap();
    let ray = Ray::between(g.tile_center(A), g.tile_center(A));
    cells.clear();
    ray_cells(&g, &ray, Fixed::ONE, &mut cells);
    assert_eq!(cells, [A]);
    assert!(line_of_sight(&m, l, A, A, |_, _| true).unwrap());
    let ray = Ray::between(g.tile_center(A), g.tile_center(B));
    assert!(
        cast_ray(&m, l, &ray, Fixed::ONE, |_, _| false)
            .unwrap()
            .is_none()
    );
    m.tile_set_mut(0)
        .unwrap()
        .set_collision(
            0,
            Some(TileCollision::polygons(vec![
                Polygon::rect(0, 0, 5, 5).unwrap(),
            ])),
        )
        .unwrap();
    m.put(l, A, Some(t.with_transform(TileTransform::FLIP_V)))
        .unwrap();
    let region = TileRect::spanning(A, B);
    let geom = build_geometry(&m, l, region, CollisionOptions::BOTH).unwrap();
    assert_eq!(geom.polygons.len(), 1);
    let empty = build_geometry(
        &m,
        l,
        TileRect::from_size(A, 0, 0),
        CollisionOptions::RECTANGLES,
    )
    .unwrap();
    assert!(empty.is_empty());
}
#[test]
fn partition_preserves_every_mask_on_a_small_board() {
    use renew_tilemap::merge_rectangles;
    let mut rects = Vec::new();
    merge_rectangles(TileRect::from_size(A, 0, 1), |_| true, &mut rects);
    assert_eq!(rects, []);
    let region = TileRect::from_size(A, 4, 3);
    for mask in 0..4096 {
        let bit = |p: TileCoord| 1 << (p.y * 4 + p.x);
        rects.clear();
        merge_rectangles(region, |c| mask & bit(c) != 0, &mut rects);
        let mut filled = 0;
        for rect in &rects {
            assert!(region.contains_rect(*rect));
            for cell in rect.cells() {
                assert_eq!(filled & bit(cell), 0);
                filled |= bit(cell);
            }
        }
        assert_eq!(filled, mask);
    }
}
#[test]
fn retiling_a_disagreement_keeps_both_centers_and_joins_the_edges() {
    let mut m = TileMap::new(Grid::orthogonal(8, 8).unwrap());
    let mut s = TileSet::new("border", 8, 8, 17).unwrap();
    let mut ts = TerrainSet::new("", TerrainMode::Sides);
    ts.terrains = vec![Terrain::default(); 2];
    s.add_terrain_set(ts).unwrap();
    assign_wang_edges(
        &mut s,
        0,
        [1, 2],
        &std::array::from_fn(|i| u32::try_from(i).unwrap()),
    )
    .unwrap();
    let set = m.add_tile_set(s).unwrap();
    let l = m.add_layer(Layer::Tiles(TileLayer::new("ground"))).unwrap();
    m.put(l, A, Tile::new(set, 0)).unwrap();
    m.put(l, B, Tile::new(set, 15)).unwrap();
    renew_tilemap::terrain::retile(&mut m, l, set, 0, TileRect::spanning(A, B), 1).unwrap();
    let matcher = TerrainMatcher::new(&m, set, 0).unwrap();
    let a = matcher.shown(m.get(l, A).unwrap()).unwrap();
    let b = matcher.shown(m.get(l, B).unwrap()).unwrap();
    assert_eq!((a.center, b.center), (1, 2));
    assert_eq!(a.peering[2], b.peering[6]);
    let edge = TileCoord::new(i32::MIN, 0);
    let adjacent = TileCoord::new(i32::MIN + 1, 0);
    m.put(l, adjacent, Tile::new(set, 16)).unwrap();
    paint(&mut m, l, set, 0, &[edge], 1, 1).unwrap();
    paint(&mut m, l, set, 0, &[edge], 1, 1).unwrap();
    assert_eq!(m.get(l, adjacent), Tile::new(set, 16));
}

#[test]
fn positive_scale_keeps_outlines_and_ray_normals_consistent_across_region_seams() {
    use renew_tilemap::{Ray, build_geometry, cast_ray_collision};
    let (mut m, l, t) = map();
    let up = Grid::orthogonal(8, 8)
        .unwrap()
        .with_scale(Vec2::from_ints(1, 1))
        .unwrap();
    m.set_grid(up);
    let set = m.tile_set_mut(0).unwrap();
    set.set_collision(0, Some(TileCollision::one_way(Side::Top)))
        .unwrap();
    m.put(l, A, Some(t)).unwrap();
    m.put(l, B, Some(t)).unwrap();
    m.put(l, TileCoord::new(0, 1), t.with_id(1)).unwrap();
    let g = build_geometry(&m, l, TileRect::from_size(A, 1, 2), CollisionOptions::BOTH).unwrap();
    assert_eq!(g.rects.len(), 1);
    assert_eq!(g.chains.len(), 1);
    let chain = &g.chains[0];
    assert_eq!(chain.one_way, Some(-Vec2::Y));
    assert_eq!(chain.points, [Vec2::ZERO, Vec2::from_ints(8, 0)]);
    assert_eq!(chain.ghost_next, Some(Vec2::from_ints(16, 0)));
    let ray = Ray::between(Vec2::from_ints(4, -4), Vec2::from_ints(4, 4));
    let hit = cast_ray_collision(&m, l, &ray, Fixed::ONE, u32::MAX)
        .unwrap()
        .unwrap();
    assert_eq!(hit.normal, -Vec2::Y);
    assert_eq!(hit.t, Fixed::HALF);
}

#[test]
fn corner_neighbors_and_expansion_clip_at_the_signed_limit() {
    let corner = TileCoord::new(i32::MIN, i32::MIN);
    let grid = Grid::orthogonal(1, 1).unwrap();
    let n = grid.neighbours(corner);
    assert_eq!(n.sides().len(), 2);
    assert_eq!(n.corners().len(), 1);
    assert_eq!(
        TileRect::from_size(corner, 1, 1).expand(1),
        TileRect::from_size(corner, 2, 2)
    );
    assert_eq!(TileTransform::FLIP_V.transformed_size(3, 5), (3, 5));
}

#[test]
fn replacing_a_tileset_can_leave_placed_cells_without_metadata() {
    let (mut m, l, t) = map();
    m.put(l, A, t.with_id(10)).unwrap();
    *m.tile_set_mut(0).unwrap() = TileSet::new("new", 8, 8, 2).unwrap();
    let nav = cost_grid(&m, &[l], TileRect::spanning(A, B), None).unwrap();
    assert_eq!(nav.cost(A), Some(Fixed::ONE));
    assert_eq!(nav.cost(B), None);
}

#[test]
fn overlapping_cuts_still_cover_each_occupied_cell_once() {
    use renew_tilemap::merge_rectangles;
    let mut rects = Vec::new();
    let region = TileRect::from_size(A, 8, 8);
    let mut state = 1u64;
    let bit = |p: TileCoord| 1u64 << (p.x + 8 * p.y);
    for _ in 0..256 {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        let mask = state | state.rotate_left(31);
        rects.clear();
        merge_rectangles(region, |c| mask & bit(c) != 0, &mut rects);
        let mut covered = 0;
        for rect in &rects {
            for p in rect.cells() {
                assert!(region.contains(p));
                assert_eq!(covered & bit(p), 0);
                covered |= bit(p);
            }
        }
        assert_eq!(covered, mask);
    }
}

#[test]
fn strokes_along_the_outermost_staggered_column_never_wrap() {
    use renew_tilemap::line_cells;
    for parity in [StaggerIndex::Even, StaggerIndex::Odd] {
        let grid = Grid::staggered(16, 16, StaggerAxis::Y, parity).unwrap();
        for x in [i32::MIN, i32::MAX] {
            let from = TileCoord::new(x, 0);
            let to = TileCoord::new(x, 8);
            let mut cells = Vec::new();
            line_cells(&grid, from, to, &mut cells);
            assert_eq!(cells.first(), Some(&from));
            assert_eq!(cells.last(), Some(&to));
            assert!(cells.iter().all(|cell| cell.x.abs_diff(x) <= 1));
        }
    }
}
