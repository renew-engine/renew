//! LDtk's JSON project (`.ldtk`) and separately saved level (`.ldtkl`) documents.
//!
//! One level becomes one orthogonal map whose cells are the grid size of the level's first
//! tile-bearing layer (bottom first); a tile-bearing layer with another grid size is refused.
//! Every tile set of the project is added in definition order, then one generated tile set per
//! integer grid layer definition, so tile set indices are the same for every level of a project.

use crate::common::{
    Budget, MAX_DEPTH, Node, atlas_fits, cost, join, json_kind, len64, parse, put_cell, to_fixed,
};
use crate::error::{ImportError, ImportErrorKind as K};
use crate::tiled::opacity;
use crate::{ImportOptions, LdtkLevel};
use renew_fixed::{Fixed, Vec2};
use renew_tilemap::{
    Atlas, Grid, Layer, LayerId, LayerInfo, MapError, MapObject, ObjectLayer, ObjectShape,
    Properties, PropertyValue, Tile, TileCoord, TileLayer, TileMap, TileRect, TileSet,
    TileTransform,
};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

/// What the project defines for one integer grid layer.
struct IntGridDef {
    /// The generated tile set, until it is added to the map.
    set: Option<TileSet>,
    /// Its index in the map.
    index: u16,
    /// The values the layer defines.
    defined: BTreeSet<u32>,
}

/// The project's definitions, read before any level.
struct Defs {
    /// Tile sets by uid: map index.
    tilesets: BTreeMap<i64, u16>,
    /// Integer grid layer definitions by uid.
    int_grids: BTreeMap<i64, IntGridDef>,
    /// Every tile set in map order, until added.
    sets: Vec<TileSet>,
}

/// A level found in the project, with the world layout it belongs to.
struct LevelRef<'a> {
    node: Node<'a>,
    linear: bool,
}

/// One LDtk level.
pub(crate) fn read(
    json: &[u8],
    which: LdtkLevel<'_>,
    files: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    options: &ImportOptions,
) -> Result<TileMap, ImportError> {
    let budget = Budget::new(&options.limits, json.len());
    let doc = parse(json, None)?;
    let root = Node::root(doc.root(), &budget);
    let mut defs = read_defs(&root, options)?;
    let levels = collect_levels(&root)?;
    let found = find_level(&levels, which)?;
    let Some(level) = found else {
        return Err(root.err_at("levels", K::UnknownLevel));
    };
    // A project saving levels separately leaves `layerInstances` null and names the file.
    let external_bytes;
    let external_doc;
    let mut file: Option<String> = None;
    let node = if level.node.get("layerInstances").is_none()
        && let Some(rel) = level.node.get("externalRelPath")
    {
        let path = rel.file_path("")?;
        external_bytes =
            files(&path).ok_or_else(|| rel.err(K::MissingFile { path: path.clone() }))?;
        budget.add_input(external_bytes.len());
        external_doc = parse(&external_bytes, Some(&path))?;
        file = Some(path);
        Node::root(external_doc.root(), &budget)
    } else {
        level.node.clone()
    };
    let result = read_level(&node, level.linear, &mut defs, options, &budget);
    match file {
        Some(path) => result.map_err(|e| e.in_file(&path)),
        None => result,
    }
}

/// Every level of the project, top-level ones first, then each world's.
fn collect_levels<'a>(root: &Node<'a>) -> Result<Vec<LevelRef<'a>>, ImportError> {
    let linear = |n: &Node<'_>| -> Result<bool, ImportError> {
        Ok(n.opt_string("worldLayout")?
            .is_some_and(|l| l.starts_with("Linear")))
    };
    let mut out = Vec::new();
    let top_linear = linear(root)?;
    if let Some(levels) = root.get("levels") {
        for node in levels.items()? {
            out.push(LevelRef {
                node,
                linear: top_linear,
            });
        }
    }
    if let Some(worlds) = root.get("worlds") {
        for w in worlds.items()? {
            let world_linear = linear(&w)?;
            if let Some(levels) = w.get("levels") {
                for node in levels.items()? {
                    out.push(LevelRef {
                        node,
                        linear: world_linear,
                    });
                }
            }
        }
    }
    Ok(out)
}

