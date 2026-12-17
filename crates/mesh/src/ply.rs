//! The PLY reader: an ASCII header describing a body that may not be.
//!
//! # The format
//!
//! A PLY file opens with a header that is always ASCII, however the body
//! is written:
//!
//! ```text
//! ply
//! format ascii 1.0
//! comment made by something
//! element vertex 8
//! property float x
//! property float y
//! property float z
//! element face 12
//! property list uchar int vertex_indices
//! end_header
//! ```
//!
//! Then the elements, in the order the header declared them, each with
//! the properties the header gave it. **The header is a schema and the
//! body is rows against it**, which is what makes PLY worth reading: a
//! file describes its own layout, so a reader that follows the header
//! reads files nobody anticipated.
//!
//! It is also what makes PLY worth being careful about. The header is
//! attacker-controlled arithmetic: a count, a property list and a type
//! width multiply into an offset, and a reader that trusts the product
//! reads wherever the file asks it to.
//!
//! # What this reader takes and leaves
//!
//! It reads the `vertex` element's `x`, `y` and `z`, and the `face`
//! element's index list. **Everything else in the file is skipped by
//! width rather than parsed**, which is the whole benefit of the header
//! being a schema: colours, confidence values, texture coordinates and
//! elements this reader has never heard of cost their own size in bytes
//! and nothing else.
//!
//! Normals are not read even where a file has them, and that is a
//! decision rather than an omission: PLY stores them per vertex, and
//! [`Mesh`] carries one per triangle because that is what the formats
//! reaching it so far provide. Reading them would mean choosing which
//! of a triangle's three to keep.
//!
//! # What it will not do
//!
//! **Triangulate anything but a fan.** A face with more than three
//! corners becomes triangles `(0, i, i+1)`, which is correct for a
//! convex polygon and wrong for a concave one. Real PLY files are
//! overwhelmingly triangles and quads from a subdivision surface, both
//! convex; a general tessellation needs an ear-clipping pass and a
//! decision about what to do with a self-intersecting face, which is
//! more than a reader should decide alone.
//!
//! [`Mesh`]: crate::Mesh

use crate::Mesh;
use crate::data::MeshData;
use crate::error::{MeshError, quoted};
use crate::ops::{SoupOptions, UpAxis};
use crate::refuse_over_ceiling;

/// How the body after the header is written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Encoding {
    Ascii,
    BinaryLittle,
    BinaryBig,
}

/// A scalar type a property can have, and the width it occupies.
///
/// **The names are doubled because the format doubles them.** PLY's own
/// specification uses `float`/`float32`, `uchar`/`uint8` and so on
/// interchangeably, and real files use both spellings, sometimes in the
/// same header.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scalar {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl Scalar {
    fn parse(word: &str) -> Option<Self> {
        Some(match word {
            "char" | "int8" => Self::I8,
            "uchar" | "uint8" => Self::U8,
            "short" | "int16" => Self::I16,
            "ushort" | "uint16" => Self::U16,
            "int" | "int32" => Self::I32,
            "uint" | "uint32" => Self::U32,
            "float" | "float32" => Self::F32,
            "double" | "float64" => Self::F64,
            // A type this reader does not know is refused rather than
            // guessed at: guessing its width would misalign every
            // property after it in a binary body.
            _ => return None,
        })
    }

    fn width(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }
}

/// One property of one element: either a scalar or a counted list.
#[derive(Clone)]
struct Property {
    name: String,
    kind: PropertyKind,
}

#[derive(Clone, Copy)]
enum PropertyKind {
    Scalar(Scalar),
    /// A list, whose length is read as `count` and whose entries are
    /// `item`.
    List {
        count: Scalar,
        item: Scalar,
    },
}

/// One element: a name, how many rows of it there are, and its schema.
struct Element {
    name: String,
    count: u64,
    properties: Vec<Property>,
}

impl Element {
    /// The fewest bytes one row of this element can occupy.
    ///
    /// **The number that makes a row count checkable.** A count is the
    /// third attacker-controlled number in a PLY header, after the
    /// element and property counts, and it was the one with no ceiling
    /// — so a header could declare eighteen quintillion rows of an
    /// element carrying no properties, each row consuming nothing, and
    /// the reader would spin forever on a two-hundred-byte file. A row
    /// cannot be narrower than this, so a count multiplied by it and
    /// compared against the bytes actually present refuses that file
    /// before a single row is read.
    ///
    /// **Zero is the answer that matters.** An element with no
    /// properties has a row width of nothing, so the bound below says
    /// the body can supply no rows of it, and any count at all is
    /// refused. That is the case that hung.
    ///
    /// In a binary body a scalar occupies its declared width and a list
    /// occupies at least its count field. In a text body every property
    /// needs at least one character, so the property count is the floor.
    fn least_row_bytes(&self, binary: bool) -> usize {
        if !binary {
            return self.properties.len();
        }
        self.properties
            .iter()
            .map(|property| match property.kind {
                PropertyKind::Scalar(scalar) => scalar.width(),
                PropertyKind::List { count, .. } => count.width(),
            })
            .sum()
    }
}

