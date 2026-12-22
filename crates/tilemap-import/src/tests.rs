//! Tests over small documents written inline.

// Each test reads one document and checks everything it says, which takes room.
#![allow(clippy::too_many_lines)]

use crate::{ImportError, ImportErrorKind as K, ImportOptions, LdtkLevel};
use renew_fixed::{Angle, Fixed, Vec2};
use renew_json::Kind;
use renew_tilemap::{
    CollisionShape, GridShape, HexLayout, HexOrientation, Layer, LayerId, MapObject, ObjectShape,
    Polygon, PropertyValue, StaggerAxis, StaggerIndex, TerrainMode, Tile, TileCoord, TileMap,
    TileRect, TileTransform,
};

fn fx(v: f64) -> Fixed {
    Fixed::from_f64(v)
}

fn v2(x: f64, y: f64) -> Vec2 {
    Vec2::new(fx(x), fx(y))
}

fn tile(set: u16, id: u32) -> Tile {
    Tile::new(set, id).unwrap()
}

fn tiled_with(
    json: &str,
    files: &[(&str, &str)],
    options: &ImportOptions,
) -> Result<TileMap, ImportError> {
    let mut lookup = |path: &str| {
        files
            .iter()
            .find(|(name, _)| *name == path)
            .map(|(_, body)| body.as_bytes().to_vec())
    };
    crate::read_tiled_map(json.as_bytes(), &mut lookup, options)
}

fn tiled(json: &str) -> TileMap {
    tiled_with(json, &[], &ImportOptions::default()).unwrap()
}

fn tiled_err(json: &str) -> ImportError {
    tiled_with(json, &[], &ImportOptions::default()).unwrap_err()
}

fn get(map: &TileMap, layer: u32, x: i32, y: i32) -> Option<Tile> {
    map.get(LayerId(layer), TileCoord::new(x, y))
}

fn objects(map: &TileMap, layer: u32) -> &[MapObject] {
    &map.layer(LayerId(layer))
        .unwrap()
        .as_objects()
        .unwrap()
        .objects
}

const ATLAS_SET: &str = r#"{"firstgid":1,"name":"ground","tilewidth":16,"tileheight":16,
    "tilecount":4,"columns":2,"image":"ground.png","imagewidth":36,"imageheight":36,
    "margin":1,"spacing":2}"#;

/// A minimal orthogonal map around one layer list, with the atlas set at gid 1.
fn map_with_layers(layers: &str) -> String {
    format!(
        r#"{{"type":"map","orientation":"orthogonal","width":3,"height":2,"tilewidth":16,
        "tileheight":16,"infinite":false,"tilesets":[{ATLAS_SET}],"layers":[{layers}]}}"#
    )
}

fn data_layer(data: &str) -> String {
    format!(r#"{{"type":"tilelayer","name":"floor","width":3,"height":2,"data":{data}}}"#)
}

#[test]
fn finite_orthogonal_csv_with_flips() {
    let json = r##"{"type":"map","orientation":"orthogonal","width":3,"height":2,
        "tilewidth":16,"tileheight":16,"infinite":false,"backgroundcolor":"#80102030",
        "class":"Level","properties":[{"name":"music","type":"string","value":"calm"}],
        "tilesets":[
          {"firstgid":1,"name":"ground","tilewidth":16,"tileheight":16,"tilecount":4,"columns":2,
           "image":"ground.png","imagewidth":36,"imageheight":36,"margin":1,"spacing":2},
          {"firstgid":5,"name":"props","tilewidth":16,"tileheight":16,"tilecount":2,"columns":2,
           "image":"props.png","imagewidth":32,"imageheight":16}],
        "layers":[{"type":"tilelayer","name":"floor","width":3,"height":2,"opacity":0.5,
          "offsetx":4,"offsety":-2,"parallaxx":0.5,"tintcolor":"#ff8080ff","class":"Ground",
          "data":[1,2,0,2147483649,1073741830,536870915]}]}"##;
    let map = tiled(json);
    assert_eq!(
        map.bounds(),
        Some(TileRect::from_size(TileCoord::new(0, 0), 3, 2))
    );
    assert_eq!(map.background, Some([0x10, 0x20, 0x30, 0x80]));
    assert_eq!(map.class, "Level");
    assert_eq!(map.properties.str("music"), Some("calm"));
    assert_eq!(map.grid().shape(), GridShape::Orthogonal);
    assert_eq!(map.grid().scale(), Vec2::new(Fixed::ONE, -Fixed::ONE));
    assert_eq!(map.tile_sets().len(), 2);
    let atlas = map.tile_set(0).unwrap().atlas.clone().unwrap();
    assert_eq!(
        (
            atlas.image.as_str(),
            atlas.columns,
            atlas.margin,
            atlas.spacing
        ),
        ("ground.png", 2, 1, 2)
    );
    assert_eq!(get(&map, 0, 0, 0), Some(tile(0, 0)));
    assert_eq!(get(&map, 0, 1, 0), Some(tile(0, 1)));
    assert_eq!(get(&map, 0, 2, 0), None);
    assert_eq!(
        get(&map, 0, 0, 1),
        Some(tile(0, 0).with_transform(TileTransform::FLIP_H))
    );
    assert_eq!(
        get(&map, 0, 1, 1),
        Some(tile(1, 1).with_transform(TileTransform::FLIP_V))
    );
    assert_eq!(
        get(&map, 0, 2, 1),
        Some(tile(0, 2).with_transform(TileTransform::FLIP_D))
    );
    let info = map.layer(LayerId(0)).unwrap().info();
    assert_eq!(info.name, "floor");
    assert_eq!(info.class, "Ground");
    assert_eq!(info.opacity, Fixed::HALF);
    assert_eq!(info.offset, v2(4.0, -2.0));
    assert_eq!(info.parallax, v2(0.5, 1.0));
    assert_eq!(info.tint, [0x80, 0x80, 0xff, 0xff]);
}

#[test]
fn infinite_chunks_and_base64() {
    let json = r#"{"type":"map","orientation":"orthogonal","width":0,"height":0,
        "tilewidth":8,"tileheight":8,"infinite":true,"tilesets":[{"firstgid":1,"name":"a",
        "tilewidth":8,"tileheight":8,"tilecount":4,"columns":2}],
        "layers":[
          {"type":"tilelayer","name":"csv","chunks":[
            {"x":-16,"y":-16,"width":2,"height":1,"data":[1,0]},
            {"x":16,"y":-32,"width":1,"height":2,"data":[0,3]}]},
          {"type":"tilelayer","name":"b64","encoding":"base64","chunks":[
            {"x":0,"y":0,"width":2,"height":1,"data":"AAAAAAIAAAA="}]}]}"#;
    let map = tiled(json);
    assert_eq!(map.bounds(), None);
    assert_eq!(get(&map, 0, -16, -16), Some(tile(0, 0)));
    assert_eq!(get(&map, 0, -15, -16), None);
    assert_eq!(get(&map, 0, 16, -31), Some(tile(0, 2)));
    assert_eq!(get(&map, 1, 0, 0), None);
    assert_eq!(get(&map, 1, 1, 0), Some(tile(0, 1)));

    let finite = map_with_layers(
        r#"{"type":"tilelayer","name":"f","width":2,"height":1,"encoding":"base64",
        "data":"AQAAAAIAAAA="}"#,
    );
    let map = tiled(&finite);
    assert_eq!(get(&map, 0, 0, 0), Some(tile(0, 0)));
    assert_eq!(get(&map, 0, 1, 0), Some(tile(0, 1)));
}

const TERRAIN_SET: &str = r##"{"type":"tileset","name":"terrain","tilewidth":16,"tileheight":16,
  "tilecount":4,"columns":2,"image":"terrain.png","imagewidth":32,"imageheight":32,
  "tileoffset":{"x":0,"y":4},
  "transformations":{"hflip":true,"vflip":false,"rotate":true,"preferuntransformed":true},
  "properties":[
    {"name":"s","type":"string","value":"text"},
    {"name":"i","type":"int","value":-7},
    {"name":"f","type":"float","value":1.5},
    {"name":"b","type":"bool","value":true},
    {"name":"c","type":"color","value":"#ff00ff80"},
    {"name":"file","type":"file","value":"../sounds/step.wav"},
    {"name":"o","type":"object","value":12},
    {"name":"k","type":"class","propertytype":"Stats",
     "value":{"hp":10,"speed":2.5,"tag":"x","inner":{"on":true},"list":[1,2]}}],
  "tiles":[
    {"id":0,"type":"wall","probability":0.25,"objectgroup":{"type":"objectgroup","objects":[
      {"id":1,"x":0,"y":8,"width":16,"height":8},
      {"id":2,"x":0,"y":0,"polygon":[{"x":0,"y":0},{"x":8,"y":0},{"x":0,"y":8}]},
      {"id":3,"x":16,"y":0,"width":4,"height":2,"rotation":90}]}},
    {"id":1,"class":"water","animation":[{"tileid":1,"duration":100},{"tileid":2,"duration":250},
      {"tileid":3,"duration":1}]}],
  "wangsets":[{"name":"ground","type":"corner","tile":-1,
    "properties":[{"name":"layer","type":"int","value":2}],
    "colors":[{"name":"grass","color":"#00ff00","tile":-1,"probability":1},
              {"name":"dirt","color":"#804000","tile":-1,"probability":1}],
    "wangtiles":[{"tileid":0,"wangid":[0,1,0,1,0,2,0,1]},
                 {"tileid":2,"wangid":[0,1,0,2,0,2,0,1]}]}]}"##;

const EXTERNAL_MAP: &str = r#"{"type":"map","orientation":"orthogonal","width":2,"height":1,
  "tilewidth":16,"tileheight":16,"tilesets":[{"firstgid":1,"source":"sets/terrain.tsj"}],
  "layers":[{"type":"tilelayer","name":"t","width":2,"height":1,"data":[1,4]}]}"#;

