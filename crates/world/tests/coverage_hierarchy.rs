//! The hierarchy: child lists, lookups by name and path, tags, layers and
//! the enabled flags that flow down a tree.

use std::cell::RefCell;
use std::rc::Rc;

use renew_world::prelude::*;
use renew_world::{EntityMap, HierarchyError, Reader, Tags, Writer};

component! { pub struct Marker; }

fn named(world: &mut World, name: &str) -> Entity {
    world.spawn((Name::new(name),))
}

fn child_named(world: &mut World, parent: Entity, name: &str) -> Entity {
    world.spawn_child(parent, (Name::new(name),))
}

#[test]
fn errors_say_what_the_hierarchy_refused() {
    assert_eq!(
        HierarchyError::NotAlive.to_string(),
        "the child or the parent is not alive"
    );
    assert_eq!(
        HierarchyError::WouldLoop.to_string(),
        "the parent is the child or one of its descendants"
    );
}

#[test]
fn a_child_list_is_ordered_and_can_be_read_by_position() {
    let mut world = World::new();
    let parent = world.spawn_empty();
    let a = world.spawn_child(parent, ());
    let b = world.spawn_child(parent, ());
    let c = world.spawn_child(parent, ());
    let list = world.get::<Children>(parent);
    let list = list.as_deref();
    assert_eq!(list.map(Children::len), Some(3));
    assert_eq!(list.map(Children::is_empty), Some(false));
    assert_eq!(list.and_then(|l| l.get(1)), Some(b));
    assert_eq!(list.and_then(|l| l.get(3)), None);
    assert_eq!(
        list.map(|l| l.iter().rev().collect::<Vec<_>>()),
        Some(vec![c, b, a])
    );
    assert_eq!(world.child_count(parent), 3);
    assert_eq!(world.child_count(a), 0);
    assert_eq!(world.children(a), Vec::<Entity>::new());
}

#[test]
fn siblings_can_be_reordered_and_the_middle_one_can_leave() {
    let mut world = World::new();
    let parent = world.spawn_empty();
    let a = world.spawn_child(parent, ());
    let b = world.spawn_child(parent, ());
    let c = world.spawn_child(parent, ());
    world.set_sibling_index(c, 0);
    assert_eq!(world.children(parent), vec![c, a, b]);
    world.set_sibling_index(c, 99);
    assert_eq!(world.children(parent), vec![a, b, c]);
    world.set_sibling_index(parent, 0);
    assert_eq!(
        world.children(parent),
        vec![a, b, c],
        "a root has no siblings"
    );

    world.remove_parent(b);
    assert_eq!(world.children(parent), vec![a, c]);
    world.remove_parent(b);
    world.remove_parent(a);
    world.remove_parent(c);
    assert!(
        !world.has::<Children>(parent),
        "the list goes with its last child"
    );
}

#[test]
fn attaching_twice_to_the_same_parent_changes_nothing_and_loops_are_refused() {
    let mut world = World::new();
    let a = world.spawn_empty();
    let b = world.spawn_child(a, ());
    assert_eq!(world.set_parent(b, a), Ok(()));
    assert_eq!(world.children(a), vec![b]);
    assert_eq!(world.set_parent(a, b), Err(HierarchyError::WouldLoop));
    assert_eq!(world.set_parent(a, a), Err(HierarchyError::WouldLoop));
    let gone = world.spawn_empty();
    world.despawn(gone);
    assert_eq!(world.set_parent(b, gone), Err(HierarchyError::NotAlive));
    assert_eq!(world.set_parent(gone, a), Err(HierarchyError::NotAlive));
    assert_eq!(world.parent(b), Some(a));
}

#[test]
fn the_tree_can_be_walked_up_and_down() {
    let mut world = World::new();
    let root = world.spawn_empty();
    let mid = world.spawn_child(root, ());
    let leaf = world.spawn_child(mid, (Marker,));
    let other = world.spawn_child(root, ());

    assert_eq!(world.root(leaf), root);
    assert_eq!(world.root(root), root);
    assert!(world.is_ancestor(root, leaf));
    assert!(world.is_ancestor(mid, leaf));
    assert!(!world.is_ancestor(leaf, root));
    assert!(!world.is_ancestor(other, leaf));
    assert!(!world.is_ancestor(leaf, leaf));

    let mut up = Vec::new();
    world.ancestors(leaf, &mut up);
    assert_eq!(up, vec![mid, root]);

    let mut down = Vec::new();
    world.descendants(root, &mut down);
    assert_eq!(down, vec![mid, other, leaf], "breadth first");
    let mut none = Vec::new();
    world.descendants(leaf, &mut none);
    assert_eq!(none.len(), 0);

    assert_eq!(world.find_in_ancestors::<Marker>(leaf), Some(leaf));
    assert_eq!(world.find_in_ancestors::<Marker>(root), None);
    assert_eq!(world.find_in_descendants::<Marker>(root), Some(leaf));
    assert_eq!(world.find_in_descendants::<Marker>(leaf), Some(leaf));
    assert_eq!(world.find_in_descendants::<Marker>(other), None);

    world.despawn(root);
    let mut dead = Vec::new();
    world.descendants(root, &mut dead);
    assert_eq!(dead.len(), 0);
}