/// Refuse an element declaring more rows than the bytes could hold.
///
/// This is the pack reader's rule applied one level in: **a count is
/// reported by the file and believed by nobody**, and the bytes the
/// caller already holds are what bound it. It is also the only thing
/// standing between this reader and a header that asks it to run
/// forever.
fn refuse_impossible_count(element: &Element, body: usize, binary: bool) -> Result<(), MeshError> {
    let least = element.least_row_bytes(binary);
    // `None` when a row is zero bytes wide, which is the element that
    // hung: no quantity of nothing is supplied by any body, so it
    // reads as a capacity of zero and every count is refused.
    let could_supply = body.checked_div(least).unwrap_or(0);
    if element.count > could_supply as u64 {
        return Err(MeshError::CountMismatch {
            declared: element.count.saturating_mul(least as u64),
            actual: body,
            count: u32::try_from(element.count).unwrap_or(u32::MAX),
        });
    }
    Ok(())
}

/// The most elements, properties or list entries a header may declare.
///
/// **A header is a schema an attacker writes.** Without a ceiling, a
/// twenty-byte header can declare four billion properties and a reader
/// that reserved for them is out of memory before it has read a row.
/// The bound is generous against real files — the largest PLY schemas in
/// the wild run to a few dozen properties — and stingy against a file
/// whose only purpose is to be large.
const MAX_SCHEMA: usize = 1024;

/// The most corners a single face may name.
///
/// Same reasoning one level down: a face's corner count is read from the
/// body, so it is also attacker-controlled, and a fan over four billion
/// corners is four billion triangles from one row.
const MAX_FACE_CORNERS: u16 = 1024;

/// Read a PLY file.
///
/// # Errors
///
/// Every way the bytes can fail to be a PLY this reader can use, by
/// name — see [`MeshError`]. A file that reads has at least one
/// triangle, a position count that is a multiple of three, and no
/// coordinate that is not a finite number.
pub fn read(bytes: &[u8]) -> Result<Mesh, MeshError> {
    let (elements, encoding, body_at) = header(bytes)?;
    let body = bytes.get(body_at..).unwrap_or(&[]);
    let rows = read_rows(&elements, encoding, body, &[])?;
    assemble(&rows.vertices, &rows.faces)
}

/// What a body holds once its rows are read.
struct Rows {
    /// One position per vertex row.
    vertices: Vec<[f32; 3]>,
    /// The other scalar columns a caller asked to keep, row after row.
    kept: Vec<f32>,
    /// The index list of each face row.
    faces: Vec<Vec<u64>>,
}

/// Read a body in whichever encoding the header named, keeping the
/// scalar columns of the vertex element that `keep` lists.
fn read_rows(
    elements: &[Element],
    encoding: Encoding,
    body: &[u8],
    keep: &[usize],
) -> Result<Rows, MeshError> {
    match encoding {
        Encoding::Ascii => ascii_body(elements, body, keep),
        Encoding::BinaryLittle => binary_body(elements, body, false, keep),
        Encoding::BinaryBig => binary_body(elements, body, true, keep),
    }
}

/// The kept columns of one vertex row, narrowed to the record's width.
/// A value that is not finite becomes zero: these are shading values,
/// and each has a fallback a mesh can be drawn with.
fn keep_columns(row: &[f64], keep: &[usize], kept: &mut Vec<f32>) {
    for &column in keep {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "narrowing to the record's width is the conversion, and the result is checked on the next line"
        )]
        let value = row.get(column).copied().unwrap_or(0.0) as f32;
        kept.push(if value.is_finite() { value } else { 0.0 });
    }
}

/// Where the optional per-vertex streams sit in a vertex element.
#[derive(Default)]
struct Streams {
    /// Scalar columns to keep, in the order the fields below index.
    keep: Vec<usize>,
    /// Offset in a kept row of `nx ny nz`.
    normal: Option<usize>,
    /// Offset in a kept row of the two texture coordinates.
    texcoord: Option<usize>,
    /// Offset in a kept row of `red green blue`, how many channels
    /// follow it, and what the largest stored value means.
    color: Option<(usize, usize, f32)>,
}

