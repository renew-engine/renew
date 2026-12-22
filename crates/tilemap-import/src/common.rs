//! What both readers share: a cursor that knows its JSON pointer, number and colour
//! conversions, base64, and relative path resolution.

use crate::ImportLimits;
use crate::error::{ImportError, ImportErrorKind};
use core::cell::Cell;
use renew_fixed::{Angle, Fixed};
use renew_json::{Elements, Json, JsonError, JsonErrorKind, Kind, Str, Value, pointer};
use renew_tilemap::{LayerId, Properties, PropertyValue, Tile, TileCoord, TileMap};
use std::rc::Rc;

/// How deep group layers and class properties may nest.
pub(crate) const MAX_DEPTH: usize = 32;

/// The largest coordinate magnitude accepted, comfortably inside the fixed-point range.
const COORD_LIMIT: f64 = 140_737_488_355_327.0;

/// How far from a whole number a collision coordinate may be and still count as one, absorbing
/// the rounding editors leave in their decimal output.
const WHOLE_TOLERANCE: f64 = 1e-6;

/// A value in a document together with its JSON pointer, so every refusal can say where.
#[derive(Clone)]
pub(crate) struct Node<'a> {
    pub(crate) v: Value<'a>,
    pub(crate) path: String,
    /// The import's memory budget, shared by every node of every document it reads.
    pub(crate) budget: Rc<Budget>,
}

impl<'a> Node<'a> {
    /// The root of a document read under `budget`.
    pub(crate) fn root(v: Value<'a>, budget: &Rc<Budget>) -> Self {
        Self {
            v,
            path: String::new(),
            budget: Rc::clone(budget),
        }
    }

    /// Charge `bytes` to the budget, refusing at this node when they do not fit.
    pub(crate) fn charge(&self, bytes: u64) -> Result<(), ImportError> {
        self.budget.charge(bytes).map_err(|kind| self.err(kind))
    }

    /// An error at this node.
    pub(crate) fn err(&self, kind: ImportErrorKind) -> ImportError {
        ImportError::new(&self.path, kind)
    }

    /// An error at member `key` of this node.
    pub(crate) fn err_at(&self, key: &str, kind: ImportErrorKind) -> ImportError {
        ImportError::new(&self.key_path(key), kind)
    }

    /// An error at element `index` of this node.
    pub(crate) fn err_index(&self, index: usize, kind: ImportErrorKind) -> ImportError {
        ImportError::new(&format!("{}/{index}", self.path), kind)
    }

    fn json(&self, e: &JsonError) -> ImportError {
        self.err(json_kind(e, self.v))
    }

    fn key_path(&self, key: &str) -> String {
        let mut path = self.path.clone();
        pointer::push_token(&mut path, key);
        path
    }

    /// Member `key`, unless it is absent or `null`.
    pub(crate) fn get(&self, key: &str) -> Option<Self> {
        let v = self.v.get(key)?;
        (!v.is_null()).then(|| Self {
            v,
            path: self.key_path(key),
            budget: Rc::clone(&self.budget),
        })
    }

    /// Member `key`, `null` included.
    pub(crate) fn get_nullable(&self, key: &str) -> Option<Self> {
        let v = self.v.get(key)?;
        Some(Self {
            v,
            path: self.key_path(key),
            budget: Rc::clone(&self.budget),
        })
    }

    /// Element `index` of an array, refusing a shorter one.
    pub(crate) fn req_index(&self, index: usize) -> Result<Self, ImportError> {
        let elements = self.v.elements().map_err(|e| self.json(&e))?;
        elements
            .enumerate()
            .find(|(i, _)| *i == index)
            .map(|(_, v)| Self {
                v,
                path: format!("{}/{index}", self.path),
                budget: Rc::clone(&self.budget),
            })
            .ok_or_else(|| self.err_index(index, ImportErrorKind::MissingField))
    }

