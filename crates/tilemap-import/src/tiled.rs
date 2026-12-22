//! Tiled's JSON map (`.tmj`), tile set (`.tsj`) and template (`.tj`) documents.

use crate::ImportOptions;
use crate::common::{
    Budget, MAX_DEPTH, Node, angle_from_degrees, atlas_fits, base64, cost, dir_of, join, json_kind,
    len64, parse, put_cell, to_fixed, to_whole, value_cost,
};
use crate::compress::{Method, decompress};
use crate::error::{ImportError, ImportErrorKind as K};
use renew_fixed::{Fixed, Vec2};
use renew_json::Kind;
use renew_tilemap::terrain::{Terrain, TransformRules};
use renew_tilemap::{
    Animation, Atlas, Frame, Grid, HexLayout, HexOrientation, ImageLayer, Layer, LayerId,
    LayerInfo, MapError, MapObject, ObjectLayer, ObjectShape, Polygon, Properties, PropertyValue,
    StaggerAxis, StaggerIndex, TerrainMode, TerrainSet, Tile, TileCollision, TileCoord, TileLayer,
    TileMap, TileRect, TileSet, TileTerrain, TileTransform,
};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

const FLIP_H: u32 = 1 << 31;
const FLIP_V: u32 = 1 << 30;
const FLIP_D: u32 = 1 << 29;
const ROTATE_HEX: u32 = 1 << 28;
const GID_MASK: u32 = (1 << 28) - 1;

/// Refuse a document whose `type` member says it is something else.
fn expect_type(root: &Node<'_>, wanted: &str) -> Result<(), ImportError> {
    if let Some(t) = root.get("type")
        && !t.text()?.eq_str(wanted)
    {
        return Err(t.err(K::UnknownValue { value: t.string()? }));
    }
    Ok(())
}

/// Multiply a whole number of pixels by the layout scale.
fn scaled(node: &Node<'_>, pixels: i32, options: &ImportOptions) -> Result<i32, ImportError> {
    pixels
        .checked_mul(options.units_per_pixel)
        .ok_or_else(|| node.out_of_range())
}

/// Pixels (possibly fractional) to layout units in fixed point.
fn layout(node: &Node<'_>, pixels: f64, options: &ImportOptions) -> Result<Fixed, ImportError> {
    to_fixed(pixels * f64::from(options.units_per_pixel)).ok_or_else(|| node.out_of_range())
}

// --- Properties -------------------------------------------------------------------------------

/// The `properties` member of `node`.
pub(crate) fn properties(node: &Node<'_>, base: &str) -> Result<Properties, ImportError> {
    Ok(Properties::from_entries(property_entries(node, base)?))
}

/// The `properties` member of `node` as entries in document order, in either the array form or
/// the old name-to-value form. Every value is charged to the budget.
fn property_entries(
    node: &Node<'_>,
    base: &str,
) -> Result<Vec<(String, PropertyValue)>, ImportError> {
    let mut out = Vec::new();
    let Some(list) = node.get("properties") else {
        return Ok(out);
    };
    if list.v.kind() == Kind::Object {
        for (name, value) in list.members()? {
            value.charge(len64(name.len()))?;
            if let Some(v) = inferred(&value, 1)? {
                out.push((name, v));
            }
        }
        return Ok(out);
    }
    for p in list.items()? {
        let name = p.req("name")?.string()?;
        let value = property(&p, base, 1)?;
        out.push((name, value));
    }
    Ok(out)
}

/// One typed property: `{name, type, propertytype, value}`.
fn property(p: &Node<'_>, base: &str, depth: usize) -> Result<PropertyValue, ImportError> {
    p.charge(cost::PROPERTY)?;
    let kind = p.string_or("type", "string")?;
    let value = p.req("value")?;
    Ok(match kind.as_str() {
        "string" => PropertyValue::String(value.string()?),
        "int" => PropertyValue::Int(value.int(i64::MIN, i64::MAX)?),
        "float" => PropertyValue::Fixed(value.fixed()?),
        "bool" => PropertyValue::Bool(value.boolean()?),
        "color" => PropertyValue::Color(value.color()?.unwrap_or([0; 4])),
        "file" => PropertyValue::File(join(base, &value.string()?)),
        "object" => PropertyValue::ObjectRef(value.u32()?),
        "class" => {
            if depth > MAX_DEPTH {
                return Err(value.err(K::TooDeep { limit: MAX_DEPTH }));
            }
            let class = p.string_or("propertytype", "")?;
            PropertyValue::Class {
                class,
                members: inferred_members(&value, depth + 1)?,
            }
        }
        _ => {
            return Err(p.err_at("type", K::UnknownValue { value: kind }));
        }
    })
}

/// The members of an object whose types the document does not state.
fn inferred_members(v: &Node<'_>, depth: usize) -> Result<Properties, ImportError> {
    let mut entries = Vec::new();
    for (name, member) in v.members()? {
        member.charge(len64(name.len()))?;
        if let Some(x) = inferred(&member, depth)? {
            entries.push((name, x));
        }
    }
    Ok(Properties::from_entries(entries))
}

/// A value whose type the document does not state (class members, old-style properties):
/// read from its JSON kind. `None` for `null`.
fn inferred(v: &Node<'_>, depth: usize) -> Result<Option<PropertyValue>, ImportError> {
    if depth > MAX_DEPTH {
        return Err(v.err(K::TooDeep { limit: MAX_DEPTH }));
    }
    let kind = v.v.kind();
    if kind == Kind::Null {
        return Ok(None);
    }
    v.charge(cost::PROPERTY)?;
    Ok(Some(match kind {
        Kind::Null => return Ok(None),
        Kind::Bool => PropertyValue::Bool(v.boolean()?),
        Kind::Number => match v.v.as_i64() {
            Ok(i) => PropertyValue::Int(i),
            Err(_) => PropertyValue::Fixed(v.fixed()?),
        },
        Kind::String => PropertyValue::String(v.string()?),
        Kind::Array => {
            let mut items = Vec::new();
            for item in v.items()? {
                if let Some(x) = inferred(&item, depth + 1)? {
                    items.push(x);
                }
            }
            PropertyValue::Array(items)
        }
        Kind::Object => PropertyValue::Class {
            class: String::new(),
            members: inferred_members(v, depth + 1)?,
        },
    }))
}

