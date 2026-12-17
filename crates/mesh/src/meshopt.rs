//! Decoder for the streams of the glTF `EXT_meshopt_compression`
//! extension.
//!
//! Asset pipelines compress vertex and index buffers with this scheme
//! because it is small on disk and quick to undo. A buffer view that
//! carries the extension names a compressed stream, how many elements it
//! decodes to and how wide each is; this module turns such a stream back
//! into the bytes the view describes.
//!
//! Written from the bitstream description published with the extension.
//! Three stream kinds exist:
//!
//! * **attributes** — elements are stored in blocks; within a block
//!   each byte position is a separate plane of deltas from the element
//!   before, packed in groups of sixteen at zero, two, four or eight bits
//!   a value. An optional filter then rebuilds unit vectors, quaternions
//!   or floats from the compact integers that were stored.
//! * **triangles** — one code byte a triangle says which recently seen
//!   edge or vertex it reuses, so most triangles cost that one byte.
//! * **indices** — each index is a small signed step from one of two
//!   running values.
//!
//! As everywhere in this crate, every byte string gets an answer: a
//! stream that is cut short, runs long or opens with the wrong header is
//! refused by name, and nothing is read outside the slice that was
//! passed.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    reason = "the triangle codec is one state machine and reads best in one piece; the \
              filters are defined in terms of wrapping integer conversions and float \
              rounding, and the index codec in terms of wrapping 32-bit arithmetic"
)]

/// What kind of stream a compressed buffer view holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Vertex attributes or any other fixed-width records.
    Attributes,
    /// A triangle list's indices.
    Triangles,
    /// Indices that are not a triangle list.
    Indices,
}

/// The transform applied to decoded attribute data.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    /// The decoded bytes are the data.
    #[default]
    None,
    /// Unit vectors stored as octahedral coordinates.
    Octahedral,
    /// Unit quaternions stored as their three smallest components.
    Quaternion,
    /// Floats stored as a 24-bit mantissa and an 8-bit exponent.
    Exponential,
}

/// Why a compressed stream could not be decoded.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshoptError {
    /// The stream does not open with the header its kind requires, or
    /// is a version this decoder does not know.
    Header {
        /// The first byte of the stream, or zero when it is empty.
        found: u8,
    },
    /// The element width is not one the kind or filter allows.
    Stride {
        /// The width that was asked for, in bytes.
        stride: usize,
    },
    /// A triangle stream's index count is not a multiple of three.
    Count {
        /// The count that was asked for.
        count: usize,
    },
    /// The stream ends before the data it promises.
    Truncated,
    /// The stream holds more than the data it promises.
    Trailing,
}

impl core::fmt::Display for MeshoptError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Self::Header { found } => write!(
                f,
                "a compressed stream opens with {found:#04x}, which is not a header this decoder knows"
            ),
            Self::Stride { stride } => write!(
                f,
                "an element width of {stride} bytes is not one this kind of compressed stream allows"
            ),
            Self::Count { count } => {
                write!(f, "{count} indices do not make whole triangles")
            }
            Self::Truncated => f.write_str("a compressed stream ends before the data it promises"),
            Self::Trailing => {
                f.write_str("a compressed stream holds more than the data it promises")
            }
        }
    }
}

impl std::error::Error for MeshoptError {}

/// Decodes a compressed stream into `count * stride` bytes.
///
/// `stride` is the width of one element: any multiple of four up to 256
/// for attributes, and two or four for either index kind. `filter` only
/// applies to attributes.
///
/// # Errors
///
/// A [`MeshoptError`] naming why the stream is not one that decodes to
/// exactly that many elements of that width.
pub fn decode(
    mode: Mode,
    filter: Filter,
    count: usize,
    stride: usize,
    data: &[u8],
) -> Result<Vec<u8>, MeshoptError> {
    match mode {
        Mode::Attributes => {
            let mut out = decode_attributes(count, stride, data)?;
            match filter {
                Filter::None => {}
                Filter::Octahedral => filter_octahedral(&mut out, stride)?,
                Filter::Quaternion => filter_quaternion(&mut out, stride)?,
                Filter::Exponential => filter_exponential(&mut out),
            }
            Ok(out)
        }
        Mode::Triangles => decode_triangles(count, stride, data),
        Mode::Indices => decode_sequence(count, stride, data),
    }
}