    /// Member `key`, refusing a document without it.
    pub(crate) fn req(&self, key: &str) -> Result<Self, ImportError> {
        if self.v.kind() != Kind::Object {
            return Err(self.err(ImportErrorKind::WrongType {
                expected: kind_name(Kind::Object),
                found: self.v.kind(),
            }));
        }
        self.get(key)
            .ok_or_else(|| self.err_at(key, ImportErrorKind::MissingField))
    }

    /// The string, escapes still in it.
    pub(crate) fn text(&self) -> Result<Str<'a>, ImportError> {
        self.v.as_str().map_err(|e| self.json(&e))
    }

    /// The string, decoded.
    /// The string, decoded, its length charged to the budget (every string a reader keeps comes
    /// through here).
    pub(crate) fn string(&self) -> Result<String, ImportError> {
        let text = self.text()?;
        self.charge(len64(text.as_written().len()))?;
        Ok(text.decode())
    }

    /// The string as a path for the file callback, resolved against `base` and kept inside the
    /// document's directory.
    pub(crate) fn file_path(&self, base: &str) -> Result<String, ImportError> {
        let written = self.string()?;
        confined(base, &written)
            .ok_or_else(|| self.err(ImportErrorKind::PathEscapes { path: written }))
    }

    /// A whole number in `min..=max`.
    pub(crate) fn int(&self, min: i64, max: i64) -> Result<i64, ImportError> {
        let v = self.v.as_i64().map_err(|e| self.json(&e))?;
        if (min..=max).contains(&v) {
            Ok(v)
        } else {
            Err(self.out_of_range())
        }
    }

    /// A whole number that fits an `i32`.
    pub(crate) fn i32(&self) -> Result<i32, ImportError> {
        let v = self.int(i64::from(i32::MIN), i64::from(i32::MAX))?;
        i32::try_from(v).map_err(|_| self.out_of_range())
    }

    /// A whole number that fits a `u32`.
    pub(crate) fn u32(&self) -> Result<u32, ImportError> {
        self.v.as_u32().map_err(|e| self.json(&e))
    }

    /// Any number.
    pub(crate) fn number(&self) -> Result<f64, ImportError> {
        self.v.as_f64().map_err(|e| self.json(&e))
    }

    /// A number as fixed point, refusing one past the fixed-point range.
    pub(crate) fn fixed(&self) -> Result<Fixed, ImportError> {
        let v = self.number()?;
        to_fixed(v).ok_or_else(|| self.out_of_range())
    }

    /// `true` or `false`.
    pub(crate) fn boolean(&self) -> Result<bool, ImportError> {
        self.v.as_bool().map_err(|e| self.json(&e))
    }

    /// A colour written `#AARRGGBB` or `#RRGGBB`, as red, green, blue, alpha bytes; `None` for
    /// an empty string (an unset colour).
    pub(crate) fn color(&self) -> Result<Option<[u8; 4]>, ImportError> {
        let text = self.string()?;
        if text.is_empty() {
            return Ok(None);
        }
        parse_color(&text)
            .map(Some)
            .ok_or_else(|| self.err(ImportErrorKind::UnknownValue { value: text }))
    }

    /// The elements of an array, each with its path.
    pub(crate) fn items(&self) -> Result<impl Iterator<Item = Node<'a>> + '_, ImportError> {
        let elements = self.v.elements().map_err(|e| self.json(&e))?;
        Ok(elements.enumerate().map(move |(i, v)| Node {
            v,
            path: format!("{}/{i}", self.path),
            budget: Rc::clone(&self.budget),
        }))
    }

    /// The elements of an array, without paths (for long arrays of scalars).
    pub(crate) fn raw_items(&self) -> Result<Elements<'a>, ImportError> {
        self.v.elements().map_err(|e| self.json(&e))
    }

    /// The members of an object, names decoded, each with its path.
    pub(crate) fn members(
        &self,
    ) -> Result<impl Iterator<Item = (String, Node<'a>)> + '_, ImportError> {
        let entries = self.v.entries().map_err(|e| self.json(&e))?;
        Ok(entries.map(move |(name, v)| {
            let name = name.decode();
            let path = self.key_path(&name);
            (
                name,
                Node {
                    v,
                    path,
                    budget: Rc::clone(&self.budget),
                },
            )
        }))
    }

    /// A number out of range, quoting it.
    pub(crate) fn out_of_range(&self) -> ImportError {
        self.err(ImportErrorKind::OutOfRange {
            value: self.v.text().to_owned(),
        })
    }

    /// Member `key` as a string, or `None`.
    pub(crate) fn opt_string(&self, key: &str) -> Result<Option<String>, ImportError> {
        self.get(key).map(|n| n.string()).transpose()
    }

    /// Member `key` as a string, or `default`.
    pub(crate) fn string_or(&self, key: &str, default: &str) -> Result<String, ImportError> {
        Ok(self.opt_string(key)?.unwrap_or_else(|| default.to_owned()))
    }

    /// Member `key` as an `i32`, or `default`.
    pub(crate) fn i32_or(&self, key: &str, default: i32) -> Result<i32, ImportError> {
        self.get(key).map_or(Ok(default), |n| n.i32())
    }

    /// Member `key` as a `u32`, or `default`.
    pub(crate) fn u32_or(&self, key: &str, default: u32) -> Result<u32, ImportError> {
        self.get(key).map_or(Ok(default), |n| n.u32())
    }

    /// Member `key` as a number, or `default`.
    pub(crate) fn number_or(&self, key: &str, default: f64) -> Result<f64, ImportError> {
        self.get(key).map_or(Ok(default), |n| n.number())
    }

    /// Member `key` as fixed point, or `default`.
    pub(crate) fn fixed_or(&self, key: &str, default: Fixed) -> Result<Fixed, ImportError> {
        self.get(key).map_or(Ok(default), |n| n.fixed())
    }

    /// Member `key` as a boolean, or `default`.
    pub(crate) fn bool_or(&self, key: &str, default: bool) -> Result<bool, ImportError> {
        self.get(key).map_or(Ok(default), |n| n.boolean())
    }

    /// Member `key` as a colour, or `None` when absent or empty.
    pub(crate) fn color_opt(&self, key: &str) -> Result<Option<[u8; 4]>, ImportError> {
        self.get(key).map_or(Ok(None), |n| n.color())
    }
}

