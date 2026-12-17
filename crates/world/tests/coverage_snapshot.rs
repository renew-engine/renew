//! Snapshots: every way stored bytes can be refused, and what a restore
#![allow(clippy::expect_used)]
//! leaves behind.

use renew_world::prelude::*;
use renew_world::{DecodeError, Reader, SNAPSHOT_VERSION, SnapshotError, Writer};

component! { #[derive(Debug, PartialEq)] pub struct Hp(pub u32); }
component! { #[derive(Debug, PartialEq)] pub struct Extra(pub u32); }
component! { #[derive(Debug, PartialEq)] pub struct Gold(pub u32); }

fn world() -> World {
    let mut world = World::with_seed(9);
    assert!(world.register::<Hp>().is_ok());
    assert!(world.register_resource(Gold(5)).is_ok());
    world
}

/// A snapshot of a fresh world taken apart into the pieces a test wants to
/// damage: everything before the component sections, the component sections
/// and the resource sections, by stored name.
struct Parts {
    prefix: Vec<u8>,
    components: Vec<(String, Vec<u8>)>,
    resources: Vec<(String, Vec<u8>)>,
}

/// The size of a fresh world's header: the fixed fields and no schedule.
const HEADER: usize = 8 + 8 + 8 + 8 + 24 + 8 + 4 + 1 + 8 + 4;

fn take_apart(bytes: &[u8]) -> Parts {
    let mut input = Reader::new(bytes);
    let prefix_len = {
        let mut probe = Reader::new(&bytes[8 + HEADER - 8..]);
        // The header is `HEADER` bytes after the 8 of signature and version;
        // the entity table follows.
        let capacity = probe.u32().expect("a capacity") as usize;
        8 + HEADER - 8 + 4 + capacity * 6 + 4 + {
            let mut free = Reader::new(&bytes[8 + HEADER - 8 + 4 + capacity * 6..]);
            free.u32().expect("a free count") as usize * 4
        }
    };
    let prefix = input.raw(prefix_len).expect("a prefix").to_vec();
    let sections = |input: &mut Reader<'_>| {
        let count = input.u32().expect("a count");
        (0..count)
            .map(|_| {
                let name = input.str().expect("a name").to_owned();
                let payload = input.bytes().expect("a payload").to_vec();
                (name, payload)
            })
            .collect::<Vec<_>>()
    };
    let components = sections(&mut input);
    let resources = sections(&mut input);
    assert!(input.is_empty());
    Parts {
        prefix,
        components,
        resources,
    }
}

fn put_apart(parts: &Parts, trailing: &[u8]) -> Vec<u8> {
    let mut out = Writer::new();
    out.raw(&parts.prefix);
    for list in [&parts.components, &parts.resources] {
        out.len_prefix(list.len());
        for (name, payload) in list {
            out.str(name);
            out.bytes(payload);
        }
    }
    out.raw(trailing);
    out.into_bytes()
}

fn invalid(section: &str, error: DecodeError) -> SnapshotError {
    SnapshotError::Invalid {
        section: section.to_owned(),
        error,
    }
}

fn base() -> (World, Vec<u8>) {
    let mut world = world();
    world.spawn((Hp(1),));
    let bytes = world.snapshot();
    (world, bytes)
}

#[test]
fn taking_a_snapshot_apart_and_putting_it_back_changes_nothing() {
    let (_, bytes) = base();
    assert_eq!(put_apart(&take_apart(&bytes), &[]), bytes);
}

#[test]
fn errors_say_which_part_was_wrong() {
    assert_eq!(
        SnapshotError::NotASnapshot.to_string(),
        "not a world snapshot"
    );
    assert_eq!(
        SnapshotError::UnsupportedVersion(7).to_string(),
        "snapshot layout 7 is not supported"
    );
    assert_eq!(
        SnapshotError::UnknownSection("x".into()).to_string(),
        "the snapshot holds `x`, which this world has not registered"
    );
    assert_eq!(
        SnapshotError::DuplicateSection("x".into()).to_string(),
        "the snapshot holds `x` twice"
    );
    assert_eq!(
        invalid("header", DecodeError::UnexpectedEnd).to_string(),
        "snapshot section `header`: input ended inside a value"
    );
}

#[test]
fn bytes_that_are_not_this_layout_are_refused_and_change_nothing() {
    let (mut world, bytes) = base();
    let before = world.digest();
    assert_eq!(world.restore(b"nope"), Err(SnapshotError::NotASnapshot));
    assert_eq!(world.restore(&[]), Err(SnapshotError::NotASnapshot));
    let mut other = bytes.clone();
    other[4..8].copy_from_slice(&(SNAPSHOT_VERSION + 1).to_le_bytes());
    assert_eq!(
        world.restore(&other),
        Err(SnapshotError::UnsupportedVersion(SNAPSHOT_VERSION + 1))
    );
    assert_eq!(
        world.restore(&bytes[..6]),
        Err(invalid("header", DecodeError::UnexpectedEnd))
    );
    assert_eq!(world.digest(), before);
}

#[test]
fn every_truncation_is_refused_without_touching_the_world() {
    let (mut world, bytes) = base();
    let before = world.digest();
    for cut in 0..bytes.len() {
        assert!(world.restore(&bytes[..cut]).is_err(), "cut at {cut}");
    }
    assert_eq!(world.digest(), before);
    assert_eq!(world.restore(&bytes), Ok(()));
}

#[test]
fn impossible_header_values_are_refused() {
    let (mut world, bytes) = base();
    let header = |bytes: &mut Vec<u8>, at: usize, value: u64| {
        bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
    };

    // The random stream's increment must be odd.
    let mut even = bytes.clone();
    even[48] &= !1;
    assert_eq!(
        world.restore(&even),
        Err(invalid(
            "header",
            DecodeError::Invalid("a random stream with an even increment")
        ))
    );

    for (what, at, value) in [
        ("change stamp zero", 8, 0),
        ("change stamp past the ceiling", 8, (1 << 62) + 1),
        ("propagation from the future", 56, u64::MAX),
    ] {
        let mut damaged = bytes.clone();
        header(&mut damaged, at, value);
        assert_eq!(
            world.restore(&damaged),
            Err(invalid(
                "header",
                DecodeError::Invalid("a change stamp from the future")
            )),
            "{what}"
        );
    }

    // A parked schedule with no schedule to have left.
    let mut parked = bytes.clone();
    let parked_at = 8 + HEADER - 8 - 4;
    parked[parked_at..parked_at + 4].copy_from_slice(&1_u32.to_le_bytes());
    assert_eq!(
        world.restore(&parked),
        Err(invalid(
            "header",
            DecodeError::Invalid("more parked schedules than are kept")
        ))
    );
}

#[test]
fn parked_schedules_must_be_distinct_nonzero_and_not_the_running_one() {
    let (mut world, bytes) = base();
    let at = 8 + HEADER - 8 - 4;
    let with_parked = |signature: u64, running: u64, twice: bool| {
        let mut out = Writer::new();
        out.raw(&bytes[..at - 8]);
        out.u64(running);
        out.len_prefix(if twice { 2 } else { 1 });
        for _ in 0..if twice { 2 } else { 1 } {
            out.u64(signature);
            out.len_prefix(0);
        }
        out.raw(&bytes[at + 4..]);
        out.into_bytes()
    };
    let refused = DecodeError::Invalid("a parked schedule that cannot occur");
    assert_eq!(
        world.restore(&with_parked(0, 5, false)),
        Err(invalid("header", refused))
    );
    assert_eq!(
        world.restore(&with_parked(5, 5, false)),
        Err(invalid("header", refused))
    );
    assert_eq!(
        world.restore(&with_parked(6, 5, true)),
        Err(invalid("header", refused))
    );
    assert_eq!(world.restore(&with_parked(6, 5, false)), Ok(()));
}

#[test]
fn an_entity_table_that_contradicts_itself_is_refused() {
    let (mut world, bytes) = base();
    let table = 8 + HEADER - 8 + 4;
    // Slot 0 is alive: flag bits other than "disabled" cannot occur.
    let mut flags = bytes.clone();
    flags[table + 5] = 4;
    assert_eq!(
        world.restore(&flags),
        Err(invalid(
            "entities",
            DecodeError::Invalid("entity flags that cannot occur")
        ))
    );
    // A dead slot cannot be disabled.
    let mut dead_flag = bytes.clone();
    dead_flag[table + 4] = 0;
    dead_flag[table + 5] = 1;
    assert_eq!(
        world.restore(&dead_flag),
        Err(invalid(
            "entities",
            DecodeError::Invalid("entity flags that cannot occur")
        ))
    );
    // The live slot listed as free as well.
    let mut parts = take_apart(&bytes);
    let free_count_at = table + 6;
    parts.prefix.truncate(free_count_at);
    parts.prefix.extend_from_slice(&1_u32.to_le_bytes());
    parts.prefix.extend_from_slice(&0_u32.to_le_bytes());
    assert_eq!(
        world.restore(&put_apart(&parts, &[])),
        Err(invalid(
            "entities",
            DecodeError::Invalid("an entity table that contradicts itself")
        ))
    );
}

#[test]
fn sections_must_be_known_once_and_whole() {
    let (mut world, bytes) = base();

    let mut parts = take_apart(&bytes);
    parts.components.push(("Mystery".into(), Vec::new()));
    assert_eq!(
        world.restore(&put_apart(&parts, &[])),
        Err(SnapshotError::UnknownSection("Mystery".into()))
    );

    let mut parts = take_apart(&bytes);
    let again = parts.components[parts.components.len() - 1].clone();
    parts.components.push(again.clone());
    assert_eq!(
        world.restore(&put_apart(&parts, &[])),
        Err(SnapshotError::DuplicateSection(again.0))
    );

    let mut parts = take_apart(&bytes);
    parts.resources.push(("Mystery".into(), Vec::new()));
    assert_eq!(
        world.restore(&put_apart(&parts, &[])),
        Err(SnapshotError::UnknownSection("Mystery".into()))
    );

    let mut parts = take_apart(&bytes);
    let again = parts.resources[0].clone();
    parts.resources.push(again);
    assert_eq!(
        world.restore(&put_apart(&parts, &[])),
        Err(SnapshotError::DuplicateSection("Gold".into()))
    );

    let mut parts = take_apart(&bytes);
    parts.resources[0].1.push(0);
    assert_eq!(
        world.restore(&put_apart(&parts, &[])),
        Err(invalid(
            "Gold",
            DecodeError::Invalid("bytes left over after a resource")
        ))
    );

    assert_eq!(
        world.restore(&put_apart(&take_apart(&bytes), &[0])),
        Err(invalid(
            "end",
            DecodeError::Invalid("bytes left over after the snapshot")
        ))
    );
}

#[test]
fn a_resource_name_that_belongs_to_no_described_resource_is_unknown() {
    let (mut world, bytes) = base();
    world.insert_resource(7_u8);
    let mut parts = take_apart(&bytes);
    parts.resources.push(("u8".into(), vec![1]));
    assert_eq!(
        world.restore(&put_apart(&parts, &[])),
        Err(SnapshotError::UnknownSection("u8".into()))
    );
}

#[test]
fn retired_names_are_read_past_in_both_kinds_of_section() {
    let (_, bytes) = base();
    let mut parts = take_apart(&bytes);
    parts.components.push(("gone.component".into(), vec![9, 9]));
    parts.resources.push(("gone.resource".into(), vec![9]));
    let damaged = put_apart(&parts, &[]);

    let mut world = world();
    assert!(world.restore(&damaged).is_err());
    world.retire("gone.component");
    assert!(
        world.restore(&damaged).is_err(),
        "one of the two is still unknown"
    );
    world.retire("gone.resource");
    assert_eq!(world.restore(&damaged), Ok(()));
    assert_eq!(world.digest(), {
        let mut plain = world.clone();
        assert_eq!(plain.restore(&bytes), Ok(()));
        plain.digest()
    });
}

#[test]
fn restoring_empties_the_types_the_snapshot_never_held() {
    let (_, bytes) = base();
    let mut other = world();
    assert!(other.register::<Extra>().is_ok());
    other.insert_resource(Plain);
    let stray = other.spawn((Extra(3), Hp(8)));
    assert!(other.register_resource(Gold(99)).is_ok());
    assert_eq!(other.restore(&bytes), Ok(()));
    assert!(!other.has::<Extra>(stray));
    assert_eq!(other.count::<Extra>(), 0);
    assert_eq!(other.count::<Hp>(), 1);
    assert_eq!(other.resource::<Gold>().map(|g| g.0), Some(5));
    assert!(
        other.has_resource::<Plain>(),
        "undescribed resources keep their value"
    );
}

struct Plain;

#[test]
fn a_snapshot_of_a_world_without_a_resource_removes_it_on_restore() {
    let bare = World::new();
    let bytes = bare.snapshot();
    let mut world = World::new();
    assert!(world.register_resource(Gold(1)).is_ok());
    assert_eq!(world.restore(&bytes), Ok(()));
    assert!(!world.has_resource::<Gold>());
}

#[test]
fn a_digest_can_be_taken_apart_to_find_where_two_runs_parted() {
    let (a, _) = base();
    let b = a.clone();
    let names = |world: &World| {
        world
            .digest_sections()
            .into_iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
    };
    let sections = names(&a);
    assert_eq!(&sections[..2], ["header", "entities"]);
    assert!(sections.contains(&"Hp".to_owned()));
    assert_eq!(sections.last().map(String::as_str), Some("Gold"));
    assert_eq!(a.digest_sections(), b.digest_sections());

    if let Some(mut g) = a.resource_mut::<Gold>() {
        g.0 += 1;
    }
    let diverged: Vec<_> = a
        .digest_sections()
        .iter()
        .zip(b.digest_sections())
        .filter(|(left, right)| **left != *right)
        .map(|(left, _)| left.0.clone())
        .collect();
    assert_eq!(diverged, vec!["Gold".to_owned()]);
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "is mutably borrowed during a snapshot")]
fn snapshotting_while_a_resource_is_borrowed_for_writing_is_a_contract_violation() {
    let world = world();
    let _held = world.resource_mut::<Gold>();
    let _ = world.snapshot();
}

#[test]
#[cfg(debug_assertions)]
#[should_panic(expected = "commands are queued and will not be saved")]
fn snapshotting_with_commands_waiting_is_a_contract_violation() {
    let world = world();
    world.commands().despawn(Entity::from_parts(0, 0));
    let _ = world.snapshot();
}