/// Values are packed sixteen to a group.
const GROUP: usize = 16;

/// Undoes the zigzag mapping of a signed byte delta.
const fn unzigzag8(value: u8) -> u8 {
    (value >> 1) ^ 0_u8.wrapping_sub(value & 1)
}

/// Decodes one plane of bytes, `out.len()` of them (a multiple of
/// sixteen), from `data` starting at `at`. Returns where the plane ends.
fn decode_plane(data: &[u8], mut at: usize, out: &mut [u8]) -> Result<usize, MeshoptError> {
    let groups = out.len() / GROUP;
    // Two bits a group say how wide its values are.
    let header_len = groups.div_ceil(4);
    let header = data
        .get(at..at + header_len)
        .ok_or(MeshoptError::Truncated)?;
    at += header_len;
    for (index, group) in out.as_chunks_mut::<GROUP>().0.iter_mut().enumerate() {
        let width = (header[index / 4] >> ((index % 4) * 2)) & 3;
        match width {
            0 => group.fill(0),
            1 | 2 => {
                // Values are packed most significant first; one that is
                // all ones is a marker for a whole byte stored after the
                // packed ones.
                let bits = usize::from(width) * 2;
                let per_byte = 8 / bits;
                let packed_len = GROUP / per_byte;
                let marker = (1_u8 << bits) - 1;
                let packed = data
                    .get(at..at + packed_len)
                    .ok_or(MeshoptError::Truncated)?;
                let mut spill = at + packed_len;
                for (slot, value) in group.iter_mut().enumerate() {
                    let shift = 8 - bits * (slot % per_byte + 1);
                    let small = (packed[slot / per_byte] >> shift) & marker;
                    *value = if small == marker {
                        let whole = *data.get(spill).ok_or(MeshoptError::Truncated)?;
                        spill += 1;
                        whole
                    } else {
                        small
                    };
                }
                at = spill;
            }
            _ => {
                let whole = data.get(at..at + GROUP).ok_or(MeshoptError::Truncated)?;
                group.copy_from_slice(whole);
                at += GROUP;
            }
        }
    }
    Ok(at)
}

fn decode_attributes(count: usize, stride: usize, data: &[u8]) -> Result<Vec<u8>, MeshoptError> {
    if stride == 0 || stride > 256 || !stride.is_multiple_of(4) {
        return Err(MeshoptError::Stride { stride });
    }
    // The stream ends with the element every delta chain starts from,
    // padded in front so the tail is never shorter than 32 bytes.
    let tail = stride.max(32);
    let Some(&header) = data.first() else {
        return Err(MeshoptError::Header { found: 0 });
    };
    if header != 0xa0 {
        return Err(MeshoptError::Header { found: header });
    }
    if data.len() < 1 + tail {
        return Err(MeshoptError::Truncated);
    }
    let end = data.len() - tail;
    let blocks = &data[..end];
    let mut last = [0_u8; 256];
    last[..stride].copy_from_slice(&data[data.len() - stride..]);

    let total = count.checked_mul(stride).ok_or(MeshoptError::Truncated)?;
    // The densest a stream can be is one byte of group widths for four
    // groups of sixteen values: sixty-four bytes out for each byte in. A
    // count the stream could not fill at that rate is refused before
    // anything is allocated for it, so a number a caller read from a
    // file cannot size an allocation the file does not pay for.
    if total > (end - 1).saturating_mul(64) {
        return Err(MeshoptError::Truncated);
    }
    let mut out = vec![0_u8; total];
    // A block holds as many elements as fit in 8192 bytes, rounded down
    // to whole groups and never more than 256.
    let block = ((8192 / stride) & !(GROUP - 1)).min(256);
    let mut plane = [0_u8; 256];
    let mut at = 1;
    let mut done = 0;
    while done < count {
        let elements = (count - done).min(block);
        let aligned = elements.div_ceil(GROUP) * GROUP;
        for (position, previous) in last.iter_mut().enumerate().take(stride) {
            at = decode_plane(blocks, at, &mut plane[..aligned])?;
            let mut value = *previous;
            for (element, &delta) in plane[..elements].iter().enumerate() {
                value = unzigzag8(delta).wrapping_add(value);
                out[(done + element) * stride + position] = value;
            }
            *previous = value;
        }
        done += elements;
    }
    if at != end {
        return Err(MeshoptError::Trailing);
    }
    Ok(out)
}

