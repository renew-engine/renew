//! Copies of an allocator, and stored state that does not add up.

use renew_ecs::Entities;

#[test]
fn a_clone_hands_out_the_same_handles_as_the_original_would() {
    let mut original = Entities::new();
    let a = original.spawn();
    let b = original.spawn();
    original.despawn(a);
    let mut copy = original.clone();
    assert_eq!(copy.len(), original.len());
    assert!(!copy.is_alive(a));
    assert!(copy.is_alive(b));
    assert_eq!(copy.spawn(), original.spawn());
    assert_eq!(copy.spawn(), original.spawn());
}

#[test]
fn copying_into_an_existing_allocator_replaces_all_of_its_state() {
    let mut source = Entities::new();
    let first = source.spawn();
    let second = source.spawn();
    source.despawn(first);

    let mut target = Entities::new();
    for _ in 0..5 {
        target.spawn();
    }
    target.clone_from(&source);
    assert_eq!(target.len(), 1);
    assert!(target.is_alive(second));
    assert_eq!(target.free_slots(), source.free_slots());
    assert_eq!(
        target.generation_of(first.index()),
        source.generation_of(first.index())
    );
    assert_eq!(
        target.entity_at(3),
        None,
        "the slots past the source's are gone"
    );
    assert_eq!(target.spawn(), source.spawn());
}

#[test]
fn stored_state_must_agree_with_itself() {
    assert!(Entities::from_parts(vec![0, 0], vec![true], vec![]).is_none());
    assert!(Entities::from_parts(vec![0, 0], vec![true, false], vec![5]).is_none());
    assert!(Entities::from_parts(vec![0, 0], vec![true, false], vec![0]).is_none());
    assert!(Entities::from_parts(vec![0, 0], vec![false, false], vec![0, 0]).is_none());
    assert!(Entities::from_parts(vec![0, 0], vec![false, true], vec![]).is_none());
    let ok = Entities::from_parts(vec![3, 4], vec![false, true], vec![0]);
    assert_eq!(ok.as_ref().map(Entities::len), Some(1));
    assert_eq!(ok.as_ref().and_then(|e| e.generation_of(0)), Some(3));
}
