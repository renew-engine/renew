//! Every world query honours the filter, and reports the nearest of several candidates.
#![allow(clippy::unwrap_used)]

use renew_fixed::{Fixed, Transform3, Vec3};
use renew_rigid::{
    BodyDesc, BodyHandle, ColliderDesc, QueryFilter, QueryScratch, Shape, TriMesh, World,
    WorldConfig,
};
use std::sync::Arc;

fn f(n: i32, d: i32) -> Fixed {
    Fixed::from_ratio(n, d)
}

fn near(a: Fixed, b: Fixed, tolerance: Fixed) -> bool {
    (a - b).abs() <= tolerance
}

/// Two unit balls on static bodies at x = 0 and x = 4.
fn two_balls() -> (World, BodyHandle, BodyHandle) {
    let mut world = World::new(WorldConfig::default());
    let mut make = |x: i32| {
        let b = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(x, 0, 0)));
        world
            .create_collider(b, &ColliderDesc::sphere(Fixed::ONE))
            .unwrap();
        b
    };
    let (a, b) = (make(0), make(4));
    (world, a, b)
}

fn ignoring(body: BodyHandle) -> QueryFilter {
    QueryFilter {
        ignore_body: Some(body),
        ..QueryFilter::default()
    }
}

#[test]
fn shape_queries_skip_the_ignored_body() {
    let (world, a, b) = two_balls();
    let probe = Shape::Sphere {
        radius: Fixed::HALF,
    };
    let all = QueryFilter::default();

    // Swept from the left: meets ball A unless A is ignored, then B.
    let start = Transform3::from_translation(Vec3::from_ints(-4, 0, 0));
    let travel = Vec3::from_ints(10, 0, 0);
    assert_eq!(
        world.cast_shape(&probe, start, travel, &all).unwrap().body,
        a
    );
    let past = world
        .cast_shape(&probe, start, travel, &ignoring(a))
        .unwrap();
    assert_eq!(past.body, b);
    // B's surface is at x = 3; the probe's centre is half a metre short: 6.5 of 10 m.
    assert!(
        near(past.fraction, f(65, 100), f(1, 100)),
        "{}",
        past.fraction.to_f32()
    );

    // A box spanning both overlaps both, or only B.
    let wide = Shape::Box {
        half_extents: Vec3::new(Fixed::from_int(3), Fixed::HALF, Fixed::HALF),
    };
    let middle = Transform3::from_translation(Vec3::from_ints(2, 0, 0));
    let mut found = Vec::new();
    world.overlap_shape(&wide, middle, &all, &mut found);
    assert_eq!(found.len(), 2);
    world.overlap_shape(&wide, middle, &ignoring(a), &mut found);
    assert_eq!(found, world.body_colliders(b).to_vec());

    let mut contacts = Vec::new();
    world.shape_contacts(&wide, middle, f(1, 100), &all, &mut contacts);
    assert!(contacts.iter().any(|c| c.body == a) && contacts.iter().any(|c| c.body == b));
    world.shape_contacts(&wide, middle, f(1, 100), &ignoring(b), &mut contacts);
    assert!(!contacts.is_empty() && contacts.iter().all(|c| c.body == a));
}

#[test]
fn the_closest_point_is_on_the_nearest_visible_collider() {
    let (world, a, b) = two_balls();
    let query = Vec3::from_ints(1, 2, 0);
    let all = QueryFilter::default();
    let hit = world
        .closest_point(query, Fixed::from_int(10), &all)
        .unwrap();
    assert_eq!(hit.body, a, "sqrt(5) - 1 from A, sqrt(13) - 1 from B");
    assert!(near(hit.distance, f(1236, 1000), f(1, 100)));
    let other = world
        .closest_point(query, Fixed::from_int(10), &ignoring(a))
        .unwrap();
    assert_eq!(other.body, b);
    assert!(near(other.distance, f(2606, 1000), f(1, 100)));
    // Within a reach that only A's surface is inside of, B is not reported.
    assert!(world.closest_point(query, f(2, 1), &ignoring(a)).is_none());
}