impl Streams {
    fn locate(element: &Element) -> Self {
        // Numbered over scalars only, exactly as the coordinates are.
        let scalars: Vec<(&str, Scalar)> = element
            .properties
            .iter()
            .filter_map(|property| match property.kind {
                PropertyKind::Scalar(scalar) => Some((property.name.as_str(), scalar)),
                PropertyKind::List { .. } => None,
            })
            .collect();
        let find = |name: &str| scalars.iter().position(|(found, _)| *found == name);
        let all = |names: &[&str]| {
            names
                .iter()
                .map(|name| find(name))
                .collect::<Option<Vec<_>>>()
        };

        let mut streams = Self::default();
        if let Some(columns) = all(&["nx", "ny", "nz"]) {
            streams.normal = Some(streams.keep.len());
            streams.keep.extend(columns);
        }
        // Three spellings of the same two numbers are in circulation.
        let texcoord = all(&["s", "t"])
            .or_else(|| all(&["u", "v"]))
            .or_else(|| all(&["texture_u", "texture_v"]));
        if let Some(columns) = texcoord {
            streams.texcoord = Some(streams.keep.len());
            streams.keep.extend(columns);
        }
        if let Some(mut columns) = all(&["red", "green", "blue"]) {
            // An integer colour is a fraction of its type's range.
            let full = match scalars[columns[0]].1 {
                Scalar::U8 => 255.0,
                Scalar::U16 => 65535.0,
                _ => 1.0,
            };
            columns.extend(find("alpha"));
            streams.color = Some((streams.keep.len(), columns.len(), full));
            streams.keep.extend(columns);
        }
        streams
    }
}

/// Read a PLY file into an indexed mesh, with the normals, texture
/// coordinates and colours its vertices carry.
///
/// PLY is indexed already, so vertices are kept as the file has them
/// rather than split and welded. Per-vertex `nx ny nz` become normals;
/// `s t`, `u v` or `texture_u texture_v` become the first texture
/// coordinate set, flipped vertically to a top-left origin; `red green
/// blue` and `alpha` become linear colours, eight- and sixteen-bit ones
/// being decoded from sRGB. A file with no normals gets smooth ones.
///
/// # Errors
///
/// A [`MeshError`], exactly as [`read`] gives.
pub fn read_mesh_data(bytes: &[u8]) -> Result<MeshData, MeshError> {
    read_mesh_data_with(
        bytes,
        &SoupOptions {
            flip_v: true,
            ..SoupOptions::default()
        },
    )
}

/// Read a PLY file into an indexed mesh with stated conversion options.
///
/// See [`read_mesh_data`] for what is read.
///
/// # Errors
///
/// A [`MeshError`], exactly as [`read`] gives.
pub fn read_mesh_data_with(bytes: &[u8], options: &SoupOptions) -> Result<MeshData, MeshError> {
    let (elements, encoding, body_at) = header(bytes)?;
    let body = bytes.get(body_at..).unwrap_or(&[]);
    let (vertex_at, _) = geometry_elements(&elements)?;
    let streams = Streams::locate(&elements[vertex_at]);
    let rows = read_rows(&elements, encoding, body, &streams.keep)?;

    let turn = |v: [f32; 3]| match options.up {
        UpAxis::Y => v,
        UpAxis::Z => [v[0], v[2], -v[1]],
    };
    let stride = streams.keep.len();
    let count = rows.vertices.len();
    let kept =
        |vertex: usize, at: usize| rows.kept.get(vertex * stride + at).copied().unwrap_or(0.0);
    let mut mesh = MeshData {
        positions: rows
            .vertices
            .iter()
            .map(|&p| turn(p).map(|value| value * crate::ops::unit_scale(options.scale)))
            .collect(),
        ..MeshData::default()
    };
    if let Some(at) = streams.normal {
        mesh.normals = (0..count)
            .map(|v| {
                let stated = turn([kept(v, at), kept(v, at + 1), kept(v, at + 2)]);
                crate::ops::unit_or(stated, [0.0, 1.0, 0.0])
            })
            .collect();
    }
    if let Some(at) = streams.texcoord {
        mesh.uv0 = (0..count)
            .map(|v| {
                let (u, t) = (kept(v, at), kept(v, at + 1));
                [u, if options.flip_v { 1.0 - t } else { t }]
            })
            .collect();
    }
    if let Some((at, channels, full)) = streams.color {
        // Colours stored as integers are authored for display.
        let decode = |value: f32| {
            let fraction = (value / full).clamp(0.0, 1.0);
            if full > 1.0 {
                crate::import::srgb_to_linear(fraction)
            } else {
                fraction
            }
        };
        mesh.colors = (0..count)
            .map(|v| {
                let alpha = if channels > 3 {
                    (kept(v, at + 3) / full).clamp(0.0, 1.0)
                } else {
                    1.0
                };
                [
                    decode(kept(v, at)),
                    decode(kept(v, at + 1)),
                    decode(kept(v, at + 2)),
                    alpha,
                ]
            })
            .collect();
    }

    for (number, corners) in rows.faces.iter().enumerate() {
        let face = u32::try_from(number).unwrap_or(u32::MAX);
        if corners.len() < 3 {
            return Err(MeshError::NotAFace {
                face,
                corners: corners.len(),
            });
        }
        let mut named = Vec::with_capacity(corners.len());
        for &corner in corners {
            match u32::try_from(corner) {
                Ok(index) if (index as usize) < count => named.push(index),
                _ => {
                    return Err(MeshError::IndexOutOfRange {
                        index: i64::try_from(corner).unwrap_or(i64::MAX),
                        count,
                        face,
                    });
                }
            }
        }
        refuse_over_ceiling(mesh.indices.len(), (named.len() - 2) * 3)?;
        for step in 1..named.len() - 1 {
            mesh.indices
                .extend([named[0], named[step], named[step + 1]]);
        }
    }
    if mesh.indices.is_empty() {
        return Err(MeshError::NoGeometry);
    }
    if mesh.normals.is_empty() {
        mesh.compute_normals(options.normals);
    }
    if options.tangents {
        mesh.compute_tangents();
    }
    Ok(mesh)
}