// --- Tile sets --------------------------------------------------------------------------------

/// A stand-alone tile set document.
pub(crate) fn read_tileset_document(
    json: &[u8],
    options: &ImportOptions,
) -> Result<TileSet, ImportError> {
    let budget = Budget::new(&options.limits, json.len());
    let doc = parse(json, None)?;
    let root = Node::root(doc.root(), &budget);
    expect_type(&root, "tileset")?;
    read_tileset(&root, "", options)
}

/// A tile set object (embedded in a map or a document of its own); paths in it are resolved
/// against `base`.
pub(crate) fn read_tileset(
    node: &Node<'_>,
    base: &str,
    options: &ImportOptions,
) -> Result<TileSet, ImportError> {
    node.charge(cost::TILE_SET)?;
    let name = node.string_or("name", "")?;
    let declared = node.u32_or("tilecount", 0)?;
    // Image-collection sets may number their tiles sparsely: the set holds every id up to the
    // largest one used. Ids are gathered in a first pass; the tiles are read in a second.
    let mut count = declared;
    if let Some(list) = node.get("tiles") {
        for t in list.items()? {
            let id_node = t.req("id")?;
            let next = id_node
                .u32()?
                .checked_add(1)
                .ok_or_else(|| id_node.out_of_range())?;
            count = count.max(next);
        }
    }
    let size = |key: &str| -> Result<(i32, i32), ImportError> {
        let n = node.req(key)?;
        let px = n.i32()?;
        // An empty image collection is written with a zero tile size.
        let px = if px == 0 && count == 0 { 1 } else { px };
        Ok((px, scaled(&n, px, options)?))
    };
    let ((width_px, tw), (height_px, th)) = (size("tilewidth")?, size("tileheight")?);
    let mut set = TileSet::new(&name, tw, th, count).map_err(|e| node.err(K::TileSet(e)))?;
    set.class = node.string_or("class", "")?;
    set.properties = properties(node, base)?;
    if let Some(image) = node.opt_string("image")? {
        let atlas = Atlas {
            image: join(base, &image),
            width: node.u32_or("imagewidth", 0)?,
            height: node.u32_or("imageheight", 0)?,
            margin: node.u32_or("margin", 0)?,
            spacing: node.u32_or("spacing", 0)?,
            columns: node.u32_or("columns", 0)?,
        };
        let tile_px = [width_px.unsigned_abs(), height_px.unsigned_abs()];
        let image_px = [atlas.width, atlas.height];
        if !atlas_fits(
            count,
            tile_px,
            atlas.columns,
            atlas.margin,
            atlas.spacing,
            image_px,
        ) {
            return Err(node.err(K::AtlasTooSmall {
                tiles: count,
                width: atlas.width,
                height: atlas.height,
            }));
        }
        set.atlas = Some(atlas);
    }
    if let Some(offset) = node.get("tileoffset") {
        let x = offset.req("x")?;
        let y = offset.req("y")?;
        set.draw_offset = [
            scaled(&x, x.i32()?, options)?,
            scaled(&y, y.i32()?, options)?,
        ];
    }
    // A tile set drawn on an isometric grid keeps its collision shapes in isometric object space.
    let isometric = match node.get("grid") {
        Some(grid) => grid.string_or("orientation", "orthogonal")? == "isometric",
        None => false,
    };
    if let Some(list) = node.get("tiles") {
        for t in list.items()? {
            read_tile(&mut set, &t, base, isometric, options)?;
        }
    }
    let transforms = match node.get("transformations") {
        Some(t) => TransformRules {
            flip_h: t.bool_or("hflip", false)?,
            flip_v: t.bool_or("vflip", false)?,
            rotate: t.bool_or("rotate", false)?,
            prefer_untransformed: t.bool_or("preferuntransformed", false)?,
        },
        None => TransformRules::default(),
    };
    if let Some(wangsets) = node.get("wangsets") {
        for ws in wangsets.items()? {
            read_wang_set(&mut set, &ws, transforms, base)?;
        }
    }
    Ok(set)
}

/// One entry of a tile set's `tiles`.
fn read_tile(
    set: &mut TileSet,
    t: &Node<'_>,
    base: &str,
    isometric: bool,
    options: &ImportOptions,
) -> Result<(), ImportError> {
    t.charge(cost::TILE)?;
    let id = t.req("id")?.u32()?;
    let class = match t.opt_string("class")? {
        Some(c) => c,
        None => t.string_or("type", "")?,
    };
    let props = properties(t, base)?;
    let image = t.opt_string("image")?.map(|i| join(base, &i));
    if let Some(data) = set.tile_mut(id) {
        data.class = class;
        data.properties = props;
        if let Some(image) = image {
            data.image = image;
        }
    }
    if let Some(p) = t.get("probability") {
        let probability = p.fixed()?;
        set.set_probability(id, probability)
            .map_err(|e| p.err(K::TileSet(e)))?;
    }
    if let Some(group) = t.get("objectgroup") {
        let mut polygons = Vec::new();
        if let Some(objects) = group.get("objects") {
            for o in objects.items()? {
                if isometric {
                    return Err(o.err(K::UnsupportedCollisionShape { shape: "isometric" }));
                }
                polygons.push(collision_polygon(&o, options)?);
            }
        }
        if !polygons.is_empty() {
            set.set_collision(id, Some(TileCollision::polygons(polygons)))
                .map_err(|e| group.err(K::TileSet(e)))?;
        }
    }
    if let Some(anim) = t.get("animation") {
        let mut frames = Vec::new();
        for f in anim.items()? {
            f.charge(cost::FRAME)?;
            let tile = f.req("tileid")?.u32()?;
            let ms = f.req("duration")?.u32()?;
            let ticks = (u64::from(ms) * u64::from(options.ticks_per_second) + 500) / 1000;
            let ticks = u32::try_from(ticks.max(1)).map_err(|_| f.out_of_range())?;
            frames.push(Frame { tile, ticks });
        }
        let animation = Animation::new(frames).map_err(|e| anim.err(K::TileSet(e)))?;
        set.set_animation(id, Some(animation))
            .map_err(|e| anim.err(K::TileSet(e)))?;
    }
    Ok(())
}