/// Parse `bytes` as JSON, naming the file on failure.
pub(crate) fn parse<'b>(bytes: &'b [u8], file: Option<&str>) -> Result<Json<'b>, ImportError> {
    Json::parse(bytes).map_err(|e| {
        let err = ImportError::new("", ImportErrorKind::Json(e));
        match file {
            Some(f) => err.in_file(f),
            None => err,
        }
    })
}

/// The JSON reader's refusal, as this crate names it.
pub(crate) fn json_kind(e: &JsonError, v: Value<'_>) -> ImportErrorKind {
    match e.kind() {
        JsonErrorKind::NotThisKind { wanted, found } => ImportErrorKind::WrongType {
            expected: kind_name(*wanted),
            found: *found,
        },
        JsonErrorKind::FractionalInteger => ImportErrorKind::WrongType {
            expected: "a whole number",
            found: Kind::Number,
        },
        JsonErrorKind::IntegerOutOfRange { .. } | JsonErrorKind::NumberNotFinite => {
            ImportErrorKind::OutOfRange {
                value: v.text().to_owned(),
            }
        }
        _ => ImportErrorKind::Json(e.clone()),
    }
}

/// How a JSON kind reads in an error message.
pub(crate) const fn kind_name(kind: Kind) -> &'static str {
    match kind {
        Kind::Null => "null",
        Kind::Bool => "a boolean",
        Kind::Number => "a number",
        Kind::String => "a string",
        Kind::Array => "an array",
        Kind::Object => "an object",
    }
}

/// A float as fixed point, or `None` past the range a coordinate may take.
pub(crate) fn to_fixed(v: f64) -> Option<Fixed> {
    (v.is_finite() && v.abs() <= COORD_LIMIT).then(|| Fixed::from_f64(v))
}

