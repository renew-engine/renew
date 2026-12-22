//! The one error type: where in which document, and what was wrong there.

use crate::compress::CompressionFault;
use core::fmt;
use renew_json::{JsonError, Kind};
use renew_tilemap::{GridError, MapError, PolygonError, TileSetError};

/// Why an import was refused.
#[derive(Clone, Debug, PartialEq)]
pub struct ImportError {
    /// The file the error is in, as handed to the file callback; `None` for the document passed
    /// to the reader itself.
    pub file: Option<String>,
    /// Where in that document, as a JSON pointer (`/layers/2/chunks/0/data`); empty for the
    /// document root.
    pub path: String,
    /// What was wrong.
    pub kind: ImportErrorKind,
}

impl ImportError {
    /// An error at `path` of the main document.
    #[must_use]
    pub fn new(path: &str, kind: ImportErrorKind) -> Self {
        Self {
            file: None,
            path: path.to_owned(),
            kind,
        }
    }

    /// The same error, placed in `file` unless it already names one.
    #[must_use]
    pub(crate) fn in_file(mut self, file: &str) -> Self {
        if self.file.is_none() {
            self.file = Some(file.to_owned());
        }
        self
    }
}

impl fmt::Display for ImportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(file) = &self.file {
            write!(f, "{file}: ")?;
        }
        if self.path.is_empty() {
            write!(f, "document root: {}", self.kind)
        } else {
            write!(f, "{}: {}", self.path, self.kind)
        }
    }
}

impl core::error::Error for ImportError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match &self.kind {
            ImportErrorKind::Json(e) => Some(e),
            ImportErrorKind::Polygon(e) => Some(e),
            ImportErrorKind::Grid(e) => Some(e),
            ImportErrorKind::TileSet(e) => Some(e),
            ImportErrorKind::Map(e) => Some(e),
            _ => None,
        }
    }
}

/// What was wrong. Closed: every refusal has its own variant.
#[derive(Clone, Debug, PartialEq)]
pub enum ImportErrorKind {
    /// The bytes are not a JSON document (an XML `.tmx`, `.tsx` or `.tx` file lands here too).
    Json(JsonError),
    /// A member the format requires is absent; the path names it.
    MissingField,
    /// A value of the wrong JSON kind.
    WrongType {
        /// What the format wants there.
        expected: &'static str,
        /// What the document holds.
        found: Kind,
    },
    /// A number outside the range the field allows.
    OutOfRange {
        /// The number as written.
        value: String,
    },
    /// A string the format does not define at this place (a layer type, an encoding, a
    /// property type, a stagger axis).
    UnknownValue {
        /// The string.
        value: String,
    },
    /// A map orientation other than orthogonal, isometric, staggered or hexagonal.
    UnknownOrientation {
        /// The orientation as written.
        value: String,
    },
    /// Tile data compressed with a method this reader does not decode.
    UnsupportedCompression {
        /// The method as written (`zlib`, `gzip`, `zstd`).
        method: String,
    },
    /// Compressed tile data whose frame or deflate stream is broken.
    Compressed {
        /// The method (`zlib` or `gzip`).
        method: &'static str,
        /// What was wrong.
        fault: CompressionFault,
    },
    /// A `compression` on a layer whose data is not base64 (only base64 data is compressed).
    CompressedCsv,
    /// Base64 tile data with a character outside the alphabet or a bad length.
    Base64 {
        /// Character offset in the string.
        offset: usize,
    },
    /// Tile data with a different number of cells than the layer or chunk has.
    DataLength {
        /// Cells the layer or chunk has.
        expected: u64,
        /// Cells the data holds.
        found: u64,
    },
    /// A global tile id that no tile set covers.
    UnknownGid {
        /// The id, flags removed.
        gid: u32,
    },
    /// A tile with the hexagonal 120-degree rotation flag (bit 28), which tiles here cannot carry.
    HexRotation {
        /// The id as written, flags included.
        gid: u32,
    },
    /// Two tile sets of one map start at the same global id.
    OverlappingTileSets {
        /// The shared first global id.
        firstgid: u32,
    },
    /// The file callback had no bytes for a referenced file.
    MissingFile {
        /// The path asked for, relative to the main document's directory.
        path: String,
    },
    /// A collision coordinate that is not a whole number of layout units.
    FractionalCoordinate {
        /// The coordinate in layout units.
        value: f64,
    },
    /// A tile collision object of a kind the tile set cannot hold.
    UnsupportedCollisionShape {
        /// `ellipse`, `point`, `polyline`, `text`, `tile`, `template`, or `isometric` for any
        /// shape of a tile set drawn on an isometric grid.
        shape: &'static str,
    },
    /// Group layers or class properties nested past the limit.
    TooDeep {
        /// The limit.
        limit: usize,
    },
    /// The import would allocate more than its budget allows (see
    /// [`ImportLimits`](crate::ImportLimits)).
    Budget {
        /// The bytes the import would have charged, at least.
        needed: u64,
        /// The bytes it may charge.
        limit: u64,
    },
    /// More layers than [`ImportLimits::max_layers`](crate::ImportLimits), spill layers
    /// included.
    TooManyLayers {
        /// The limit.
        limit: u32,
    },
    /// More tiles stacked in one cell than
    /// [`ImportLimits::max_stacked_tiles`](crate::ImportLimits).
    StackTooDeep {
        /// The limit.
        limit: u32,
    },
    /// An atlas whose last tile reaches past the edge of its image.
    AtlasTooSmall {
        /// The tiles the set declares.
        tiles: u32,
        /// The image width in pixels.
        width: u32,
        /// The image height in pixels.
        height: u32,
    },
    /// A path for the file callback that leaves the main document's directory: absolute, a
    /// drive or URL, or climbing past the top with `..`.
    PathEscapes {
        /// The path as written.
        path: String,
    },
    /// A collision object rotated by other than a whole number of quarter turns.
    UnsupportedRotation {
        /// The rotation, in degrees.
        degrees: f64,
    },
    /// Two objects of one map share an id.
    DuplicateObjectId {
        /// The id.
        id: u32,
    },
    /// The level asked for is not in the project.
    UnknownLevel,
    /// A reference to a definition the project does not have.
    UnknownDefinition {
        /// The uid referred to.
        uid: i64,
    },
    /// An integer grid cell holding a value its layer does not define.
    UnknownIntGridValue {
        /// The value.
        value: i64,
    },
    /// A tile placed off the layer's grid.
    UnalignedTile {
        /// Layer pixel x.
        x: i64,
        /// Layer pixel y.
        y: i64,
    },
    /// A tile layer whose grid size differs from the map's.
    GridSizeMismatch {
        /// The map's cell size, in pixels.
        expected: i64,
        /// The layer's.
        found: i64,
    },
    /// An [`ImportOptions`](crate::ImportOptions) field out of its range; the path is empty.
    InvalidOption {
        /// The field's name.
        name: &'static str,
    },
    /// A collision polygon the tile set refuses.
    Polygon(PolygonError),
    /// The map's grid was refused.
    Grid(GridError),
    /// A tile set refused a value.
    TileSet(TileSetError),
    /// The map refused a value.
    Map(MapError),
}