/// A variable-length integer: seven bits a byte, low bits first, at
/// most five bytes.
fn read_varint(data: &[u8], at: &mut usize) -> Result<u32, MeshoptError> {
    let mut result = 0_u32;
    for step in 0..5 {
        let byte = *data.get(*at).ok_or(MeshoptError::Truncated)?;
        *at += 1;
        result |= u32::from(byte & 127) << (7 * step);
        if byte < 128 {
            break;
        }
    }
    Ok(result)
}

/// An index stored as a zigzag step from `last`.
fn read_index(data: &[u8], at: &mut usize, last: u32) -> Result<u32, MeshoptError> {
    let value = read_varint(data, at)?;
    let step = (value >> 1) ^ 0_u32.wrapping_sub(value & 1);
    Ok(last.wrapping_add(step))
}

/// Writes one index at element `at` of an index buffer.
fn write_index(out: &mut [u8], stride: usize, at: usize, index: u32) {
    let start = at * stride;
    if stride == 2 {
        out[start..start + 2].copy_from_slice(&(index as u16).to_le_bytes());
    } else {
        out[start..start + 4].copy_from_slice(&index.to_le_bytes());
    }
}

/// The two sixteen-entry histories the triangle codec refers back to.
struct History {
    edges: [[u32; 2]; 16],
    vertices: [u32; 16],
    edge_at: usize,
    vertex_at: usize,
}

impl History {
    /// The edge pushed `back + 1` pushes ago.
    fn edge(&self, back: usize) -> [u32; 2] {
        self.edges[self.edge_at.wrapping_sub(1 + back) & 15]
    }

    /// The vertex `back` slots behind the write position.
    fn vertex(&self, back: usize) -> u32 {
        self.vertices[self.vertex_at.wrapping_sub(back) & 15]
    }

    fn push_edge(&mut self, a: u32, b: u32) {
        self.edges[self.edge_at] = [a, b];
        self.edge_at = (self.edge_at + 1) & 15;
    }

    /// Writes a vertex, and keeps it only when `keep` is set: a vertex
    /// that was read from the history is already in it.
    fn push_vertex(&mut self, vertex: u32, keep: bool) {
        self.vertices[self.vertex_at] = vertex;
        self.vertex_at = (self.vertex_at + usize::from(keep)) & 15;
    }
}