/// A coordinate in whole layout units.
fn whole(at: &Node<'_>, pixels: f64, options: &ImportOptions) -> Result<i64, ImportError> {
    let value = pixels * f64::from(options.units_per_pixel);
    to_whole(value)
        .map(i64::from)
        .ok_or_else(|| at.err(K::FractionalCoordinate { value }))
}

/// A collision object of a tile as a polygon in whole layout units, turned by whole quarter
/// turns only, with integer arithmetic.
fn collision_polygon(object: &Node<'_>, options: &ImportOptions) -> Result<Polygon, ImportError> {
    for (key, shape) in [
        ("ellipse", "ellipse"),
        ("point", "point"),
        ("polyline", "polyline"),
        ("text", "text"),
        ("gid", "tile"),
        ("template", "template"),
    ] {
        let present = match object.get(key) {
            Some(v) if v.v.kind() == Kind::Bool => v.boolean()?,
            Some(_) => true,
            None => false,
        };
        if present {
            return Err(object.err_at(key, K::UnsupportedCollisionShape { shape }));
        }
    }
    let degrees = object.number_or("rotation", 0.0)?;
    // `rem_euclid` is exact, so only rotations that are whole quarter turns land on these, and
    // the comparison is meant to be exact.
    let turned = degrees.rem_euclid(360.0);
    #[allow(clippy::float_cmp)]
    let quarter = [0.0, 90.0, 180.0, 270.0]
        .iter()
        .position(|&q| turned == q)
        .ok_or_else(|| object.err_at("rotation", K::UnsupportedRotation { degrees }))?;
    let origin = [
        whole(object, object.number_or("x", 0.0)?, options)?,
        whole(object, object.number_or("y", 0.0)?, options)?,
    ];
    let mut local: Vec<[i64; 2]> = Vec::new();
    if let Some(list) = object.get("polygon") {
        for p in list.items()? {
            p.charge(cost::COLLISION_POINT)?;
            local.push([
                whole(&p, p.req("x")?.number()?, options)?,
                whole(&p, p.req("y")?.number()?, options)?,
            ]);
        }
    } else {
        object.charge(4 * cost::COLLISION_POINT)?;
        let width = whole(object, object.number_or("width", 0.0)?, options)?;
        let height = whole(object, object.number_or("height", 0.0)?, options)?;
        local.extend([[0, 0], [width, 0], [width, height], [0, height]]);
    }
    let mut points = Vec::with_capacity(local.len());
    for [x, y] in local {
        // A clockwise quarter turn on screen (rows going down) takes (x, y) to (-y, x).
        let [rx, ry] = match quarter {
            0 => [x, y],
            1 => [-y, x],
            2 => [-x, -y],
            _ => [y, -x],
        };
        let place = |o: i64, d: i64| i32::try_from(o + d).map_err(|_| object.out_of_range());
        points.push([place(origin[0], rx)?, place(origin[1], ry)?]);
    }
    Polygon::new(&points).map_err(|e| object.err(K::Polygon(e)))
}

/// A Wang set as a terrain set, and its tiles' places in it.
fn read_wang_set(
    set: &mut TileSet,
    ws: &Node<'_>,
    transforms: TransformRules,
    base: &str,
) -> Result<(), ImportError> {
    let kind = ws.req("type")?;
    let mode = match kind.string()?.as_str() {
        "corner" => TerrainMode::Corners,
        "edge" => TerrainMode::Sides,
        "mixed" => TerrainMode::CornersAndSides,
        other => {
            return Err(kind.err(K::UnknownValue {
                value: other.to_owned(),
            }));
        }
    };
    let mut terrain_set = TerrainSet::new(&ws.string_or("name", "")?, mode);
    terrain_set.transforms = transforms;
    terrain_set.properties = properties(ws, base)?;
    if let Some(colors) = ws.get("colors") {
        for c in colors.items()? {
            c.charge(cost::TERRAIN)?;
            terrain_set.terrains.push(Terrain {
                name: c.string_or("name", "")?,
                color: c.color_opt("color")?.unwrap_or([0, 0, 0, 255]),
                properties: properties(&c, base)?,
            });
        }
    }
    let index = set
        .add_terrain_set(terrain_set)
        .map_err(|e| ws.err(K::TileSet(e)))?;
    let Some(tiles) = ws.get("wangtiles") else {
        return Ok(());
    };
    for wt in tiles.items()? {
        wt.charge(cost::TILE)?;
        let id = wt.req("tileid")?.u32()?;
        let wangid = wt.req("wangid")?;
        let mut peering = [0u8; 8];
        let mut found = 0u64;
        for (slot, v) in wangid.items()?.enumerate() {
            found += 1;
            let value = u8::try_from(v.int(0, 255)?).map_err(|_| v.out_of_range())?;
            if let Some(p) = peering.get_mut(slot) {
                *p = value;
            }
        }
        if found != 8 {
            return Err(wangid.err(K::DataLength { expected: 8, found }));
        }
        // A tile in several Wang sets keeps its place in the first.
        if set.tile(id).is_some_and(|t| t.terrain().is_some()) {
            continue;
        }
        let terrain = TileTerrain {
            set: index,
            center: majority(peering, mode),
            peering,
        };
        set.set_terrain(id, Some(terrain))
            .map_err(|e| wt.err(K::TileSet(e)))?;
    }
    Ok(())
}