/// Whether these bytes open the way a PLY does.
///
/// How far past the magic word a line ending may be and the word still
/// be a magic word.
///
/// The magic is a line holding `ply` and nothing else, so what follows is
/// at most a carriage return and whatever trailing spaces an exporter
/// left. Sixteen bytes is generous for that and short enough that a file
/// which is not a PLY is declined without being scanned.
const AFTER_THE_MAGIC: usize = 16;

/// The magic word and nothing more. PLY has one, which is what lets this
/// reader say "not a PLY" where the STL reader cannot.
///
/// **The word has to be the whole word.** This asked only whether the
/// file *starts with* `ply`, and `ply` is an English prefix: a binary STL
/// whose eighty-byte header opens "plywood panel" was handed to this
/// reader, which refused it for having no `end_header`, so the tool
/// reported a PLY refusal about a file that was never a PLY.
///
/// **The rest of this module was already stricter.** `read` tokenises the
/// line and matches the whole word, and `header_end` requires
/// `end_header` to both open a line and close one. Only this function
/// took a prefix for a magic, which made the detector and the reader
/// disagree about the same bytes — the one thing a detector must not do,
/// because every refusal downstream is then answering a question about
/// the wrong format.
#[must_use]
pub fn looks_like(bytes: &[u8]) -> bool {
    let mut cursor = bytes;
    while cursor.first().is_some_and(u8::is_ascii_whitespace) {
        cursor = cursor.get(1..).unwrap_or(&[]);
    }
    let Some(rest) = cursor.strip_prefix(b"ply") else {
        return false;
    };

    // Bounded deliberately: without the window, a file that is not a PLY
    // and holds no line ending at all is scanned to its end to decide
    // that it is not a PLY.
    let window = rest.get(..AFTER_THE_MAGIC).unwrap_or(rest);
    match window.iter().position(|byte| *byte == b'\n') {
        // Whatever sits between the word and the line ending has to be
        // nothing: a carriage return, or spaces, or neither.
        Some(end) => window[..end].iter().all(u8::is_ascii_whitespace),
        // No line ending within reach. Only a file that ends right after
        // the word can still be one, and it has no header, so the reader
        // says so by name rather than the detector guessing.
        None => window.is_empty(),
    }
}

/// Read the header, returning the schema, the encoding, and where the
/// body starts.
fn header(bytes: &[u8]) -> Result<(Vec<Element>, Encoding, usize), MeshError> {
    // The header is ASCII by definition, so it is found by searching the
    // bytes rather than by decoding the file: a body full of binary
    // floats is not text, and decoding the whole file to find where the
    // text stops would refuse every binary PLY there is.
    // **The magic is asked first, and it used to be asked last.**
    //
    // `end_header` was searched for before anything established that
    // these bytes were a PLY at all, so a file of another format was
    // told its terminator was missing — a claim about a truncated PLY,
    // made about a file that was never one. Worse, a genuinely truncated
    // PLY produced the identical refusal, so two different faults were
    // one message.
    if !looks_like(bytes) {
        return Err(MeshError::NotThisFormat { expected: "ply" });
    }

    let end = header_end(bytes).ok_or(MeshError::ExpectedKeyword {
        expected: "end_header",
        found: String::new(),
        line: 1,
    })?;
    let after = bytes
        .get(end + b"end_header".len()..)
        .unwrap_or(&[])
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(bytes.len(), |at| end + b"end_header".len() + at + 1);

    let text = core::str::from_utf8(bytes.get(..end).unwrap_or(&[])).map_err(|_| {
        MeshError::ExpectedKeyword {
            expected: "ply",
            found: String::new(),
            line: 1,
        }
    })?;

    let (elements, encoding) = parse_schema(text)?;
    Ok((elements, encoding, after))
}