fn decode_triangles(count: usize, stride: usize, data: &[u8]) -> Result<Vec<u8>, MeshoptError> {
    if stride != 2 && stride != 4 {
        return Err(MeshoptError::Stride { stride });
    }
    if !count.is_multiple_of(3) {
        return Err(MeshoptError::Count { count });
    }
    let triangles = count / 3;
    let Some(&header) = data.first() else {
        return Err(MeshoptError::Header { found: 0 });
    };
    if header & 0xf0 != 0xe0 || header & 0x0f > 1 {
        return Err(MeshoptError::Header { found: header });
    }
    // One code byte a triangle, then data bytes, then a sixteen-entry
    // table of the commonest codes for triangles that reuse no edge.
    let minimum = triangles.checked_add(17).ok_or(MeshoptError::Truncated)?;
    if data.len() < minimum {
        return Err(MeshoptError::Truncated);
    }
    // In the first version of the stream every code below fifteen names
    // a history slot; the second keeps two of them for "one before" and
    // "one after" the last index stored in full.
    let history_codes = if header & 0x0f >= 1 { 13 } else { 15 };
    let table_at = data.len() - 16;
    let table = &data[table_at..];
    let codes = &data[1..=triangles];
    let mut at = 1 + triangles;

    let mut out = vec![0_u8; count.checked_mul(stride).ok_or(MeshoptError::Truncated)?];
    let mut history = History {
        edges: [[u32::MAX; 2]; 16],
        vertices: [u32::MAX; 16],
        edge_at: 0,
        vertex_at: 0,
    };
    let mut next = 0_u32;
    let mut last = 0_u32;
    for (triangle, &code) in codes.iter().enumerate() {
        if at > table_at {
            return Err(MeshoptError::Truncated);
        }
        let (a, b, c);
        if code < 0xf0 {
            // Two corners are an edge seen recently.
            [a, b] = history.edge(usize::from(code >> 4));
            let third = usize::from(code & 15);
            if third < history_codes {
                let fresh = third == 0;
                c = if fresh {
                    next
                } else {
                    history.vertex(1 + third)
                };
                next = next.wrapping_add(u32::from(fresh));
                history.push_vertex(c, fresh);
            } else {
                c = match third {
                    13 => last.wrapping_sub(1),
                    14 => last.wrapping_add(1),
                    _ => read_index(data, &mut at, last)?,
                };
                last = c;
                history.push_vertex(c, true);
            }
            history.push_edge(c, b);
            history.push_edge(a, c);
        } else {
            let first_stored;
            let aux = if code < 0xfe {
                first_stored = false;
                table[usize::from(code & 15)]
            } else {
                first_stored = code == 0xff;
                let aux = *data.get(at).ok_or(MeshoptError::Truncated)?;
                at += 1;
                // A zero here, which the table could have supplied, is
                // the signal that numbering starts again from zero.
                if aux == 0 {
                    next = 0;
                }
                aux
            };
            let second = usize::from(aux >> 4);
            let third = usize::from(aux & 15);
            let mut take_next = || {
                let fresh = next;
                next = next.wrapping_add(1);
                fresh
            };
            let mut corners = [0_u32; 3];
            if !first_stored {
                corners[0] = take_next();
            }
            // Both history reads happen before anything is pushed.
            for (slot, how) in [(1, second), (2, third)] {
                corners[slot] = if how == 0 {
                    take_next()
                } else {
                    history.vertex(how)
                };
            }
            let stored = [first_stored, second == 15, third == 15];
            for (corner, is_stored) in corners.iter_mut().zip(stored) {
                if is_stored {
                    last = read_index(data, &mut at, last)?;
                    *corner = last;
                }
            }
            [a, b, c] = corners;
            history.push_vertex(a, true);
            history.push_vertex(b, second == 0 || second == 15);
            history.push_vertex(c, third == 0 || third == 15);
            history.push_edge(b, a);
            history.push_edge(c, b);
            history.push_edge(a, c);
        }
        write_index(&mut out, stride, triangle * 3, a);
        write_index(&mut out, stride, triangle * 3 + 1, b);
        write_index(&mut out, stride, triangle * 3 + 2, c);
    }
    match at.cmp(&table_at) {
        core::cmp::Ordering::Less => Err(MeshoptError::Trailing),
        core::cmp::Ordering::Equal => Ok(out),
        core::cmp::Ordering::Greater => Err(MeshoptError::Truncated),
    }
}