/// The terrain occupying most of the positions `mode` matches on (ties to the lowest), or 0.
pub(crate) fn majority(peering: [u8; 8], mode: TerrainMode) -> u8 {
    let slots: &[usize] = match mode {
        TerrainMode::Corners => &[1, 3, 5, 7],
        TerrainMode::Sides => &[0, 2, 4, 6],
        TerrainMode::CornersAndSides => &[0, 1, 2, 3, 4, 5, 6, 7],
    };
    let values = slots.iter().filter_map(|&i| peering.get(i).copied());
    let mut best = (0usize, 0u8);
    for v in values.clone().filter(|&v| v != 0) {
        let n = values.clone().filter(|&w| w == v).count();
        if n > best.0 || (n == best.0 && v < best.1) {
            best = (n, v);
        }
    }
    best.1
}

// --- Maps ---------------------------------------------------------------------------------------

/// Where a range of global tile ids lands.
#[derive(Clone, Copy)]
struct GidRange {
    firstgid: u32,
    count: u32,
    index: u16,
}

/// How a document's global tile ids resolve.
#[derive(Clone, Copy)]
enum Gids {
    /// Through the map's tile sets.
    Map,
    /// Through one tile set (a template's).
    Set(GidRange),
}

/// What an object's fields say, gathered from a template and then the instance. Point lists
/// are shared, so a template's shape is not copied for every object that uses it.
#[derive(Clone)]
struct Draft {
    name: String,
    class: String,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    rotation: f64,
    visible: bool,
    shape: DraftShape,
    /// In document order, template entries first; the last of a name wins.
    properties: Vec<(String, PropertyValue)>,
}

#[derive(Clone)]
enum DraftShape {
    Rectangle,
    Ellipse,
    Point,
    Polygon(Rc<[[f64; 2]]>),
    Polyline(Rc<[[f64; 2]]>),
    Tile(Tile),
    Text(String),
}

impl Default for Draft {
    fn default() -> Self {
        Self {
            name: String::new(),
            class: String::new(),
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
            rotation: 0.0,
            visible: true,
            shape: DraftShape::Rectangle,
            properties: Vec::new(),
        }
    }
}

impl Draft {
    /// What a copy of this draft costs: its strings and properties (point lists are shared).
    fn copy_cost(&self) -> u64 {
        let text = match &self.shape {
            DraftShape::Text(s) => len64(s.len()),
            _ => 0,
        };
        let props = self.properties.iter().fold(0u64, |sum, (name, v)| {
            sum.saturating_add(len64(name.len()))
                .saturating_add(value_cost(v))
        });
        len64(self.name.len())
            .saturating_add(len64(self.class.len()))
            .saturating_add(text)
            .saturating_add(props)
    }
}

/// What group layers pass down to their children.
struct Inherited {
    prefix: String,
    offset: Vec2,
    opacity: Fixed,
    visible: bool,
    parallax: Vec2,
    tint: [u8; 4],
}

/// A template read once, with what each further use costs.
struct Template {
    draft: Draft,
    copy_cost: u64,
}

struct MapReader<'f, 'o> {
    files: &'f mut dyn FnMut(&str) -> Option<Vec<u8>>,
    options: &'o ImportOptions,
    budget: Rc<Budget>,
    map: TileMap,
    ranges: Vec<GidRange>,
    external: BTreeMap<String, u16>,
    templates: BTreeMap<String, Template>,
    object_ids: BTreeSet<u32>,
    /// Tile width and height in pixels, for isometric maps (whose object coordinates are
    /// projected).
    isometric: Option<(f64, f64)>,
}

/// A Tiled map document.
pub(crate) fn read_map(
    json: &[u8],
    files: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    options: &ImportOptions,
) -> Result<TileMap, ImportError> {
    let budget = Budget::new(&options.limits, json.len());
    let doc = parse(json, None)?;
    let root = Node::root(doc.root(), &budget);
    expect_type(&root, "map")?;
    let (grid, isometric) = map_grid(&root, options)?;
    let mut map = TileMap::new(options.scale(grid)?);
    if !root.bool_or("infinite", false)? {
        let w = root.req("width")?;
        let h = root.req("height")?;
        let (wv, hv) = (
            w.int(0, i64::from(i32::MAX))?,
            h.int(0, i64::from(i32::MAX))?,
        );
        let (wv, hv) = (
            u32::try_from(wv).map_err(|_| w.out_of_range())?,
            u32::try_from(hv).map_err(|_| h.out_of_range())?,
        );
        map = map.with_bounds(TileRect::from_size(TileCoord::new(0, 0), wv, hv));
    }
    map.class = root.string_or("class", "")?;
    map.properties = properties(&root, "")?;
    map.background = root.color_opt("backgroundcolor")?;
    // The editor's object id counter, so ids of objects deleted there are not handed out again.
    map.reserve_object_ids(root.u32_or("nextobjectid", 1)?);
    let mut reader = MapReader {
        files,
        options,
        budget,
        map,
        ranges: Vec::new(),
        external: BTreeMap::new(),
        templates: BTreeMap::new(),
        object_ids: BTreeSet::new(),
        isometric,
    };
    if let Some(sets) = root.get("tilesets") {
        for ts in sets.items()? {
            reader.map_tileset(&ts)?;
        }
    }
    reader.ranges.sort_by_key(|r| r.firstgid);
    for pair in reader.ranges.windows(2) {
        if let [a, b] = pair
            && a.firstgid == b.firstgid
        {
            return Err(root.err_at(
                "tilesets",
                K::OverlappingTileSets {
                    firstgid: a.firstgid,
                },
            ));
        }
    }
    let top = Inherited {
        prefix: String::new(),
        offset: Vec2::ZERO,
        opacity: Fixed::ONE,
        visible: true,
        parallax: Vec2::new(Fixed::ONE, Fixed::ONE),
        tint: [255; 4],
    };
    if let Some(layers) = root.get("layers") {
        reader.layers(&layers, &top, 0)?;
    }
    Ok(reader.map)
}