/// Turn the header's text into a schema and an encoding.
///
/// Split from locating the header because they are two jobs: one is
/// about where the text stops in a file that may not be text at all, and
/// this one is about what the text says.
fn parse_schema(text: &str) -> Result<(Vec<Element>, Encoding), MeshError> {
    let mut encoding = None;
    let mut elements: Vec<Element> = Vec::new();

    for (number, source) in text.lines().enumerate() {
        // One-based, as an editor counts, and carried into every refusal
        // this loop can make.
        let line = u32::try_from(number + 1).unwrap_or(u32::MAX);
        let mut words = source.split_ascii_whitespace();
        let Some(keyword) = words.next() else {
            continue;
        };
        match keyword {
            // **Three keywords that contribute nothing to the schema,
            // and one body between them.** The magic word is here
            // because `looks_like` has already established it above:
            // the loop meets it again on line 1 with nothing left to do.
            // The other two carry free text to the end of their line,
            // which is by definition not schema.
            "ply" | "comment" | "obj_info" => {}
            "format" => {
                let word = words.next().unwrap_or("");
                encoding = Some(match word {
                    "ascii" => Encoding::Ascii,
                    "binary_little_endian" => Encoding::BinaryLittle,
                    "binary_big_endian" => Encoding::BinaryBig,
                    other => {
                        return Err(MeshError::ExpectedKeyword {
                            expected: "ascii, binary_little_endian or binary_big_endian",
                            found: quoted(other),
                            line,
                        });
                    }
                });
                // The version is read and checked rather than ignored:
                // every PLY in existence is 1.0, and a file claiming
                // otherwise is describing a format this reader has not
                // been written against.
                let version = words.next().unwrap_or("");
                if version != "1.0" {
                    return Err(MeshError::ExpectedKeyword {
                        expected: "1.0",
                        found: quoted(version),
                        line,
                    });
                }
            }
            "element" => {
                let name = words.next().unwrap_or("");
                let count = number_word(words.next().unwrap_or(""), line)?;
                if elements.len() >= MAX_SCHEMA {
                    return Err(MeshError::TooLarge {
                        field: "element count",
                        value: elements.len() as u64 + 1,
                    });
                }
                elements.push(Element {
                    name: name.to_owned(),
                    count,
                    properties: Vec::new(),
                });
            }
            "property" => {
                let Some(element) = elements.last_mut() else {
                    return Err(MeshError::ExpectedKeyword {
                        expected: "element",
                        found: "property".to_owned(),
                        line,
                    });
                };
                if element.properties.len() >= MAX_SCHEMA {
                    return Err(MeshError::TooLarge {
                        field: "property count",
                        value: element.properties.len() as u64 + 1,
                    });
                }
                let first = words.next().unwrap_or("");
                let kind = if first == "list" {
                    let count = scalar_word(words.next().unwrap_or(""), line)?;
                    let item = scalar_word(words.next().unwrap_or(""), line)?;
                    PropertyKind::List { count, item }
                } else {
                    PropertyKind::Scalar(scalar_word(first, line)?)
                };
                element.properties.push(Property {
                    name: words.next().unwrap_or("").to_owned(),
                    kind,
                });
            }
            other => {
                return Err(MeshError::ExpectedKeyword {
                    expected: "ply, format, comment, element, property or end_header",
                    found: quoted(other),
                    line,
                });
            }
        }
    }

    let encoding = encoding.ok_or(MeshError::ExpectedKeyword {
        expected: "format",
        found: String::new(),
        line: 1,
    })?;
    Ok((elements, encoding))
}

/// Where the header's terminator begins.
///
/// **A keyword, not a substring.** This matched `end_header` anywhere in
/// the bytes, so a legal file carrying `comment written by the
/// end_header exporter` had its header cut off at the comment and was
/// then refused for lacking the schema that followed it. Exporters write
/// tool names and paths into comments, which is what comments are for.
///
/// A terminator sits alone on its line, so it has to start one and be
/// followed by the end of one.
fn header_end(bytes: &[u8]) -> Option<usize> {
    const KEYWORD: &[u8] = b"end_header";
    let mut at = 0;
    while let Some(found) = bytes.get(at..).and_then(|rest| {
        rest.windows(KEYWORD.len())
            .position(|window| window == KEYWORD)
    }) {
        let start = at + found;
        let opens_a_line = start == 0 || bytes.get(start - 1) == Some(&b'\n');
        let closes_one = bytes
            .get(start + KEYWORD.len())
            .is_none_or(u8::is_ascii_whitespace);
        if opens_a_line && closes_one {
            return Some(start);
        }
        at = start + 1;
    }
    None
}

fn scalar_word(word: &str, line: u32) -> Result<Scalar, MeshError> {
    Scalar::parse(word).ok_or_else(|| MeshError::ExpectedKeyword {
        expected: "a property type",
        found: quoted(word),
        line,
    })
}

fn number_word(word: &str, line: u32) -> Result<u64, MeshError> {
    word.parse::<u64>().map_err(|_| MeshError::NotANumber {
        found: quoted(word),
        line,
    })
}

/// Where the `x`, `y` and `z` properties sit in an element's schema.
struct Coordinates {
    at: [usize; 3],
}