fn find_level<'l, 'a>(
    levels: &'l [LevelRef<'a>],
    which: LdtkLevel<'_>,
) -> Result<Option<&'l LevelRef<'a>>, ImportError> {
    let by = |key: &str, wanted: &str| -> Result<Option<&'l LevelRef<'a>>, ImportError> {
        for l in levels {
            if l.node.req(key)?.text()?.eq_str(wanted) {
                return Ok(Some(l));
            }
        }
        Ok(None)
    };
    match which {
        LdtkLevel::Index(i) => Ok(levels.get(i)),
        LdtkLevel::Identifier(name) => by("identifier", name),
        LdtkLevel::Iid(iid) => by("iid", iid),
    }
}

/// A grid size in pixels, scaled to layout units.
fn cell_size(node: &Node<'_>, options: &ImportOptions) -> Result<(i32, i32), ImportError> {
    let px = node.i32()?;
    if px < 1 {
        return Err(node.out_of_range());
    }
    let units = px
        .checked_mul(options.units_per_pixel)
        .ok_or_else(|| node.out_of_range())?;
    Ok((px, units))
}

/// Tile sets and integer grid layers from `defs`.
fn read_defs(root: &Node<'_>, options: &ImportOptions) -> Result<Defs, ImportError> {
    let mut defs = Defs {
        tilesets: BTreeMap::new(),
        int_grids: BTreeMap::new(),
        sets: Vec::new(),
    };
    let Some(d) = root.get("defs") else {
        return Ok(defs);
    };
    if let Some(list) = d.get("tilesets") {
        for ts in list.items()? {
            room_for_tile_set(&defs, &ts)?;
            let uid = ts.req("uid")?.int(i64::MIN, i64::MAX)?;
            let set = read_tileset(&ts, options)?;
            let index = u16::try_from(defs.sets.len()).map_err(|_| ts.out_of_range())?;
            defs.sets.push(set);
            defs.tilesets.insert(uid, index);
        }
    }
    if let Some(list) = d.get("layers") {
        for l in list.items()? {
            if !l.req("type")?.text()?.eq_str("IntGrid") {
                continue;
            }
            room_for_tile_set(&defs, &l)?;
            l.charge(cost::TILE_SET)?;
            let uid = l.req("uid")?.int(i64::MIN, i64::MAX)?;
            let (_, size) = cell_size(&l.req("gridSize")?, options)?;
            let name = l.string_or("identifier", "")?;
            let mut values = Vec::new();
            let mut count = 0u64;
            if let Some(list) = l.get("intGridValues") {
                for v in list.items()? {
                    v.charge(cost::TILE + cost::PROPERTY)?;
                    let value_node = v.req("value")?;
                    let value = value_node.int(1, i64::from(Tile::MAX_ID) + 1)?;
                    let value = u32::try_from(value).map_err(|_| value_node.out_of_range())?;
                    count = count.max(u64::from(value));
                    values.push((value, v));
                }
            }
            let count = u32::try_from(count).map_err(|_| l.out_of_range())?;
            let mut set =
                TileSet::new(&name, size, size, count).map_err(|e| l.err(K::TileSet(e)))?;
            let mut defined = BTreeSet::new();
            for (value, v) in values {
                defined.insert(value);
                if let Some(tile) = set.tile_mut(value - 1) {
                    tile.class = v.string_or("identifier", "")?;
                    if let Some(color) = v.color_opt("color")? {
                        tile.properties = Properties::from_entries(vec![(
                            "color".to_owned(),
                            PropertyValue::Color(color),
                        )]);
                    }
                }
            }
            defs.int_grids.insert(
                uid,
                IntGridDef {
                    set: Some(set),
                    index: 0,
                    defined,
                },
            );
        }
    }
    Ok(defs)
}

