//! Prefabs: building, overriding, writing and reading, and every way an
//! instance can be refused.

use renew_world::prelude::*;
use renew_world::{DecodeError, Prefab, PrefabError, Writer};

component! { #[derive(Debug, PartialEq)] pub struct Hp(pub u32); }
component! { #[derive(Debug, PartialEq)] pub struct Link(pub Entity); }
component! { #[derive(Debug, PartialEq)] pub struct Flag; }

fn world() -> World {
    let mut world = World::new();
    assert!(world.register::<Hp>().is_ok());
    assert!(world.register::<Link>().is_ok());
    assert!(world.register::<Flag>().is_ok());
    world
}

fn two_nodes() -> (Prefab, NodeId, NodeId) {
    let mut prefab = Prefab::new();
    let root = prefab.add_node(None);
    let child = prefab.add_node(Some(root));
    prefab.insert(root, &Hp(10));
    prefab.insert(child, &Hp(2));
    prefab.insert(child, &Link(Prefab::node_entity(root)));
    (prefab, root, child)
}

#[test]
fn errors_say_what_was_wrong() {
    assert_eq!(PrefabError::Empty.to_string(), "the prefab has no nodes");
    assert_eq!(
        PrefabError::UnknownComponent("x.y".into()).to_string(),
        "the prefab uses `x.y`, which this world has not registered"
    );
    let invalid = PrefabError::Invalid {
        component: "Hp".into(),
        error: DecodeError::UnexpectedEnd,
    };
    assert_eq!(
        invalid.to_string(),
        "prefab component `Hp`: input ended inside a value"
    );
}

#[test]
fn a_prefab_counts_its_nodes_and_replaces_a_component_of_the_same_type() {
    let mut prefab = Prefab::new();
    assert!(prefab.is_empty());
    let root = prefab.add_node(None);
    assert_eq!(prefab.len(), 1);
    prefab.insert(root, &Hp(1));
    prefab.insert(root, &Hp(5));
    prefab.insert(NodeId(9), &Hp(7));
    prefab.set_enabled(NodeId(9), false);
    assert_eq!(prefab.len(), 1, "a node that is not there is ignored");

    let mut world = world();
    let spawned = world.instantiate(&prefab).expect("it instantiates");
    assert_eq!(world.get::<Hp>(spawned).map(|h| h.0), Some(5));
}

#[test]
fn a_parent_that_is_no_node_leaves_a_root() {
    let mut prefab = Prefab::new();
    let a = prefab.add_node(Some(NodeId(4)));
    prefab.add_node(Some(a));
    let mut world = world();
    let root = world.instantiate(&prefab).expect("it instantiates");
    assert_eq!(world.parent(root), None);
    assert_eq!(world.child_count(root), 1);
}

#[test]
fn an_empty_prefab_cannot_be_instantiated() {
    let mut world = world();
    assert_eq!(world.instantiate(&Prefab::new()), Err(PrefabError::Empty));
    assert_eq!(world.entity_count(), 0);
}

#[test]
fn overrides_apply_in_order_and_can_be_baked_in() {
    let (prefab, root, child) = two_nodes();
    let overrides = Overrides::new()
        .set(root, &Hp(99))
        .set(child, &Flag)
        .remove::<Link>(child)
        .remove::<Flag>(root)
        .set(root, &Hp(100));

    let mut world = world();
    let direct = world
        .instantiate_with(&prefab, &overrides)
        .expect("it instantiates");
    let kid = world.children(direct)[0];
    assert_eq!(
        world.get::<Hp>(direct).map(|h| h.0),
        Some(100),
        "the later set wins"
    );
    assert!(world.has::<Flag>(kid));
    assert!(!world.has::<Link>(kid));

    let mut variant = prefab.clone();
    variant.apply(&overrides);
    let baked = world.instantiate(&variant).expect("it instantiates");
    let baked_kid = world.children(baked)[0];
    assert_eq!(world.get::<Hp>(baked).map(|h| h.0), Some(100));
    assert!(world.has::<Flag>(baked_kid));
    assert!(!world.has::<Link>(baked_kid));
    assert_eq!(world.component_names(kid), world.component_names(baked_kid));
}

#[test]
fn a_node_can_start_disabled_and_handles_follow_the_copies() {
    let (mut prefab, _, child) = two_nodes();
    prefab.set_enabled(child, false);
    let mut world = world();
    let root = world.instantiate(&prefab).expect("it instantiates");
    let kid = world.children(root)[0];
    assert!(!world.is_self_enabled(kid));
    assert!(world.is_enabled(root));
    assert_eq!(world.get::<Link>(kid).map(|l| l.0), Some(root));
}

#[test]
fn a_prefab_survives_a_round_trip_through_bytes() {
    let (prefab, _, _) = two_nodes();
    let bytes = prefab.to_bytes();
    assert_eq!(Prefab::from_bytes(&bytes), Ok(prefab));
    for cut in 0..bytes.len() {
        assert!(Prefab::from_bytes(&bytes[..cut]).is_err(), "cut at {cut}");
    }
}

fn node_bytes(parent: u32, components: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Writer::new();
    out.u32(parent);
    out.bool(true);
    out.len_prefix(components.len());
    for (name, bytes) in components {
        out.str(name);
        out.bytes(bytes);
    }
    out.into_bytes()
}

fn prefab_bytes(version: u32, nodes: &[Vec<u8>], trailing: &[u8]) -> Vec<u8> {
    let mut out = Writer::new();
    out.raw(b"RNPF");
    out.u32(version);
    out.len_prefix(nodes.len());
    for node in nodes {
        out.raw(node);
    }
    out.raw(trailing);
    out.into_bytes()
}

#[test]
fn bytes_that_are_not_a_whole_prefab_are_refused() {
    assert_eq!(
        Prefab::from_bytes(b"NOPE\0\0\0\0"),
        Err(DecodeError::Invalid("not a prefab"))
    );
    assert_eq!(
        Prefab::from_bytes(&prefab_bytes(2, &[], &[])),
        Err(DecodeError::Invalid("an unsupported prefab version"))
    );
    assert_eq!(
        Prefab::from_bytes(&prefab_bytes(
            1,
            &[node_bytes(u32::MAX, &[]), node_bytes(1, &[])],
            &[]
        )),
        Err(DecodeError::Invalid(
            "a prefab node listed before its parent"
        ))
    );
    assert_eq!(
        Prefab::from_bytes(&prefab_bytes(
            1,
            &[node_bytes(u32::MAX, &[("a", &[]), ("a", &[])])],
            &[]
        )),
        Err(DecodeError::Invalid(
            "a prefab node with one component twice"
        ))
    );
    assert_eq!(
        Prefab::from_bytes(&prefab_bytes(1, &[node_bytes(u32::MAX, &[])], &[0])),
        Err(DecodeError::Invalid("bytes left over after the prefab"))
    );
}

#[test]
fn an_instance_is_refused_whole_when_a_value_is_bad() {
    let mut world = world();
    let mut hp = Writer::new();
    hp.u32(0);
    hp.u32(7);
    let good = hp.into_bytes();
    let mut extra = good.clone();
    extra.push(0);

    let unknown = Prefab::from_bytes(&prefab_bytes(
        1,
        &[node_bytes(u32::MAX, &[("Hp", &good), ("no.such", &[])])],
        &[],
    ))
    .expect("a well-formed prefab");
    assert_eq!(
        world.instantiate(&unknown),
        Err(PrefabError::UnknownComponent("no.such".into()))
    );

    let short = Prefab::from_bytes(&prefab_bytes(
        1,
        &[node_bytes(u32::MAX, &[("Hp", &[0, 0])])],
        &[],
    ))
    .expect("a well-formed prefab");
    assert!(matches!(
        world.instantiate(&short),
        Err(PrefabError::Invalid { ref component, error: DecodeError::UnexpectedEnd }) if component == "Hp"
    ));

    let long = Prefab::from_bytes(&prefab_bytes(
        1,
        &[node_bytes(u32::MAX, &[("Hp", &extra)])],
        &[],
    ))
    .expect("a well-formed prefab");
    assert!(matches!(
        world.instantiate(&long),
        Err(PrefabError::Invalid {
            error: DecodeError::Invalid("bytes left over after a component"),
            ..
        })
    ));
    assert_eq!(world.entity_count(), 0, "nothing was spawned");
}

#[test]
fn stored_links_and_retired_components_are_skipped() {
    let mut world = world();
    let mut hp = Writer::new();
    hp.u32(0);
    hp.u32(3);
    let prefab = Prefab::from_bytes(&prefab_bytes(
        1,
        &[node_bytes(
            u32::MAX,
            &[
                ("Hp", &hp.into_bytes()),
                ("renew.parent", &[1, 2, 3]),
                ("renew.children", &[9]),
                ("gone.component", &[4]),
            ],
        )],
        &[],
    ))
    .expect("a well-formed prefab");
    assert!(world.instantiate(&prefab).is_err(), "still unknown");
    world.retire("gone.component");
    world.retire("gone.component");
    let root = world
        .instantiate(&prefab)
        .expect("the retired one is read past");
    assert_eq!(world.get::<Hp>(root).map(|h| h.0), Some(3));
    assert!(!world.has::<Parent>(root));
}

#[test]
fn a_live_tree_is_captured_and_can_be_copied_whole() {
    let mut world = world();
    let root = world.spawn((Hp(1), Name::new("root")));
    let kid = world.spawn_child(root, (Hp(2),));
    let outsider = world.spawn_empty();
    world.insert(kid, Link(root));
    world.insert(root, Link(outsider));
    world.set_enabled(kid, false);
    world.insert(kid, LocalTransform::IDENTITY);
    world.propagate_transforms();

    let copy = world.duplicate(root).expect("the root is alive");
    assert_ne!(copy, root);
    let copy_kid = world.children(copy)[0];
    assert_eq!(world.get::<Link>(copy_kid).map(|l| l.0), Some(copy));
    assert_eq!(world.get::<Link>(copy).map(|l| l.0), Some(outsider));
    assert!(!world.is_self_enabled(copy_kid));
    assert!(
        !world.has::<GlobalTransform>(copy_kid),
        "derived, not captured"
    );
    assert_eq!(world.parent(copy), None);

    let under = world.spawn_empty();
    let inner = world.spawn_child(under, (Hp(8),));
    let twin = world.duplicate(inner).expect("alive");
    assert_eq!(world.parent(twin), Some(under));
    assert_eq!(world.children(under), vec![inner, twin]);

    world.despawn(root);
    assert_eq!(world.duplicate(root), Err(PrefabError::Empty));
    assert!(Prefab::from_entity(&world, root).is_empty());
}

#[test]
fn an_instance_can_be_hung_under_a_parent_or_left_a_root() {
    let (prefab, _, _) = two_nodes();
    let mut world = world();
    let parent = world.spawn_empty();
    let hung = world
        .instantiate_child(parent, &prefab, &Overrides::new())
        .expect("it instantiates");
    assert_eq!(world.parent(hung), Some(parent));

    let gone = world.spawn_empty();
    world.despawn(gone);
    let loose = world
        .instantiate_child(gone, &prefab, &Overrides::new())
        .expect("it instantiates");
    assert_eq!(world.parent(loose), None);

    assert_eq!(
        world.instantiate_child(parent, &Prefab::new(), &Overrides::new()),
        Err(PrefabError::Empty)
    );
}