impl Coordinates {
    /// Locate them, or say which one is missing.
    ///
    /// **By name and not by position.** A schema is allowed to put its
    /// coordinates anywhere and to interleave anything between them, and
    /// files from scanners routinely do — `x y z nx ny nz red green
    /// blue` is ordinary, and so is `x y z confidence intensity`.
    ///
    /// **Counted over scalars only, because that is what a row holds.**
    /// A list is consumed and — except the face element's — discarded, so
    /// it never reaches the row. Numbering these by their position in
    /// the schema instead meant a list declared before `x` shifted every
    /// coordinate after it, and the reader returned a neighbouring
    /// column as the position: `Ok`, with geometry the file does not
    /// describe, which is the worst of the three answers a reader can
    /// give. It only surfaced when enough trailing scalars existed to
    /// absorb the shift; otherwise it ran off the end and refused,
    /// which is how the comment claiming "the fallback is a refusal
    /// rather than a wrong coordinate" came to be written.
    fn locate(element: &Element) -> Result<Self, MeshError> {
        let mut at = [usize::MAX; 3];
        let mut scalars = 0usize;
        for property in &element.properties {
            // A coordinate is one number, so a list named `x` is not
            // one. Leaving it unmatched refuses the file below rather
            // than reading its first entry as a position.
            if !matches!(property.kind, PropertyKind::Scalar(_)) {
                continue;
            }
            let slot = match property.name.as_str() {
                "x" => Some(0),
                "y" => Some(1),
                "z" => Some(2),
                _ => None,
            };
            // The first wins: a schema naming `x` twice is describing
            // something this reader has no way to choose between, and
            // taking the earlier is at least deterministic.
            if let Some(slot) = slot
                && at[slot] == usize::MAX
            {
                at[slot] = scalars;
            }
            scalars += 1;
        }
        for (slot, wanted) in ["x", "y", "z"].into_iter().enumerate() {
            if at[slot] == usize::MAX {
                return Err(MeshError::Unsupported { wanted });
            }
        }
        Ok(Self { at })
    }
}

/// Which element is the vertices and which the faces.
fn geometry_elements(elements: &[Element]) -> Result<(usize, usize), MeshError> {
    let vertex = elements
        .iter()
        .position(|element| element.name == "vertex")
        .ok_or(MeshError::Unsupported { wanted: "vertex" })?;
    // `vertex_indices` is the spelling the specification uses and
    // `vertex_index` is the one half the tools in the world write, so a
    // face element is found by its own name rather than by its property.
    let face = elements
        .iter()
        .position(|element| element.name == "face")
        .ok_or(MeshError::Unsupported { wanted: "face" })?;
    Ok((vertex, face))
}

/// The index list of a face element, located by name.
fn face_list(element: &Element) -> Result<usize, MeshError> {
    element
        .properties
        .iter()
        .position(|property| {
            matches!(property.kind, PropertyKind::List { .. })
                && (property.name == "vertex_indices" || property.name == "vertex_index")
        })
        .ok_or(MeshError::Unsupported {
            wanted: "vertex_indices",
        })
}

/// Turn vertices and faces into triangles.
///
/// The one place the two halves meet, so the index check that separates
/// a mesh from a read past the end lives here rather than in each
/// encoding's reader.
fn assemble(vertices: &[[f32; 3]], faces: &[Vec<u64>]) -> Result<Mesh, MeshError> {
    let mut positions = Vec::new();
    for (number, corners) in faces.iter().enumerate() {
        let face = u32::try_from(number).unwrap_or(u32::MAX);
        if corners.len() < 3 {
            return Err(MeshError::NotAFace {
                face,
                corners: corners.len(),
            });
        }
        for corner in corners {
            let at = usize::try_from(*corner).unwrap_or(usize::MAX);
            if at >= vertices.len() {
                return Err(MeshError::IndexOutOfRange {
                    // PLY's indices are unsigned; the refusal is shared
                    // with a format whose are not, and every value this
                    // reader can produce fits.
                    index: i64::try_from(*corner).unwrap_or(i64::MAX),
                    count: vertices.len(),
                    face,
                });
            }
        }
        // Checked as the fan emits rather than after it, so the refusal
        // arrives before the memory does — which is the difference
        // between a policy ceiling and a representation limit.
        let fanned = (corners.len() - 2) * 3;
        refuse_over_ceiling(positions.len(), fanned)?;
        // A fan from the first corner. Correct for a convex polygon,
        // which is what a triangle and a quad from a subdivision surface
        // both are; see this module's own documentation for why nothing
        // more general is attempted here.
        for step in 1..corners.len() - 1 {
            for corner in [corners[0], corners[step], corners[step + 1]] {
                let at = usize::try_from(corner).unwrap_or(usize::MAX);
                positions.push(*vertices.get(at).unwrap_or(&[0.0; 3]));
            }
        }
    }
    if positions.is_empty() {
        return Err(MeshError::NoGeometry);
    }
    Ok(Mesh {
        positions,
        // PLY stores normals per vertex where it stores them at all, so
        // there is no face normal here to report: choosing which of a
        // triangle's three to keep would be a decision about a model
        // rather than about a file.
        face_normals: Vec::new(),
        // `corner_normals` is where a per-vertex stream belongs and this
        // reader does not yet fill it. The schema is already parsed, so
        // what is missing is reading `nx`/`ny`/`nz` beside the
        // coordinates and emitting one per corner through the fan.
        ..Mesh::default()
    })
}