impl fmt::Display for ImportErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Json(e) => write!(f, "not a valid JSON document: {e}"),
            Self::MissingField => f.write_str("required member is missing"),
            Self::WrongType { expected, found } => write!(f, "expected {expected}, found {found}"),
            Self::OutOfRange { value } => write!(f, "{value} is out of range"),
            Self::UnknownValue { value } => write!(f, "unknown value \"{value}\""),
            Self::UnknownOrientation { value } => write!(f, "unknown map orientation \"{value}\""),
            Self::UnsupportedCompression { method } => {
                write!(f, "tile data compressed with \"{method}\" is not supported")
            }
            Self::Compressed { method, fault } => {
                write!(f, "{method}-compressed tile data is broken: {fault}")
            }
            Self::CompressedCsv => f.write_str("only base64 tile data can be compressed"),
            Self::Base64 { offset } => write!(f, "invalid base64 at character {offset}"),
            Self::DataLength { expected, found } => {
                write!(f, "expected {expected} cells of tile data, found {found}")
            }
            Self::UnknownGid { gid } => write!(f, "no tile set holds global tile id {gid}"),
            Self::HexRotation { gid } => write!(
                f,
                "tile {gid:#010x} uses the hexagonal 120-degree rotation flag, which is not supported"
            ),
            Self::OverlappingTileSets { firstgid } => {
                write!(f, "two tile sets start at global id {firstgid}")
            }
            Self::MissingFile { path } => write!(f, "file \"{path}\" was not supplied"),
            Self::FractionalCoordinate { value } => {
                write!(
                    f,
                    "collision coordinate {value} is not a whole number of layout units"
                )
            }
            Self::UnsupportedCollisionShape { shape } => {
                write!(f, "a tile collision {shape} is not supported")
            }
            Self::TooDeep { limit } => write!(f, "nested deeper than {limit} levels"),
            Self::Budget { needed, limit } => write!(
                f,
                "the import needs at least {needed} bytes, more than its budget of {limit}"
            ),
            Self::TooManyLayers { limit } => write!(f, "more than {limit} layers"),
            Self::StackTooDeep { limit } => {
                write!(f, "more than {limit} tiles stacked in one cell")
            }
            Self::AtlasTooSmall {
                tiles,
                width,
                height,
            } => write!(
                f,
                "{tiles} tiles do not fit an image of {width}x{height} pixels"
            ),
            Self::PathEscapes { path } => {
                write!(f, "path \"{path}\" leaves the document's directory")
            }
            Self::UnsupportedRotation { degrees } => write!(
                f,
                "a collision shape rotated {degrees} degrees is not a whole number of quarter turns"
            ),
            Self::DuplicateObjectId { id } => write!(f, "object id {id} is used twice"),
            Self::UnknownLevel => f.write_str("the project has no such level"),
            Self::UnknownDefinition { uid } => write!(f, "no definition has uid {uid}"),
            Self::UnknownIntGridValue { value } => {
                write!(f, "integer grid value {value} is not defined by its layer")
            }
            Self::UnalignedTile { x, y } => {
                write!(f, "tile at pixel ({x}, {y}) is not on the layer's grid")
            }
            Self::GridSizeMismatch { expected, found } => write!(
                f,
                "layer grid size {found} differs from the map's {expected}"
            ),
            Self::InvalidOption { name } => write!(f, "import option {name} is out of range"),
            Self::Polygon(e) => write!(f, "collision polygon refused: {e}"),
            Self::Grid(e) => write!(f, "grid refused: {e}"),
            Self::TileSet(e) => write!(f, "tile set refused: {e}"),
            Self::Map(e) => write!(f, "map refused: {e}"),
        }
    }
}