fn decode_sequence(count: usize, stride: usize, data: &[u8]) -> Result<Vec<u8>, MeshoptError> {
    if stride != 2 && stride != 4 {
        return Err(MeshoptError::Stride { stride });
    }
    let Some(&header) = data.first() else {
        return Err(MeshoptError::Header { found: 0 });
    };
    if header & 0xf0 != 0xd0 || header & 0x0f > 1 {
        return Err(MeshoptError::Header { found: header });
    }
    // At least a byte an index, and four bytes of padding at the end.
    let minimum = count.checked_add(5).ok_or(MeshoptError::Truncated)?;
    if data.len() < minimum {
        return Err(MeshoptError::Truncated);
    }
    let end = data.len() - 4;
    let mut out = vec![0_u8; count.checked_mul(stride).ok_or(MeshoptError::Truncated)?];
    let mut at = 1;
    let mut last = [0_u32; 2];
    for index in 0..count {
        if at >= end {
            return Err(MeshoptError::Truncated);
        }
        let value = read_varint(data, &mut at)?;
        // The low bit picks which of the two running values the step is
        // from; the rest is a zigzag step.
        let which = (value & 1) as usize;
        let value = value >> 1;
        let step = (value >> 1) ^ 0_u32.wrapping_sub(value & 1);
        last[which] = last[which].wrapping_add(step);
        write_index(&mut out, stride, index, last[which]);
    }
    match at.cmp(&end) {
        core::cmp::Ordering::Less => Err(MeshoptError::Trailing),
        core::cmp::Ordering::Equal => Ok(out),
        core::cmp::Ordering::Greater => Err(MeshoptError::Truncated),
    }
}

/// Rounds half away from zero and truncates, as the filters define.
fn round(value: f32) -> i32 {
    (value + if value >= 0.0 { 0.5 } else { -0.5 }) as i32
}

/// Rebuilds unit vectors from octahedral coordinates, in place. Each
/// element is four signed bytes or four signed 16-bit integers: `x`,
/// `y`, the value that encodes one, and a fourth that is kept.
fn filter_octahedral(data: &mut [u8], stride: usize) -> Result<(), MeshoptError> {
    match stride {
        4 => {
            for element in data.as_chunks_mut::<4>().0 {
                let [x, y, z] = octahedral(
                    f32::from(element[0] as i8),
                    f32::from(element[1] as i8),
                    f32::from(element[2] as i8),
                    127.0,
                );
                element[0] = x as i8 as u8;
                element[1] = y as i8 as u8;
                element[2] = z as i8 as u8;
            }
        }
        8 => {
            for element in data.as_chunks_mut::<8>().0 {
                let word =
                    |at: usize| f32::from(i16::from_le_bytes([element[at], element[at + 1]]));
                let unit = octahedral(word(0), word(2), word(4), 32767.0);
                for (slot, value) in unit.into_iter().enumerate() {
                    element[slot * 2..slot * 2 + 2].copy_from_slice(&(value as i16).to_le_bytes());
                }
            }
        }
        _ => return Err(MeshoptError::Stride { stride }),
    }
    Ok(())
}

/// One octahedral decode: `one` is the stored value that stands for a
/// length of one, `max` the integer a unit component is scaled to.
fn octahedral(x: f32, y: f32, one: f32, max: f32) -> [i32; 3] {
    let z = one - x.abs() - y.abs();
    // Below the equator the octahedron is folded over.
    let fold = z.min(0.0);
    let x = x + if x >= 0.0 { fold } else { -fold };
    let y = y + if y >= 0.0 { fold } else { -fold };
    let scale = max / (x * x + y * y + z * z).sqrt();
    [round(x * scale), round(y * scale), round(z * scale)]
}

/// Rebuilds unit quaternions, in place. Each element is four signed
/// 16-bit integers: the three smallest components, then a word whose
/// low two bits say which component was left out.
fn filter_quaternion(data: &mut [u8], stride: usize) -> Result<(), MeshoptError> {
    if stride != 8 {
        return Err(MeshoptError::Stride { stride });
    }
    for element in data.as_chunks_mut::<8>().0 {
        let word =
            |at: usize| i32::from(i16::from_le_bytes([element[at * 2], element[at * 2 + 1]]));
        let tag = word(3);
        // The stored components are scaled by the tag word itself.
        let scale = core::f32::consts::FRAC_1_SQRT_2 / (tag | 3) as f32;
        let x = word(0) as f32 * scale;
        let y = word(1) as f32 * scale;
        let z = word(2) as f32 * scale;
        let w = (1.0 - x * x - y * y - z * z).max(0.0).sqrt();
        let dropped = (tag & 3) as usize;
        let stored = [
            (dropped, round(w * 32767.0)),
            ((dropped + 1) & 3, round(x * 32767.0)),
            ((dropped + 2) & 3, round(y * 32767.0)),
            ((dropped + 3) & 3, round(z * 32767.0)),
        ];
        for (slot, value) in stored {
            element[slot * 2..slot * 2 + 2].copy_from_slice(&(value as i16).to_le_bytes());
        }
    }
    Ok(())
}