#[test]
fn names_resolve_to_entities_by_name_child_and_path() {
    let mut world = World::new();
    let rig = named(&mut world, "Rig");
    let arm = child_named(&mut world, rig, "Arm");
    let hand = child_named(&mut world, arm, "Hand");
    let _unnamed = world.spawn_child(rig, ());
    let stray = named(&mut world, "Hand");
    world.set_enabled(stray, false);

    assert_eq!(
        world.find_by_name("Hand"),
        Some(hand),
        "the lowest index wins"
    );
    assert_eq!(world.find_by_name("Nobody"), None);
    assert_eq!(world.find_child(rig, "Arm"), Some(arm));
    assert_eq!(world.find_child(rig, "Hand"), None);
    assert_eq!(world.find_child(hand, "Arm"), None);
    assert_eq!(world.find_by_path("Rig/Arm/Hand"), Some(hand));
    assert_eq!(world.find_by_path("Rig"), Some(rig));
    assert_eq!(world.find_by_path("Arm"), None, "a path starts at a root");
    assert_eq!(world.find_by_path("Hand"), Some(stray));
    assert_eq!(world.find_from(hand, ".."), Some(arm));
    assert_eq!(world.find_from(hand, "../.."), Some(rig));
    assert_eq!(world.find_from(hand, "../../.."), None);
    assert_eq!(world.find_from(rig, "./Arm//Hand/"), Some(hand));
    assert_eq!(world.find_from(rig, "Arm/Missing"), None);
    assert_eq!(world.path_of(hand), "Rig/Arm/Hand");

    let unnamed = world.spawn_empty();
    assert_eq!(world.path_of(unnamed), unnamed.to_string());
    world.despawn(unnamed);
    assert_eq!(world.path_of(unnamed), "");
    world.despawn(rig);
    assert_eq!(world.find_from(rig, ""), None);
}

#[test]
fn tags_form_a_sorted_set_that_entities_can_be_searched_by() {
    let enemy = TagId::new("enemy");
    let boss = TagId::new("boss");
    assert_eq!(enemy, TagId(renew_world::fnv1a_str("enemy")));
    assert_ne!(enemy, boss);

    let mut tags = Tags::new();
    assert_eq!(tags.as_slice().len(), 0);
    assert!(tags.insert(enemy));
    assert!(!tags.insert(enemy));
    assert!(tags.has(enemy));
    assert!(!tags.has(boss));
    assert!(!tags.remove(boss));
    assert!(tags.remove(enemy));
    assert!(!tags.has(enemy));

    let both = Tags::one(enemy).with(boss).with(enemy);
    let mut sorted = vec![enemy, boss];
    sorted.sort();
    assert_eq!(both.as_slice(), sorted.as_slice());

    let mut world = World::new();
    let a = world.spawn((Tags::one(enemy),));
    let b = world.spawn((both,));
    let c = world.spawn((Tags::one(boss),));
    let hidden = world.spawn((Tags::one(enemy),));
    world.set_enabled(hidden, false);
    let mut found = Vec::new();
    world.find_tagged(enemy, &mut found);
    assert_eq!(found, vec![a, b], "disabled entities are skipped");
    assert!(world.has_tag(c, boss));
    assert!(!world.has_tag(c, enemy));
    assert!(!world.has_tag(Entity::from_parts(900, 0), enemy));
}

#[test]
fn tags_that_are_out_of_order_are_refused_on_decode() {
    let mut out = Writer::new();
    out.len_prefix(2);
    out.u64(9);
    out.u64(3);
    assert!(Tags::decode(&mut Reader::new(out.as_bytes())).is_err());
    let mut ok = Writer::new();
    Tags::one(TagId(4)).with(TagId(8)).encode(&mut ok);
    assert!(Tags::decode(&mut Reader::new(ok.as_bytes())).is_ok());
}