/// The grid a map header describes, and the pixel tile size when it is isometric.
fn map_grid(
    root: &Node<'_>,
    options: &ImportOptions,
) -> Result<(Grid, Option<(f64, f64)>), ImportError> {
    let orientation = root.req("orientation")?;
    let width_node = root.req("tilewidth")?;
    let height_node = root.req("tileheight")?;
    let (width_px, height_px) = (width_node.i32()?, height_node.i32()?);
    let tw = scaled(&width_node, width_px, options)?;
    let th = scaled(&height_node, height_px, options)?;
    let axis = || -> Result<StaggerAxis, ImportError> {
        let Some(n) = root.get("staggeraxis") else {
            return Ok(StaggerAxis::Y);
        };
        match n.string()?.as_str() {
            "x" => Ok(StaggerAxis::X),
            "y" => Ok(StaggerAxis::Y),
            other => Err(n.err(K::UnknownValue {
                value: other.to_owned(),
            })),
        }
    };
    let index = || -> Result<StaggerIndex, ImportError> {
        let Some(n) = root.get("staggerindex") else {
            return Ok(StaggerIndex::Odd);
        };
        match n.string()?.as_str() {
            "odd" => Ok(StaggerIndex::Odd),
            "even" => Ok(StaggerIndex::Even),
            other => Err(n.err(K::UnknownValue {
                value: other.to_owned(),
            })),
        }
    };
    let name = orientation.string()?;
    let grid = match name.as_str() {
        "orthogonal" => Grid::orthogonal(tw, th),
        "isometric" => Grid::isometric(tw, th),
        "staggered" => Grid::staggered(tw, th, axis()?, index()?),
        "hexagonal" => {
            let side_node = root.req("hexsidelength")?;
            let side = scaled(&side_node, side_node.i32()?, options)?;
            let orientation = match axis()? {
                StaggerAxis::Y => HexOrientation::PointyTop,
                StaggerAxis::X => HexOrientation::FlatTop,
            };
            Grid::hexagonal(tw, th, side, orientation, HexLayout::Offset(index()?))
        }
        _ => return Err(orientation.err(K::UnknownOrientation { value: name })),
    }
    .map_err(|e| root.err(K::Grid(e)))?;
    let isometric =
        (name == "isometric").then_some((f64::from(width_px), f64::from(height_px.max(1))));
    Ok((grid, isometric))
}

impl MapReader<'_, '_> {
    /// Refuse a tile set past the most a map can hold, before reading it.
    fn room_for_tile_set(&self, at: &Node<'_>) -> Result<(), ImportError> {
        if self.map.tile_sets().len() > usize::from(Tile::MAX_SET) {
            return Err(at.err(K::Map(MapError::TooManyTileSets)));
        }
        Ok(())
    }

    /// One entry of the map's `tilesets`.
    fn map_tileset(&mut self, ts: &Node<'_>) -> Result<(), ImportError> {
        let first = ts.req("firstgid")?;
        let firstgid = first.u32()?;
        if firstgid == 0 || firstgid > GID_MASK {
            return Err(first.out_of_range());
        }
        let index = if let Some(source) = ts.get("source") {
            let path = source.file_path("")?;
            self.external_set(&path, &source)?
        } else {
            self.room_for_tile_set(ts)?;
            let set = read_tileset(ts, "", self.options)?;
            self.map.add_tile_set(set).map_err(|e| ts.err(K::Map(e)))?
        };
        let count = self.map.tile_set(index).map_or(0, TileSet::tile_count);
        self.ranges.push(GidRange {
            firstgid,
            count,
            index,
        });
        Ok(())
    }

    /// The bytes of a referenced file, counted as input.
    fn load(&mut self, path: &str, at: &Node<'_>) -> Result<Vec<u8>, ImportError> {
        let bytes = (self.files)(path).ok_or_else(|| {
            at.err(K::MissingFile {
                path: path.to_owned(),
            })
        })?;
        self.budget.add_input(bytes.len());
        Ok(bytes)
    }

    /// An external tile set by its resolved path, loaded and added on first use.
    fn external_set(&mut self, path: &str, at: &Node<'_>) -> Result<u16, ImportError> {
        if let Some(&index) = self.external.get(path) {
            return Ok(index);
        }
        self.room_for_tile_set(at)?;
        let bytes = self.load(path, at)?;
        let doc = parse(&bytes, Some(path))?;
        let root = Node::root(doc.root(), &self.budget);
        let set = expect_type(&root, "tileset")
            .and_then(|()| read_tileset(&root, dir_of(path), self.options))
            .map_err(|e| e.in_file(path))?;
        let index = self.map.add_tile_set(set).map_err(|e| at.err(K::Map(e)))?;
        self.external.insert(path.to_owned(), index);
        Ok(index)
    }

    /// A global tile id with its flags, as a tile.
    fn tile(&self, raw: u32, gids: Gids) -> Result<Option<Tile>, K> {
        if raw & ROTATE_HEX != 0 {
            return Err(K::HexRotation { gid: raw });
        }
        let gid = raw & GID_MASK;
        if gid == 0 {
            return Ok(None);
        }
        let range = match gids {
            Gids::Map => {
                let pos = self.ranges.partition_point(|r| r.firstgid <= gid);
                pos.checked_sub(1).and_then(|i| self.ranges.get(i)).copied()
            }
            Gids::Set(r) => (r.firstgid <= gid).then_some(r),
        }
        .ok_or(K::UnknownGid { gid })?;
        let local = gid - range.firstgid;
        if local >= range.count {
            return Err(K::UnknownGid { gid });
        }
        let tile = Tile::new(range.index, local).ok_or(K::UnknownGid { gid })?;
        Ok(Some(tile.with_transform(TileTransform::from_flags(
            raw & FLIP_H != 0,
            raw & FLIP_V != 0,
            raw & FLIP_D != 0,
        ))))
    }

