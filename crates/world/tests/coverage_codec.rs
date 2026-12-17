//! The byte codec: writers, readers, the handle map and the built-in encodings.

use renew_world::prelude::*;
use renew_world::{DecodeError, EntityMap, Reader, Writer};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Menu,
    Playing,
}
renew_world::encode_enum!(Mode { Menu = 0, Playing = 7 });

fn round_trip<T: Encode + PartialEq + std::fmt::Debug>(value: &T) {
    let mut out = Writer::new();
    value.encode(&mut out);
    let mut input = Reader::new(out.as_bytes());
    let back = T::decode(&mut input);
    assert_eq!(back.as_ref().ok(), Some(value));
    assert!(input.is_empty());
}

#[test]
fn errors_say_what_went_wrong() {
    assert_eq!(
        DecodeError::UnexpectedEnd.to_string(),
        "input ended inside a value"
    );
    assert_eq!(
        DecodeError::Invalid("a thing").to_string(),
        "invalid stored value: a thing"
    );
}

#[test]
fn a_writer_tracks_its_length_and_can_be_emptied() {
    let mut out = Writer::default();
    assert!(out.is_empty());
    out.u16(0x0102);
    out.i32(-2);
    assert_eq!(out.len(), 6);
    assert!(!out.is_empty());
    assert_eq!(out.as_bytes(), &[2, 1, 0xfe, 0xff, 0xff, 0xff]);
    out.clear();
    assert!(out.is_empty());
    assert_eq!(out.into_bytes(), Vec::<u8>::new());
}

#[test]
fn a_reader_reads_what_a_writer_wrote_in_every_width() {
    let mut out = Writer::new();
    out.u16(65_000);
    out.i32(-123_456);
    out.bool(true);
    let mut input = Reader::new(out.as_bytes());
    assert_eq!(input.u16(), Ok(65_000));
    assert_eq!(input.i32(), Ok(-123_456));
    assert_eq!(input.bool(), Ok(true));
    assert_eq!(input.u16(), Err(DecodeError::UnexpectedEnd));
    assert_eq!(input.i32(), Err(DecodeError::UnexpectedEnd));
}

#[test]
fn a_bool_is_exactly_zero_or_one() {
    let mut input = Reader::new(&[2]);
    assert_eq!(
        input.bool(),
        Err(DecodeError::Invalid("a bool that is neither 0 nor 1"))
    );
}

#[test]
fn the_handle_map_overwrites_an_earlier_answer_and_passes_strangers_through() {
    let a = Entity::from_parts(1, 0);
    let b = Entity::from_parts(2, 0);
    let c = Entity::from_parts(3, 0);
    let mut map = EntityMap::new();
    map.insert(a, b);
    map.insert(a, c);
    assert_eq!(map.get(a), c);
    assert_eq!(map.get(b), b);
}

#[test]
fn built_in_values_round_trip() {
    round_trip(&Vec2::from_ints(3, -4));
    round_trip(&Vec3::from_ints(1, 2, 3));
    round_trip(&Some(5_u32));
    round_trip(&None::<u32>);
    round_trip(&"hello".to_owned());
    round_trip(&vec![1_i32, -2, 3]);
    round_trip(&[1_u8, 2, 3]);
    round_trip(&(1_u8, true));
    round_trip(&Entity::from_parts(9, 4));
    round_trip(&Mode::Playing);
}

#[test]
fn a_none_is_one_byte_and_a_bad_option_tag_is_refused() {
    let mut out = Writer::new();
    None::<u8>.encode(&mut out);
    assert_eq!(out.as_bytes(), &[0]);
    let mut input = Reader::new(&[2]);
    assert_eq!(
        Option::<u8>::decode(&mut input),
        Err(DecodeError::Invalid(
            "an option tag that is neither 0 nor 1"
        ))
    );
}

#[test]
fn an_enum_refuses_a_number_that_names_no_variant() {
    let mut out = Writer::new();
    Mode::Menu.encode(&mut out);
    assert_eq!(out.as_bytes(), &[0]);
    let mut input = Reader::new(&[3]);
    assert_eq!(
        Mode::decode(&mut input),
        Err(DecodeError::Invalid("an unknown Mode variant"))
    );
}