#[test]
fn layers_are_a_mask_of_thirty_two_groups() {
    assert_eq!(Layers::layer(0), Layers(1));
    assert_eq!(Layers::layer(31), Layers(1 << 31));
    assert_eq!(Layers::layer(32), Layers::NONE);
    assert!(Layers::ALL.intersects(Layers::layer(7)));
    assert!(!Layers::NONE.intersects(Layers::ALL));
    assert!(!Layers::layer(1).intersects(Layers::layer(2)));
    assert!(Layers(0b110).intersects(Layers(0b010)));
}

#[test]
fn names_and_child_lists_copy_into_existing_ones() {
    let mut name = Name::new("long old name");
    name.clone_from(&Name::new("new"));
    assert_eq!(name.as_str(), "new");

    let mut tags = Tags::one(TagId(1)).with(TagId(2));
    tags.clone_from(&Tags::one(TagId(3)));
    assert_eq!(tags.as_slice(), &[TagId(3)]);

    let mut world = World::new();
    let parent = world.spawn_empty();
    let a = world.spawn_child(parent, ());
    let b = world.spawn_child(parent, ());
    let list = world.get::<Children>(parent).map(|l| l.clone());
    let mut target = world.get::<Children>(parent).map(|l| l.clone());
    let other = world.spawn_empty();
    let c = world.spawn_child(other, ());
    let mut shorter = world.get::<Children>(other).map(|l| l.clone());
    if let (Some(target), Some(shorter)) = (target.as_mut(), shorter.as_mut()) {
        target.clone_from(shorter);
        assert_eq!(target.iter().collect::<Vec<_>>(), vec![c]);
        shorter.clone_from(list.as_ref().unwrap_or(target));
        assert_eq!(shorter.iter().collect::<Vec<_>>(), vec![a, b]);
    } else {
        panic!("both lists exist");
    }
}

#[test]
fn a_child_list_follows_handles_through_a_map() {
    let mut world = World::new();
    let parent = world.spawn_empty();
    let a = world.spawn_child(parent, ());
    let new_a = Entity::from_parts(40, 1);
    let mut list = world
        .get::<Children>(parent)
        .map(|l| l.clone())
        .expect("it has a child");
    let mut map = EntityMap::new();
    map.insert(a, new_a);
    list.map_entities(&map);
    assert_eq!(list.iter().collect::<Vec<_>>(), vec![new_a]);
    let mut out = Writer::new();
    list.encode(&mut out);
    let back = Children::decode(&mut Reader::new(out.as_bytes()));
    assert_eq!(back.map(|l| l.get(0)), Ok(Some(new_a)));
}

#[test]
fn enabled_observers_hear_every_flip_parents_first() {
    let mut world = World::new();
    let root = world.spawn_empty();
    let mid = world.spawn_child(root, ());
    let leaf = world.spawn_child(mid, ());
    let heard = Rc::new(RefCell::new(Vec::new()));
    let sink = Rc::clone(&heard);
    world.on_enabled_changed(move |_, entity, enabled| sink.borrow_mut().push((entity, enabled)));

    world.set_enabled(mid, false);
    assert!(world.is_self_enabled(root));
    assert!(!world.is_self_enabled(mid));
    assert!(world.is_self_enabled(leaf), "its own flag is untouched");
    assert!(!world.is_enabled(leaf), "but an ancestor is off");
    assert_eq!(*heard.borrow(), vec![(mid, false), (leaf, false)]);

    heard.borrow_mut().clear();
    world.set_enabled(mid, false);
    assert!(heard.borrow().is_empty(), "nothing flipped");

    world.remove_parent(mid);
    assert!(heard.borrow().is_empty(), "still off on its own");
    world.set_enabled(mid, true);
    assert_eq!(*heard.borrow(), vec![(mid, true), (leaf, true)]);

    let dead = world.spawn_empty();
    world.despawn(dead);
    world.set_enabled(dead, false);
    assert!(!world.is_enabled(dead) && !world.is_self_enabled(dead));
}

#[test]
fn moving_under_a_disabled_parent_disables_the_subtree() {
    let mut world = World::new();
    let off = world.spawn_empty();
    world.set_enabled(off, false);
    let child = world.spawn_empty();
    let grandchild = world.spawn_child(child, ());
    assert!(world.set_parent(child, off).is_ok());
    assert!(!world.is_enabled(child));
    assert!(!world.is_enabled(grandchild));
    world.remove_parent(child);
    assert!(world.is_enabled(child));
    assert!(world.is_enabled(grandchild));
}