    /// A list of layers, flattened into the map in drawing order.
    fn layers(
        &mut self,
        list: &Node<'_>,
        parent: &Inherited,
        depth: usize,
    ) -> Result<(), ImportError> {
        if depth > MAX_DEPTH {
            return Err(list.err(K::TooDeep { limit: MAX_DEPTH }));
        }
        for layer in list.items()? {
            let kind = layer.req("type")?;
            let info = self.layer_info(&layer, parent)?;
            match kind.string()?.as_str() {
                "tilelayer" => self.tile_layer(&layer, info)?,
                "objectgroup" => self.object_layer(&layer, info)?,
                "imagelayer" => {
                    let mut l = ImageLayer::new("", &layer.string_or("image", "")?);
                    l.info = info;
                    l.repeat_x = layer.bool_or("repeatx", false)?;
                    l.repeat_y = layer.bool_or("repeaty", false)?;
                    self.add_layer(&layer, Layer::Image(l))?;
                }
                "group" => {
                    let inherited = Inherited {
                        prefix: format!("{}/", info.name),
                        offset: info.offset,
                        opacity: info.opacity,
                        visible: info.visible,
                        parallax: info.parallax,
                        tint: info.tint,
                    };
                    if let Some(children) = layer.get("layers") {
                        self.layers(&children, &inherited, depth + 1)?;
                    }
                }
                other => {
                    return Err(kind.err(K::UnknownValue {
                        value: other.to_owned(),
                    }));
                }
            }
        }
        Ok(())
    }

    /// Add a layer, charging it and refusing one past the layer limit.
    fn add_layer(&mut self, at: &Node<'_>, layer: Layer) -> Result<LayerId, ImportError> {
        let limit = self.options.limits.max_layers;
        if len64(self.map.layers().len()) >= u64::from(limit) {
            return Err(at.err(K::TooManyLayers { limit }));
        }
        at.charge(cost::LAYER.saturating_add(len64(layer.name().len())))?;
        self.map.add_layer(layer).map_err(|e| at.err(K::Map(e)))
    }

    /// A layer's common fields, composed with its groups'.
    fn layer_info(&self, layer: &Node<'_>, parent: &Inherited) -> Result<LayerInfo, ImportError> {
        let mut info = LayerInfo::new(&format!(
            "{}{}",
            parent.prefix,
            layer.string_or("name", "")?
        ));
        info.class = layer.string_or("class", "")?;
        info.visible = parent.visible && layer.bool_or("visible", true)?;
        info.opacity = parent.opacity.saturating_mul(opacity(layer, "opacity")?);
        let dx = layout(layer, layer.number_or("offsetx", 0.0)?, self.options)?;
        let dy = layout(layer, layer.number_or("offsety", 0.0)?, self.options)?;
        info.offset = Vec2::new(
            parent
                .offset
                .x
                .checked_add(dx)
                .ok_or_else(|| layer.out_of_range())?,
            parent
                .offset
                .y
                .checked_add(dy)
                .ok_or_else(|| layer.out_of_range())?,
        );
        info.parallax = Vec2::new(
            parent
                .parallax
                .x
                .saturating_mul(layer.fixed_or("parallaxx", Fixed::ONE)?),
            parent
                .parallax
                .y
                .saturating_mul(layer.fixed_or("parallaxy", Fixed::ONE)?),
        );
        let tint = layer.color_opt("tintcolor")?.unwrap_or([255; 4]);
        info.tint = core::array::from_fn(|i| {
            let a = u16::from(parent.tint.get(i).copied().unwrap_or(255));
            let b = u16::from(tint.get(i).copied().unwrap_or(255));
            u8::try_from((a * b + 127) / 255).unwrap_or(255)
        });
        info.properties = properties(layer, "")?;
        Ok(info)
    }

    /// A tile layer: finite `data` or infinite `chunks`.
    fn tile_layer(&mut self, layer: &Node<'_>, info: LayerInfo) -> Result<(), ImportError> {
        let mut tiles = TileLayer::new("");
        tiles.info = info;
        let id = self.add_layer(layer, Layer::Tiles(tiles))?;
        let encoding = layer.string_or("encoding", "csv")?;
        if !matches!(encoding.as_str(), "csv" | "base64") {
            return Err(layer.err_at("encoding", K::UnknownValue { value: encoding }));
        }
        let base64 = encoding == "base64";
        let compression = match layer.string_or("compression", "")?.as_str() {
            "" => None,
            _ if !base64 => return Err(layer.err_at("compression", K::CompressedCsv)),
            "zlib" => Some(Method::Zlib),
            "gzip" => Some(Method::Gzip),
            other => {
                return Err(layer.err_at(
                    "compression",
                    K::UnsupportedCompression {
                        method: other.to_owned(),
                    },
                ));
            }
        };
        if let Some(chunks) = layer.get("chunks") {
            for chunk in chunks.items()? {
                let origin = [chunk.req("x")?.i32()?, chunk.req("y")?.i32()?];
                let size = [chunk.req("width")?.u32()?, chunk.req("height")?.u32()?];
                let fits = |origin: i32, size: u32| {
                    size == 0 || i64::from(origin) + i64::from(size) - 1 <= i64::from(i32::MAX)
                };
                if !fits(origin[0], size[0]) || !fits(origin[1], size[1]) {
                    return Err(chunk.out_of_range());
                }
                let rect = Rect { origin, size };
                self.cells(id, &chunk.req("data")?, base64, compression, rect)?;
            }
        } else if let Some(data) = layer.get("data") {
            let origin = [layer.i32_or("x", 0)?, layer.i32_or("y", 0)?];
            let size = [layer.req("width")?.u32()?, layer.req("height")?.u32()?];
            self.cells(id, &data, base64, compression, Rect { origin, size })?;
        }
        Ok(())
    }