/// A float as a whole number, or `None` when it is further than the tolerance from one or out
/// of the `i32` range.
// The value is range-checked and rounded before the cast.
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn to_whole(v: f64) -> Option<i32> {
    let r = v.round();
    let in_range = r >= f64::from(i32::MIN) && r <= f64::from(i32::MAX);
    ((v - r).abs() <= WHOLE_TOLERANCE && in_range).then_some(r as i32)
}

/// An angle from degrees, clockwise as the editors measure it, wrapped into one turn.
// `turn` is in [0, 1), so the scaled value is in [0, 2^32] before the wrap.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(crate) fn angle_from_degrees(degrees: f64) -> Angle {
    if !degrees.is_finite() {
        return Angle::ZERO;
    }
    let turns = degrees / 360.0;
    let turn = turns - turns.floor();
    let units = (turn * 4_294_967_296.0).round() as u64;
    Angle::from_bits((units & 0xffff_ffff) as u32)
}

/// A colour from `#AARRGGBB` or `#RRGGBB` (the `#` optional), as red, green, blue, alpha.
pub(crate) fn parse_color(text: &str) -> Option<[u8; 4]> {
    let hex = text.strip_prefix('#').unwrap_or(text);
    let byte = |i: usize| -> Option<u8> {
        let pair = hex.get(i..i + 2)?;
        u8::from_str_radix(pair, 16).ok()
    };
    if !hex.is_ascii() {
        return None;
    }
    match hex.len() {
        6 => Some([byte(0)?, byte(2)?, byte(4)?, 255]),
        8 => Some([byte(2)?, byte(4)?, byte(6)?, byte(0)?]),
        _ => None,
    }
}

/// Standard base64 (`+`, `/`, optional `=` padding, whitespace ignored) to bytes. The error is
/// the character offset of the first fault.
// The pushed value is masked to eight bits first.
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn base64(text: &str) -> Result<Vec<u8>, usize> {
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let mut acc = 0u32;
    let mut bits = 0u32;
    let mut padding_at: Option<usize> = None;
    for (offset, c) in text.char_indices() {
        let value = match c {
            'A'..='Z' => u32::from(c) - u32::from('A'),
            'a'..='z' => u32::from(c) - u32::from('a') + 26,
            '0'..='9' => u32::from(c) - u32::from('0') + 52,
            '+' => 62,
            '/' => 63,
            '=' => {
                padding_at.get_or_insert(offset);
                continue;
            }
            ' ' | '\t' | '\r' | '\n' => continue,
            _ => return Err(offset),
        };
        if let Some(at) = padding_at {
            return Err(at);
        }
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((acc >> bits) & 0xff) as u8);
        }
        acc &= (1 << bits) - 1;
    }
    // Six leftover bits cannot end a valid encoding; fewer leftover bits must be zero.
    if bits >= 6 || acc & ((1 << bits) - 1) != 0 {
        return Err(text.len());
    }
    Ok(out)
}

// --- The memory budget ------------------------------------------------------------------------

/// The budget never falls below this many bytes, however small the input.
pub(crate) const BUDGET_FLOOR: u64 = 1 << 20;

/// What each thing a document can make the reader build is charged, in bytes, on top of the
/// strings it keeps (which [`Node::string`] charges at their length).
pub(crate) mod cost {
    /// A tile set.
    pub(crate) const TILE_SET: u64 = 512;
    /// A tile entry carrying data (class, properties, image, collision, animation, terrain).
    pub(crate) const TILE: u64 = 256;
    /// A property value, nested ones included.
    pub(crate) const PROPERTY: u64 = 64;
    /// A layer.
    pub(crate) const LAYER: u64 = 256;
    /// A placed cell.
    pub(crate) const CELL: u64 = 4;
    /// A chunk a placed cell creates (a short list of its cells, while it holds few).
    pub(crate) const CHUNK: u64 = 128;
    /// A chunk's switch to its full 4 KiB array, charged when its 65th cell is placed.
    pub(crate) const DENSE_CHUNK: u64 = 4096;
    /// Cells a chunk holds as a list before it switches to the full array.
    pub(crate) const SPARSE_CELLS: u32 = 64;
    /// An object.
    pub(crate) const OBJECT: u64 = 192;
    /// A point of an object's polygon or polyline.
    pub(crate) const POINT: u64 = 16;
    /// A point of a collision polygon.
    pub(crate) const COLLISION_POINT: u64 = 8;
    /// An animation frame.
    pub(crate) const FRAME: u64 = 16;
    /// A terrain of a terrain set.
    pub(crate) const TERRAIN: u64 = 96;
    /// A cell holding more than one stacked tile, while a layer is read.
    pub(crate) const STACK: u64 = 32;
}