/// Refuse a tile set definition past the most a map can hold, before reading it.
fn room_for_tile_set(defs: &Defs, at: &Node<'_>) -> Result<(), ImportError> {
    if defs.sets.len() + defs.int_grids.len() > usize::from(Tile::MAX_SET) {
        return Err(at.err(K::Map(MapError::TooManyTileSets)));
    }
    Ok(())
}

/// One tile set definition.
fn read_tileset(ts: &Node<'_>, options: &ImportOptions) -> Result<TileSet, ImportError> {
    ts.charge(cost::TILE_SET)?;
    let name = ts.string_or("identifier", "")?;
    let (px, size) = cell_size(&ts.req("tileGridSize")?, options)?;
    let columns = ts.req("__cWid")?.u32()?;
    let rows = ts.req("__cHei")?.u32()?;
    let count =
        u32::try_from(u64::from(columns) * u64::from(rows)).map_err(|_| ts.out_of_range())?;
    let mut set = TileSet::new(&name, size, size, count).map_err(|e| ts.err(K::TileSet(e)))?;
    if let Some(image) = ts.opt_string("relPath")? {
        let atlas = Atlas {
            image: join("", &image),
            width: ts.u32_or("pxWid", 0)?,
            height: ts.u32_or("pxHei", 0)?,
            margin: ts.u32_or("padding", 0)?,
            spacing: ts.u32_or("spacing", 0)?,
            columns,
        };
        let tile = [px.unsigned_abs(); 2];
        let image_px = [atlas.width, atlas.height];
        if !atlas_fits(count, tile, columns, atlas.margin, atlas.spacing, image_px) {
            return Err(ts.err(K::AtlasTooSmall {
                tiles: count,
                width: atlas.width,
                height: atlas.height,
            }));
        }
        set.atlas = Some(atlas);
    }
    if let Some(tags) = ts.get("enumTags") {
        let mut per_tile: BTreeMap<u32, Vec<PropertyValue>> = BTreeMap::new();
        for tag in tags.items()? {
            let value = tag.req("enumValueId")?.string()?;
            if let Some(ids) = tag.get("tileIds") {
                for id in ids.items()? {
                    id.charge(cost::TILE + cost::PROPERTY)?;
                    let tile = id.u32()?;
                    if tile >= count {
                        return Err(id.out_of_range());
                    }
                    per_tile
                        .entry(tile)
                        .or_default()
                        .push(PropertyValue::String(value.clone()));
                }
            }
        }
        for (id, tags) in per_tile {
            if let Some(t) = set.tile_mut(id) {
                t.properties =
                    Properties::from_entries(vec![("tags".to_owned(), PropertyValue::Array(tags))]);
            }
        }
    }
    if let Some(custom) = ts.get("customData") {
        for c in custom.items()? {
            c.charge(cost::TILE + cost::PROPERTY)?;
            let id_node = c.req("tileId")?;
            let id = id_node.u32()?;
            let data = c.string_or("data", "")?;
            let tile = set.tile_mut(id).ok_or_else(|| id_node.out_of_range())?;
            tile.properties.set("data", PropertyValue::String(data));
        }
    }
    Ok(set)
}

/// The three kinds of tile-bearing layer instance.
fn is_tile_layer(kind: &str) -> bool {
    matches!(kind, "IntGrid" | "Tiles" | "AutoLayer")
}

/// Reading one level into a map.
struct LevelReader<'d, 'o> {
    defs: &'d Defs,
    options: &'o ImportOptions,
    map: TileMap,
    /// The map's cell size, in pixels.
    grid_px: i64,
    /// Entity instance ids to object ids.
    iids: BTreeMap<String, u32>,
    budget: Rc<Budget>,
}