    /// The bytes of base64 tile data, decoded and inflated under the budget.
    fn tile_bytes(
        data: &Node<'_>,
        compression: Option<Method>,
        expected: u64,
    ) -> Result<Vec<u8>, ImportError> {
        let text = data.text()?;
        let decoded;
        let plain = if let Some(p) = text.as_plain() {
            p
        } else {
            data.charge(len64(text.as_written().len()))?;
            decoded = text.decode();
            decoded.as_str()
        };
        data.charge(len64(plain.len() / 4 * 3 + 3))?;
        let bytes = base64(plain).map_err(|offset| data.err(K::Base64 { offset }))?;
        let Some(method) = compression else {
            return Ok(bytes);
        };
        // A correct stream inflates to exactly four bytes per cell of the layer, so that is charged
        // before anything is inflated and is also the most the stream may produce. A bomb that
        // declares a huge layer is refused here without inflating a byte.
        let cells = expected.saturating_mul(4);
        data.charge(cells)?;
        let limit = usize::try_from(cells).map_err(|_| data.out_of_range())?;
        decompress(method, &bytes, limit).map_err(|fault| {
            data.err(K::Compressed {
                method: method.name(),
                fault,
            })
        })
    }

    /// Put one rectangle of global tile ids into layer `id`, reading them straight from the
    /// document or the decoded bytes.
    fn cells(
        &mut self,
        id: LayerId,
        data: &Node<'_>,
        base64_encoded: bool,
        compression: Option<Method>,
        rect: Rect,
    ) -> Result<(), ImportError> {
        let expected = u64::from(rect.size[0]) * u64::from(rect.size[1]);
        let mut walk = rect.walk();
        if base64_encoded {
            let bytes = Self::tile_bytes(data, compression, expected)?;
            let found = len64(bytes.len() / 4);
            if bytes.len() % 4 != 0 || found != expected {
                return Err(data.err(K::DataLength { expected, found }));
            }
            for (i, b) in bytes.as_chunks::<4>().0.iter().enumerate() {
                let cell = walk.next();
                self.cell(id, data, i, u32::from_le_bytes(*b), cell)?;
            }
        } else {
            let found = len64(data.raw_items()?.count());
            if found != expected {
                return Err(data.err(K::DataLength { expected, found }));
            }
            for (i, v) in data.raw_items()?.enumerate() {
                let raw = v
                    .as_u32()
                    .map_err(|e| data.err_index(i, json_kind(&e, v)))?;
                let cell = walk.next();
                self.cell(id, data, i, raw, cell)?;
            }
        }
        Ok(())
    }

    /// One global tile id at layer `id`, `cell`.
    fn cell(
        &mut self,
        id: LayerId,
        data: &Node<'_>,
        i: usize,
        raw: u32,
        cell: [i64; 2],
    ) -> Result<(), ImportError> {
        if raw == 0 {
            return Ok(());
        }
        let at = |kind| data.err_index(i, kind);
        let Some(tile) = self.tile(raw, Gids::Map).map_err(at)? else {
            return Ok(());
        };
        let [x, y] = cell;
        let coord = match (i32::try_from(x), i32::try_from(y)) {
            (Ok(x), Ok(y)) => TileCoord::new(x, y),
            _ => {
                return Err(at(K::OutOfRange {
                    value: format!("({x}, {y})"),
                }));
            }
        };
        put_cell(&mut self.map, id, coord, tile, &self.budget).map_err(at)
    }

    /// An object layer.
    fn object_layer(&mut self, layer: &Node<'_>, info: LayerInfo) -> Result<(), ImportError> {
        let mut l = ObjectLayer::new("");
        l.info = info;
        if let Some(color) = layer.color_opt("color")? {
            l.color = color;
        }
        let id = self.add_layer(layer, Layer::Objects(l))?;
        let Some(objects) = layer.get("objects") else {
            return Ok(());
        };
        for o in objects.items()? {
            let object = self.object(&o)?;
            self.map
                .add_object(id, object)
                .map_err(|e| o.err(K::Map(e)))?;
        }
        Ok(())
    }

    /// One object, its template applied first.
    fn object(&mut self, node: &Node<'_>) -> Result<MapObject, ImportError> {
        let mut draft = match node.get("template") {
            Some(t) => {
                let path = t.file_path("")?;
                self.template(&path, &t)?;
                let template = self
                    .templates
                    .get(&path)
                    .ok_or_else(|| t.err(K::MissingFile { path: path.clone() }))?;
                // Every use pays for its copy before it is made.
                node.charge(template.copy_cost)?;
                template.draft.clone()
            }
            None => Draft::default(),
        };
        self.apply(node, &mut draft, "", Gids::Map)?;
        let id = node.u32_or("id", 0)?;
        if id != 0 && !self.object_ids.insert(id) {
            return Err(node.err_at("id", K::DuplicateObjectId { id }));
        }
        self.finish(node, draft, id)
    }

    /// Read a template's object once per file.
    fn template(&mut self, path: &str, at: &Node<'_>) -> Result<(), ImportError> {
        if self.templates.contains_key(path) {
            return Ok(());
        }
        let bytes = self.load(path, at)?;
        let doc = parse(&bytes, Some(path))?;
        let root = Node::root(doc.root(), &self.budget);
        let draft = self
            .template_object(&root, path)
            .map_err(|e| e.in_file(path))?;
        let copy_cost = draft.copy_cost();
        self.templates
            .insert(path.to_owned(), Template { draft, copy_cost });
        Ok(())
    }

    fn template_object(&mut self, root: &Node<'_>, path: &str) -> Result<Draft, ImportError> {
        expect_type(root, "template")?;
        let base = dir_of(path);
        let gids = match root.get("tileset") {
            Some(ts) => {
                let first = ts.req("firstgid")?;
                let firstgid = first.u32()?;
                if firstgid == 0 || firstgid > GID_MASK {
                    return Err(first.out_of_range());
                }
                let source = ts.req("source")?;
                let set_path = source.file_path(base)?;
                let index = self.external_set(&set_path, &source)?;
                let count = self.map.tile_set(index).map_or(0, TileSet::tile_count);
                Gids::Set(GidRange {
                    firstgid,
                    count,
                    index,
                })
            }
            None => Gids::Set(GidRange {
                firstgid: 1,
                count: 0,
                index: 0,
            }),
        };
        let mut draft = Draft::default();
        self.apply(&root.req("object")?, &mut draft, base, gids)?;
        Ok(draft)
    }