/// What an import may allocate, and what it has charged so far.
#[derive(Debug)]
pub(crate) struct Budget {
    used: Cell<u64>,
    input: Cell<u64>,
    max_bytes: u64,
    max_expansion: u64,
}

impl Budget {
    /// A budget for an import whose main document is `input` bytes long.
    pub(crate) fn new(limits: &ImportLimits, input: usize) -> Rc<Self> {
        Rc::new(Self {
            used: Cell::new(0),
            input: Cell::new(len64(input)),
            max_bytes: limits.max_bytes,
            max_expansion: limits.max_expansion,
        })
    }

    /// Count another file the callback returned as input.
    pub(crate) fn add_input(&self, bytes: usize) {
        self.input
            .set(self.input.get().saturating_add(len64(bytes)));
    }

    /// The bytes the import may charge in all: `min(max_bytes, max(1 MiB, max_expansion x
    /// input bytes))`.
    pub(crate) fn limit(&self) -> u64 {
        self.max_bytes
            .min(BUDGET_FLOOR.max(self.max_expansion.saturating_mul(self.input.get())))
    }

    /// Charge `bytes`, or refuse when they do not fit.
    pub(crate) fn charge(&self, bytes: u64) -> Result<(), ImportErrorKind> {
        let needed = self.used.get().saturating_add(bytes);
        let limit = self.limit();
        if needed > limit {
            return Err(ImportErrorKind::Budget { needed, limit });
        }
        self.used.set(needed);
        Ok(())
    }
}

/// A length as a `u64`.
pub(crate) fn len64(n: usize) -> u64 {
    u64::try_from(n).unwrap_or(u64::MAX)
}

/// What a property value costs, nested values and strings included.
pub(crate) fn value_cost(v: &PropertyValue) -> u64 {
    cost::PROPERTY.saturating_add(match v {
        PropertyValue::String(s) | PropertyValue::File(s) => len64(s.len()),
        PropertyValue::Array(items) => items
            .iter()
            .fold(0u64, |sum, item| sum.saturating_add(value_cost(item))),
        PropertyValue::Class { class, members } => {
            len64(class.len()).saturating_add(properties_cost(members))
        }
        _ => 0,
    })
}

/// What a property list costs.
pub(crate) fn properties_cost(p: &Properties) -> u64 {
    p.iter().fold(0u64, |sum, (name, v)| {
        sum.saturating_add(len64(name.len()))
            .saturating_add(value_cost(v))
    })
}

/// Put `tile` at `cell`, charging the cell and, when it starts one, the chunk (and the chunk's
/// full array when the cell is the one that makes it switch).
pub(crate) fn put_cell(
    map: &mut TileMap,
    layer: LayerId,
    cell: TileCoord,
    tile: Tile,
    budget: &Budget,
) -> Result<(), ImportErrorKind> {
    let tiles = map.tile_layer(layer).map_err(ImportErrorKind::Map)?;
    let extra = match tiles.chunk(cell.chunk()) {
        None => cost::CHUNK,
        Some(view) if view.count() == cost::SPARSE_CELLS && tiles.get(cell).is_none() => {
            cost::DENSE_CHUNK
        }
        Some(_) => 0,
    };
    budget.charge(cost::CELL + extra)?;
    map.put(layer, cell, Some(tile))
        .map_err(ImportErrorKind::Map)?;
    Ok(())
}