#[test]
fn external_tile_set_with_collision_animation_properties_and_wang_set() {
    let mut asked = Vec::new();
    let mut lookup = |path: &str| {
        asked.push(path.to_owned());
        (path == "sets/terrain.tsj").then(|| TERRAIN_SET.as_bytes().to_vec())
    };
    let map = crate::read_tiled_map(
        EXTERNAL_MAP.as_bytes(),
        &mut lookup,
        &ImportOptions::default(),
    )
    .unwrap();
    assert_eq!(asked, ["sets/terrain.tsj"]);
    assert_eq!(get(&map, 0, 1, 0), Some(tile(0, 3)));
    let set = map.tile_set(0).unwrap();
    assert_eq!(set.atlas.as_ref().unwrap().image, "sets/terrain.png");
    assert_eq!(set.draw_offset, [0, 4]);

    let p = &set.properties;
    assert_eq!(p.str("s"), Some("text"));
    assert_eq!(p.int("i"), Some(-7));
    assert_eq!(p.get("f"), Some(&PropertyValue::Fixed(fx(1.5))));
    assert_eq!(p.bool("b"), Some(true));
    assert_eq!(
        p.get("c"),
        Some(&PropertyValue::Color([0, 0xff, 0x80, 0xff]))
    );
    assert_eq!(
        p.get("file"),
        Some(&PropertyValue::File("sounds/step.wav".into()))
    );
    assert_eq!(p.get("o"), Some(&PropertyValue::ObjectRef(12)));
    let Some(PropertyValue::Class { class, members }) = p.get("k") else {
        panic!("class property expected");
    };
    assert_eq!(class, "Stats");
    assert_eq!(members.int("hp"), Some(10));
    assert_eq!(members.get("speed"), Some(&PropertyValue::Fixed(fx(2.5))));
    assert_eq!(members.str("tag"), Some("x"));
    assert_eq!(
        members.get("list"),
        Some(&PropertyValue::Array(vec![
            PropertyValue::Int(1),
            PropertyValue::Int(2)
        ]))
    );
    let Some(PropertyValue::Class { members: inner, .. }) = members.get("inner") else {
        panic!("nested class expected");
    };
    assert_eq!(inner.bool("on"), Some(true));

    let wall = set.tile(0).unwrap();
    assert_eq!(wall.class, "wall");
    assert_eq!(wall.probability, fx(0.25));
    let collision = wall.collision().unwrap();
    let expected = vec![
        Polygon::rect(0, 8, 16, 8).unwrap(),
        Polygon::new(&[[0, 0], [8, 0], [0, 8]]).unwrap(),
        // A 4 x 2 box turned a quarter clockwise about (16, 0) spans x 14..16, y 0..4.
        Polygon::rect(14, 0, 2, 4).unwrap(),
    ];
    assert_eq!(collision.shape, CollisionShape::Polygons(expected));

    let water = set.tile(1).unwrap();
    assert_eq!(water.class, "water");
    let frames: Vec<_> = water
        .animation()
        .unwrap()
        .frames()
        .iter()
        .map(|f| (f.tile, f.ticks))
        .collect();
    assert_eq!(frames, [(1, 6), (2, 15), (3, 1)]);

    let terrains = set.terrain_set(0).unwrap();
    assert_eq!(terrains.mode, TerrainMode::Corners);
    assert_eq!(terrains.name, "ground");
    assert_eq!(terrains.properties.int("layer"), Some(2));
    assert_eq!(terrains.terrains.len(), 2);
    assert_eq!(terrains.terrains[1].name, "dirt");
    assert_eq!(terrains.terrains[1].color, [0x80, 0x40, 0, 0xff]);
    assert!(terrains.transforms.flip_h && terrains.transforms.rotate);
    assert!(!terrains.transforms.flip_v && terrains.transforms.prefer_untransformed);
    let t0 = wall.terrain().unwrap();
    assert_eq!(t0.peering, [0, 1, 0, 1, 0, 2, 0, 1]);
    assert_eq!(t0.center, 1);
    // Two corners each: the tie goes to the lower terrain.
    assert_eq!(set.tile(2).unwrap().terrain().unwrap().center, 1);

    // The same set read on its own keeps its paths as written.
    let alone =
        crate::read_tiled_tileset(TERRAIN_SET.as_bytes(), &ImportOptions::default()).unwrap();
    assert_eq!(alone.atlas.unwrap().image, "terrain.png");
}

#[test]
fn objects_of_every_shape_templates_and_groups() {
    let json = r#"{"type":"map","orientation":"orthogonal","width":4,"height":4,
      "tilewidth":16,"tileheight":16,"tilesets":[{"firstgid":1,"name":"a","tilewidth":16,
        "tileheight":16,"tilecount":4,"columns":2}],
      "layers":[{"type":"group","name":"world","offsetx":10,"opacity":0.5,"layers":[
        {"type":"objectgroup","name":"things","offsety":5,"opacity":0.5,"objects":[
          {"id":1,"name":"door","type":"Door","x":32,"y":48,"width":16,"height":32,
           "rotation":90,"properties":[{"name":"locked","type":"bool","value":true}]},
          {"id":2,"class":"Zone","x":0,"y":0,"width":10,"height":20,"ellipse":true},
          {"id":3,"x":5.5,"y":6,"point":true,"visible":false},
          {"id":4,"x":0,"y":0,"polygon":[{"x":0,"y":0},{"x":4,"y":0},{"x":0,"y":4}]},
          {"id":5,"x":1,"y":1,"polyline":[{"x":0,"y":0},{"x":3,"y":3}]},
          {"id":6,"x":0,"y":0,"width":50,"height":10,"text":{"text":"Hello","wrap":true}},
          {"id":7,"gid":2147483650,"x":16,"y":32,"width":16,"height":16},
          {"id":8,"template":"chest.tj","x":64,"y":64,
           "properties":[{"name":"gold","type":"int","value":5}]}]},
        {"type":"tilelayer","name":"deco","visible":false,"width":4,"height":4,
         "data":[0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,1]},
        {"type":"group","name":"inner","layers":[
          {"type":"imagelayer","name":"sky","image":"sky.png","repeatx":true}]}]}]}"#;
    let template = r#"{"type":"template","tileset":{"firstgid":1,"source":"items.tsj"},
      "object":{"name":"chest","type":"Chest","gid":2,"width":16,"height":16,
        "properties":[{"name":"gold","type":"int","value":1},
                      {"name":"opened","type":"bool","value":false}]}}"#;
    let items = r#"{"name":"items","tilewidth":16,"tileheight":16,"tilecount":2,"columns":2}"#;
    let map = tiled_with(
        json,
        &[("chest.tj", template), ("items.tsj", items)],
        &ImportOptions::default(),
    )
    .unwrap();
    let names: Vec<_> = map.layers().iter().map(Layer::name).collect();
    assert_eq!(names, ["world/things", "world/deco", "world/inner/sky"]);
    let things = map.layer(LayerId(0)).unwrap().info();
    assert_eq!(things.offset, v2(10.0, 5.0));
    assert_eq!(things.opacity, fx(0.25));
    let deco = map.layer(LayerId(1)).unwrap().info();
    assert!(!deco.visible);
    assert_eq!(deco.opacity, Fixed::HALF);
    assert_eq!(get(&map, 1, 3, 3), Some(tile(0, 0)));
    let Some(Layer::Image(sky)) = map.layer(LayerId(2)) else {
        panic!("image layer expected");
    };
    assert_eq!(sky.image, "sky.png");
    assert!(sky.repeat_x && !sky.repeat_y);
    assert_eq!(sky.info.offset, v2(10.0, 0.0));

    let o = objects(&map, 0);
    assert_eq!(o.len(), 8);
    assert_eq!(
        (o[0].id, o[0].name.as_str(), o[0].class.as_str()),
        (1, "door", "Door")
    );
    assert_eq!(o[0].position, v2(32.0, 48.0));
    assert_eq!(o[0].size, v2(16.0, 32.0));
    assert_eq!(o[0].rotation, Angle::QUARTER);
    assert_eq!(o[0].shape, ObjectShape::Rectangle);
    assert_eq!(o[0].properties.bool("locked"), Some(true));
    assert_eq!(
        (o[1].class.as_str(), &o[1].shape),
        ("Zone", &ObjectShape::Ellipse)
    );
    assert_eq!(o[2].position, v2(5.5, 6.0));
    assert_eq!(o[2].shape, ObjectShape::Point);
    assert!(!o[2].visible);
    assert_eq!(
        o[3].shape,
        ObjectShape::Polygon(vec![v2(0.0, 0.0), v2(4.0, 0.0), v2(0.0, 4.0)])
    );
    assert_eq!(
        o[4].shape,
        ObjectShape::Polyline(vec![v2(0.0, 0.0), v2(3.0, 3.0)])
    );
    assert_eq!(o[5].shape, ObjectShape::Text("Hello".into()));
    assert_eq!(
        o[6].shape,
        ObjectShape::Tile(tile(0, 1).with_transform(TileTransform::FLIP_H))
    );
    let chest = &o[7];
    assert_eq!(
        (chest.id, chest.name.as_str(), chest.class.as_str()),
        (8, "chest", "Chest")
    );
    assert_eq!(chest.position, v2(64.0, 64.0));
    assert_eq!(chest.size, v2(16.0, 16.0));
    // The template's tile set was not listed by the map, so it was added after the map's own.
    assert_eq!(chest.shape, ObjectShape::Tile(tile(1, 1)));
    assert_eq!(map.tile_set(1).unwrap().name, "items");
    assert_eq!(chest.properties.int("gold"), Some(5));
    assert_eq!(chest.properties.bool("opened"), Some(false));
    assert_eq!(map.next_object_id(), 9);
}

#[test]
fn isometric_staggered_and_hexagonal_headers() {
    let iso = r#"{"type":"map","orientation":"isometric","width":2,"height":2,
      "tilewidth":64,"tileheight":32,"tilesets":[],"layers":[{"type":"objectgroup",
      "name":"o","objects":[{"id":1,"x":32,"y":0,"width":32,"height":32},
        {"id":2,"x":32,"y":32,"point":true}]}]}"#;
    let map = tiled(iso);
    assert_eq!(map.grid().shape(), GridShape::Isometric);
    let o = objects(&map, 0);
    assert_eq!(o[0].position, v2(32.0, 16.0));
    assert_eq!(
        o[0].shape,
        ObjectShape::Polygon(vec![
            v2(0.0, 0.0),
            v2(32.0, 16.0),
            v2(0.0, 32.0),
            v2(-32.0, 16.0)
        ])
    );
    assert_eq!(o[1].position, v2(0.0, 32.0));

    let hex = r#"{"type":"map","orientation":"hexagonal","width":2,"height":2,
      "tilewidth":28,"tileheight":24,"staggeraxis":"x","staggerindex":"even",
      "hexsidelength":12,"tilesets":[],"layers":[]}"#;
    assert_eq!(
        tiled(hex).grid().shape(),
        GridShape::Hexagonal {
            orientation: HexOrientation::FlatTop,
            layout: HexLayout::Offset(StaggerIndex::Even),
            side: 12
        }
    );
    let staggered = r#"{"type":"map","orientation":"staggered","width":2,"height":2,
      "tilewidth":64,"tileheight":32,"staggeraxis":"y","staggerindex":"odd",
      "tilesets":[],"layers":[]}"#;
    assert_eq!(
        tiled(staggered).grid().shape(),
        GridShape::Staggered {
            axis: StaggerAxis::Y,
            index: StaggerIndex::Odd
        }
    );
}