fn read_level(
    level: &Node<'_>,
    linear: bool,
    defs: &mut Defs,
    options: &ImportOptions,
    budget: &Rc<Budget>,
) -> Result<TileMap, ImportError> {
    let layers_node = level.req("layerInstances")?;
    // Stored top-most first; the map wants bottom first.
    let mut layers: Vec<Node<'_>> = layers_node.items()?.collect();
    layers.reverse();
    let mut grid_node = None;
    for l in &layers {
        let kind = l.req("__type")?.string()?;
        if is_tile_layer(&kind) || grid_node.is_none() {
            let first_tile_layer = is_tile_layer(&kind);
            grid_node = Some(l.req("__gridSize")?);
            if first_tile_layer {
                break;
            }
        }
    }
    let (grid_px, grid_units) = match &grid_node {
        Some(n) => cell_size(n, options)?,
        None => (16, 16i32.saturating_mul(options.units_per_pixel)),
    };
    let grid_px = i64::from(grid_px);
    let grid = options
        .scale(Grid::orthogonal(grid_units, grid_units).map_err(|e| level.err(K::Grid(e)))?)?;
    let origin = if linear {
        Vec2::ZERO
    } else {
        let coord = |key: &str| -> Result<Fixed, ImportError> {
            let n = level.req(key)?;
            let v = n.i32()?;
            options
                .world_per_pixel
                .checked_mul(Fixed::from_int(v))
                .ok_or_else(|| n.out_of_range())
        };
        Vec2::new(coord("worldX")?, -coord("worldY")?)
    };
    let cells = |key: &str| -> Result<u32, ImportError> {
        let n = level.req(key)?;
        let px = n.int(0, i64::from(i32::MAX))?;
        u32::try_from((px + grid_px - 1) / grid_px).map_err(|_| n.out_of_range())
    };
    let bounds = TileRect::from_size(TileCoord::new(0, 0), cells("pxWid")?, cells("pxHei")?);
    let mut map = TileMap::new(grid.with_origin(origin)).with_bounds(bounds);
    map.background = level.color_opt("__bgColor")?;
    for set in defs.sets.drain(..) {
        map.add_tile_set(set).map_err(|e| level.err(K::Map(e)))?;
    }
    for def in defs.int_grids.values_mut() {
        if let Some(set) = def.set.take() {
            def.index = map.add_tile_set(set).map_err(|e| level.err(K::Map(e)))?;
        }
    }
    let mut reader = LevelReader {
        defs,
        options,
        map,
        grid_px,
        iids: BTreeMap::new(),
        budget: Rc::clone(budget),
    };
    reader.assign_ids(&layers)?;
    reader.map.properties = reader.fields(level.get("fieldInstances"))?;
    for l in &layers {
        reader.layer(l)?;
    }
    Ok(reader.map)
}