    /// Overwrite `draft` with every field `node` states.
    fn apply(
        &self,
        node: &Node<'_>,
        draft: &mut Draft,
        base: &str,
        gids: Gids,
    ) -> Result<(), ImportError> {
        if let Some(name) = node.opt_string("name")? {
            draft.name = name;
        }
        if let Some(class) = node.opt_string("class")? {
            draft.class = class;
        } else if let Some(class) = node.opt_string("type")? {
            draft.class = class;
        }
        for (key, slot) in [
            ("x", &mut draft.x),
            ("y", &mut draft.y),
            ("width", &mut draft.width),
            ("height", &mut draft.height),
            ("rotation", &mut draft.rotation),
        ] {
            if let Some(v) = node.get(key) {
                *slot = v.number()?;
            }
        }
        draft.visible = node.bool_or("visible", draft.visible)?;
        if node.bool_or("ellipse", false)? {
            draft.shape = DraftShape::Ellipse;
        } else if node.bool_or("point", false)? {
            draft.shape = DraftShape::Point;
        } else if let Some(points) = node.get("polygon") {
            draft.shape = DraftShape::Polygon(points_of(&points)?.into());
        } else if let Some(points) = node.get("polyline") {
            draft.shape = DraftShape::Polyline(points_of(&points)?.into());
        } else if let Some(text) = node.get("text") {
            draft.shape = DraftShape::Text(text.string_or("text", "")?);
        } else if let Some(gid) = node.get("gid") {
            let raw = gid.u32()?;
            match self.tile(raw, gids).map_err(|k| gid.err(k))? {
                Some(t) => draft.shape = DraftShape::Tile(t),
                None => return Err(gid.err(K::UnknownGid { gid: raw })),
            }
        }
        draft.properties.extend(property_entries(node, base)?);
        Ok(())
    }

    /// The object a finished draft describes, projected out of isometric object space when the
    /// map is isometric. Charges the object and its points.
    fn finish(&self, node: &Node<'_>, d: Draft, id: u32) -> Result<MapObject, ImportError> {
        let point_count = match &d.shape {
            DraftShape::Polygon(p) | DraftShape::Polyline(p) => len64(p.len()),
            DraftShape::Rectangle if self.isometric.is_some() => 4,
            _ => 0,
        };
        node.charge(cost::OBJECT.saturating_add(point_count.saturating_mul(cost::POINT)))?;
        let k = f64::from(self.options.units_per_pixel);
        let fixed = |v: f64| to_fixed(v * k).ok_or_else(|| node.out_of_range());
        // Isometric object space measures both axes in tile heights along the tile axes.
        let project = |x: f64, y: f64| -> [f64; 2] {
            match self.isometric {
                Some((tw, th)) => [(x - y) * tw / (2.0 * th), f64::midpoint(x, y)],
                None => [x, y],
            }
        };
        let vec = |p: [f64; 2]| -> Result<Vec2, ImportError> {
            Ok(Vec2::new(fixed(p[0])?, fixed(p[1])?))
        };
        let points = |list: &[[f64; 2]]| -> Result<Vec<Vec2>, ImportError> {
            list.iter().map(|&[x, y]| vec(project(x, y))).collect()
        };
        let shape = match &d.shape {
            DraftShape::Rectangle if self.isometric.is_some() => ObjectShape::Polygon(points(&[
                [0.0, 0.0],
                [d.width, 0.0],
                [d.width, d.height],
                [0.0, d.height],
            ])?),
            DraftShape::Rectangle => ObjectShape::Rectangle,
            DraftShape::Ellipse => ObjectShape::Ellipse,
            DraftShape::Point => ObjectShape::Point,
            DraftShape::Polygon(p) => ObjectShape::Polygon(points(p)?),
            DraftShape::Polyline(p) => ObjectShape::Polyline(points(p)?),
            DraftShape::Tile(t) => ObjectShape::Tile(*t),
            DraftShape::Text(s) => ObjectShape::Text(s.clone()),
        };
        Ok(MapObject {
            id,
            name: d.name,
            class: d.class,
            position: vec(project(d.x, d.y))?,
            size: vec([d.width, d.height])?,
            rotation: angle_from_degrees(d.rotation),
            visible: d.visible,
            shape,
            properties: Properties::from_entries(d.properties),
        })
    }
}

/// A rectangle of cells a run of tile data fills, row by row.
#[derive(Clone, Copy)]
struct Rect {
    origin: [i32; 2],
    size: [u32; 2],
}

impl Rect {
    const fn walk(self) -> Walk {
        Walk {
            rect: self,
            col: 0,
            row: 0,
        }
    }
}

/// The cells of a [`Rect`] in data order.
struct Walk {
    rect: Rect,
    col: u32,
    row: u32,
}

impl Walk {
    /// The next cell (in i64, so a rectangle at the edge of the i32 range is caught by the
    /// caller, not here).
    fn next(&mut self) -> [i64; 2] {
        let cell = [
            i64::from(self.rect.origin[0]) + i64::from(self.col),
            i64::from(self.rect.origin[1]) + i64::from(self.row),
        ];
        self.col += 1;
        if self.col >= self.rect.size[0] {
            self.col = 0;
            self.row += 1;
        }
        cell
    }
}

/// Member `key` as an opacity in `[0, 1]`, one when absent.
pub(crate) fn opacity(node: &Node<'_>, key: &str) -> Result<Fixed, ImportError> {
    let Some(n) = node.get(key) else {
        return Ok(Fixed::ONE);
    };
    let v = n.fixed()?;
    if v < Fixed::ZERO || v > Fixed::ONE {
        return Err(n.out_of_range());
    }
    Ok(v)
}

/// A `polygon` or `polyline` member's points, each charged.
fn points_of(list: &Node<'_>) -> Result<Vec<[f64; 2]>, ImportError> {
    let mut out = Vec::new();
    for p in list.items()? {
        p.charge(cost::POINT)?;
        out.push([p.req("x")?.number()?, p.req("y")?.number()?]);
    }
    Ok(out)
}