/// A one-tile embedded set whose only tile has the given collision objects.
fn collision_map(objects: &str) -> String {
    format!(
        r#"{{"type":"map","orientation":"orthogonal","width":1,"height":1,"tilewidth":16,
        "tileheight":16,"tilesets":[{{"firstgid":1,"name":"c","tilewidth":16,"tileheight":16,
        "tilecount":1,"columns":1,"tiles":[{{"id":0,"objectgroup":{{"objects":[{objects}]}}}}]}}],
        "layers":[]}}"#
    )
}

#[test]
fn units_per_pixel_scales_layout_and_world() {
    let json = collision_map(r#"{"id":1,"x":0.5,"y":0,"width":8,"height":8}"#);
    let options = ImportOptions {
        units_per_pixel: 2,
        world_per_pixel: fx(0.5),
        ..ImportOptions::default()
    };
    let map = tiled_with(&json, &[], &options).unwrap();
    assert_eq!(map.grid().tile_width(), 32);
    assert_eq!(map.grid().scale(), v2(0.25, -0.25));
    let collision = map
        .tile_set(0)
        .unwrap()
        .tile(0)
        .unwrap()
        .collision()
        .unwrap();
    assert_eq!(
        collision.shape,
        CollisionShape::Polygons(vec![Polygon::rect(1, 0, 16, 16).unwrap()])
    );
}

#[test]
fn tiled_errors_name_what_and_where() {
    let wrong_type = tiled_err(&map_with_layers("").replace(r#""width":3"#, r#""width":"3""#));
    assert_eq!(wrong_type.path, "/width");
    assert_eq!(
        wrong_type.kind,
        K::WrongType {
            expected: "a number",
            found: Kind::String
        }
    );

    let missing = tiled_err(r#"{"width":1,"height":1,"tilewidth":1,"tileheight":1}"#);
    assert_eq!(
        (missing.path.as_str(), &missing.kind),
        ("/orientation", &K::MissingField)
    );

    let orientation = tiled_err(r#"{"orientation":"round","tilewidth":1,"tileheight":1}"#);
    assert_eq!(
        orientation.kind,
        K::UnknownOrientation {
            value: "round".into()
        }
    );

    let short = tiled_err(&map_with_layers(&data_layer("[1,2,3,4,0]")));
    assert_eq!(short.path, "/layers/0/data");
    assert_eq!(
        short.kind,
        K::DataLength {
            expected: 6,
            found: 5
        }
    );

    let unknown = tiled_err(&map_with_layers(&data_layer("[0,0,0,0,9,0]")));
    assert_eq!(unknown.path, "/layers/0/data/4");
    assert_eq!(unknown.kind, K::UnknownGid { gid: 9 });

    let hex = tiled_err(&map_with_layers(&data_layer("[268435457,0,0,0,0,0]")));
    assert_eq!(hex.path, "/layers/0/data/0");
    assert_eq!(hex.kind, K::HexRotation { gid: 0x1000_0001 });

    let zstd = tiled_err(&map_with_layers(
        r#"{"type":"tilelayer","name":"z","width":3,"height":2,"encoding":"base64",
        "compression":"zstd","data":"KLUv/QBYAA=="}"#,
    ));
    assert_eq!(zstd.path, "/layers/0/compression");
    assert_eq!(
        zstd.kind,
        K::UnsupportedCompression {
            method: "zstd".into()
        }
    );
    let csv = tiled_err(&map_with_layers(
        r#"{"type":"tilelayer","name":"z","width":3,"height":2,"compression":"gzip",
        "data":[0,0,0,0,0,0]}"#,
    ));
    assert_eq!(
        (csv.path.as_str(), csv.kind),
        ("/layers/0/compression", K::CompressedCsv)
    );

    let bad_b64 = tiled_err(&map_with_layers(
        r#"{"type":"tilelayer","name":"z","width":3,"height":2,"encoding":"base64","data":"AA*A"}"#,
    ));
    assert_eq!(bad_b64.kind, K::Base64 { offset: 2 });

    let no_file = tiled_err(EXTERNAL_MAP);
    assert_eq!(no_file.path, "/tilesets/0/source");
    assert_eq!(
        no_file.kind,
        K::MissingFile {
            path: "sets/terrain.tsj".into()
        }
    );

    let in_file = tiled_with(
        EXTERNAL_MAP,
        &[("sets/terrain.tsj", "<tileset/>")],
        &ImportOptions::default(),
    )
    .unwrap_err();
    assert_eq!(in_file.file.as_deref(), Some("sets/terrain.tsj"));
    assert!(matches!(in_file.kind, K::Json(_)));

    let bad_wang = tiled_with(
        EXTERNAL_MAP,
        &[(
            "sets/terrain.tsj",
            &TERRAIN_SET.replace("[0,1,0,2,0,2,0,1]", "[0,1,0,2,0,2,0]"),
        )],
        &ImportOptions::default(),
    )
    .unwrap_err();
    assert_eq!(bad_wang.file.as_deref(), Some("sets/terrain.tsj"));
    assert_eq!(bad_wang.path, "/wangsets/0/wangtiles/1/wangid");

    let fraction = tiled_err(&collision_map(
        r#"{"id":1,"x":0.5,"y":0,"width":8,"height":8}"#,
    ));
    assert_eq!(fraction.path, "/tilesets/0/tiles/0/objectgroup/objects/0");
    assert_eq!(fraction.kind, K::FractionalCoordinate { value: 0.5 });
    assert_eq!(
        fraction.to_string(),
        "/tilesets/0/tiles/0/objectgroup/objects/0: collision coordinate 0.5 is not a whole \
         number of layout units"
    );

    let ellipse = tiled_err(&collision_map(
        r#"{"id":1,"x":0,"y":0,"width":8,"height":8,"ellipse":true}"#,
    ));
    assert_eq!(
        ellipse.kind,
        K::UnsupportedCollisionShape { shape: "ellipse" }
    );

    let outside = tiled_err(&collision_map(
        r#"{"id":1,"x":8,"y":0,"width":16,"height":8}"#,
    ));
    assert!(matches!(outside.kind, K::TileSet(_)));

    let duplicate = tiled_err(&map_with_layers(
        r#"{"type":"objectgroup","name":"o","objects":[{"id":3,"point":true},
        {"id":3,"point":true}]}"#,
    ));
    assert_eq!(duplicate.kind, K::DuplicateObjectId { id: 3 });

    let overlap = tiled_err(&map_with_layers("").replace(
        &format!("[{ATLAS_SET}]"),
        &format!("[{ATLAS_SET},{ATLAS_SET}]"),
    ));
    assert_eq!(overlap.kind, K::OverlappingTileSets { firstgid: 1 });

    let options = ImportOptions {
        ticks_per_second: 0,
        ..ImportOptions::default()
    };
    let bad_option = tiled_with(EXTERNAL_MAP, &[], &options).unwrap_err();
    assert_eq!(
        bad_option.kind,
        K::InvalidOption {
            name: "ticks_per_second"
        }
    );
}

#[test]
fn class_properties_nest_only_so_deep() {
    let mut value = String::from("1");
    for _ in 0..40 {
        value = format!(r#"{{"a":{value}}}"#);
    }
    let json = format!(
        r#"{{"orientation":"orthogonal","tilewidth":1,"tileheight":1,"width":1,"height":1,
        "properties":[{{"name":"deep","type":"class","value":{value}}}]}}"#
    );
    assert!(matches!(tiled_err(&json).kind, K::TooDeep { .. }));
}

const LDTK_LEVEL: &str = r##"{"identifier":"Start","iid":"lvl-a","uid":0,"worldX":256,
  "worldY":128,"pxWid":48,"pxHei":32,"__bgColor":"#102030",
  "fieldInstances":[{"__identifier":"title","__type":"String","__value":"Hello"},
                    {"__identifier":"unset","__type":"Int","__value":null}],
  "layerInstances":[
    {"__identifier":"Things","__type":"Entities","__cWid":3,"__cHei":2,"__gridSize":16,
     "__opacity":1,"__pxTotalOffsetX":0,"__pxTotalOffsetY":0,"__tilesetDefUid":null,
     "layerDefUid":3,"visible":true,"intGridCsv":[],"autoLayerTiles":[],"gridTiles":[],
     "entityInstances":[
       {"__identifier":"Player","__pivot":[0.5,1],"iid":"e-1","width":16,"height":24,
        "px":[24,32],"fieldInstances":[
          {"__identifier":"hp","__type":"Int","__value":3},
          {"__identifier":"speed","__type":"Float","__value":1.25},
          {"__identifier":"alive","__type":"Bool","__value":true},
          {"__identifier":"note","__type":"Multilines","__value":"a\nb"},
          {"__identifier":"tint","__type":"Color","__value":"#FF8000"},
          {"__identifier":"kind","__type":"LocalEnum.Kind","__value":"Hero"},
          {"__identifier":"spawn","__type":"Point","__value":{"cx":2,"cy":1}},
          {"__identifier":"friend","__type":"EntityRef","__value":{"entityIid":"e-2",
            "layerIid":"l","levelIid":"lvl-a","worldIid":"w"}},
          {"__identifier":"far","__type":"EntityRef","__value":{"entityIid":"e-99",
            "layerIid":"l","levelIid":"lvl-b","worldIid":"w"}},
          {"__identifier":"script","__type":"FilePath","__value":"scripts/p.lua"},
          {"__identifier":"path","__type":"Array<Point>","__value":[{"cx":0,"cy":0},
            {"cx":1,"cy":0}]}]},
       {"__identifier":"Npc","__pivot":[0,0],"iid":"e-2","width":16,"height":16,"px":[0,0],
        "fieldInstances":[]}]},
    {"__identifier":"Ground","__type":"Tiles","__cWid":3,"__cHei":2,"__gridSize":16,
     "__opacity":0.5,"__pxTotalOffsetX":2,"__pxTotalOffsetY":0,"__tilesetDefUid":10,
     "layerDefUid":2,"visible":true,"intGridCsv":[],"autoLayerTiles":[],"entityInstances":[],
     "gridTiles":[{"px":[0,0],"src":[0,0],"f":0,"t":0},{"px":[16,0],"src":[16,0],"f":1,"t":1},
       {"px":[16,0],"src":[32,0],"f":3,"t":2},{"px":[16,0],"src":[48,0],"f":2,"t":3},
       {"px":[32,16],"src":[0,16],"f":0,"t":4}]},
    {"__identifier":"Collisions","__type":"IntGrid","__cWid":3,"__cHei":2,"__gridSize":16,
     "__opacity":1,"__pxTotalOffsetX":0,"__pxTotalOffsetY":0,"__tilesetDefUid":null,
     "layerDefUid":1,"visible":false,"intGridCsv":[1,0,3,0,1,0],"autoLayerTiles":[],
     "gridTiles":[],"entityInstances":[]}]}"##;