#[test]
fn the_closest_point_on_a_mesh_is_on_its_nearest_triangle() {
    let mut world = World::new(WorldConfig::default());
    let floor = world.create_body(&BodyDesc::fixed());
    // Two triangles of a 4 m square at y = 0.
    let sheet = TriMesh::new(
        vec![
            Vec3::from_ints(-2, 0, -2),
            Vec3::from_ints(2, 0, -2),
            Vec3::from_ints(2, 0, 2),
            Vec3::from_ints(-2, 0, 2),
        ],
        &[[0, 3, 2], [0, 2, 1]],
    )
    .unwrap();
    world
        .create_collider(floor, &ColliderDesc::new(Shape::Mesh(Arc::new(sheet))))
        .unwrap();
    for (x, z) in [(1, -1), (-1, 1)] {
        let at = Vec3::new(Fixed::from_int(x), Fixed::ONE, Fixed::from_int(z));
        let hit = world
            .closest_point(at, Fixed::from_int(3), &QueryFilter::default())
            .unwrap();
        assert!(
            near(hit.distance, Fixed::ONE, f(1, 100)),
            "{}",
            hit.distance.to_f32()
        );
        assert!(near(hit.point.x, Fixed::from_int(x), f(1, 100)));
        assert!(near(hit.point.z, Fixed::from_int(z), f(1, 100)));
        assert!(hit.normal.y > f(99, 100));
    }
    // A point lying on the surface is at distance zero from it, not out of reach.
    let on_surface = Vec3::new(Fixed::HALF, Fixed::ZERO, Fixed::HALF);
    let hit = world
        .closest_point(on_surface, Fixed::ONE, &QueryFilter::default())
        .unwrap();
    assert_eq!(hit.distance, Fixed::ZERO);
    assert_eq!(hit.point, on_surface);
    assert_eq!(hit.normal, Vec3::Y);
}

#[test]
fn every_ray_hit_is_listed_and_a_near_miss_is_not() {
    let (world, a, b) = two_balls();
    let mut hits = Vec::new();
    world.cast_ray_all(
        Vec3::from_ints(-5, 0, 0),
        Vec3::X,
        Fixed::from_int(20),
        &QueryFilter::default(),
        &mut hits,
    );
    let bodies: Vec<BodyHandle> = hits.iter().map(|h| h.body).collect();
    assert_eq!(bodies.len(), 2);
    assert!(bodies.contains(&a) && bodies.contains(&b));
    world.cast_ray_all(
        Vec3::from_ints(-5, 0, 0),
        Vec3::X,
        Fixed::from_int(20),
        &ignoring(a),
        &mut hits,
    );
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].body, b);
    // Through the corner of the balls' boxes but outside the balls themselves.
    let corner = Vec3::new(-Fixed::from_int(5), f(9, 10), f(9, 10));
    world.cast_ray_all(
        corner,
        Vec3::X,
        Fixed::from_int(20),
        &QueryFilter::default(),
        &mut hits,
    );
    assert_eq!(hits.len(), 0, "0.9^2 + 0.9^2 > 1: a miss");
}

#[test]
fn a_shape_cast_from_inside_another_hits_it_at_once() {
    let (world, a, _) = two_balls();
    let probe = Shape::Sphere {
        radius: Fixed::HALF,
    };
    // Starting exactly at ball A's centre: no direction separates them, and the cast
    // reports the hit at the start, facing back along the motion.
    let hit = world
        .cast_shape(
            &probe,
            Transform3::IDENTITY,
            Vec3::from_ints(0, 0, 3),
            &QueryFilter::default(),
        )
        .unwrap();
    assert_eq!(hit.body, a);
    assert_eq!(hit.fraction, Fixed::ZERO);
    assert_eq!(hit.normal, -Vec3::Z);
}

#[test]
fn the_closest_point_skips_a_mesh_whose_triangles_are_all_out_of_reach() {
    let mut world = World::new(WorldConfig::default());
    let floor = world.create_body(&BodyDesc::fixed());
    // Two small triangles ten metres apart: their mesh's box covers the space between.
    let pair = TriMesh::new(
        vec![
            Vec3::from_ints(-5, 0, 0),
            Vec3::from_ints(-4, 0, 0),
            Vec3::from_ints(-5, 0, -1),
            Vec3::from_ints(4, 0, 0),
            Vec3::from_ints(5, 0, 0),
            Vec3::from_ints(4, 0, -1),
        ],
        &[[0, 1, 2], [3, 4, 5]],
    )
    .unwrap();
    world
        .create_collider(floor, &ColliderDesc::new(Shape::Mesh(Arc::new(pair))))
        .unwrap();
    let query = Vec3::new(Fixed::ZERO, Fixed::HALF, Fixed::ZERO);
    assert!(
        world
            .closest_point(query, Fixed::ONE, &QueryFilter::default())
            .is_none()
    );
    let far = world
        .closest_point(query, Fixed::from_int(6), &QueryFilter::default())
        .unwrap();
    assert!(
        near(far.distance, f(4031, 1000), f(1, 100)),
        "{}",
        far.distance.to_f32()
    );
}

