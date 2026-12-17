#![allow(clippy::cast_sign_loss)]
//! The compressed-stream decoder: the attribute filters through the public
//! entry point, the triangle codec's special codes, and the refusals.

#![allow(clippy::panic, clippy::expect_used, clippy::unwrap_used)]

use renew_mesh::meshopt::{self, Filter, MeshoptError, Mode};

/// An attribute stream of one element whose deltas are all zero, so the
/// element decodes to `baseline`.
fn one_element(baseline: &[u8]) -> Vec<u8> {
    let stride = baseline.len();
    let mut stream = vec![0xa0];
    // One group of widths, all zero, for each byte of the element.
    stream.extend(std::iter::repeat_n(0, stride));
    // The tail is at least thirty-two bytes, ending in the baseline.
    stream.extend(std::iter::repeat_n(0, stride.max(32) - stride));
    stream.extend_from_slice(baseline);
    stream
}

fn words(bytes: &[u8]) -> Vec<i16> {
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| i16::from_le_bytes(*pair))
        .collect()
}

fn le16(values: [i16; 4]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_le_bytes()).collect()
}

#[test]
fn the_octahedral_filter_unpacks_sixteen_bit_vectors() {
    // (x, y, "one") = (max, 0, max) is +X; x and y both at max folds the
    // lower half of the octahedron over, which lands on -Z.
    let plus_x = one_element(&le16([32767, 0, 32767, 7]));
    let out = meshopt::decode(Mode::Attributes, Filter::Octahedral, 1, 8, &plus_x).unwrap();
    assert_eq!(words(&out), vec![32767, 0, 0, 7]);

    let below = one_element(&le16([32767, 32767, 32767, 0]));
    let out = meshopt::decode(Mode::Attributes, Filter::Octahedral, 1, 8, &below).unwrap();
    assert_eq!(words(&out)[..3], [0, 0, -32767]);

    let wide = one_element(&[0; 12]);
    assert_eq!(
        meshopt::decode(Mode::Attributes, Filter::Octahedral, 1, 12, &wide),
        Err(MeshoptError::Stride { stride: 12 })
    );
}

#[test]
fn the_quaternion_filter_needs_eight_byte_elements() {
    // Three zero components and "the fourth was dropped" is identity.
    let identity = one_element(&le16([0, 0, 0, 0x7fc | 3]));
    let out = meshopt::decode(Mode::Attributes, Filter::Quaternion, 1, 8, &identity).unwrap();
    assert_eq!(words(&out), vec![0, 0, 0, 32767]);
    let narrow = one_element(&[0; 4]);
    assert_eq!(
        meshopt::decode(Mode::Attributes, Filter::Quaternion, 1, 4, &narrow),
        Err(MeshoptError::Stride { stride: 4 })
    );
}

#[test]
fn the_exponential_filter_scales_a_mantissa_by_a_power_of_two() {
    // Mantissa 3 and exponent -1 is 1.5; mantissa -2 and exponent 2 is -8.
    let packed = |mantissa: i32, exponent: i32| {
        (((exponent as u32) << 24) | (mantissa as u32 & 0x00ff_ffff)).to_le_bytes()
    };
    let mut baseline = packed(3, -1).to_vec();
    baseline.extend_from_slice(&packed(-2, 2));
    let stream = one_element(&baseline);
    let out = meshopt::decode(Mode::Attributes, Filter::Exponential, 1, 8, &stream).unwrap();
    let floats: Vec<f32> = out
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| f32::from_le_bytes(*word))
        .collect();
    assert_eq!(floats, vec![1.5, -8.0]);
}

fn indices32(bytes: &[u8]) -> Vec<u32> {
    bytes
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect()
}

#[test]
fn a_triangle_stream_may_step_from_the_last_stored_index_or_store_one() {
    // Four triangles, second version of the codec.
    //   0: new, new, new                     -> 0 1 2   (aux byte 0)
    //   1: edge 0, "last + 1"                -> 0 2 1
    //   2: edge 0, a stored index            -> 0 1 10
    //   3: edge 0, "last - 1"                -> 0 10 9
    // The stored index is a zigzag step of +9 from the last one (1).
    let mut stream = vec![0xe1, 0xfe, 0x0e, 0x0f, 0x0d, 0x00, 18];
    stream.extend_from_slice(&[0; 16]);
    let out = meshopt::decode(Mode::Triangles, Filter::None, 12, 4, &stream).unwrap();
    assert_eq!(indices32(&out), vec![0, 1, 2, 0, 2, 1, 0, 1, 10, 0, 10, 9]);
}