fn ldtk_project(levels: &str, external: bool) -> String {
    format!(
        r##"{{"jsonVersion":"1.5.3","worldLayout":"Free","defaultGridSize":16,
      "externalLevels":{external},
      "defs":{{
        "layers":[
          {{"uid":1,"identifier":"Collisions","type":"IntGrid","gridSize":16,"intGridValues":[
            {{"value":1,"identifier":"wall","color":"#FF0000"}},
            {{"value":3,"identifier":null,"color":"#0000FF"}}]}},
          {{"uid":2,"identifier":"Ground","type":"Tiles","gridSize":16,"intGridValues":[]}},
          {{"uid":3,"identifier":"Things","type":"Entities","gridSize":16,"intGridValues":[]}}],
        "entities":[],
        "tilesets":[{{"uid":10,"identifier":"Atlas","relPath":"gfx/atlas.png","pxWid":64,
          "pxHei":32,"tileGridSize":16,"spacing":0,"padding":0,"__cWid":4,"__cHei":2,
          "enumTags":[{{"enumValueId":"Solid","tileIds":[0,5]}},
                      {{"enumValueId":"Water","tileIds":[5]}}],
          "customData":[{{"tileId":1,"data":"hello"}}]}}],
        "enums":[],"externalEnums":[],"levelFields":[]}},
      "levels":[{levels}]}}"##
    )
}

fn ldtk(json: &str, level: LdtkLevel<'_>) -> Result<TileMap, ImportError> {
    crate::read_ldtk(
        json.as_bytes(),
        level,
        &mut |_| None,
        &ImportOptions::default(),
    )
}

#[test]
fn ldtk_level_with_int_grid_stacked_tiles_and_entities() {
    let project = ldtk_project(LDTK_LEVEL, false);
    let map = ldtk(&project, LdtkLevel::Identifier("Start")).unwrap();
    let names: Vec<_> = map.layers().iter().map(Layer::name).collect();
    assert_eq!(
        names,
        ["Collisions", "Ground", "Ground#2", "Ground#3", "Things"]
    );
    assert_eq!(map.grid().origin(), v2(256.0, -128.0));
    assert_eq!(
        map.bounds(),
        Some(TileRect::from_size(TileCoord::new(0, 0), 3, 2))
    );
    assert_eq!(map.background, Some([0x10, 0x20, 0x30, 0xff]));
    assert_eq!(map.properties.str("title"), Some("Hello"));
    assert_eq!(map.properties.get("unset"), None);

    let atlas = map.tile_set(0).unwrap();
    assert_eq!(atlas.atlas.as_ref().unwrap().image, "gfx/atlas.png");
    assert_eq!(atlas.tile_count(), 8);
    let tags = |id| atlas.tile(id).unwrap().properties.get("tags").cloned();
    let s = |v: &str| PropertyValue::String(v.into());
    assert_eq!(tags(0), Some(PropertyValue::Array(vec![s("Solid")])));
    assert_eq!(
        tags(5),
        Some(PropertyValue::Array(vec![s("Solid"), s("Water")]))
    );
    assert_eq!(atlas.tile(1).unwrap().properties.str("data"), Some("hello"));

    let grid_set = map.tile_set(1).unwrap();
    assert_eq!(grid_set.name, "Collisions");
    assert_eq!(grid_set.tile(0).unwrap().class, "wall");
    assert_eq!(
        grid_set.tile(2).unwrap().properties.get("color"),
        Some(&PropertyValue::Color([0, 0, 0xff, 0xff]))
    );
    assert!(!map.layer(LayerId(0)).unwrap().info().visible);
    assert_eq!(get(&map, 0, 0, 0), Some(tile(1, 0)));
    assert_eq!(get(&map, 0, 2, 0), Some(tile(1, 2)));
    assert_eq!(get(&map, 0, 1, 1), Some(tile(1, 0)));
    assert_eq!(get(&map, 0, 1, 0), None);

    let ground = map.layer(LayerId(1)).unwrap().info();
    assert_eq!((ground.opacity, ground.offset), (Fixed::HALF, v2(2.0, 0.0)));
    assert_eq!(get(&map, 1, 0, 0), Some(tile(0, 0)));
    assert_eq!(
        get(&map, 1, 1, 0),
        Some(tile(0, 1).with_transform(TileTransform::FLIP_H))
    );
    assert_eq!(
        get(&map, 2, 1, 0),
        Some(tile(0, 2).with_transform(TileTransform::ROTATE_180))
    );
    assert_eq!(
        get(&map, 3, 1, 0),
        Some(tile(0, 3).with_transform(TileTransform::FLIP_V))
    );
    assert_eq!(get(&map, 1, 2, 1), Some(tile(0, 4)));
    assert_eq!(get(&map, 2, 0, 0), None);

    let o = objects(&map, 4);
    let player = &o[0];
    assert_eq!(
        (player.id, player.name.as_str(), player.class.as_str()),
        (1, "e-1", "Player")
    );
    assert_eq!(player.position, v2(16.0, 8.0));
    assert_eq!(player.size, v2(16.0, 24.0));
    let p = &player.properties;
    assert_eq!(p.int("hp"), Some(3));
    assert_eq!(p.get("speed"), Some(&PropertyValue::Fixed(fx(1.25))));
    assert_eq!(p.bool("alive"), Some(true));
    assert_eq!(p.str("note"), Some("a\nb"));
    assert_eq!(
        p.get("tint"),
        Some(&PropertyValue::Color([0xff, 0x80, 0, 0xff]))
    );
    assert_eq!(p.str("kind"), Some("Hero"));
    assert_eq!(p.get("spawn"), Some(&PropertyValue::Point(v2(2.0, 1.0))));
    assert_eq!(p.get("friend"), Some(&PropertyValue::ObjectRef(2)));
    let Some(PropertyValue::Class { class, members }) = p.get("far") else {
        panic!("unresolved reference expected");
    };
    assert_eq!(class, "EntityRef");
    assert_eq!(members.str("entity"), Some("e-99"));
    assert_eq!(members.str("level"), Some("lvl-b"));
    assert_eq!(
        p.get("script"),
        Some(&PropertyValue::File("scripts/p.lua".into()))
    );
    assert_eq!(
        p.get("path"),
        Some(&PropertyValue::Array(vec![
            PropertyValue::Point(v2(0.0, 0.0)),
            PropertyValue::Point(v2(1.0, 0.0))
        ]))
    );
    assert_eq!((o[1].id, o[1].class.as_str()), (2, "Npc"));

    let by_index = ldtk(&project, LdtkLevel::Index(0)).unwrap();
    let by_iid = ldtk(&project, LdtkLevel::Iid("lvl-a")).unwrap();
    assert_eq!(map.digest(), by_index.digest());
    assert_eq!(map.digest(), by_iid.digest());
    let missing = ldtk(&project, LdtkLevel::Index(1)).unwrap_err();
    assert_eq!(
        (missing.path.as_str(), &missing.kind),
        ("/levels", &K::UnknownLevel)
    );
}

#[test]
fn ldtk_external_levels_come_through_the_callback() {
    let stub = r#"{"identifier":"Start","iid":"lvl-a","worldX":256,"worldY":128,"pxWid":48,
      "pxHei":32,"layerInstances":null,"externalRelPath":"proj/Start.ldtkl"}"#;
    let project = ldtk_project(stub, true);
    let inline = ldtk(&ldtk_project(LDTK_LEVEL, false), LdtkLevel::Index(0)).unwrap();
    let mut asked = Vec::new();
    let map = crate::read_ldtk(
        project.as_bytes(),
        LdtkLevel::Identifier("Start"),
        &mut |path: &str| {
            asked.push(path.to_owned());
            Some(LDTK_LEVEL.as_bytes().to_vec())
        },
        &ImportOptions::default(),
    )
    .unwrap();
    assert_eq!(asked, ["proj/Start.ldtkl"]);
    assert_eq!(map.digest(), inline.digest());
    let missing = ldtk(&project, LdtkLevel::Index(0)).unwrap_err();
    assert_eq!(
        missing.kind,
        K::MissingFile {
            path: "proj/Start.ldtkl".into()
        }
    );
}