#[test]
fn queries_with_caller_scratch_match_and_accept_can_exclude_several_bodies() {
    let (world, a, b) = two_balls();
    let probe = Shape::Sphere { radius: f(1, 2) };
    let filter = QueryFilter::default();
    let mut scratch = QueryScratch::default();
    // A sweep from far left along +X meets ball A first.
    let start = Transform3::from_translation(Vec3::from_ints(-4, 0, 0));
    let travel = Vec3::from_ints(12, 0, 0);
    let plain = world.cast_shape(&probe, start, travel, &filter).unwrap();
    for _ in 0..2 {
        let with = world
            .cast_shape_with(&probe, start, travel, &filter, &mut scratch)
            .unwrap();
        assert_eq!(
            (with.body, with.fraction, with.point),
            (plain.body, plain.fraction, plain.point)
        );
    }
    assert_eq!(plain.body, a);
    // Excluding A finds B; excluding both finds nothing.
    let past_a = world
        .cast_shape_where(
            &probe,
            start,
            travel,
            &filter,
            &mut |body, _| body != a,
            &mut scratch,
        )
        .unwrap();
    assert_eq!(past_a.body, b);
    let none = world.cast_shape_where(
        &probe,
        start,
        travel,
        &filter,
        &mut |body, _| body != a && body != b,
        &mut scratch,
    );
    assert!(none.is_none());
    // Contacts, overlaps and the closest point agree with the plain forms.
    let at = Transform3::from_translation(Vec3::new(f(13, 10), Fixed::ZERO, Fixed::ZERO));
    let (mut plain_contacts, mut with_contacts) = (Vec::new(), Vec::new());
    world.shape_contacts(&probe, at, f(1, 10), &filter, &mut plain_contacts);
    world.shape_contacts_with(
        &probe,
        at,
        f(1, 10),
        &filter,
        &mut scratch,
        &mut with_contacts,
    );
    assert_ne!(plain_contacts.len(), 0, "the probe touches A");
    assert_eq!(plain_contacts.len(), with_contacts.len());
    for (p, w) in plain_contacts.iter().zip(&with_contacts) {
        assert_eq!(
            (p.collider, p.point, p.normal, p.depth),
            (w.collider, w.point, w.normal, w.depth)
        );
    }
    world.shape_contacts_where(
        &probe,
        at,
        f(1, 10),
        &filter,
        &mut |body, _| body != a,
        &mut scratch,
        &mut with_contacts,
    );
    assert!(with_contacts.is_empty(), "the only contact was with A");
    let (mut plain_overlaps, mut with_overlaps) = (Vec::new(), Vec::new());
    world.overlap_shape(&probe, at, &filter, &mut plain_overlaps);
    world.overlap_shape_with(&probe, at, &filter, &mut scratch, &mut with_overlaps);
    assert_eq!(plain_overlaps, with_overlaps);
    let point = Vec3::from_ints(2, 1, 0);
    let plain_point = world
        .closest_point(point, Fixed::from_int(4), &filter)
        .unwrap();
    let with_point = world
        .closest_point_with(point, Fixed::from_int(4), &filter, &mut scratch)
        .unwrap();
    assert_eq!(
        (plain_point.body, plain_point.point),
        (with_point.body, with_point.point)
    );
}

#[test]
fn every_query_takes_an_accept_predicate() {
    // Balls A (x = 0) and B (x = 4): a predicate that refuses A makes every query see B only.
    let (world, a, b) = two_balls();
    let filter = QueryFilter::default();
    let mut not_a = |body: BodyHandle, _| body != a;
    let origin = Vec3::from_ints(-4, 0, 0);
    let hit = world
        .cast_ray_where(origin, Vec3::X, Fixed::from_int(20), &filter, &mut not_a)
        .unwrap();
    assert_eq!(hit.body, b);
    let mut all = Vec::new();
    world.cast_ray_all_where(
        origin,
        Vec3::X,
        Fixed::from_int(20),
        &filter,
        &mut not_a,
        &mut all,
    );
    assert_eq!(all.iter().map(|h| h.body).collect::<Vec<_>>(), vec![b]);
    let mut scratch = QueryScratch::default();
    let mut over = Vec::new();
    let big = Shape::Sphere {
        radius: Fixed::from_int(4),
    };
    world.overlap_shape_where(
        &big,
        Transform3::from_translation(Vec3::from_ints(2, 0, 0)),
        &filter,
        &mut not_a,
        &mut scratch,
        &mut over,
    );
    assert_eq!(over.len(), 1);
    let near = world
        .closest_point_where(
            Vec3::from_ints(1, 2, 0),
            Fixed::from_int(10),
            &filter,
            &mut not_a,
            &mut scratch,
        )
        .unwrap();
    assert_eq!(near.body, b);
}