/// Read an ASCII body: whitespace-separated numbers, in schema order.
fn ascii_body(elements: &[Element], body: &[u8], keep: &[usize]) -> Result<Rows, MeshError> {
    let (vertex_at, face_at) = geometry_elements(elements)?;
    let coordinates = Coordinates::locate(&elements[vertex_at])?;
    let list_at = face_list(&elements[face_at])?;

    let text = core::str::from_utf8(body).map_err(|_| MeshError::ExpectedKeyword {
        expected: "an ascii body",
        found: String::new(),
        line: 1,
    })?;
    let mut words = text.split_ascii_whitespace();
    let mut vertices = Vec::new();
    let mut kept = Vec::new();
    let mut faces = Vec::new();

    // The elements are read in the order the header declared them,
    // because that is the order the body is written in. An element this
    // reader has no use for is still read: its rows have to be consumed
    // to reach the ones that follow.
    for (index, element) in elements.iter().enumerate() {
        refuse_impossible_count(element, body.len(), false)?;
        for _ in 0..element.count {
            let mut row: Vec<f64> = Vec::new();
            let mut list: Vec<u64> = Vec::new();
            for (slot, property) in element.properties.iter().enumerate() {
                match property.kind {
                    PropertyKind::Scalar(_) => {
                        let word = words.next().ok_or(MeshError::NoGeometry)?;
                        row.push(word.parse::<f64>().map_err(|_| MeshError::NotANumber {
                            found: quoted(word),
                            line: 0,
                        })?);
                    }
                    PropertyKind::List { .. } => {
                        let word = words.next().ok_or(MeshError::NoGeometry)?;
                        let count = word.parse::<usize>().map_err(|_| MeshError::NotANumber {
                            found: quoted(word),
                            line: 0,
                        })?;
                        if count > usize::from(MAX_FACE_CORNERS) {
                            return Err(MeshError::TooLarge {
                                field: "face corner count",
                                value: count as u64,
                            });
                        }
                        let mut entries = Vec::with_capacity(count);
                        for _ in 0..count {
                            let word = words.next().ok_or(MeshError::NoGeometry)?;
                            entries.push(word.parse::<u64>().map_err(|_| {
                                MeshError::NotANumber {
                                    found: quoted(word),
                                    line: 0,
                                }
                            })?);
                        }
                        if index == face_at && slot == list_at {
                            list = entries;
                        }
                    }
                }
            }
            if index == vertex_at {
                vertices.push(read_position(&row, &coordinates, vertices.len())?);
                keep_columns(&row, keep, &mut kept);
            } else if index == face_at {
                faces.push(list);
            }
        }
    }
    Ok(Rows {
        vertices,
        kept,
        faces,
    })
}

/// The three coordinates out of one row, checked for being numbers a
/// bounding box can hold.
fn read_position(
    row: &[f64],
    coordinates: &Coordinates,
    index: usize,
) -> Result<[f32; 3], MeshError> {
    let index = u32::try_from(index).unwrap_or(u32::MAX);
    let mut out = [0.0f32; 3];
    for (slot, value) in out.iter_mut().enumerate() {
        // A scalar property sits at its own index only because lists are
        // not counted into `row`. A vertex element carrying a list would
        // break that; no such file exists, and the fallback is a refusal
        // rather than a wrong coordinate.
        let found = row
            .get(coordinates.at[slot])
            .copied()
            .ok_or(MeshError::NotFinite {
                field: "position",
                index,
            })?;
        // Narrowed once, here, so the finite check below is on the value
        // that actually reaches a caller rather than on a wider one that
        // survived it. A PLY may store f64 and the record holds f32.
        #[expect(
            clippy::cast_possible_truncation,
            reason = "narrowing to the record's width IS the conversion, and what it produces is checked for being finite on the next line"
        )]
        let narrowed = found as f32;
        if !narrowed.is_finite() {
            return Err(MeshError::NotFinite {
                field: "position",
                index,
            });
        }
        *value = narrowed;
    }
    Ok(out)
}