/// Check that an atlas of `count` tiles of `tile` pixels, `columns` to a row, `margin` pixels
/// in from the image edge and `spacing` apart, keeps every tile inside an image of `image`
/// pixels (skipped when the image size is unknown, that is zero): the rightmost column and the
/// last row must both fit.
pub(crate) fn atlas_fits(
    count: u32,
    tile: [u32; 2],
    columns: u32,
    margin: u32,
    spacing: u32,
    image: [u32; 2],
) -> bool {
    if count == 0 || image[0] == 0 || image[1] == 0 {
        return true;
    }
    if columns == 0 {
        return false;
    }
    let last = u64::from(count - 1);
    // The furthest column any tile uses, and the last row.
    let place = [last.min(u64::from(columns) - 1), last / u64::from(columns)];
    (0..2).all(|axis| {
        let step = u64::from(tile[axis]) + u64::from(spacing);
        let end = u64::from(margin) + place[axis] * step + u64::from(tile[axis]);
        end <= u64::from(image[axis])
    })
}

/// `relative` resolved against the directory `base` (`""` or ending in `/`) for the file
/// callback, or `None` when it would leave the main document's directory: an absolute path, a
/// drive or URL (any `:`), or a `..` past the top. Backslashes count as separators.
pub(crate) fn confined(base: &str, relative: &str) -> Option<String> {
    let relative = relative.replace('\\', "/");
    if relative.is_empty()
        || relative.starts_with('/')
        || relative.contains(':')
        || relative.contains('\0')
    {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in base.split('/').chain(relative.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            other => parts.push(other),
        }
    }
    Some(parts.join("/"))
}

/// The directory part of a path, with its trailing `/` (empty for a bare file name).
pub(crate) fn dir_of(path: &str) -> &str {
    path.rfind('/').map_or("", |i| path.get(..=i).unwrap_or(""))
}

/// `relative` resolved against the directory `base` (`""` or ending in `/`), with `.` and `..`
/// steps folded. Absolute paths, drive paths and URLs come back unchanged.
pub(crate) fn join(base: &str, relative: &str) -> String {
    let absolute = relative.starts_with('/')
        || relative
            .split('/')
            .next()
            .is_some_and(|first| first.contains(':'));
    if absolute || relative.is_empty() {
        return relative.to_owned();
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in base.split('/').chain(relative.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|p| *p != "..") {
                    parts.pop();
                } else {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    parts.join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_known_vectors() {
        assert_eq!(base64("").unwrap(), b"");
        assert_eq!(base64("Zg==").unwrap(), b"f");
        assert_eq!(base64("Zm8=").unwrap(), b"fo");
        assert_eq!(base64("Zm9v").unwrap(), b"foo");
        assert_eq!(base64("Zm9vYg").unwrap(), b"foob");
        assert_eq!(base64("Zm9v\nYmFy").unwrap(), b"foobar");
        assert_eq!(base64("Zm9v!"), Err(4));
        assert_eq!(base64("Zg==Zg"), Err(2));
        assert_eq!(base64("Z"), Err(1));
    }

    #[test]
    fn colors_paths_and_angles() {
        assert_eq!(parse_color("#ff102030"), Some([0x10, 0x20, 0x30, 0xff]));
        assert_eq!(parse_color("#102030"), Some([0x10, 0x20, 0x30, 0xff]));
        assert_eq!(parse_color("#1020"), None);
        assert_eq!(parse_color("#é02030"), None);
        assert_eq!(join("maps/", "../sets/a.tsj"), "sets/a.tsj");
        assert_eq!(join("", "../a.png"), "../a.png");
        assert_eq!(join("a/b/", "./c/../d.png"), "a/b/d.png");
        assert_eq!(join("a/", "C:/x.png"), "C:/x.png");
        assert_eq!(dir_of("sets/a.tsj"), "sets/");
        assert_eq!(dir_of("a.tsj"), "");
        assert_eq!(angle_from_degrees(90.0), Angle::QUARTER);
        assert_eq!(angle_from_degrees(-90.0), Angle::THREE_QUARTERS);
        assert_eq!(angle_from_degrees(720.0), Angle::ZERO);
        assert_eq!(to_whole(3.000_000_1), Some(3));
        assert_eq!(to_whole(3.5), None);
    }
}