#[test]
fn ldtk_errors_name_what_and_where() {
    let unaligned = LDTK_LEVEL.replace(r#"{"px":[32,16]"#, r#"{"px":[33,16]"#);
    let err = ldtk(&ldtk_project(&unaligned, false), LdtkLevel::Index(0)).unwrap_err();
    assert_eq!(err.path, "/levels/0/layerInstances/1/gridTiles/4/px");
    assert_eq!(err.kind, K::UnalignedTile { x: 33, y: 16 });

    let mismatch = LDTK_LEVEL.replacen(
        r#""__identifier":"Ground","__type":"Tiles","__cWid":3,"__cHei":2,"__gridSize":16"#,
        r#""__identifier":"Ground","__type":"Tiles","__cWid":3,"__cHei":2,"__gridSize":8"#,
        1,
    );
    let err = ldtk(&ldtk_project(&mismatch, false), LdtkLevel::Index(0)).unwrap_err();
    assert_eq!(
        err.kind,
        K::GridSizeMismatch {
            expected: 16,
            found: 8
        }
    );

    let undefined = LDTK_LEVEL.replace("[1,0,3,0,1,0]", "[1,0,2,0,1,0]");
    let err = ldtk(&ldtk_project(&undefined, false), LdtkLevel::Index(0)).unwrap_err();
    assert_eq!(err.path, "/levels/0/layerInstances/2/intGridCsv/2");
    assert_eq!(err.kind, K::UnknownIntGridValue { value: 2 });

    let bad_set = LDTK_LEVEL.replace(r#""__tilesetDefUid":10"#, r#""__tilesetDefUid":11"#);
    let err = ldtk(&ldtk_project(&bad_set, false), LdtkLevel::Index(0)).unwrap_err();
    assert_eq!(err.kind, K::UnknownDefinition { uid: 11 });
}

#[test]
fn saved_object_id_counter_carries_over() {
    let json = map_with_layers(&data_layer("[0,0,0,0,0,0]")).replacen(
        r#""type":"map","#,
        r#""type":"map","nextobjectid":40,"#,
        1,
    );
    assert_eq!(tiled(&json).next_object_id(), 40);
}

/// Standard base64 with padding, for building documents.
fn base64_encode(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for group in bytes.chunks(3) {
        let b = [
            group[0],
            *group.get(1).unwrap_or(&0),
            *group.get(2).unwrap_or(&0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for i in 0..4 {
            if i <= group.len() {
                out.push(ALPHABET[((n >> (18 - 6 * i)) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

fn gid_bytes(gids: &[u32]) -> Vec<u8> {
    gids.iter().flat_map(|g| g.to_le_bytes()).collect()
}

#[test]
fn zlib_and_gzip_layers_read_like_csv() {
    // Flipped tiles too, so every byte of the ids matters.
    let gids = [1, 0, 0x8000_0002, 3, 0, 0x4000_0004];
    let csv = tiled(&map_with_layers(&data_layer(
        "[1,0,2147483650,3,0,1073741828]",
    )));
    let raw = gid_bytes(&gids);
    let zlib = renew_png::write::zlib_compress(&raw);
    let gzip = crate::compress::gzip_for_test(&raw, Some("layer"), true);
    for (method, bytes) in [("zlib", &zlib), ("gzip", &gzip)] {
        let json = map_with_layers(&format!(
            r#"{{"type":"tilelayer","name":"floor","width":3,"height":2,"encoding":"base64",
            "compression":"{method}","data":"{}"}}"#,
            base64_encode(bytes)
        ));
        let map = tiled(&json);
        assert_eq!(map.digest(), csv.digest(), "{method}");
    }
    // Infinite maps compress each chunk on its own.
    let chunk = renew_png::write::zlib_compress(&gid_bytes(&[0, 2]));
    let json = format!(
        r#"{{"type":"map","orientation":"orthogonal","width":0,"height":0,"tilewidth":8,
        "tileheight":8,"infinite":true,"tilesets":[{{"firstgid":1,"name":"a","tilewidth":8,
        "tileheight":8,"tilecount":4,"columns":2}}],"layers":[{{"type":"tilelayer","name":"z",
        "encoding":"base64","compression":"zlib","chunks":[{{"x":-16,"y":0,"width":2,
        "height":1,"data":"{}"}}]}}]}}"#,
        base64_encode(&chunk)
    );
    assert_eq!(get(&tiled(&json), 0, -15, 0), Some(tile(0, 1)));
}

#[test]
fn broken_compressed_layers_are_refused_by_name() {
    use crate::CompressionFault as F;
    let layer = |method: &str, bytes: &[u8]| {
        map_with_layers(&format!(
            r#"{{"type":"tilelayer","name":"floor","width":3,"height":2,"encoding":"base64",
            "compression":"{method}","data":"{}"}}"#,
            base64_encode(bytes)
        ))
    };
    let raw = gid_bytes(&[1, 2, 3, 4, 1, 2]);
    // Seven cells where the layer has six: the output cap stops the stream.
    let long = renew_png::write::zlib_compress(&gid_bytes(&[1, 2, 3, 4, 1, 2, 3]));
    let e = tiled_err(&layer("zlib", &long));
    assert_eq!(e.path, "/layers/0/data");
    assert!(matches!(
        e.kind,
        K::Compressed {
            method: "zlib",
            fault: F::Deflate(_)
        }
    ));
    // Five cells: decodes, then the count is wrong.
    let short = renew_png::write::zlib_compress(&gid_bytes(&[1, 2, 3, 4, 1]));
    assert_eq!(
        tiled_err(&layer("zlib", &short)).kind,
        K::DataLength {
            expected: 6,
            found: 5
        }
    );
    let mut bad = crate::compress::gzip_for_test(&raw, None, false);
    let n = bad.len();
    bad[n - 6] ^= 0x10;
    assert!(matches!(
        tiled_err(&layer("gzip", &bad)).kind,
        K::Compressed {
            method: "gzip",
            fault: F::Checksum { .. }
        }
    ));
    assert_eq!(
        tiled_err(&layer("gzip", &raw)).kind,
        K::Compressed {
            method: "gzip",
            fault: F::BadGzipHeader
        }
    );
    let e = tiled_err(&layer("zlib", &[0x78]));
    assert!(e.to_string().contains("zlib"), "{e}");
    assert_eq!(
        e.kind,
        K::Compressed {
            method: "zlib",
            fault: F::Truncated
        }
    );
}

// --- Regression tests for hostile documents -------------------------------------------------

fn limits(edit: impl FnOnce(&mut crate::ImportLimits)) -> ImportOptions {
    let mut options = ImportOptions::default();
    edit(&mut options.limits);
    options
}

/// A map with `sets` embedded tile sets, each declaring `declared` tiles and giving `entries`
/// of them a property.
fn many_sets(sets: usize, declared: u32, entries: usize) -> String {
    let mut list = Vec::new();
    for s in 0..sets {
        let tiles: Vec<String> = (0..entries)
            .map(|i| {
                format!(r#"{{"id":{i},"properties":[{{"name":"p","type":"int","value":{i}}}]}}"#)
            })
            .collect();
        list.push(format!(
            r#"{{"firstgid":{},"name":"s{s}","tilewidth":8,"tileheight":8,"tilecount":{declared},
            "columns":0,"tiles":[{}]}}"#,
            1 + s * (1 << 18),
            tiles.join(",")
        ));
    }
    format!(
        r#"{{"type":"map","orientation":"orthogonal","width":1,"height":1,"tilewidth":8,
        "tileheight":8,"tilesets":[{}],"layers":[]}}"#,
        list.join(",")
    )
}

#[test]
fn b1_tile_set_entries_are_charged_to_the_budget() {
    // Declared tile counts cost nothing: sixteen sets of 2^18 tiles fit a one-megabyte budget.
    let declared = many_sets(16, 1 << 18, 0);
    let small = limits(|l| l.max_bytes = 1 << 20);
    let map = tiled_with(&declared, &[], &small).unwrap();
    assert_eq!(map.tile_sets().len(), 16);
    // Tile entries do cost: 8,000 of them are past a budget of twice the input (floor 1 MiB).
    let entries = many_sets(16, 500, 500);
    assert!(tiled_with(&entries, &[], &ImportOptions::default()).is_ok());
    let tight = limits(|l| l.max_expansion = 2);
    let e = tiled_with(&entries, &[], &tight).unwrap_err();
    assert!(e.path.starts_with("/tilesets/"), "{e}");
    let K::Budget { needed, limit } = e.kind else {
        panic!("budget refusal expected, got {e}");
    };
    assert_eq!(limit, 1 << 20);
    assert!(needed > limit);
    // The 512th tile set is refused before it is read.
    let e = tiled_err(&many_sets(512, 1, 0));
    assert_eq!(e.path, "/tilesets/511");
    assert_eq!(e.kind, K::Map(renew_tilemap::MapError::TooManyTileSets));
}

#[test]
fn b1_ldtk_tile_set_cap_applies_while_reading_definitions() {
    let sets: Vec<String> = (0..600)
        .map(|i| {
            format!(
                r#"{{"uid":{i},"identifier":"t{i}","relPath":null,"pxWid":0,"pxHei":0,
                "tileGridSize":16,"spacing":0,"padding":0,"__cWid":512,"__cHei":512}}"#
            )
        })
        .collect();
    let project = ldtk_project(LDTK_LEVEL, false).replacen(
        r#""tilesets":[{"uid":10,"#,
        &format!(r#""tilesets":[{},{{"uid":10,"#, sets.join(",")),
        1,
    );
    let e = ldtk(&project, LdtkLevel::Index(0)).unwrap_err();
    assert_eq!(e.path, "/defs/tilesets/511");
    assert_eq!(e.kind, K::Map(renew_tilemap::MapError::TooManyTileSets));
}

#[test]
fn m2_inflated_layers_are_charged_to_the_budget() {
    let layer = |side: u32| {
        let zeros = vec![0u8; (side * side * 4) as usize];
        let zlib = renew_png::write::zlib_compress(&zeros);
        map_with_layers(&format!(
            r#"{{"type":"tilelayer","name":"z","width":{side},"height":{side},
            "encoding":"base64","compression":"zlib","data":"{}"}}"#,
            base64_encode(&zlib)
        ))
    };
    // 256 KiB of cells from a few hundred bytes: inside the one-megabyte floor.
    assert!(tiled_with(&layer(256), &[], &ImportOptions::default()).is_ok());
    // 16 MiB of cells from about 20 KB: past 256 times the input.
    let e = tiled_err(&layer(2048));
    assert_eq!(e.path, "/layers/0/data");
    assert!(matches!(e.kind, K::Budget { .. }), "{e}");
    // A fixed cap refuses it the same way.
    let e = tiled_with(&layer(1024), &[], &limits(|l| l.max_bytes = 1 << 20)).unwrap_err();
    assert!(
        matches!(e.kind, K::Budget { limit, .. } if limit == 1 << 20),
        "{e}"
    );
}