/// Read a binary body, little- or big-endian.
///
/// **Every offset is bounds-checked as it is taken, never computed
/// ahead.** A header declares counts, widths and list lengths, all of
/// which an attacker writes, and their product is exactly the number a
/// reader must not trust. The cursor here only ever moves forward by a
/// width it has just confirmed is there.
fn binary_body(
    elements: &[Element],
    body: &[u8],
    big: bool,
    keep: &[usize],
) -> Result<Rows, MeshError> {
    let (vertex_at, face_at) = geometry_elements(elements)?;
    let coordinates = Coordinates::locate(&elements[vertex_at])?;
    let list_at = face_list(&elements[face_at])?;

    let mut cursor = Cursor { bytes: body, at: 0 };
    let mut vertices = Vec::new();
    let mut kept = Vec::new();
    let mut faces = Vec::new();

    for (index, element) in elements.iter().enumerate() {
        refuse_impossible_count(element, body.len(), true)?;
        for _ in 0..element.count {
            let mut row: Vec<f64> = Vec::new();
            let mut list: Vec<u64> = Vec::new();
            for (slot, property) in element.properties.iter().enumerate() {
                match property.kind {
                    PropertyKind::Scalar(scalar) => row.push(cursor.scalar(scalar, big)?),
                    PropertyKind::List { count, item } => {
                        let declared = cursor.scalar(count, big)?;
                        // A negative length and an enormous one are the
                        // same refusal: neither is a number of corners.
                        // `f64::from` a `u16` is exact, so the bound
                        // itself needs no conversion to get wrong.
                        if !(0.0..=f64::from(MAX_FACE_CORNERS)).contains(&declared) {
                            #[expect(
                                clippy::cast_possible_truncation,
                                clippy::cast_sign_loss,
                                reason = "clamped into a u32 range on this line, so the conversion is exact; the number is being reported back to a caller, never used to size anything"
                            )]
                            let reported = declared.clamp(0.0, f64::from(u32::MAX)) as u64;
                            return Err(MeshError::TooLarge {
                                field: "face corner count",
                                value: reported,
                            });
                        }
                        #[expect(
                            clippy::cast_possible_truncation,
                            clippy::cast_sign_loss,
                            reason = "the range check on the line above is what makes this exact: the value is between zero and the corner ceiling"
                        )]
                        let corners = declared as usize;
                        let mut entries =
                            Vec::with_capacity(corners.min(usize::from(MAX_FACE_CORNERS)));
                        for _ in 0..corners {
                            let entry = cursor.scalar(item, big)?;
                            // **Refused, not coerced.** This was
                            // `entry.max(0.0) as u64`, and the reason
                            // beside it said an index out of range is
                            // caught against the vertex count later. It
                            // is not: `max` had already turned a
                            // negative index into vertex zero, and
                            // `NaN.max(0.0)` is `0.0`, so a file naming
                            // vertex -1 or vertex NaN got vertex zero
                            // and a caller got geometry the file does
                            // not describe. A fractional index was
                            // truncated the same way, silently.
                            if !entry.is_finite() || entry < 0.0 || entry.fract() != 0.0 {
                                return Err(MeshError::NotANumber {
                                    found: quoted(&entry.to_string()),
                                    line: 0,
                                });
                            }
                            #[expect(
                                clippy::cast_possible_truncation,
                                clippy::cast_sign_loss,
                                reason = "the check above admits only a non-negative whole number, and one of that shape converts exactly; whether it names a vertex that exists is `assemble`'s question"
                            )]
                            let index = entry as u64;
                            entries.push(index);
                        }
                        if index == face_at && slot == list_at {
                            list = entries;
                        }
                    }
                }
            }
            if index == vertex_at {
                vertices.push(read_position(&row, &coordinates, vertices.len())?);
                keep_columns(&row, keep, &mut kept);
            } else if index == face_at {
                faces.push(list);
            }
        }
    }
    Ok(Rows {
        vertices,
        kept,
        faces,
    })
}

/// A forward-only cursor over the body, which never reads past its end.
struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl Cursor<'_> {
    /// One scalar, widened to `f64` so every type takes one path.
    ///
    /// **A widening, not a conversion.** The widest integer here is
    /// thirty-two bits and an `f64` carries fifty-three of mantissa, so
    /// every value of every type above survives exactly. Nothing is lost
    /// on the way in, which is what lets one function serve eight types
    /// without eight code paths to get wrong.
    fn scalar(&mut self, scalar: Scalar, big: bool) -> Result<f64, MeshError> {
        let width = scalar.width();
        let end = self.at.checked_add(width).ok_or(MeshError::CountMismatch {
            declared: u64::MAX,
            actual: self.bytes.len(),
            count: 0,
        })?;
        let slice = self
            .bytes
            .get(self.at..end)
            .ok_or(MeshError::CountMismatch {
                declared: end as u64,
                actual: self.bytes.len(),
                count: 0,
            })?;
        self.at = end;
        let mut buffer = [0u8; 8];
        buffer[..width].copy_from_slice(slice);
        if big {
            buffer[..width].reverse();
        }
        Ok(match scalar {
            #[expect(
                clippy::cast_possible_wrap,
                reason = "reinterpreting the byte as signed is the point: the schema said this column is a signed eight-bit integer"
            )]
            Scalar::I8 => f64::from(buffer[0] as i8),
            Scalar::U8 => f64::from(buffer[0]),
            Scalar::I16 => f64::from(i16::from_le_bytes([buffer[0], buffer[1]])),
            Scalar::U16 => f64::from(u16::from_le_bytes([buffer[0], buffer[1]])),
            Scalar::I32 => f64::from(i32::from_le_bytes([
                buffer[0], buffer[1], buffer[2], buffer[3],
            ])),
            Scalar::U32 => f64::from(u32::from_le_bytes([
                buffer[0], buffer[1], buffer[2], buffer[3],
            ])),
            Scalar::F32 => f64::from(f32::from_le_bytes([
                buffer[0], buffer[1], buffer[2], buffer[3],
            ])),
            Scalar::F64 => f64::from_le_bytes(buffer),
        })
    }
}