#[test]
fn a_triangle_code_from_the_table_takes_no_byte_from_the_stream() {
    // Code 0xf3 reads entry 3 of the trailing table: zero, which means
    // three new vertices.
    let mut stream = vec![0xe1, 0xf3];
    stream.extend_from_slice(&[0; 16]);
    let out = meshopt::decode(Mode::Triangles, Filter::None, 3, 4, &stream).unwrap();
    assert_eq!(indices32(&out), vec![0, 1, 2]);
}

#[test]
fn a_triangle_stream_that_overruns_its_data_is_truncated() {
    // Too short to hold even the codes and the table.
    assert_eq!(
        meshopt::decode(Mode::Triangles, Filter::None, 3, 4, &[0xe1]),
        Err(MeshoptError::Truncated)
    );
    // The first triangle reads its extra byte out of the table, so the
    // second finds the data already past where the table starts.
    let mut stream = vec![0xe1, 0xfe, 0x10];
    stream.extend_from_slice(&[0; 16]);
    assert_eq!(
        meshopt::decode(Mode::Triangles, Filter::None, 6, 4, &stream),
        Err(MeshoptError::Truncated)
    );
    assert_eq!(
        meshopt::decode(Mode::Triangles, Filter::None, 3, 3, &stream),
        Err(MeshoptError::Stride { stride: 3 })
    );
}

#[test]
fn an_index_sequence_refuses_what_it_cannot_account_for() {
    // Fewer bytes than indices.
    assert_eq!(
        meshopt::decode(Mode::Indices, Filter::None, 4, 4, &[0xd1, 0, 0, 0, 0, 0]),
        Err(MeshoptError::Truncated)
    );
    // A two-byte first index eats the byte the second index needed.
    assert_eq!(
        meshopt::decode(
            Mode::Indices,
            Filter::None,
            2,
            4,
            &[0xd1, 0x80, 0x01, 0, 0, 0, 0]
        ),
        Err(MeshoptError::Truncated)
    );
    // A last index that runs into the padding.
    assert_eq!(
        meshopt::decode(
            Mode::Indices,
            Filter::None,
            1,
            4,
            &[0xd1, 0x80, 0x01, 0, 0, 0]
        ),
        Err(MeshoptError::Truncated)
    );
    // A byte nobody accounts for.
    assert_eq!(
        meshopt::decode(
            Mode::Indices,
            Filter::None,
            1,
            4,
            &[0xd1, 0x00, 0x00, 0, 0, 0, 0]
        ),
        Err(MeshoptError::Trailing)
    );
    assert_eq!(
        meshopt::decode(Mode::Indices, Filter::None, 1, 3, &[0xd1, 0, 0, 0, 0, 0]),
        Err(MeshoptError::Stride { stride: 3 })
    );
    assert_eq!(
        meshopt::decode(Mode::Indices, Filter::None, 1, 4, &[]),
        Err(MeshoptError::Header { found: 0 })
    );
}

#[test]
fn every_decoder_refusal_says_what_was_wrong() {
    let cases = [
        (
            MeshoptError::Header { found: 0x12 },
            "a compressed stream opens with 0x12, which is not a header this decoder knows",
        ),
        (
            MeshoptError::Stride { stride: 3 },
            "an element width of 3 bytes is not one this kind of compressed stream allows",
        ),
        (
            MeshoptError::Count { count: 5 },
            "5 indices do not make whole triangles",
        ),
        (
            MeshoptError::Truncated,
            "a compressed stream ends before the data it promises",
        ),
        (
            MeshoptError::Trailing,
            "a compressed stream holds more than the data it promises",
        ),
    ];
    for (error, text) in cases {
        assert_eq!(error.to_string(), text);
    }
}