impl LevelReader<'_, '_> {
    /// Give every entity of the level an object id, in drawing order, so references between
    /// entities resolve whichever comes first.
    fn assign_ids(&mut self, layers: &[Node<'_>]) -> Result<(), ImportError> {
        let mut next = 1u32;
        for l in layers {
            let Some(list) = l.get("entityInstances") else {
                continue;
            };
            for e in list.items()? {
                let iid = e.req("iid")?.string()?;
                if self.iids.insert(iid, next).is_some() {
                    return Err(e.err_at("iid", K::DuplicateObjectId { id: next }));
                }
                next = next.checked_add(1).ok_or_else(|| e.out_of_range())?;
            }
        }
        Ok(())
    }

    fn info(&self, l: &Node<'_>, name: &str) -> Result<LayerInfo, ImportError> {
        let mut info = LayerInfo::new(name);
        info.visible = l.bool_or("visible", true)?;
        info.opacity = opacity(l, "__opacity")?;
        let k = f64::from(self.options.units_per_pixel);
        let offset = |key: &str| -> Result<Fixed, ImportError> {
            let n = l.req(key)?;
            to_fixed(f64::from(n.i32()?) * k).ok_or_else(|| n.out_of_range())
        };
        info.offset = Vec2::new(offset("__pxTotalOffsetX")?, offset("__pxTotalOffsetY")?);
        Ok(info)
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

    /// One layer instance.
    fn layer(&mut self, l: &Node<'_>) -> Result<(), ImportError> {
        let kind_node = l.req("__type")?;
        let kind = kind_node.string()?;
        let name = l.string_or("__identifier", "")?;
        if is_tile_layer(&kind) {
            let size_node = l.req("__gridSize")?;
            let size = size_node.int(1, i64::from(i32::MAX))?;
            if size != self.grid_px {
                return Err(size_node.err(K::GridSizeMismatch {
                    expected: self.grid_px,
                    found: size,
                }));
            }
        }
        match kind.as_str() {
            "IntGrid" => {
                self.int_grid(l, &name)?;
                if let Some(tiles) = l.get("autoLayerTiles")
                    && !tiles.v.is_empty()
                {
                    self.tiles(l, &tiles, &format!("{name}/auto"))?;
                }
            }
            "AutoLayer" => self.tiles(l, &l.req("autoLayerTiles")?, &name)?,
            "Tiles" => self.tiles(l, &l.req("gridTiles")?, &name)?,
            "Entities" => self.entities(l, &name)?,
            _ => return Err(kind_node.err(K::UnknownValue { value: kind })),
        }
        Ok(())
    }

    fn empty_tile_layer(&mut self, l: &Node<'_>, name: &str) -> Result<LayerId, ImportError> {
        let mut layer = TileLayer::new("");
        layer.info = self.info(l, name)?;
        self.add_layer(l, Layer::Tiles(layer))
    }

    /// An integer grid layer's values, as tiles of its generated tile set.
    fn int_grid(&mut self, l: &Node<'_>, name: &str) -> Result<(), ImportError> {
        let uid_node = l.req("layerDefUid")?;
        let uid = uid_node.int(i64::MIN, i64::MAX)?;
        let def = self
            .defs
            .int_grids
            .get(&uid)
            .ok_or_else(|| uid_node.err(K::UnknownDefinition { uid }))?;
        let (set, defined) = (def.index, &def.defined);
        let id = self.empty_tile_layer(l, name)?;
        let width = l.req("__cWid")?.u32()?;
        let height = l.req("__cHei")?.u32()?;
        let csv = l.req("intGridCsv")?;
        let expected = u64::from(width) * u64::from(height);
        let found = csv.raw_items()?.count() as u64;
        if found != expected {
            return Err(csv.err(K::DataLength { expected, found }));
        }
        let (mut col, mut row) = (0u32, 0u32);
        for (i, v) in csv.raw_items()?.enumerate() {
            let cell = (col, row);
            col += 1;
            if col >= width {
                col = 0;
                row += 1;
            }
            let value = v.as_i64().map_err(|e| csv.err_index(i, json_kind(&e, v)))?;
            if value == 0 {
                continue;
            }
            let known = u32::try_from(value).ok().filter(|v| defined.contains(v));
            let Some(value) = known else {
                return Err(csv.err_index(i, K::UnknownIntGridValue { value }));
            };
            let tile = Tile::new(set, value - 1).ok_or_else(|| {
                csv.err_index(
                    i,
                    K::UnknownIntGridValue {
                        value: i64::from(value),
                    },
                )
            })?;
            let (x, y) = (
                i32::try_from(cell.0).map_err(|_| csv.out_of_range())?,
                i32::try_from(cell.1).map_err(|_| csv.out_of_range())?,
            );
            put_cell(&mut self.map, id, TileCoord::new(x, y), tile, &self.budget)
                .map_err(|kind| csv.err_index(i, kind))?;
        }
        Ok(())
    }

    /// Placed tiles; tiles stacked in one cell spill into layers `name#2`, `name#3` above. Each
    /// tile costs a lookup in the base layer and, for a stacked cell, one in a per-cell count.
    fn tiles(&mut self, l: &Node<'_>, list: &Node<'_>, name: &str) -> Result<(), ImportError> {
        let uid_node = l.req("__tilesetDefUid")?;
        let uid = uid_node.int(i64::MIN, i64::MAX)?;
        let set = *self
            .defs
            .tilesets
            .get(&uid)
            .ok_or_else(|| uid_node.err(K::UnknownDefinition { uid }))?;
        let base = self.empty_tile_layer(l, name)?;
        let mut stack = vec![base];
        // Tiles already in each cell holding two or more; a cell holding one is the base
        // layer's, a cell holding none is empty there.
        let mut depth: BTreeMap<TileCoord, u32> = BTreeMap::new();
        let limit = self.options.limits.max_stacked_tiles;
        for t in list.items()? {
            let px = t.req("px")?;
            let mut xy = [0i64; 2];
            let mut n = 0usize;
            for (slot, v) in px.items()?.enumerate() {
                n += 1;
                if let Some(s) = xy.get_mut(slot) {
                    *s = v.int(i64::from(i32::MIN), i64::from(i32::MAX))?;
                }
            }
            if n != 2 {
                return Err(px.err(K::DataLength {
                    expected: 2,
                    found: n as u64,
                }));
            }
            let [x, y] = xy;
            if x.rem_euclid(self.grid_px) != 0 || y.rem_euclid(self.grid_px) != 0 {
                return Err(px.err(K::UnalignedTile { x, y }));
            }
            let cell = match (
                i32::try_from(x.div_euclid(self.grid_px)),
                i32::try_from(y.div_euclid(self.grid_px)),
            ) {
                (Ok(cx), Ok(cy)) => TileCoord::new(cx, cy),
                _ => return Err(px.out_of_range()),
            };
            let id_node = t.req("t")?;
            let id = id_node.u32()?;
            let flips = t.get("f").map_or(Ok(0), |f| f.int(0, 3))?;
            let tile = Tile::new(set, id)
                .ok_or_else(|| id_node.out_of_range())?
                .with_transform(TileTransform::from_flags(
                    flips & 1 != 0,
                    flips & 2 != 0,
                    false,
                ));
            let below = if self.map.get(base, cell).is_none() {
                0
            } else if let Some(d) = depth.get_mut(&cell) {
                let below = *d;
                *d = below.saturating_add(1);
                below
            } else {
                t.charge(cost::STACK)?;
                depth.insert(cell, 2);
                1
            };
            if below >= limit {
                return Err(t.err(K::StackTooDeep { limit }));
            }
            let slot = usize::try_from(below).map_err(|_| t.out_of_range())?;
            let layer = if let Some(&layer) = stack.get(slot) {
                layer
            } else {
                let spill = self.empty_tile_layer(l, &format!("{name}#{}", slot + 1))?;
                stack.push(spill);
                spill
            };
            put_cell(&mut self.map, layer, cell, tile, &self.budget).map_err(|kind| t.err(kind))?;
        }
        Ok(())
    }

    /// An entity layer as objects.
    fn entities(&mut self, l: &Node<'_>, name: &str) -> Result<(), ImportError> {
        let mut layer = ObjectLayer::new("");
        layer.info = self.info(l, name)?;
        let id = self.add_layer(l, Layer::Objects(layer))?;
        let list = l.req("entityInstances")?;
        let scale = self.options.units_per_pixel;
        for e in list.items()? {
            e.charge(cost::OBJECT)?;
            // Layout units in fixed point: whole pixels times the layout scale.
            let units = |n: &Node<'_>| -> Result<Fixed, ImportError> {
                let v = n
                    .i32()?
                    .checked_mul(scale)
                    .ok_or_else(|| n.out_of_range())?;
                Ok(Fixed::from_int(v))
            };
            let px = e.req("px")?;
            let corner = [units(&px.req_index(0)?)?, units(&px.req_index(1)?)?];
            let size = [units(&e.req("width")?)?, units(&e.req("height")?)?];
            let pivot = match e.get("__pivot") {
                Some(p) => [p.req_index(0)?.fixed()?, p.req_index(1)?.fixed()?],
                None => [Fixed::ZERO; 2],
            };
            // position = px - pivot * size, rounded once (at the product), the same everywhere.
            let mut position = [Fixed::ZERO; 2];
            for axis in 0..2 {
                position[axis] = pivot[axis]
                    .checked_mul(size[axis])
                    .and_then(|offset| corner[axis].checked_sub(offset))
                    .ok_or_else(|| e.out_of_range())?;
            }
            let iid = e.req("iid")?.string()?;
            let object = MapObject {
                id: self.iids.get(&iid).copied().unwrap_or(0),
                name: iid,
                class: e.string_or("__identifier", "")?,
                position: Vec2::new(position[0], position[1]),
                size: Vec2::new(size[0], size[1]),
                rotation: renew_fixed::Angle::ZERO,
                visible: true,
                shape: ObjectShape::Rectangle,
                properties: self.fields(e.get("fieldInstances"))?,
            };
            self.map
                .add_object(id, object)
                .map_err(|err| e.err(K::Map(err)))?;
        }
        Ok(())
    }

    /// Field instances as properties; fields without a value are left out.
    fn fields(&self, list: Option<Node<'_>>) -> Result<Properties, ImportError> {
        let mut out = Vec::new();
        let Some(list) = list else {
            return Ok(Properties::new());
        };
        for f in list.items()? {
            let name = f.req("__identifier")?.string()?;
            let kind = f.req("__type")?.string()?;
            let value = f
                .get_nullable("__value")
                .ok_or_else(|| f.err_at("__value", K::MissingField))?;
            if let Some(v) = self.field(&kind, &value, 0)? {
                out.push((name, v));
            }
        }
        Ok(Properties::from_entries(out))
    }

    fn field(
        &self,
        kind: &str,
        v: &Node<'_>,
        depth: usize,
    ) -> Result<Option<PropertyValue>, ImportError> {
        if v.v.is_null() {
            return Ok(None);
        }
        if depth > MAX_DEPTH {
            return Err(v.err(K::TooDeep { limit: MAX_DEPTH }));
        }
        v.charge(cost::PROPERTY)?;
        if let Some(inner) = kind
            .strip_prefix("Array<")
            .and_then(|k| k.strip_suffix('>'))
        {
            let mut items = Vec::new();
            for item in v.items()? {
                if let Some(x) = self.field(inner, &item, depth + 1)? {
                    items.push(x);
                }
            }
            return Ok(Some(PropertyValue::Array(items)));
        }
        Ok(Some(match kind {
            "Int" => PropertyValue::Int(v.int(i64::MIN, i64::MAX)?),
            "Float" => PropertyValue::Fixed(v.fixed()?),
            "Bool" => PropertyValue::Bool(v.boolean()?),
            "String" | "Multilines" => PropertyValue::String(v.string()?),
            "Color" => PropertyValue::Color(v.color()?.unwrap_or([0; 4])),
            "FilePath" => PropertyValue::File(join("", &v.string()?)),
            "Point" => {
                let cx = v.req("cx")?.i32()?;
                let cy = v.req("cy")?.i32()?;
                PropertyValue::Point(Vec2::new(Fixed::from_int(cx), Fixed::from_int(cy)))
            }
            "EntityRef" => {
                let iid = v.req("entityIid")?.string()?;
                if let Some(&id) = self.iids.get(&iid) {
                    PropertyValue::ObjectRef(id)
                } else {
                    let mut members = vec![("entity".to_owned(), PropertyValue::String(iid))];
                    for (key, member) in [
                        ("layerIid", "layer"),
                        ("levelIid", "level"),
                        ("worldIid", "world"),
                    ] {
                        if let Some(s) = v.opt_string(key)? {
                            members.push((member.to_owned(), PropertyValue::String(s)));
                        }
                    }
                    PropertyValue::Class {
                        class: "EntityRef".to_owned(),
                        members: Properties::from_entries(members),
                    }
                }
            }
            "Tile" => {
                let mut members = Vec::new();
                for key in ["tilesetUid", "x", "y", "w", "h"] {
                    let value = PropertyValue::Int(v.req(key)?.int(i64::MIN, i64::MAX)?);
                    members.push((key.to_owned(), value));
                }
                PropertyValue::Class {
                    class: "Tile".to_owned(),
                    members: Properties::from_entries(members),
                }
            }
            k if k.starts_with("LocalEnum.") || k.starts_with("ExternEnum.") => {
                PropertyValue::String(v.string()?)
            }
            other => {
                return Err(v.err(K::UnknownValue {
                    value: other.to_owned(),
                }));
            }
        }))
    }
}