#[test]
fn m3_template_copies_are_charged_on_every_use() {
    let points: Vec<String> = (0..2000)
        .map(|i| format!(r#"{{"x":{},"y":{}}}"#, i % 50, i / 50))
        .collect();
    let template = format!(
        r#"{{"type":"template","object":{{"name":"big","polygon":[{}]}}}}"#,
        points.join(",")
    );
    let map = |uses: usize| {
        let objects: Vec<String> = (1..=uses)
            .map(|i| format!(r#"{{"id":{i},"template":"big.tj","x":{i},"y":0}}"#))
            .collect();
        map_with_layers(&format!(
            r#"{{"type":"objectgroup","name":"o","objects":[{}]}}"#,
            objects.join(",")
        ))
    };
    let options = limits(|l| l.max_bytes = 2 << 20);
    let ok = tiled_with(&map(10), &[("big.tj", &template)], &options).unwrap();
    assert_eq!(objects(&ok, 0).len(), 10);
    // 300 copies of 2,000 points are about 9.6 MB of objects from a 60 KB input.
    let e = tiled_with(&map(300), &[("big.tj", &template)], &options).unwrap_err();
    assert!(e.path.starts_with("/layers/0/objects/"), "{e}");
    assert!(matches!(e.kind, K::Budget { .. }), "{e}");
}

#[test]
fn m4_descending_property_names_build_in_one_sort() {
    // Descending names were the worst case of inserting one at a time (each at the front);
    // the bulk build sorts once. The tile map crate's own test checks the build itself.
    let count = 50_000;
    let props: Vec<String> = (0..count)
        .rev()
        .map(|i| format!(r#"{{"name":"p{i:06}","type":"int","value":{i}}}"#))
        .collect();
    let json = map_with_layers("").replacen(
        r#""type":"map","#,
        &format!(r#""type":"map","properties":[{}],"#, props.join(",")),
        1,
    );
    let map = tiled(&json);
    assert_eq!(map.properties.len(), count);
    assert_eq!(map.properties.int("p000007"), Some(7));
}

#[test]
fn m4_ldtk_stacks_and_layer_counts_are_capped() {
    let stacked = |n: usize| {
        let tiles: Vec<String> = (0..n)
            .map(|i| format!(r#"{{"px":[0,0],"src":[0,0],"f":0,"t":{}}}"#, i % 8))
            .collect();
        let level = LDTK_LEVEL.replacen(
            r#""gridTiles":[{"px":[0,0],"src":[0,0],"f":0,"t":0},"#,
            &format!(r#""gridTiles":[{}],"unused":["#, tiles.join(",")),
            1,
        );
        ldtk_project(&level, false)
    };
    let e = ldtk(&stacked(20), LdtkLevel::Index(0)).unwrap_err();
    assert_eq!(e.path, "/levels/0/layerInstances/1/gridTiles/16");
    assert_eq!(e.kind, K::StackTooDeep { limit: 16 });
    let deep = limits(|l| l.max_stacked_tiles = 32);
    let map = crate::read_ldtk(
        stacked(20).as_bytes(),
        LdtkLevel::Index(0),
        &mut |_| None,
        &deep,
    )
    .unwrap();
    assert_eq!(map.layer_by_name("Ground#20"), Some(LayerId(20)));
    assert_eq!(get(&map, 20, 0, 0), Some(tile(0, 3)));
    // Spill layers count against the layer cap.
    let few = limits(|l| {
        l.max_stacked_tiles = 32;
        l.max_layers = 8;
    });
    let e = crate::read_ldtk(
        stacked(20).as_bytes(),
        LdtkLevel::Index(0),
        &mut |_| None,
        &few,
    )
    .unwrap_err();
    assert_eq!(e.kind, K::TooManyLayers { limit: 8 });
    // So do Tiled layers.
    let layers: Vec<String> = (0..10)
        .map(|i| format!(r#"{{"type":"objectgroup","name":"l{i}","objects":[]}}"#))
        .collect();
    let e = tiled_with(
        &map_with_layers(&layers.join(",")),
        &[],
        &limits(|l| l.max_layers = 4),
    )
    .unwrap_err();
    assert_eq!(e.path, "/layers/4");
    assert_eq!(e.kind, K::TooManyLayers { limit: 4 });
}

#[test]
fn m5_atlas_tiles_must_fit_the_image() {
    let set = |extra: &str| {
        format!(
            r#"{{"type":"tileset","name":"a","tilewidth":16,"tileheight":16,"tilecount":4,
            "columns":2,"image":"a.png","imagewidth":32,"imageheight":32{extra}}}"#
        )
    };
    let read = |json: &str| crate::read_tiled_tileset(json.as_bytes(), &ImportOptions::default());
    assert!(read(&set("")).is_ok());
    for extra in [
        r#","margin":4294967295"#,
        r#","spacing":4294967295"#,
        r#","margin":1"#,
        r#","columns":3"#,
    ] {
        let e = read(&set(extra)).unwrap_err();
        assert!(matches!(e.kind, K::AtlasTooSmall { .. }), "{extra}: {e}");
        assert_eq!(e.path, "", "{extra}");
    }
    let five = set("").replace(r#""tilecount":4"#, r#""tilecount":5"#);
    assert!(matches!(
        read(&five).unwrap_err().kind,
        K::AtlasTooSmall { .. }
    ));
    // An image of unknown size is not checked.
    assert!(read(&set("").replace(r#""imagewidth":32"#, r#""imagewidth":0"#)).is_ok());
    let project =
        ldtk_project(LDTK_LEVEL, false).replacen(r#""padding":0"#, r#""padding":4294967295"#, 1);
    let e = ldtk(&project, LdtkLevel::Index(0)).unwrap_err();
    assert_eq!(e.path, "/defs/tilesets/0");
    assert!(matches!(e.kind, K::AtlasTooSmall { .. }), "{e}");
}

#[test]
fn m9_callback_paths_stay_inside_the_document_directory() {
    let map = |source: &str| EXTERNAL_MAP.replace("sets/terrain.tsj", source);
    for source in [
        "../terrain.tsj",
        "sets/../../terrain.tsj",
        "/etc/terrain.tsj",
        "C:/terrain.tsj",
        "https://example.com/terrain.tsj",
        r"sets\\..\\..\\terrain.tsj",
    ] {
        let mut asked = 0;
        let e = crate::read_tiled_map(
            map(source).as_bytes(),
            &mut |_| {
                asked += 1;
                None
            },
            &ImportOptions::default(),
        )
        .unwrap_err();
        assert_eq!(asked, 0, "{source}");
        assert_eq!(e.path, "/tilesets/0/source", "{source}");
        assert!(matches!(e.kind, K::PathEscapes { .. }), "{source}: {e}");
    }
    // Inside the directory is fine, however it is spelled.
    let ok = tiled_with(
        &map("sets/../sets/./terrain.tsj"),
        &[("sets/terrain.tsj", TERRAIN_SET)],
        &ImportOptions::default(),
    );
    assert!(ok.is_ok());
    let objects = map_with_layers(
        r#"{"type":"objectgroup","name":"o","objects":[{"id":1,"template":"../t.tj"}]}"#,
    );
    let e = tiled_err(&objects);
    assert_eq!(e.path, "/layers/0/objects/0/template");
    assert!(matches!(e.kind, K::PathEscapes { .. }));
    let stub = r#"{"identifier":"Start","iid":"lvl-a","worldX":0,"worldY":0,"pxWid":48,
      "pxHei":32,"layerInstances":null,"externalRelPath":"../Start.ldtkl"}"#;
    let e = ldtk(&ldtk_project(stub, true), LdtkLevel::Index(0)).unwrap_err();
    assert_eq!(e.path, "/levels/0/externalRelPath");
    assert!(matches!(e.kind, K::PathEscapes { .. }));
}

#[test]
fn m11_rotations_are_quarter_turns_and_pivots_are_fixed_point() {
    for degrees in ["45", "30.5", "90.000001"] {
        let json = collision_map(&format!(
            r#"{{"id":1,"x":8,"y":8,"width":4,"height":2,"rotation":{degrees}}}"#
        ));
        let e = tiled_err(&json);
        assert_eq!(e.path, "/tilesets/0/tiles/0/objectgroup/objects/0/rotation");
        assert!(
            matches!(e.kind, K::UnsupportedRotation { .. }),
            "{degrees}: {e}"
        );
    }
    for (degrees, expected) in [
        ("450", Polygon::rect(6, 8, 2, 4)),
        ("-90", Polygon::rect(8, 4, 2, 4)),
        ("180", Polygon::rect(4, 6, 4, 2)),
    ] {
        let json = collision_map(&format!(
            r#"{{"id":1,"x":8,"y":8,"width":4,"height":2,"rotation":{degrees}}}"#
        ));
        let map = tiled(&json);
        let shape = &map
            .tile_set(0)
            .unwrap()
            .tile(0)
            .unwrap()
            .collision()
            .unwrap()
            .shape;
        assert_eq!(
            shape,
            &CollisionShape::Polygons(vec![expected.unwrap()]),
            "{degrees}"
        );
    }
    // position = px - pivot * size, in fixed point: 3 - 0.1 * 3 rounds once, at the pivot.
    let level = LDTK_LEVEL.replacen(
        r#"{"__identifier":"Npc","__pivot":[0,0],"iid":"e-2","width":16,"height":16,"px":[0,0],"#,
        r#"{"__identifier":"Npc","__pivot":[0.1,0],"iid":"e-2","width":3,"height":2,"px":[3,0],"#,
        1,
    );
    let map = ldtk(&ldtk_project(&level, false), LdtkLevel::Index(0)).unwrap();
    let npc = &objects(&map, 4)[1];
    let expected = Fixed::from_int(3) - fx(0.1) * Fixed::from_int(3);
    assert_ne!(expected, fx(2.7));
    assert_eq!(npc.position, Vec2::new(expected, Fixed::ZERO));
}

#[test]
fn refusals_keep_the_location_and_the_cause() {
    use renew_tilemap::{GridError, MapError, PolygonError, TileSetError};
    use std::error::Error;
    for kind in [
        tiled_err("{").kind,
        K::Polygon(PolygonError::TooFewPoints { found: 2 }),
        K::Grid(GridError::InvalidScale { scale: Vec2::ZERO }),
        K::Map(MapError::UnknownLayer { layer: LayerId(8) }),
        K::TileSet(TileSetError::TooManyTiles { count: u32::MAX }),
    ] {
        let err = ImportError::new("", kind)
            .in_file("tiles.tsj")
            .in_file("level.tmj");
        let cause = err.source().unwrap().to_string();
        let full = err.to_string();
        assert!(full.starts_with("tiles.tsj: document root: "));
        assert!(!cause.is_empty() && full.ends_with(&cause));
    }
    for (kind, detail) in [
        (K::MissingField, "missing"),
        (
            K::WrongType {
                expected: "a string",
                found: Kind::Number,
            },
            "a string",
        ),
        (K::OutOfRange { value: "-9".into() }, "-9"),
        (
            K::UnknownValue {
                value: "junk".into(),
            },
            "junk",
        ),
        (
            K::UnknownOrientation {
                value: "flat".into(),
            },
            "flat",
        ),
        (
            K::UnsupportedCompression {
                method: "bz2".into(),
            },
            "bz2",
        ),
        (K::CompressedCsv, "base64"),
        (K::Base64 { offset: 13 }, "13"),
        (
            K::DataLength {
                expected: 12,
                found: 17,
            },
            "17",
        ),
        (K::UnknownGid { gid: 55 }, "55"),
        (K::HexRotation { gid: 1 << 28 }, "0x10000000"),
        (K::OverlappingTileSets { firstgid: 77 }, "77"),
        (
            K::MissingFile {
                path: "a.tsj".into(),
            },
            "a.tsj",
        ),
        (K::UnsupportedCollisionShape { shape: "ellipse" }, "ellipse"),
        (K::TooDeep { limit: 32 }, "32"),
        (
            K::Budget {
                needed: 256,
                limit: 64,
            },
            "256",
        ),
        (K::TooManyLayers { limit: 78 }, "78"),
        (K::StackTooDeep { limit: 3 }, "3"),
        (
            K::AtlasTooSmall {
                tiles: 11,
                width: 22,
                height: 44,
            },
            "22x44",
        ),
        (
            K::PathEscapes {
                path: "../outer".into(),
            },
            "../outer",
        ),
        (K::UnsupportedRotation { degrees: 91.0 }, "91"),
        (K::DuplicateObjectId { id: 99 }, "99"),
        (K::UnknownLevel, "level"),
        (K::UnknownDefinition { uid: 23 }, "23"),
        (K::UnknownIntGridValue { value: 65 }, "65"),
        (K::UnalignedTile { x: -7, y: 8 }, "(-7, 8)"),
        (
            K::GridSizeMismatch {
                expected: 32,
                found: 48,
            },
            "48",
        ),
        (
            K::InvalidOption {
                name: "world_per_pixel",
            },
            "world_per_pixel",
        ),
    ] {
        let err = ImportError::new("/a", kind);
        let line = err.to_string();
        assert!(line.starts_with("/a: ") && line.contains(detail), "{line}");
        assert!(err.source().is_none());
    }
}

#[test]
fn gzip_extra_field_is_skipped_before_the_filename() {
    use crate::CompressionFault as F;
    use crate::compress::{Method, decompress};
    let mut packed = crate::compress::gzip_for_test(b"hello", Some("data"), false);
    packed[3] |= 4;
    packed.splice(10..10, [3, 0, 1, 2, 3]);
    assert_eq!(decompress(Method::Gzip, &packed, 5).unwrap(), b"hello");
    let fault = decompress(Method::Gzip, &packed, 4).unwrap_err();
    assert!(fault.to_string().contains("deflate"));
    packed[10] = 255;
    assert_eq!(decompress(Method::Gzip, &packed, 5), Err(F::Truncated));
    for (fault, detail) in [
        (F::BadZlibHeader, "zlib"),
        (F::BadGzipHeader, "gzip"),
        (F::PresetDictionary, "dictionary"),
        (F::HeaderChecksum, "header checksum"),
        (
            F::Checksum {
                stated: 1,
                computed: 2,
            },
            "0x00000002",
        ),
        (
            F::Size {
                stated: 77,
                decoded: 23,
            },
            "23",
        ),
    ] {
        assert!(fault.to_string().contains(detail));
    }
}

#[test]
fn bad_options_and_bad_numbers_are_distinct() {
    let text = map_with_layers("");
    let defaults = ImportOptions::default();
    for (world_per_pixel, units_per_pixel, max_stacked_tiles, name) in [
        (Fixed::ZERO, 1, 1, "world_per_pixel"),
        (Fixed::from_bits(1), 32, 1, "world_per_pixel"),
        (Fixed::ONE, 0, 1, "units_per_pixel"),
        (Fixed::ONE, 1, 0, "limits.max_stacked_tiles"),
    ] {
        let options = ImportOptions {
            world_per_pixel,
            units_per_pixel,
            limits: crate::ImportLimits {
                max_stacked_tiles,
                ..defaults.limits
            },
            ..defaults
        };
        assert_eq!(
            tiled_with(&text, &[], &options).unwrap_err().kind,
            K::InvalidOption { name }
        );
    }
    let options = ImportOptions {
        world_per_pixel: Fixed::MAX,
        ..defaults
    };
    assert!(matches!(
        tiled_with(&text, &[], &options).unwrap_err().kind,
        K::Grid(_)
    ));
    let options = ImportOptions {
        units_per_pixel: 2,
        ..defaults
    };
    let bad = text.replace("\"tilewidth\":16", "\"tilewidth\":2147483647");
    assert_eq!(
        tiled_with(&bad, &[], &options).unwrap_err().path,
        "/tilewidth"
    );
    for (value, expected) in [
        ("-1", "out of range"),
        ("1.2", "whole number"),
        ("true", "number"),
    ] {
        let err = tiled_err(&map_with_layers(&data_layer(&format!(
            "[1,{value},2,3,4,0]"
        ))));
        assert!(err.to_string().contains(expected), "{err}");
        assert_eq!(err.path, "/layers/0/data/1");
    }
    assert_eq!(
        crate::common::angle_from_degrees(f64::INFINITY),
        Angle::ZERO
    );
    assert!(!crate::common::atlas_fits(1, [1; 2], 0, 0, 0, [1; 2]));
    let json = renew_json::Json::parse(b"null").unwrap();
    let err = renew_json::Json::parse(b"[").unwrap_err();
    assert_eq!(crate::common::json_kind(&err, json.root()), K::Json(err));
    assert_eq!(crate::common::kind_name(Kind::Null), "null");
}

#[test]
fn worlds_linear_layout_and_tile_fields() {
    let json = r#"{"defs":{},"worlds":[{"worldLayout":"LinearHorizontal","levels":[{"iid":"a","pxWid":16,"pxHei":32,"layerInstances":[]},{"iid":"b","pxWid":16,"pxHei":32,"layerInstances":[],"fieldInstances":[{"__identifier":"icon","__type":"Tile","__value":{"tilesetUid":17,"x":2,"y":3,"w":1,"h":1}}]}]}]}"#;
    let map = ldtk(json, LdtkLevel::Iid("b")).unwrap();
    assert_eq!(map.grid().origin(), Vec2::ZERO);
    let Some(PropertyValue::Class { class, members }) = map.properties.get("icon") else {
        panic!()
    };
    assert_eq!(class, "Tile");
    assert_eq!(members.get("tilesetUid"), Some(&PropertyValue::Int(17)));
    assert_eq!(
        ldtk(json, LdtkLevel::Iid("c")).unwrap_err().kind,
        K::UnknownLevel
    );
}

#[test]
fn ldtk_invalid_references_fields_and_grid_values() {
    let base = ldtk_project(LDTK_LEVEL, false);
    for (from, to, reason) in [
        (r#""tileIds":[0,5]"#, r#""tileIds":[8]"#, "out of range"),
        (r#""__gridSize":16"#, r#""__gridSize":0"#, "out of range"),
        (r#""layerDefUid":1"#, r#""layerDefUid":99"#, "uid 99"),
        ("[1,0,3,0,1,0]", "[1]", "expected 6"),
        ("[1,0,3,0,1,0]", "[1,0,2,0,1,0]", "grid value 2"),
        (r#""iid":"e-2""#, r#""iid":"e-1""#, "used twice"),
        (r#""__type":"Tiles""#, r#""__type":"Ice""#, "Ice"),
        (r#""__type":"Int""#, r#""__type":"Time""#, "Time"),
        (r#""__value":3"#, r#""empty":3"#, "missing"),
        (r#""px":[16,0]"#, r#""px":[16,0,0]"#, "expected 2"),
        (r#""px":[24,32]"#, r#""px":[24]"#, "missing"),
        (r#""t":4"#, r#""t":4294967295"#, "out of range"),
        (
            r#""__pivot":[0.5,1],"#,
            r#""__pivot":[100000000000000,1],"#,
            "out of range",
        ),
    ] {
        let err = ldtk(&base.replace(from, to), LdtkLevel::Index(0)).unwrap_err();
        assert!(err.to_string().contains(reason), "{from} {err}");
    }
    let options = ImportOptions {
        units_per_pixel: 2,
        ..ImportOptions::default()
    };
    for bad in [
        base.replace(r#""px":[24,32]"#, r#""px":[2147483647,0]"#),
        base.replace(r#""tileGridSize":16"#, r#""tileGridSize":2147483647"#),
    ] {
        assert!(matches!(
            crate::read_ldtk(bad.as_bytes(), LdtkLevel::Index(0), &mut |_| None, &options)
                .unwrap_err()
                .kind,
            K::OutOfRange { .. }
        ));
    }
    let deep = format!(
        r#""__type":"{}Int{}","__value":{}1{}"#,
        "Array<".repeat(34),
        ">".repeat(34),
        "[".repeat(34),
        "]".repeat(34)
    );
    let bad = base.replace(r#""__type":"Int","__value":3"#, &deep);
    assert!(matches!(
        ldtk(&bad, LdtkLevel::Index(0)).unwrap_err().kind,
        K::TooDeep { .. }
    ));
}

#[test]
fn legacy_properties_and_template_defaults() {
    let layer = r##"{"type":"objectgroup","color":"#010203","objects":[{"template":"t.tj"}]}"##;
    let json = map_with_layers(layer);
    let t = r#"{"object":{"text":{"text":"note"},"properties":{"skip":null,"list":[null,{"text":"a","b":null}]}}}"#;
    let map = tiled_with(&json, &[("t.tj", t)], &ImportOptions::default()).unwrap();
    let obj = &objects(&map, 0)[0];
    assert!(obj.properties.get("skip").is_none());
    assert!(matches!(obj.properties.get("list"),Some(PropertyValue::Array(a)) if a.len()==1));
    for template in [r#"{"tileset":{"firstgid":0}}"#, r#"{"object":{"gid":0}}"#] {
        let err = tiled_with(&json, &[("t.tj", template)], &ImportOptions::default()).unwrap_err();
        assert_eq!(err.file.as_deref(), Some("t.tj"));
    }
    let json = map_with_layers(&data_layer("[1,2,3,4,5,6]")).replace(
        ATLAS_SET,
        r#"{"firstgid":1,"source":"t.tsj"},{"firstgid":5,"source":"t.tsj"}"#,
    );
    let map = tiled_with(&json, &[("t.tsj", ATLAS_SET)], &ImportOptions::default()).unwrap();
    assert_eq!(map.tile_sets().len(), 1);
    assert_eq!(get(&map, 0, 1, 1), get(&map, 0, 0, 0));
}

#[test]
fn collection_tiles_and_wang_aliases() {
    let read = |s: &str| crate::read_tiled_tileset(s.as_bytes(), &ImportOptions::default());
    let doc = r#"{"tilewidth":8,"tileheight":8,"tiles":[{"id":2,"image":"x.png","objectgroup":{}}],
 "wangsets":[{"type":"mixed","colors":[{}],"wangtiles":[{"tileid":2,"wangid":[1,1,1,1,1,1,1,1]}]},
 {"type":"edge","colors":[{}],"wangtiles":[{"tileid":0,"wangid":[1,0,1,0,1,0,1,0]},{"tileid":2,"wangid":[0,0,0,0,0,0,0,0]}]},
 {"type":"edge"}]}"#;
    let set = read(doc).unwrap();
    assert_eq!(set.tile(2).unwrap().image, "x.png");
    assert_eq!(set.tile(2).unwrap().terrain().unwrap().set, 0);
    assert_eq!(set.tile(0).unwrap().terrain().unwrap().center, 1);
    for (from, to, reason) in [
        ("corner", "dots", "dots"),
        ("0.25", "-1", "probability"),
        (r#""tileid":3"#, r#""tileid":91"#, "91"),
        (r#""id":0"#, r#""id":4294967295"#, "4294967295"),
        (r#""type":"class""#, r#""type":"other""#, "other"),
        (
            r#""id":1,"x":0"#,
            r#""id":1,"polyline":[],"x":0"#,
            "polyline",
        ),
        (
            r#""tileoffset""#,
            r#""grid":{"orientation":"isometric"},"tileoffset""#,
            "isometric",
        ),
        ("0,1,0,1,0,2,0,1", "0,1,0,1,0,2,0,1,0", "found 9"),
        ("0,1,0,1,0,2,0,1", "0,1,0,1,0,2,0,9", "9"),
    ] {
        let err = read(&TERRAIN_SET.replace(from, to)).unwrap_err();
        assert!(err.to_string().contains(reason), "{from} {err}");
    }
    let many = doc.replace(
        r#""colors":[{}]"#,
        &format!(r#""colors":[{}]"#, vec!["{}"; 256].join(",")),
    );
    assert!(matches!(read(&many).unwrap_err().kind, K::TileSet(_)));
}

#[test]
fn bad_layer_headers_never_silently_change_the_map() {
    let base = map_with_layers("");
    for (from, to, reason) in [
        ("\"map\"", "\"other\"", "other"),
        ("\"infinite\":false", "\"infinite\":1", "a boolean"),
        ("\"layers\":[]", "\"layers\":3", "an array"),
        ("\"layers\":[]", "\"layers\":[3]", "an object"),
        ("\"layers\":[]", "\"layers\":[{\"type\":3}]", "a string"),
        ("\"firstgid\":1", "\"firstgid\":0", "out of range"),
        ("\"width\":3", "\"width\":-3", "out of range"),
        ("\"tilewidth\":16", "\"tilewidth\":0", "grid refused"),
        (
            "\"orientation\":\"orthogonal\"",
            "\"orientation\":\"staggered\",\"staggeraxis\":\"z\"",
            "\"z\"",
        ),
        (
            "\"orientation\":\"orthogonal\"",
            "\"orientation\":\"staggered\",\"staggerindex\":\"none\"",
            "none",
        ),
    ] {
        let err = tiled_err(&base.replace(from, to));
        assert!(err.to_string().contains(reason), "{from} {err}");
    }
    for (layer, reason) in [
        (r#"{"type":"void"}"#, "void"),
        (r#"{"type":"objectgroup","color":"grey"}"#, "grey"),
        (r#"{"type":"tilelayer","opacity":2}"#, "out of range"),
        (r#"{"type":"tilelayer","encoding":"zip"}"#, "zip"),
        (
            r#"{"type":"tilelayer","chunks":[{"width":2,"height":1,"x":2147483647,"y":0}]}"#,
            "out of range",
        ),
        (
            r#"{"type":"tilelayer","x":2147483647,"width":2,"height":1,"data":[0,1]}"#,
            "2147483648",
        ),
        (
            r#"{"type":"group","offsetx":1e14,"layers":[{"type":"group","offsetx":1e14}]}"#,
            "out of range",
        ),
        (
            r#"{"type":"group","offsety":1e14,"layers":[{"type":"group","offsety":1e14}]}"#,
            "out of range",
        ),
    ] {
        let err = tiled_err(&map_with_layers(layer));
        assert!(err.to_string().contains(reason), "{layer} {err}");
    }
    let deep = format!(
        "{}{}",
        r#"{"type":"group","layers":["#.repeat(35),
        "]}".repeat(35)
    );
    assert!(matches!(
        tiled_err(&map_with_layers(&deep)).kind,
        K::Json(_)
    ));
    let empty = tiled(
        r#"{"orientation":"hexagonal","hexsidelength":8,"tilewidth":16,"tileheight":16,"infinite":true}"#,
    );
    assert_eq!(empty.layers(), []);
    let empty = tiled(&map_with_layers(
        r#"{"type":"objectgroup","color":""},{"type":"group"},{"type":"tilelayer"}"#,
    ));
    assert_eq!(empty.layers().len(), 2);
}

#[test]
fn cell_payloads_decode_escapes_and_bill_dense_chunks() {
    let map = tiled(&map_with_layers(
        r#"{"type":"tilelayer","width":1,"height":1,"encoding":"base64","data":"AQAAAA\u003d\u003d"}"#,
    ));
    assert_eq!(get(&map, 0, 0, 0), Some(tile(0, 0)));
    let flags = tiled(&map_with_layers(&data_layer("[2147483648,0,0,0,0,0]")));
    assert_eq!(get(&flags, 0, 0, 0), None);
    let layer = format!(
        r#"{{"type":"tilelayer","width":9,"height":8,"data":[{}]}}"#,
        ["1"; 72].join(",")
    );
    let json = map_with_layers(&layer).replace("\"infinite\":false", "\"infinite\":true");
    assert_eq!(get(&tiled(&json), 0, 8, 7), Some(tile(0, 0)));
    assert!(
        matches!(tiled_with(&json,&[],&limits(|l|l.max_bytes=4096)).unwrap_err().kind,K::Budget{needed,..} if needed>4096)
    );
}

#[test]
fn ldtk_auto_tiles_and_optional_fields() {
    let base = ldtk_project(LDTK_LEVEL, false);
    let project = base
        .replace("\"__type\":\"Tiles\"", "\"__type\":\"AutoLayer\"")
        .replace(
            "\"autoLayerTiles\":[],\"entityInstances\":[]",
            "\"entityInstances\":[]",
        )
        .replace("\"gridTiles\":[{", "\"autoLayerTiles\":[{")
        .replace("\"__pivot\":[0,0],", "")
        .replace(",\"fieldInstances\":[]", "")
        .replace("\"fieldInstances\":[]", "\"other\":[]")
        .replace("\"layerIid\":\"l\",", "")
        .replace(
            "\"Array<Point>\",\"__value\":[",
            "\"Array<Point>\",\"__value\":[null,",
        )
        .replace("\"tileIds\":[5]", "\"extra\":true")
        .replace("\"entityInstances\":[],", "")
        .replace(
            "\"visible\":false,\"intGridCsv\":[1,0,3,0,1,0],\"autoLayerTiles\":[]",
            r#""visible":false,"intGridCsv":[1,0,3,0,1,0],"autoLayerTiles":[{"t":1,"px":[0,0]}]"#,
        )
        .replace(
            "\"__tilesetDefUid\":null,\n    \"layerDefUid\":1",
            "\"__tilesetDefUid\":10,\n    \"layerDefUid\":1",
        )
        .replace("\"__tilesetDefUid\":null", "\"__tilesetDefUid\":10");
    let map = ldtk(&project, LdtkLevel::Index(0)).unwrap();
    assert_eq!(get(&map, 1, 0, 0), Some(tile(0, 1)));
    assert_eq!(get(&map, 2, 0, 0), Some(tile(0, 0)));
    let small = r#"{"defs":{"layers":[{"type":"IntGrid","uid":1,"gridSize":16}]},"worldLayout":"Linear","worlds":[{}],"levels":[{"pxWid":16,"pxHei":16,"layerInstances":[{"__type":"Entities","__gridSize":16,"__pxTotalOffsetX":0,"__pxTotalOffsetY":0,"entityInstances":[]},{"__type":"Entities","__gridSize":16,"__pxTotalOffsetX":0,"__pxTotalOffsetY":0,"entityInstances":[]}]}]}"#;
    let map = ldtk(small, LdtkLevel::Index(0)).unwrap();
    assert_eq!(map.layers().len(), 2);
}

#[test]
fn ldtk_world_coordinates_and_integer_layers_obey_level_limits() {
    let base = ldtk_project(LDTK_LEVEL, false);
    let fallback = base.replace(r##","color":"#FF0000""##, "");
    assert_eq!(
        get(&ldtk(&fallback, LdtkLevel::Index(0)).unwrap(), 0, 0, 0),
        Some(tile(1, 0))
    );
    let short = base.replace(r#""pxWid":48"#, r#""pxWid":16"#);
    let err = ldtk(&short, LdtkLevel::Index(0)).unwrap_err();
    assert!(matches!(
        err.kind,
        K::Map(renew_tilemap::MapError::OutOfBounds { .. })
    ));
    assert!(err.path.ends_with("/intGridCsv/2"));
    let large = base.replace(r#""worldX":256"#, r#""worldX":2147483647"#);
    let opts = ImportOptions {
        world_per_pixel: Fixed::from_int(100_000),
        units_per_pixel: 4,
        ..ImportOptions::default()
    };
    let err =
        crate::read_ldtk(large.as_bytes(), LdtkLevel::Index(0), &mut |_| None, &opts).unwrap_err();
    assert!(err.path.ends_with("/worldX"), "{err}");
}

#[test]
fn entities_only_level_needs_no_tileset_definitions() {
    let source = r#"{"levels":[{"worldX":0,"worldY":0,"pxWid":32,"pxHei":16,"layerInstances":[{"__type":"Entities","__gridSize":16,"__pxTotalOffsetX":0,"__pxTotalOffsetY":0,"entityInstances":[]}]}]}"#;
    let map = ldtk(source, LdtkLevel::Index(0)).unwrap();
    assert_eq!(map.tile_sets(), []);
    assert_eq!(map.layers().len(), 1);
    assert_eq!(map.bounds().unwrap().width(), 2);
}