/// Rebuilds floats from a signed 24-bit mantissa and a signed 8-bit
/// exponent, in place: the value is the mantissa times two to the
/// exponent.
fn filter_exponential(data: &mut [u8]) {
    for word in data.as_chunks_mut::<4>().0 {
        let packed = u32::from_le_bytes(*word);
        let mantissa = ((packed << 8) as i32) >> 8;
        let exponent = (packed as i32) >> 24;
        let power = f32::from_bits(((exponent + 127) as u32) << 23);
        *word = (power * mantissa as f32).to_le_bytes();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Packs one plane of sixteen bytes at a stated width, the way an
    /// encoder would, so the decoder has something to undo.
    fn pack_plane(values: [u8; 16], width: u8) -> Vec<u8> {
        let mut out = vec![width];
        match width {
            0 => {}
            3 => out.extend_from_slice(&values),
            _ => {
                let bits = usize::from(width) * 2;
                let marker = (1_u8 << bits) - 1;
                let per_byte = 8 / bits;
                let mut spill = Vec::new();
                for chunk in values.chunks(per_byte) {
                    let mut byte = 0_u8;
                    for &value in chunk {
                        let small = if value >= marker {
                            spill.push(value);
                            marker
                        } else {
                            value
                        };
                        byte = (byte << bits) | small;
                    }
                    out.push(byte);
                }
                out.extend(spill);
            }
        }
        out
    }

    #[test]
    fn an_attribute_stream_decodes_through_every_group_width() {
        // Sixteen elements of four bytes. Each byte position is a plane
        // stored at a different width; the deltas are zigzag steps from
        // the element before, starting from the tail's baseline.
        let mut stream = vec![0xa0];
        let mut steps = [[0_u8; 16]; 4];
        steps[1] = [2; 16]; // +1 each element, fits two bits
        steps[2] = [1, 14, 2, 30, 4, 6, 8, 10, 12, 3, 5, 7, 9, 11, 13, 200]; // mixed, four bits with spills
        steps[3] = core::array::from_fn(|i| (i as u8).wrapping_mul(37)); // raw bytes
        for (plane, width) in steps.iter().zip([0, 1, 2, 3]) {
            stream.extend(pack_plane(*plane, width));
        }
        let baseline = [10_u8, 20, 30, 40];
        stream.extend_from_slice(&[0; 28]);
        stream.extend_from_slice(&baseline);

        let out = decode(Mode::Attributes, Filter::None, 16, 4, &stream).unwrap();
        let mut expected = baseline;
        for element in 0..16 {
            for position in 0..4 {
                expected[position] =
                    unzigzag8(steps[position][element]).wrapping_add(expected[position]);
            }
            assert_eq!(
                out[element * 4..element * 4 + 4],
                expected,
                "element {element}"
            );
        }

        // One byte short, one byte long, and a wrong header are three
        // different refusals.
        let mut long = stream.clone();
        long.insert(1 + 1, 0);
        assert!(decode(Mode::Attributes, Filter::None, 16, 4, &long).is_err());
        assert_eq!(
            decode(
                Mode::Attributes,
                Filter::None,
                16,
                4,
                &stream[..stream.len() - 1]
            ),
            Err(MeshoptError::Truncated)
        );
        stream[0] = 0xa1;
        assert_eq!(
            decode(Mode::Attributes, Filter::None, 16, 4, &stream),
            Err(MeshoptError::Header { found: 0xa1 })
        );
        assert_eq!(
            decode(Mode::Attributes, Filter::None, 16, 3, &stream),
            Err(MeshoptError::Stride { stride: 3 })
        );
    }

    #[test]
    fn a_triangle_stream_reuses_edges_and_vertices() {
        // Two triangles of a quad: 0 1 2, then 2 1 3.
        //
        // The first reuses nothing: code 0xfe says "new first corner,
        // read the rest from a byte", and that byte is zero: the next
        // two new corners. The second reuses the edge pushed second to
        // last -- (2, 1) -- and takes the next new vertex: code 0x10.
        let mut stream = vec![0xe1, 0xfe, 0x10, 0x00];
        stream.extend_from_slice(&[0; 16]);
        let out = decode(Mode::Triangles, Filter::None, 6, 2, &stream).unwrap();
        let indices: Vec<u16> = out
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| u16::from_le_bytes(*pair))
            .collect();
        assert_eq!(indices, vec![0, 1, 2, 2, 1, 3]);

        assert_eq!(
            decode(Mode::Triangles, Filter::None, 5, 2, &stream),
            Err(MeshoptError::Count { count: 5 })
        );
        stream.push(0);
        assert_eq!(
            decode(Mode::Triangles, Filter::None, 6, 2, &stream),
            Err(MeshoptError::Trailing)
        );
    }

    #[test]
    fn an_index_sequence_steps_from_two_running_values() {
        // 5, 6, 4 from the first running value, then 100 from the
        // second. A step is zigzag coded, then shifted to make room for
        // the bit that picks the running value.
        let code = |step: i32, which: u32| (((step << 1) ^ (step >> 31)) as u32) << 1 | which;
        let mut stream = vec![0xd1];
        for value in [code(5, 0), code(1, 0), code(-2, 0), code(100, 1)] {
            let mut value = value;
            while value >= 128 {
                stream.push((value & 127) as u8 | 128);
                value >>= 7;
            }
            stream.push(value as u8);
        }
        stream.extend_from_slice(&[0; 4]);
        let out = decode(Mode::Indices, Filter::None, 4, 4, &stream).unwrap();
        let indices: Vec<u32> = out
            .as_chunks::<4>()
            .0
            .iter()
            .map(|word| u32::from_le_bytes(*word))
            .collect();
        assert_eq!(indices, vec![5, 6, 4, 100]);
    }

    #[test]
    fn the_filters_rebuild_what_was_stored() {
        // Octahedral, eight bits: (0, 0) with "one" at 127 is +Z.
        let mut normal = [0_u8, 0, 127, 5];
        filter_octahedral(&mut normal, 4).unwrap();
        assert_eq!(normal, [0, 0, 127, 5]);
        // (127, 0) is +X, and the folded lower half reaches -Z.
        let mut side = [127_u8, 0, 127, 0];
        filter_octahedral(&mut side, 4).unwrap();
        assert_eq!(side, [127, 0, 0, 0]);
        let mut down = [127_u8, 127, 127, 0];
        filter_octahedral(&mut down, 4).unwrap();
        assert_eq!(down[2] as i8, -127);

        // Quaternion: three zero components and "w was dropped".
        let mut identity = Vec::new();
        for word in [0_i16, 0, 0, 0x7fc | 3] {
            identity.extend_from_slice(&word.to_le_bytes());
        }
        filter_quaternion(&mut identity, 8).unwrap();
        let words: Vec<i16> = identity
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes(*pair))
            .collect();
        assert_eq!(words, vec![0, 0, 0, 32767]);

        // Exponential: mantissa 3, exponent -1 is 1.5.
        let mut float = (((-1_i32 as u32) << 24) | 3).to_le_bytes();
        filter_exponential(&mut float);
        assert_eq!(f32::from_le_bytes(float).to_bits(), 1.5_f32.to_bits());
    }
}
