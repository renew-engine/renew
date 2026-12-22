//! Regression tests for collision detection and scene queries.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::similar_names,
    clippy::too_many_lines,
    clippy::many_single_char_names
)]

use renew_fixed::{Angle, Fixed, Quat, Transform3, Vec3};
use renew_rigid::{
    BodyDesc, BodyHandle, ColliderDesc, ConvexHull, HeightField, QueryFilter, RigidError, Shape,
    ShapeContact, TriMesh, World, WorldConfig,
};
use std::sync::Arc;

fn f(n: i32, d: i32) -> Fixed {
    Fixed::from_ratio(n, d)
}

fn dt() -> Fixed {
    f(1, 60)
}

fn v(x: Fixed, y: Fixed, z: Fixed) -> Vec3 {
    Vec3::new(x, y, z)
}

fn near(a: Fixed, b: Fixed, tolerance: Fixed) -> bool {
    (a - b).abs() <= tolerance
}

fn at(p: Vec3) -> Transform3 {
    Transform3::from_translation(p)
}

/// A small deterministic generator for test inputs.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    /// A value in `[lo, hi)` with a resolution of one part in 2^16 of the span.
    fn range(&mut self, lo: Fixed, hi: Fixed) -> Fixed {
        let t = Fixed::from_bits((self.next() & 0xFFFF) as i64);
        lo + (hi - lo) * t
    }
}

/// A world holding one static collider of `shape` at `pose`.
fn world_with_static(shape: Shape, pose: Transform3) -> (World, BodyHandle) {
    let mut world = World::new(WorldConfig::default());
    let body = world.create_body(
        &BodyDesc::fixed()
            .at(pose.translation)
            .rotated(pose.rotation),
    );
    world
        .create_collider(body, &ColliderDesc::new(shape))
        .unwrap();
    (world, body)
}

/// A flat square mesh floor at height zero made of `cells` by `cells` squares of `size` metres,
/// centred on the origin, facing up.
fn grid_mesh(cells: u32, size: Fixed) -> Shape {
    let half = size * Fixed::from_int(cells as i32) * Fixed::HALF;
    let mut vertices = Vec::new();
    for z in 0..=cells {
        for x in 0..=cells {
            vertices.push(v(
                size * Fixed::from_int(x as i32) - half,
                Fixed::ZERO,
                size * Fixed::from_int(z as i32) - half,
            ));
        }
    }
    let mut indices = Vec::new();
    let row = cells + 1;
    for z in 0..cells {
        for x in 0..cells {
            let i = z * row + x;
            indices.push([i, i + row, i + row + 1]);
            indices.push([i, i + row + 1, i + 1]);
        }
    }
    Shape::Mesh(Arc::new(TriMesh::new(vertices, &indices).unwrap()))
}

// ---- contacts and overlaps ----

fn contacts(world: &World, shape: &Shape, pose: Transform3, margin: Fixed) -> Vec<ShapeContact> {
    let mut out = Vec::new();
    world.shape_contacts(shape, pose, margin, &QueryFilter::default(), &mut out);
    out
}

fn overlaps(world: &World, shape: &Shape, pose: Transform3) -> bool {
    let mut out = Vec::new();
    world.overlap_shape(shape, pose, &QueryFilter::default(), &mut out);
    !out.is_empty()
}

fn ball(radius: Fixed) -> Shape {
    Shape::Sphere { radius }
}

fn cube(half: Fixed) -> Shape {
    Shape::Box {
        half_extents: Vec3::splat(half),
    }
}

fn cube_hull(half: Fixed) -> Shape {
    let mut points = Vec::new();
    for i in 0..8 {
        let s = |bit: i32| if i & bit == 0 { -half } else { half };
        points.push(v(s(1), s(2), s(4)));
    }
    Shape::Convex(Arc::new(ConvexHull::from_points(&points).unwrap()))
}

fn flat_field() -> Shape {
    Shape::HeightField(Arc::new(
        HeightField::new(9, 9, Vec3::splat(Fixed::ONE), vec![Fixed::ZERO; 81]).unwrap(),
    ))
}

/// Flat floors of every kind with their surface at height zero around the origin.
fn floors() -> Vec<(&'static str, World)> {
    vec![
        ("plane", world_with_static(Shape::Plane, at(Vec3::ZERO)).0),
        (
            "box",
            world_with_static(
                Shape::Box {
                    half_extents: v(Fixed::from_int(5), Fixed::HALF, Fixed::from_int(5)),
                },
                at(v(Fixed::ZERO, -Fixed::HALF, Fixed::ZERO)),
            )
            .0,
        ),
        (
            "mesh",
            world_with_static(grid_mesh(8, Fixed::ONE), at(Vec3::ZERO)).0,
        ),
        (
            "height field",
            world_with_static(flat_field(), at(Vec3::from_ints(-4, 0, -4))).0,
        ),
    ]
}

#[test]
fn a_shape_hovering_within_the_margin_reports_its_gap_on_every_floor() {
    // Each shape with its lowest point 0.4 m above the floor, asked with a 0.5 m margin: the
    // step relies on this to stop a fast body before it arrives.
    let tenth = f(1, 10);
    let shapes = [
        ("ball", ball(tenth), f(5, 10)),
        (
            "capsule",
            Shape::Capsule {
                half_height: f(2, 10),
                radius: tenth,
            },
            f(7, 10),
        ),
        ("box", cube(tenth), f(5, 10)),
        (
            "cylinder",
            Shape::Cylinder {
                half_height: tenth,
                radius: tenth,
            },
            f(5, 10),
        ),
        ("hull", cube_hull(tenth), f(5, 10)),
    ];
    for (floor, world) in floors() {
        for (name, shape, height) in &shapes {
            let pose = at(v(f(3, 10), *height, f(2, 10)));
            let found = contacts(&world, shape, pose, Fixed::HALF);
            assert!(!found.is_empty(), "{name} over {floor}: no contact");
            for c in &found {
                assert!(
                    c.normal.y > f(99, 100) && near(c.depth, -f(4, 10), f(2, 1000)),
                    "{name} over {floor}: normal {:?}, depth {}",
                    c.normal,
                    c.depth.to_f32()
                );
            }
            // Beyond the margin there is nothing.
            let far = at(v(f(3, 10), *height + f(2, 10), f(2, 10)));
            assert!(
                contacts(&world, shape, far, Fixed::HALF).is_empty(),
                "{name} over {floor}: contact beyond the margin"
            );
        }
    }
}

#[test]
fn a_shape_whose_centre_sank_under_a_mesh_floor_is_still_pushed_up() {
    let thin = Shape::Box {
        half_extents: v(Fixed::HALF, f(5, 1000), f(1, 10)),
    };
    for (floor, world) in floors() {
        if floor == "plane" || floor == "box" {
            continue;
        }
        // A plank 1 cm thick with its centre 2 mm under the surface, a ball of radius 4 mm
        // with its centre 1 mm under, and a coin lying flat with its centre half a millimetre under.
        let coin = Shape::Cylinder {
            half_height: f(1, 1000),
            radius: f(12, 1000),
        };
        let cases = [
            ("plank", &thin, -f(2, 1000), f(7, 1000)),
            ("ball", &ball(f(4, 1000)), -f(1, 1000), f(5, 1000)),
            ("coin", &coin, -f(5, 10_000), f(15, 10_000)),
        ];
        for (name, shape, y, depth) in cases {
            let found = contacts(&world, shape, at(v(f(3, 10), y, f(2, 10))), Fixed::ZERO);
            assert!(!found.is_empty(), "{name} in {floor}: fell through");
            for c in &found {
                assert!(
                    c.normal.y > f(99, 100) && near(c.depth, depth, f(1, 1000)),
                    "{name} in {floor}: normal {:?}, depth {}",
                    c.normal,
                    c.depth.to_f32()
                );
            }
        }
        // Wholly under the surface, or coming up from below without reaching it: it passes.
        for y in [-f(2, 10), -f(6, 100)] {
            let under = contacts(
                &world,
                &ball(f(5, 100)),
                at(v(f(3, 10), y, f(2, 10))),
                f(2, 100),
            );
            assert!(
                under.is_empty(),
                "{floor}: a ball under the surface was held"
            );
        }
    }
}

#[test]
fn a_two_sided_sheet_holds_a_sunk_shape_from_one_side_only() {
    let corners = vec![
        Vec3::from_ints(-4, 0, -4),
        Vec3::from_ints(4, 0, -4),
        Vec3::from_ints(4, 0, 4),
        Vec3::from_ints(-4, 0, 4),
    ];
    let sheet = Shape::Mesh(Arc::new(
        TriMesh::two_sided(corners, &[[0, 3, 2], [0, 2, 1]]).unwrap(),
    ));
    let (world, _) = world_with_static(sheet, at(Vec3::ZERO));
    let thin = Shape::Box {
        half_extents: v(Fixed::HALF, f(5, 1000), f(1, 10)),
    };
    for (y, up) in [(f(2, 1000), true), (-f(2, 1000), false)] {
        let found = contacts(&world, &thin, at(v(f(3, 10), y, f(2, 10))), Fixed::ZERO);
        assert_ne!(found.len(), 0);
        for c in &found {
            assert!(
                (c.normal.y > f(99, 100)) == up && c.normal.y.abs() > f(99, 100),
                "centre at {}: pushed along {:?}",
                y.to_f32(),
                c.normal
            );
            assert!(
                near(c.depth, f(3, 1000), f(1, 1000)),
                "depth {}",
                c.depth.to_f32()
            );
        }
    }
    // A wall 3 mm thick with a face on each side: a plank lying on the upper face, sunk far
    // enough to reach out through the lower one, is held by the upper face alone.
    let low = -f(3, 1000);
    let slab = Shape::Mesh(Arc::new(
        TriMesh::new(
            vec![
                Vec3::from_ints(-4, 0, -4),
                Vec3::from_ints(4, 0, -4),
                Vec3::from_ints(4, 0, 4),
                Vec3::from_ints(-4, 0, 4),
                v(-Fixed::from_int(4), low, -Fixed::from_int(4)),
                v(Fixed::from_int(4), low, -Fixed::from_int(4)),
                v(Fixed::from_int(4), low, Fixed::from_int(4)),
                v(-Fixed::from_int(4), low, Fixed::from_int(4)),
            ],
            &[[0, 3, 2], [0, 2, 1], [4, 6, 7], [4, 5, 6]],
        )
        .unwrap(),
    ));
    let (world, _) = world_with_static(slab, at(Vec3::ZERO));
    let found = contacts(
        &world,
        &thin,
        at(v(f(3, 10), f(1, 1000), f(2, 10))),
        Fixed::ZERO,
    );
    assert_ne!(found.len(), 0);
    for c in &found {
        assert!(
            c.normal.y > f(99, 100) && near(c.depth, f(4, 1000), f(1, 1000)),
            "{c:?}"
        );
    }
}

#[test]
fn thin_and_small_bodies_rest_on_a_mesh_floor() {
    for floor in [grid_mesh(8, Fixed::ONE), flat_field()] {
        let offset = if matches!(floor, Shape::HeightField(_)) {
            Vec3::from_ints(-4, 0, -4)
        } else {
            Vec3::ZERO
        };
        let (mut world, _) = world_with_static(floor, at(offset));
        let plank = world.create_body(&BodyDesc::dynamic().at(v(f(3, 10), f(6, 1000), f(2, 10))));
        world
            .create_collider(
                plank,
                &ColliderDesc::cuboid(v(Fixed::HALF, f(5, 1000), f(1, 10))),
            )
            .unwrap();
        let pea =
            world.create_body(&BodyDesc::dynamic().at(v(-Fixed::ONE, f(5, 1000), -Fixed::ONE)));
        world
            .create_collider(pea, &ColliderDesc::sphere(f(4, 1000)))
            .unwrap();
        for _ in 0..300 {
            world.step(dt());
        }
        for (name, body) in [("plank", plank), ("pea", pea)] {
            let y = world.body(body).unwrap().position().y;
            assert!(y > -f(1, 100), "{name} fell through: y = {}", y.to_f32());
        }
    }
}

#[test]
fn a_ball_arriving_faster_than_its_radius_per_step_is_caught_by_a_mesh() {
    // 5 m/s is 8.3 cm a step for a ball of radius 5 cm: from some heights its centre is
    // under the surface at the end of the step in which it arrives.
    let (mut world, _) = world_with_static(grid_mesh(8, Fixed::ONE), at(Vec3::ZERO));
    let mut balls = Vec::new();
    for i in 0..40 {
        let x = Fixed::from_int(i % 8 - 4) * f(8, 10) + f(4, 10);
        let z = Fixed::from_int(i / 8 - 2) * f(8, 10);
        let y = f(3, 10) + f(i, 500);
        let body = world.create_body(
            &BodyDesc::dynamic()
                .at(v(x, y, z))
                .with_velocity(v(Fixed::ZERO, -Fixed::from_int(5), Fixed::ZERO), Vec3::ZERO),
        );
        world
            .create_collider(body, &ColliderDesc::sphere(f(5, 100)))
            .unwrap();
        balls.push(body);
    }
    for _ in 0..60 {
        world.step(dt());
    }
    let lost = balls
        .iter()
        .filter(|b| world.body(**b).unwrap().position().y < -f(3, 10))
        .count();
    assert_eq!(lost, 0, "{lost} of 40 balls went through the mesh");
}

#[test]
fn fast_and_thin_bodies_do_not_fall_through_mesh_or_box_floors() {
    // Balls dropped straight down without continuous collision, from forty slightly
    // different heights each, and a plank dropped a metre.
    let cases: [(Fixed, i32); 3] = [(f(5, 100), 10), (f(5, 100), 20), (f(2, 100), 8)];
    for (floor, mut world) in floors() {
        if floor == "plane" {
            continue;
        }
        let mut bodies = Vec::new();
        for (k, (radius, speed)) in cases.iter().enumerate() {
            for i in 0..40 {
                let x = Fixed::from_int(i % 8) * f(6, 10) - f(21, 10);
                let z = Fixed::from_int(i / 8) * f(4, 10) - f(3, 1)
                    + Fixed::from_int(k as i32) * f(21, 10);
                let y = f(4, 10) + f(i, 400);
                let body = world.create_body(&BodyDesc::dynamic().at(v(x, y, z)).with_velocity(
                    v(Fixed::ZERO, -Fixed::from_int(*speed), Fixed::ZERO),
                    Vec3::ZERO,
                ));
                world
                    .create_collider(body, &ColliderDesc::sphere(*radius))
                    .unwrap();
                bodies.push(("ball", body));
            }
        }
        let plank = world.create_body(&BodyDesc::dynamic().at(v(f(33, 10), Fixed::ONE, f(31, 10))));
        world
            .create_collider(
                plank,
                &ColliderDesc::cuboid(v(f(3, 10), f(1, 100), f(1, 10))),
            )
            .unwrap();
        bodies.push(("plank", plank));
        for _ in 0..120 {
            world.step(dt());
        }
        for (name, body) in bodies {
            let y = world.body(body).unwrap().position().y;
            assert!(
                y > -f(1, 10),
                "{name} went through the {floor} floor: y = {}",
                y.to_f32()
            );
        }
    }
}

#[test]
fn a_dropped_coin_rests_on_every_floor() {
    // 2 mm thick: it must never come to rest wholly under the surface, where a one-sided
    // triangle would rightly count it as behind.
    for (floor, mut world) in floors() {
        let coin = world.create_body(&BodyDesc::dynamic().at(v(-f(33, 10), f(3, 10), f(33, 10))));
        world
            .create_collider(coin, &ColliderDesc::cylinder(f(1, 1000), f(12, 1000)))
            .unwrap();
        for _ in 0..120 {
            world.step(dt());
        }
        let y = world.body(coin).unwrap().position().y;
        assert!(
            y > -f(1, 1000),
            "the coin sank into or through the {floor} floor: y = {}",
            y.to_f32()
        );
    }
}

#[test]
fn a_small_or_thin_box_on_a_plane_is_carried_by_its_underside() {
    let (world, _) = world_with_static(Shape::Plane, at(Vec3::ZERO));
    // A 2 cm cube lying flat, 4 mm deep, asked with a margin as large as the cube.
    let found = contacts(
        &world,
        &cube(f(1, 100)),
        at(v(Fixed::ZERO, f(6, 1000), Fixed::ZERO)),
        f(2, 100),
    );
    assert_eq!(found.len(), 4);
    for c in &found {
        assert!(
            near(c.depth, f(4, 1000), f(2, 10_000)),
            "depth {}",
            c.depth.to_f32()
        );
    }
    // A plank 1.6 cm thick, 1 mm deep: its four bottom corners, one in each quadrant.
    let plank = Shape::Box {
        half_extents: v(Fixed::HALF, f(8, 1000), f(1, 10)),
    };
    let found = contacts(
        &world,
        &plank,
        at(v(Fixed::ZERO, f(7, 1000), Fixed::ZERO)),
        f(2, 100),
    );
    assert_eq!(found.len(), 4);
    let mut quadrants = 0;
    for c in &found {
        assert!(
            near(c.depth, f(1, 1000), f(2, 10_000)),
            "depth {}",
            c.depth.to_f32()
        );
        assert!(near(c.point.x.abs(), Fixed::HALF, f(1, 1000)));
        quadrants |=
            1 << (usize::from(c.point.x > Fixed::ZERO) * 2 + usize::from(c.point.z > Fixed::ZERO));
    }
    assert_eq!(quadrants, 0b1111);
    // A coin lying flat is carried by the rim of its lower face, not by both faces.
    let coin = Shape::Cylinder {
        half_height: f(1, 1000),
        radius: f(12, 1000),
    };
    let found = contacts(
        &world,
        &coin,
        at(v(Fixed::ZERO, f(5, 10_000), Fixed::ZERO)),
        f(2, 100),
    );
    assert_eq!(found.len(), 4);
    for c in &found {
        assert!(
            near(c.depth, f(5, 10_000), f(1, 10_000)),
            "depth {}",
            c.depth.to_f32()
        );
    }
}

#[test]
fn a_two_centimetre_cube_comes_to_rest_on_a_plane() {
    let (mut world, _) = world_with_static(Shape::Plane, at(Vec3::ZERO));
    let body = world.create_body(&BodyDesc::dynamic().at(v(Fixed::ZERO, f(12, 1000), Fixed::ZERO)));
    world
        .create_collider(body, &ColliderDesc::cuboid(Vec3::splat(f(1, 100))))
        .unwrap();
    let mut worst_spin = Fixed::ZERO;
    for step in 0..600 {
        world.step(dt());
        if step >= 300 {
            worst_spin = worst_spin.max(world.body(body).unwrap().angular_velocity().length());
        }
    }
    assert!(
        worst_spin < Fixed::ONE,
        "still turning at {} rad/s",
        worst_spin.to_f32()
    );
    let y = world.body(body).unwrap().position().y;
    assert!(y > Fixed::ZERO && y < f(15, 1000), "y = {}", y.to_f32());
}

#[test]
fn a_ball_centred_inside_a_box_is_pushed_out_through_the_nearest_face() {
    let r = f(1, 10);
    for half in [
        v(Fixed::from_int(20), Fixed::HALF, Fixed::from_int(20)),
        v(f(5, 1000), Fixed::from_int(50), Fixed::from_int(50)),
    ] {
        let (world, _) = world_with_static(Shape::Box { half_extents: half }, at(Vec3::ZERO));
        let mut rng = Lcg(11);
        let mut tested = 0;
        for _ in 0..2000 {
            let c = v(
                rng.range(-half.x, half.x),
                rng.range(-half.y, half.y),
                rng.range(-half.z, half.z),
            );
            // Distance to the nearest face on each axis; skip centres with no clear nearest.
            let d = [half.x - c.x.abs(), half.y - c.y.abs(), half.z - c.z.abs()];
            let axis = (0..3).min_by_key(|i| d[*i]).unwrap();
            if (0..3).any(|i| i != axis && d[i] - d[axis] < f(2, 1000)) {
                continue;
            }
            tested += 1;
            let comp = |p: Vec3| [p.x, p.y, p.z][axis];
            let sign = if comp(c) >= Fixed::ZERO {
                Fixed::ONE
            } else {
                -Fixed::ONE
            };
            let found = contacts(&world, &ball(r), at(c), Fixed::ZERO);
            assert_eq!(found.len(), 1, "centre {c:?}");
            assert!(
                comp(found[0].normal) * sign > f(999, 1000)
                    && near(found[0].depth, d[axis] + r, f(1, 1000)),
                "centre {c:?}: normal {:?}, depth {} (expected axis {axis}, depth {})",
                found[0].normal,
                found[0].depth.to_f32(),
                (d[axis] + r).to_f32()
            );
        }
        assert!(tested > 1000);
    }
    // One centre that used to be pushed out sideways and down.
    let (world, _) = world_with_static(
        Shape::Box {
            half_extents: v(Fixed::from_int(20), Fixed::HALF, Fixed::from_int(20)),
        },
        at(Vec3::ZERO),
    );
    let c = v(-f(98_875, 10_000), f(2466, 10_000), f(20_164, 10_000));
    let found = contacts(&world, &ball(r), at(c), Fixed::ZERO);
    assert_eq!(found.len(), 1);
    assert!(found[0].normal.y > f(999, 1000) && near(found[0].depth, f(3534, 10_000), f(1, 1000)));
    // A capsule wholly inside is pushed out the same way: its ends are 0.2 and 0.8 under the
    // top, and each is reported with its own depth.
    let capsule = Shape::Capsule {
        half_height: f(3, 10),
        radius: r,
    };
    let found = contacts(
        &world,
        &capsule,
        at(v(Fixed::from_int(3), f(1, 10), -Fixed::from_int(4))),
        Fixed::ZERO,
    );
    assert_ne!(found.len(), 0);
    for c in &found {
        assert!(c.normal.y > f(99, 100) && c.depth > f(15, 100), "{c:?}");
    }
    let deepest = found.iter().map(|c| c.depth).max().unwrap();
    assert!(near(deepest, f(8, 10), f(2, 1000)), "{}", deepest.to_f32());
}

#[test]
fn a_ball_on_a_capsule_axis_and_capsules_along_one_line_overlap() {
    let capsule = Shape::Capsule {
        half_height: Fixed::ONE,
        radius: f(3, 10),
    };
    let (world, _) = world_with_static(capsule, at(Vec3::ZERO));
    let probe = ball(f(2, 10));
    // Exactly on the axis: no direction in the geometry, but still an overlap of 0.5.
    let on_axis = at(v(Fixed::ZERO, Fixed::HALF, Fixed::ZERO));
    assert!(overlaps(&world, &probe, on_axis));
    let found = contacts(&world, &probe, on_axis, Fixed::ZERO);
    assert_eq!(found.len(), 1);
    assert!(near(found[0].depth, Fixed::HALF, f(1, 1000)));
    assert!(
        found[0].normal.y.abs() < f(1, 100),
        "normal {:?}",
        found[0].normal
    );
    assert!(near(found[0].normal.length(), Fixed::ONE, f(1, 1000)));
    // A millimetre off the axis the answer is nearly the same.
    let found = contacts(
        &world,
        &probe,
        at(v(f(1, 1000), Fixed::HALF, Fixed::ZERO)),
        Fixed::ZERO,
    );
    assert_eq!(found.len(), 1);
    assert!(near(found[0].depth, f(499, 1000), f(1, 1000)) && found[0].normal.x > f(99, 100));
    // A blast sphere at the capsule's own position finds it, whatever its radius.
    for radius in [f(1, 100), Fixed::ONE, Fixed::from_int(30)] {
        assert!(overlaps(&world, &ball(radius), at(Vec3::ZERO)));
    }
    // Two capsules along one line, their inner segments overlapping.
    let other = Shape::Capsule {
        half_height: Fixed::HALF,
        radius: f(2, 10),
    };
    let coaxial = at(v(Fixed::ZERO, f(7, 10), Fixed::ZERO));
    assert!(overlaps(&world, &other, coaxial));
    let found = contacts(&world, &other, coaxial, Fixed::ZERO);
    assert_ne!(found.len(), 0);
    for c in &found {
        assert!(
            near(c.depth, Fixed::HALF, f(1, 1000)) && c.normal.y.abs() < f(1, 100),
            "{c:?}"
        );
    }
    // The same answer on every call.
    assert_eq!(found, contacts(&world, &other, coaxial, Fixed::ZERO));
}

#[test]
fn a_cylinder_collides_as_a_cylinder_up_to_its_rim() {
    let cylinder = Shape::Cylinder {
        half_height: Fixed::HALF,
        radius: Fixed::HALF,
    };
    let (world, _) = world_with_static(cylinder.clone(), at(Vec3::ZERO));
    // Just inside the rim: the point query, a small ball and a small box all agree.
    let inside = v(f(48, 100), f(48, 100), Fixed::ZERO);
    let mut hits = Vec::new();
    world.overlap_point(inside, &QueryFilter::default(), &mut hits);
    assert_eq!(hits.len(), 1);
    assert!(overlaps(&world, &ball(f(1, 100)), at(inside)));
    assert!(overlaps(&world, &cube(f(5, 1000)), at(inside)));
    // A ball of 1 cm whose centre is 5.7 mm outside the rim corner touches it; 2.8 cm out it does not.
    assert!(overlaps(
        &world,
        &ball(f(1, 100)),
        at(v(f(504, 1000), f(504, 1000), Fixed::ZERO))
    ));
    assert!(!overlaps(
        &world,
        &ball(f(1, 100)),
        at(v(f(52, 100), f(52, 100), Fixed::ZERO))
    ));
    // Resting on the flat top near the rim, a small box is carried by the top face.
    let found = contacts(
        &world,
        &cube(f(5, 100)),
        at(v(f(44, 100), f(548, 1000), Fixed::ZERO)),
        Fixed::ZERO,
    );
    assert!(found.len() >= 3, "{found:?}");
    for c in &found {
        assert!(
            c.normal.y > f(999, 1000) && near(c.depth, f(2, 1000), f(5, 10_000)),
            "{c:?}"
        );
    }
    // Tilted 45 degrees over a box floor, its rim is 7.07 mm into the floor when the centre
    // is at 0.700: reported as a few millimetres deep, pushing straight up.
    let (floor, _) = world_with_static(
        Shape::Box {
            half_extents: v(Fixed::from_int(5), Fixed::HALF, Fixed::from_int(5)),
        },
        at(v(Fixed::ZERO, -Fixed::HALF, Fixed::ZERO)),
    );
    let tilted = Transform3::new(
        v(Fixed::ZERO, f(7, 10), Fixed::ZERO),
        Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(45)),
    );
    let found = contacts(&floor, &cylinder, tilted, Fixed::ZERO);
    assert!(
        !found.is_empty(),
        "the tilted cylinder does not touch the floor"
    );
    let deepest = found.iter().map(|c| c.depth).max().unwrap();
    assert!(
        deepest > f(2, 1000) && deepest < f(8, 1000),
        "depth {}",
        deepest.to_f32()
    );
    for c in &found {
        assert!(c.normal.y > f(999, 1000), "{c:?}");
    }
    // Sunk far into the floor it is still pushed up, by about how far it is in.
    let sunk = at(v(Fixed::ZERO, f(2, 10), Fixed::ZERO));
    let found = contacts(&floor, &cylinder, sunk, Fixed::ZERO);
    assert_ne!(found.len(), 0);
    for c in &found {
        assert!(
            c.normal.y > f(99, 100) && near(c.depth, f(3, 10), f(2, 100)),
            "{c:?}"
        );
    }
}

#[test]
fn a_box_set_on_a_cylinder_top_near_the_rim_stays_there() {
    let (mut world, _) = world_with_static(
        Shape::Cylinder {
            half_height: Fixed::HALF,
            radius: Fixed::HALF,
        },
        at(Vec3::ZERO),
    );
    let body = world.create_body(&BodyDesc::dynamic().at(v(f(44, 100), f(551, 1000), Fixed::ZERO)));
    world
        .create_collider(body, &ColliderDesc::cuboid(Vec3::splat(f(5, 100))))
        .unwrap();
    for _ in 0..180 {
        world.step(dt());
    }
    let p = world.body(body).unwrap().position();
    assert!(
        p.y > f(53, 100) && near(p.x, f(44, 100), f(2, 100)),
        "the box slid off: {p:?}"
    );
}

#[test]
fn small_boxes_crossed_edge_to_edge_are_separated_by_the_edge_axis() {
    // Two 2 cm cubes, each turned so an edge leads: one edge along Z, the other along Y.
    let half = f(1, 100);
    let fixed_pose = Transform3::new(
        Vec3::ZERO,
        Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(45)),
    );
    let (world, _) = world_with_static(cube(half), fixed_pose);
    let reach = f(28_284, 1_000_000);
    for (gap, tolerance) in [(f(5, 1000), f(6, 10_000)), (f(88, 10_000), f(6, 10_000))] {
        let pose = Transform3::new(
            v(reach + gap, Fixed::ZERO, Fixed::ZERO),
            Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(45)),
        );
        let found = contacts(&world, &cube(half), pose, f(1, 100));
        assert!(!found.is_empty(), "gap {}", gap.to_f32());
        for c in &found {
            assert!(
                near(c.depth, -gap, tolerance) && c.normal.x > f(99, 100),
                "true gap {}: reported depth {}, normal {:?}",
                gap.to_f32(),
                c.depth.to_f32(),
                c.normal
            );
        }
    }
    // Pressed 2 mm together they overlap by 2 mm.
    let pose = Transform3::new(
        v(reach - f(2, 1000), Fixed::ZERO, Fixed::ZERO),
        Quat::from_axis_angle(Vec3::Y, Angle::from_degrees(45)),
    );
    let found = contacts(&world, &cube(half), pose, Fixed::ZERO);
    assert_ne!(found.len(), 0);
    assert!(
        near(found[0].depth, f(2, 1000), f(6, 10_000)),
        "{:?}",
        found[0]
    );
}

#[test]
fn contacts_between_two_shapes_do_not_depend_on_which_one_asks() {
    // Every pair of convex kinds at random poses, asked both ways round: the normals are
    // unit length and opposite, and the deepest point is as deep either way.
    let shapes = [
        ball(f(3, 10)),
        Shape::Capsule {
            half_height: f(4, 10),
            radius: f(2, 10),
        },
        Shape::Box {
            half_extents: v(f(4, 10), f(2, 10), f(3, 10)),
        },
        Shape::Cylinder {
            half_height: f(3, 10),
            radius: f(3, 10),
        },
        cube_hull(f(3, 10)),
    ];
    let mut rng = Lcg(21);
    let mut touching = 0;
    for round in 0..600 {
        let a = &shapes[round % 5];
        let b = &shapes[(round / 5) % 5];
        let pose = |rng: &mut Lcg, spread: Fixed| {
            let axis = v(
                rng.range(-Fixed::ONE, Fixed::ONE),
                rng.range(-Fixed::ONE, Fixed::ONE),
                rng.range(-Fixed::ONE, Fixed::ONE),
            )
            .normalize()
            .unwrap_or(Vec3::Y);
            Transform3::new(
                v(
                    rng.range(-spread, spread),
                    rng.range(-spread, spread),
                    rng.range(-spread, spread),
                ),
                Quat::from_axis_angle(
                    axis,
                    Angle::from_radians(rng.range(Fixed::ZERO, f(628, 100))),
                ),
            )
        };
        let pose_a = pose(&mut rng, f(6, 10));
        let pose_b = pose(&mut rng, f(1, 10));
        let margin = f(1, 10);
        let (world_b, _) = world_with_static(b.clone(), pose_b);
        let (world_a, _) = world_with_static(a.clone(), pose_a);
        let ab = contacts(&world_b, a, pose_a, margin);
        let ba = contacts(&world_a, b, pose_b, margin);
        assert_eq!(
            ab.is_empty(),
            ba.is_empty(),
            "round {round}: only one of the two finds the other"
        );
        if ab.is_empty() {
            continue;
        }
        touching += 1;
        for c in ab.iter().chain(&ba) {
            assert!(
                near(c.normal.length(), Fixed::ONE, f(2, 1000)) && c.depth >= -margin,
                "round {round}: {c:?}"
            );
        }
        let facing = ab[0].normal.dot(ba[0].normal);
        let deep_ab = ab.iter().map(|c| c.depth).max().unwrap();
        let deep_ba = ba.iter().map(|c| c.depth).max().unwrap();
        assert!(
            facing < -f(98, 100) && near(deep_ab, deep_ba, f(1, 100)),
            "round {round}: normals {:?} and {:?}, depths {} and {}",
            ab[0].normal,
            ba[0].normal,
            deep_ab.to_f32(),
            deep_ba.to_f32()
        );
    }
    assert!(touching > 200, "only {touching} pairs touched");
}

#[test]
fn shapes_slide_across_the_inner_edges_of_a_mesh_without_catching() {
    // Frictionless shapes at 8 m/s diagonally over half-metre cells: every triangle edge
    // they cross continues the surface, so nothing may slow them or lift them.
    let mut world = World::new(WorldConfig::default());
    let ground = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(
            ground,
            &ColliderDesc::new(grid_mesh(40, Fixed::HALF)).with_friction(Fixed::ZERO),
        )
        .unwrap();
    let fifth = f(2, 10);
    let shapes = [
        ("box", cube(fifth), fifth),
        ("ball", ball(fifth), fifth),
        (
            "capsule",
            Shape::Capsule {
                half_height: fifth,
                radius: fifth,
            },
            f(4, 10),
        ),
        (
            "cylinder",
            Shape::Cylinder {
                half_height: fifth,
                radius: fifth,
            },
            fifth,
        ),
        ("hull", cube_hull(fifth), fifth),
    ];
    let speed = v(f(566, 100), Fixed::ZERO, f(566, 100));
    let mut bodies = Vec::new();
    for (i, (name, shape, rest)) in shapes.iter().enumerate() {
        let start = v(
            -Fixed::from_int(6),
            *rest,
            Fixed::from_int(i as i32) * f(13, 10) - Fixed::from_int(8),
        );
        let body = world.create_body(
            &BodyDesc::dynamic()
                .at(start)
                .with_velocity(speed, Vec3::ZERO),
        );
        world
            .create_collider(
                body,
                &ColliderDesc::new(shape.clone()).with_friction(Fixed::ZERO),
            )
            .unwrap();
        bodies.push((*name, body, *rest));
    }
    for step in 0..60 {
        world.step(dt());
        for (name, body, rest) in &bodies {
            let b = world.body(*body).unwrap();
            assert!(
                near(b.position().y, *rest, f(2, 100)) && b.linear_velocity().y.abs() < f(3, 10),
                "step {step}: the {name} left the floor: y = {}, vy = {}",
                b.position().y.to_f32(),
                b.linear_velocity().y.to_f32()
            );
        }
    }
    for (name, body, _) in &bodies {
        let vel = world.body(*body).unwrap().linear_velocity();
        let along = (vel.x + vel.z) * f(7071, 10_000);
        assert!(
            along > f(79, 10) && (vel.x - vel.z).abs() < f(1, 10),
            "the {name} was slowed or turned: {vel:?}"
        );
    }
}

#[test]
fn thin_bodies_across_the_seams_of_a_flat_mesh_rest_as_on_a_plane() {
    // Planks lying across a cell's diagonal, across a cell edge and over a vertex of a
    // floor of 2 m cells: each crossing seam adds contact points on the plank's own edges.
    // They must not cost the plank a corner of its support, which made it rock for ever.
    let placements = [
        (f(3, 10), f(2, 10)),
        (Fixed::ZERO, Fixed::ONE),
        (Fixed::ZERO, Fixed::ZERO),
        (-f(13, 10), f(6, 10)),
    ];
    for (thickness, label) in [(f(25, 1000), "5 cm"), (f(8, 1000), "1.6 cm")] {
        for (x, z) in placements {
            let mut world = World::new(WorldConfig::default());
            let ground = world.create_body(&BodyDesc::fixed());
            world
                .create_collider(ground, &ColliderDesc::new(grid_mesh(8, Fixed::from_int(2))))
                .unwrap();
            let plank = world.create_body(&BodyDesc::dynamic().at(v(x, thickness + f(1, 1000), z)));
            world
                .create_collider(
                    plank,
                    &ColliderDesc::cuboid(v(Fixed::HALF, thickness, f(1, 10)))
                        .with_density(Fixed::from_int(700)),
                )
                .unwrap();
            let mut slept = None;
            for step in 0..240 {
                world.step(dt());
                if world.body(plank).unwrap().is_sleeping() {
                    slept = Some(step);
                    break;
                }
            }
            assert!(
                slept.is_some_and(|s| s < 90),
                "a {label} plank at ({}, {}) did not come to rest: slept at {slept:?}",
                x.to_f32(),
                z.to_f32()
            );
        }
    }
    // Slid across the seams it stays flat.
    let mut world = World::new(WorldConfig::default());
    let ground = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(
            ground,
            &ColliderDesc::new(grid_mesh(16, Fixed::ONE)).with_friction(Fixed::ZERO),
        )
        .unwrap();
    let plank = world.create_body(&BodyDesc::dynamic().at(v(-f(33, 10), f(26, 1000), -f(17, 100))));
    world
        .create_collider(
            plank,
            &ColliderDesc::cuboid(v(Fixed::HALF, f(25, 1000), f(1, 10)))
                .with_mass(f(35, 10))
                .with_friction(Fixed::ZERO),
        )
        .unwrap();
    // Settled first, then pushed along a row of cells.
    for _ in 0..20 {
        world.step(dt());
    }
    assert!(world.set_linear_velocity(plank, v(Fixed::from_int(4), Fixed::ZERO, Fixed::ZERO)));
    let mut turn = Fixed::ZERO;
    for _ in 0..90 {
        world.step(dt());
        turn = turn.max(world.body(plank).unwrap().angular_velocity().length());
    }
    assert!(
        turn < f(5, 100),
        "the sliding plank rocked at {} rad/s",
        turn.to_f32()
    );
}

#[test]
fn a_fast_body_passing_an_edge_is_not_stopped_on_the_extended_face() {
    // Zero gravity: a ball whose straight path clears the far top edge of a box by 5 cm
    // (and by 10 cm past a ledge corner, with gravity) flies on as if the box were not
    // there, though it passes well within the reach speculative contacts are given.
    for with_gravity in [false, true] {
        let mut ends = Vec::new();
        for with_box in [false, true] {
            let config = WorldConfig {
                allow_sleep: false,
                gravity: if with_gravity {
                    WorldConfig::default().gravity
                } else {
                    Vec3::ZERO
                },
                ..WorldConfig::default()
            };
            let mut world = World::new(config);
            let (start, velocity) = if with_gravity {
                if with_box {
                    let ledge = world.create_body(&BodyDesc::fixed().at(v(
                        -Fixed::ONE,
                        Fixed::HALF,
                        Fixed::ZERO,
                    )));
                    world
                        .create_collider(
                            ledge,
                            &ColliderDesc::cuboid(v(Fixed::ONE, Fixed::HALF, Fixed::ONE)),
                        )
                        .unwrap();
                }
                // Passes the corner (0, 1) at 0.1 m beyond the ball's radius.
                let off = f(2828, 10_000);
                (
                    v(
                        -Fixed::ONE + off * Fixed::HALF,
                        Fixed::from_int(2) + off * Fixed::HALF,
                        Fixed::ZERO,
                    ),
                    v(Fixed::from_int(10), -Fixed::from_int(10), Fixed::ZERO),
                )
            } else {
                if with_box {
                    let block = world.create_body(&BodyDesc::fixed().at(v(
                        f(275, 100),
                        Fixed::ZERO,
                        Fixed::ZERO,
                    )));
                    world
                        .create_collider(
                            block,
                            &ColliderDesc::cuboid(v(f(25, 100), f(35, 100), Fixed::ONE)),
                        )
                        .unwrap();
                }
                (
                    v(
                        Fixed::ZERO,
                        f(35, 100) + f(15, 100) + f(15, 10),
                        Fixed::ZERO,
                    ),
                    v(Fixed::from_int(30), -Fixed::from_int(15), Fixed::ZERO),
                )
            };
            let ball = world.create_body(
                &BodyDesc::dynamic()
                    .at(start)
                    .with_velocity(velocity, Vec3::ZERO)
                    .with_damping(Fixed::ZERO, Fixed::ZERO),
            );
            world
                .create_collider(ball, &ColliderDesc::sphere(f(1, 10)))
                .unwrap();
            for _ in 0..20 {
                world.step(dt());
            }
            ends.push(world.body(ball).unwrap().position());
        }
        assert!(
            (ends[1] - ends[0]).length() < f(1, 100),
            "gravity {with_gravity}: ended at {:?} instead of {:?}",
            ends[1],
            ends[0]
        );
    }
}

#[test]
fn oversized_and_degenerate_shapes_are_refused() {
    let mut world = World::new(WorldConfig::default());
    let body = world.create_body(&BodyDesc::fixed());
    let big = Fixed::from_int(100_000);
    let bad = [
        ball(Fixed::MAX),
        ball(big),
        ball(Fixed::ZERO),
        ball(-Fixed::ONE),
        cube(big),
        Shape::Box {
            half_extents: v(Fixed::ONE, -Fixed::ONE, Fixed::ONE),
        },
        Shape::Capsule {
            half_height: big,
            radius: Fixed::ONE,
        },
        Shape::Cylinder {
            half_height: -Fixed::ONE,
            radius: Fixed::ONE,
        },
        Shape::Cylinder {
            half_height: Fixed::ONE,
            radius: Fixed::MAX,
        },
    ];
    for shape in bad {
        assert!(!shape.is_valid(), "{shape:?}");
        assert_eq!(
            world.create_collider(body, &ColliderDesc::new(shape)).err(),
            Some(RigidError::InvalidShape)
        );
    }
    // The largest allowed sizes are accepted.
    assert!(cube(Shape::MAX_EXTENT).is_valid() && ball(Shape::MAX_EXTENT).is_valid());
}

#[test]
fn a_box_at_the_size_limit_carries_a_large_box_without_overflow() {
    let mut world = World::new(WorldConfig::default());
    let ground =
        world.create_body(&BodyDesc::fixed().at(v(Fixed::ZERO, -Shape::MAX_EXTENT, Fixed::ZERO)));
    world
        .create_collider(
            ground,
            &ColliderDesc::cuboid(Vec3::splat(Shape::MAX_EXTENT)),
        )
        .unwrap();
    // A ten-metre crate dropped onto it comes to rest on its top face.
    let five = Fixed::from_int(5);
    let crate_body = world.create_body(&BodyDesc::dynamic().at(v(
        Fixed::from_int(300),
        five + f(1, 100),
        -Fixed::from_int(700),
    )));
    world
        .create_collider(crate_body, &ColliderDesc::cuboid(Vec3::splat(five)))
        .unwrap();
    for _ in 0..60 {
        world.step(dt());
    }
    let y = world.body(crate_body).unwrap().position().y;
    assert!(near(y, five, f(5, 100)), "y = {}", y.to_f32());
    // A box 200 m across lying on it 1 cm deep: its four bottom corners.
    let hundred = Fixed::from_int(100);
    let found = contacts(
        &world,
        &cube(hundred),
        at(v(
            -Fixed::from_int(2000),
            hundred - f(1, 100),
            Fixed::from_int(900),
        )),
        Fixed::ZERO,
    );
    assert_eq!(found.len(), 4);
    for c in &found {
        assert!(
            c.normal.y > f(999, 1000) && near(c.depth, f(1, 100), f(1, 1000)),
            "{c:?}"
        );
    }
    // Turned so that edges cross, at the same scale.
    let turned = Transform3::new(
        v(Fixed::ZERO, Fixed::from_int(150), Fixed::ZERO),
        Quat::from_axis_angle(
            v(Fixed::ONE, Fixed::ONE, Fixed::ZERO).normalize().unwrap(),
            Angle::from_degrees(50),
        ),
    );
    let found = contacts(&world, &cube(hundred), turned, Fixed::ONE);
    assert_ne!(found.len(), 0);
    for c in &found {
        assert!(c.normal.y > f(99, 100) && c.depth > Fixed::ZERO, "{c:?}");
    }
}

#[test]
fn every_query_accepts_hostile_numbers() {
    // One collider of every kind near the origin, and one far out.
    let mut world = World::new(WorldConfig::default());
    let statics = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(statics, &ColliderDesc::plane())
        .unwrap();
    let shapes = [
        ball(Fixed::HALF),
        Shape::Capsule {
            half_height: Fixed::ONE,
            radius: f(3, 10),
        },
        cube(Fixed::ONE),
        Shape::Cylinder {
            half_height: Fixed::HALF,
            radius: Fixed::HALF,
        },
        cube_hull(Fixed::HALF),
        grid_mesh(4, Fixed::ONE),
        flat_field(),
    ];
    let deep = world.create_body(&BodyDesc::fixed().at(v(
        Fixed::ZERO,
        -Fixed::from_int(20_000),
        Fixed::ZERO,
    )));
    world
        .create_collider(deep, &ColliderDesc::cuboid(Vec3::splat(Shape::MAX_EXTENT)))
        .unwrap();
    for (i, shape) in shapes.iter().enumerate() {
        let body = world.create_body(&BodyDesc::fixed().at(v(
            Fixed::from_int(i as i32 * 3 - 9),
            Fixed::from_int(2),
            Fixed::ZERO,
        )));
        world
            .create_collider(body, &ColliderDesc::new(shape.clone()))
            .unwrap();
    }
    let far = world.create_body(&BodyDesc::fixed().at(Vec3::splat(Fixed::from_int(1 << 29))));
    world
        .create_collider(far, &ColliderDesc::cuboid(Vec3::splat(Fixed::ONE)))
        .unwrap();
    world.step(dt());

    let values = [
        Fixed::ZERO,
        Fixed::EPSILON,
        -Fixed::EPSILON,
        Fixed::ONE,
        -Fixed::from_int(3),
        Fixed::from_int(1 << 29),
        -Fixed::from_int(1 << 30),
        Fixed::from_int(1 << 30) + Fixed::ONE,
        Fixed::from_bits(1 << 56),
        Fixed::MAX,
        Fixed::MIN,
    ];
    let probes = [
        ball(Fixed::HALF),
        ball(Fixed::ZERO),
        ball(-Fixed::ONE),
        ball(Fixed::MAX),
        cube(Fixed::ONE),
        cube(Fixed::MAX),
        Shape::Box {
            half_extents: v(Fixed::ONE, Fixed::MIN, Fixed::ONE),
        },
        Shape::Capsule {
            half_height: Fixed::MAX,
            radius: Fixed::MAX,
        },
        Shape::Capsule {
            half_height: Fixed::ONE,
            radius: f(3, 10),
        },
        Shape::Cylinder {
            half_height: Fixed::HALF,
            radius: Fixed::HALF,
        },
        Shape::Cylinder {
            half_height: Fixed::MIN,
            radius: Fixed::MAX,
        },
        cube_hull(Fixed::HALF),
        Shape::Plane,
        grid_mesh(2, Fixed::ONE),
    ];
    let filter = QueryFilter::default();
    let mut rng = Lcg(3);
    let pick = |rng: &mut Lcg| values[(rng.next() % values.len() as u64) as usize];
    let (mut ray_hits, mut handles, mut touching) = (Vec::new(), Vec::new(), Vec::new());
    for round in 0..4000 {
        let p = v(pick(&mut rng), pick(&mut rng), pick(&mut rng));
        let d = v(pick(&mut rng), pick(&mut rng), pick(&mut rng));
        let distance = pick(&mut rng);
        let probe = &probes[round % probes.len()];
        let pose = Transform3::new(
            p,
            match round % 5 {
                0 => Quat::from_axis_angle(Vec3::X, Angle::from_degrees(33)),
                1 => Quat::new(Fixed::MAX, Fixed::MAX, Fixed::MAX, Fixed::MAX),
                2 => Quat::new(Fixed::ZERO, Fixed::ZERO, Fixed::ZERO, Fixed::ZERO),
                3 => Quat::new(Fixed::MIN, Fixed::ONE, d.x, distance),
                _ => Quat::IDENTITY,
            },
        );
        if let Some(hit) = world.cast_ray(p, d, distance, &filter) {
            assert!(hit.fraction >= Fixed::ZERO && hit.fraction <= Fixed::ONE);
        }
        world.cast_ray_all(p, d, distance, &filter, &mut ray_hits);
        if let Some(hit) = world.cast_shape(probe, pose, d, &filter) {
            assert!(hit.fraction >= Fixed::ZERO && hit.fraction <= Fixed::ONE);
        }
        world.overlap_shape(probe, pose, &filter, &mut handles);
        world.overlap_point(p, &filter, &mut handles);
        if let Some(hit) = world.closest_point(p, distance, &filter) {
            assert!(hit.distance >= Fixed::ZERO);
        }
        world.shape_contacts(probe, pose, distance, &filter, &mut touching);
    }
    // The world still answers ordinary questions afterwards.
    let down = world
        .cast_ray(
            v(Fixed::from_int(40), Fixed::from_int(5), Fixed::from_int(40)),
            -Vec3::Y,
            Fixed::from_int(10),
            &filter,
        )
        .unwrap();
    assert!(near(down.point.y, Fixed::ZERO, f(1, 1000)));
}

// ---- rays, trees and sweeps ----

/// The unit direction from `from` toward `to`.
fn toward(from: Vec3, to: Vec3) -> Vec3 {
    (to - from).normalize().unwrap()
}

#[test]
fn rays_hit_capsule_and_cylinder_sides_at_any_distance() {
    let r = f(3, 10);
    let shapes = [
        (
            Shape::Capsule {
                half_height: f(6, 10),
                radius: r,
            },
            f(4, 10),
        ),
        (
            Shape::Cylinder {
                half_height: f(9, 10),
                radius: r,
            },
            f(7, 10),
        ),
    ];
    for (which, (shape, aim)) in shapes.into_iter().enumerate() {
        let (world, _) = world_with_static(shape, at(Vec3::ZERO));
        let mut rng = Lcg(7 + which as u64);
        for distance in [10, 50, 100, 200, 500, 1000] {
            let dist = Fixed::from_int(distance);
            let (mut missed, mut wrong) = (0, 0);
            let mut worst = Fixed::ZERO;
            for _ in 0..300 {
                // A random heading, an elevation within 0.3 rad, aimed at a point of the axis.
                let (sh, ch) =
                    Angle::from_radians(rng.range(Fixed::ZERO, f(628, 100))).sin_cos_precise();
                let (se, ce) =
                    Angle::from_radians(rng.range(-f(3, 10), f(3, 10))).sin_cos_precise();
                let dir = v(ch * ce, se, sh * ce).normalize().unwrap();
                let target = v(Fixed::ZERO, rng.range(-aim, aim), Fixed::ZERO);
                let origin = target - dir * dist;
                let hit = world.cast_ray(
                    origin,
                    dir,
                    dist * Fixed::from_int(2),
                    &QueryFilter::default(),
                );
                let Some(hit) = hit else {
                    missed += 1;
                    continue;
                };
                // The ray crosses the axis at `dist`, so it enters the side `r / cos(elevation)` earlier.
                let expected = target - dir * (r / ce);
                let error = (hit.point - expected).length();
                worst = worst.max(error);
                if error > f(5, 1000) {
                    wrong += 1;
                }
            }
            assert!(
                missed == 0 && wrong == 0,
                "shape {which} from {distance} m: {missed} rays missed, {wrong} hit in the wrong place (worst {} m)",
                worst.to_f32()
            );
        }
    }
    // Balls, boxes and the flat ends of a cylinder are as exact from a kilometre away.
    let ball = world_with_static(Shape::Sphere { radius: r }, at(Vec3::ZERO)).0;
    let cube = world_with_static(
        Shape::Box {
            half_extents: Vec3::splat(r),
        },
        at(Vec3::ZERO),
    )
    .0;
    let can = world_with_static(
        Shape::Cylinder {
            half_height: r,
            radius: Fixed::ONE,
        },
        at(Vec3::ZERO),
    )
    .0;
    let far = Fixed::from_int(1000);
    let filter = QueryFilter::default();
    let mut rng = Lcg(21);
    for _ in 0..300 {
        let (sh, ch) = Angle::from_radians(rng.range(Fixed::ZERO, f(628, 100))).sin_cos_precise();
        let (se, ce) = Angle::from_radians(rng.range(-f(3, 10), f(3, 10))).sin_cos_precise();
        let dir = v(ch * ce, se, sh * ce).normalize().unwrap();
        let hit = ball.cast_ray(-dir * far, dir, far * Fixed::from_int(2), &filter);
        let error = hit.map_or(Fixed::MAX, |h| (h.point + dir * r).length());
        assert!(error <= f(5, 1000), "ball: off by {} m", error.to_f32());
        // Straight down the X axis onto a face, and straight down onto the cylinder's top.
        let side = v(
            -far,
            rng.range(-f(2, 10), f(2, 10)),
            rng.range(-f(2, 10), f(2, 10)),
        );
        let hit = cube.cast_ray(side, Vec3::X, far * Fixed::from_int(2), &filter);
        assert!(hit.is_some_and(|h| near(h.point.x, -r, f(1, 1000)) && h.normal == -Vec3::X));
        let above = v(
            rng.range(-f(6, 10), f(6, 10)),
            far,
            rng.range(-f(6, 10), f(6, 10)),
        );
        let hit = can.cast_ray(above, -Vec3::Y, far * Fixed::from_int(2), &filter);
        assert!(hit.is_some_and(|h| near(h.point.y, r, f(1, 1000)) && h.normal == Vec3::Y));
    }
}

#[test]
fn rays_do_not_leak_through_a_mesh_between_its_triangles() {
    // 64 x 64 cells of one metre spanning 0..64 on X and Z.
    let (world, _) = world_with_static(grid_mesh(64, Fixed::ONE), at(Vec3::from_ints(32, 0, 32)));
    let filter = QueryFilter::default();
    let reach = Fixed::from_int(400);
    let lands = |origin: Vec3, dir: Vec3| {
        world
            .cast_ray(origin, dir, reach, &filter)
            .is_some_and(|hit| hit.point.y.abs() <= f(1, 100))
    };
    // A ray that slipped between two cells before the tree's box test was made exact.
    let origin = v(f(852_330, 10_000), Fixed::from_int(30), f(149_792, 10_000));
    let dir = v(-f(9124, 10_000), -f(3843, 10_000), -f(1406, 10_000))
        .normalize()
        .unwrap();
    assert!(
        lands(origin, dir),
        "a ray that used to slip between two cells passed through the floor"
    );

    let mut rng = Lcg(99);
    let hair = f(1, 2000);
    let mut leaks = 0;
    let mut example = None;
    for i in 0..30_000u32 {
        let cx = Fixed::from_int(2 + (rng.next() % 60) as i32);
        let cz = Fixed::from_int(2 + (rng.next() % 60) as i32);
        let along = rng.range(Fixed::ZERO, Fixed::ONE);
        let off = rng.range(-hair, hair);
        // Within half a millimetre of a cell edge, of the cell's diagonal, on a grid corner,
        // on an edge midpoint, or anywhere in the cell.
        let target = match i % 6 {
            0 => v(cx + off, Fixed::ZERO, cz + along),
            1 => v(cx + along, Fixed::ZERO, cz + off),
            2 => v(cx + along + off, Fixed::ZERO, cz + along),
            3 => v(cx, Fixed::ZERO, cz),
            4 => v(cx + Fixed::HALF, Fixed::ZERO, cz),
            _ => v(
                cx + along,
                Fixed::ZERO,
                cz + rng.range(Fixed::ZERO, Fixed::ONE),
            ),
        };
        let span = Fixed::from_int(100);
        let origin = v(
            target.x + rng.range(-span, span),
            Fixed::from_int(30),
            target.z + rng.range(-span, span),
        );
        let dir = toward(origin, target);
        if !lands(origin, dir) {
            leaks += 1;
            example.get_or_insert((origin, dir));
        }
    }
    assert_eq!(leaks, 0, "rays passed through the floor, e.g. {example:?}");
}

/// A 129 x 129 field of one-metre cells with bumps up to two metres high, and its
/// first corner sample raised to `corner`.
fn bumpy_field(corner: Fixed) -> HeightField {
    let n = 129u32;
    let mut heights = Vec::new();
    for z in 0..n {
        for x in 0..n {
            heights.push(f(((x * 37 + z * 91) % 17) as i32, 8));
        }
    }
    heights[0] = corner;
    HeightField::new(n, n, Vec3::splat(Fixed::ONE), heights).unwrap()
}

#[test]
fn height_field_rays_cost_no_more_than_the_field_and_find_the_surface() {
    let field = Arc::new(bumpy_field(Fixed::ZERO));
    let (world, _) = world_with_static(Shape::HeightField(field.clone()), at(Vec3::ZERO));
    // The same ground with a ten-metre spike in one corner, so that its box is tall and
    // the rays below run inside it.
    let spiked = Shape::HeightField(Arc::new(bumpy_field(Fixed::from_int(10))));
    let (spiked, _) = world_with_static(spiked, at(Vec3::ZERO));
    let filter = QueryFilter::default();
    // Rays that leave the field at once, or skim over all of it, with no limit on their length.
    for height in [5, 3] {
        let inside = v(f(643, 10), Fixed::from_int(height), f(647, 10));
        for dir in [
            Vec3::Y,
            Vec3::X,
            -Vec3::Z,
            v(f(6, 10), Fixed::ZERO, f(8, 10)),
            v(f(6, 10), f(8, 10), Fixed::ZERO),
        ] {
            assert!(world.cast_ray(inside, dir, Fixed::MAX, &filter).is_none());
            assert!(spiked.cast_ray(inside, dir, Fixed::MAX, &filter).is_none());
        }
    }
    // Skimming the whole field a hair above its highest ground: every column is walked once.
    let skim = v(-Fixed::ONE, f(2001, 1000), f(643, 10));
    assert!(world.cast_ray(skim, Vec3::X, Fixed::MAX, &filter).is_none());
    assert!(
        spiked
            .cast_ray(skim, Vec3::X, Fixed::MAX, &filter)
            .is_none()
    );
    // Toward the spike it is found, from the far side of the field.
    let across = v(
        Fixed::from_int(127),
        Fixed::from_int(5),
        Fixed::from_int(127),
    );
    let diagonal = toward(across, v(f(2, 10), Fixed::from_int(5), f(2, 10)));
    let spike = spiked
        .cast_ray(across, diagonal, Fixed::MAX, &filter)
        .unwrap();
    assert!(spike.point.x < Fixed::ONE && spike.point.z < Fixed::ONE);
    // The same ray below the highest ground on its line runs into the first rise that reaches it.
    let mut peak = Fixed::ZERO;
    let mut x = Fixed::ZERO;
    while x <= Fixed::from_int(128) {
        peak = peak.max(field.height_at(x, skim.z).unwrap());
        x += f(1, 16);
    }
    let low = v(-Fixed::ONE, peak - f(2, 10), skim.z);
    let bump = world.cast_ray(low, Vec3::X, Fixed::MAX, &filter).unwrap();
    assert!(near(
        bump.point.y,
        field.height_at(bump.point.x, bump.point.z).unwrap(),
        f(1, 100)
    ));
    let mut x = Fixed::ZERO;
    while x < bump.point.x - f(1, 10) {
        assert!(field.height_at(x, low.z).unwrap() <= low.y + f(1, 100));
        x += f(1, 16);
    }
    // Straight down from far above, also without a limit.
    let high = v(f(643, 10), Fixed::from_int(1_000_000), f(647, 10));
    let down = world.cast_ray(high, -Vec3::Y, Fixed::MAX, &filter).unwrap();
    let ground = field.height_at(high.x, high.z).unwrap();
    assert!(near(down.point.y, ground, f(1, 100)), "{:?}", down.point);

    let mut rng = Lcg(5);
    let edge = Fixed::from_int(128);
    let over_field =
        |p: Vec3| p.x >= Fixed::ZERO && p.z >= Fixed::ZERO && p.x <= edge && p.z <= edge;
    let (mut tested, mut found) = (0, 0);
    for case in 0..400 {
        let tx = rng.range(Fixed::ONE, edge - Fixed::ONE);
        let tz = rng.range(Fixed::ONE, edge - Fixed::ONE);
        let target = v(tx, field.height_at(tx, tz).unwrap(), tz);
        // From close by and from kilometres outside the field.
        let (span, low, high) = if case % 4 == 0 {
            (3000, 500, 3000)
        } else {
            (60, 3, 40)
        };
        let span = Fixed::from_int(span);
        let origin = v(
            tx + rng.range(-span, span),
            target.y + rng.range(Fixed::from_int(low), Fixed::from_int(high)),
            tz + rng.range(-span, span),
        );
        let dir = toward(origin, target);
        let distance = (target - origin).length();
        // A ray that comes in through the side of the field below its highest ground is
        // under the surface from the start; only rays that arrive over the top are judged.
        let mut t = Fixed::ZERO;
        while t < distance && !over_field(origin + dir * t) {
            t += f(1, 4);
        }
        if (origin + dir * t).y <= f(22, 10) {
            continue;
        }
        tested += 1;
        let limit = distance + Fixed::from_int(5);
        let hit = world.cast_ray(origin, dir, limit, &filter);
        let stop = hit.map_or(limit, |h| (h.point - origin).length());
        if let Some(hit) = hit {
            found += 1;
            let surface = field.height_at(hit.point.x, hit.point.z).unwrap();
            assert!(
                near(hit.point.y, surface, f(3, 100)),
                "case {case}: hit {:?} is not on the surface ({})",
                hit.point,
                surface.to_f32()
            );
        }
        // Follow the ray as given (a direction is only good to one part in 2^16, so a far
        // ray lands a little off its aim): the first time it is clearly under the ground,
        // the hit must already have stopped it. Nothing on the way may be skipped.
        while t < limit {
            let p = origin + dir * t;
            if field
                .height_at(p.x, p.z)
                .is_some_and(|h| p.y < h - f(5, 100))
            {
                assert!(
                    stop <= t + f(1, 10),
                    "case {case}: the ray is under the ground at {p:?} without a hit before it"
                );
                break;
            }
            t += f(1, 4);
        }
    }
    assert!(tested > 250, "only {tested} rays arrived over the field");
    assert!(found > 200, "only {found} rays hit the field");
}

#[test]
fn hull_builder_refuses_floods_of_points_and_survives_extreme_ones() {
    // Far more distinct points than the cap: refused without comparing them all to each other.
    let many: Vec<Vec3> = (0..300_000)
        .map(|i| Vec3::from_ints(i % 1000, i / 1000, (i * 7) % 13))
        .collect();
    assert_eq!(
        ConvexHull::from_points(&many).unwrap_err(),
        RigidError::InvalidShape
    );
    // Coordinates at the end of the number range are refused, not multiplied.
    let mut extreme = Vec::new();
    for x in [Fixed::MIN, Fixed::MAX] {
        for y in [Fixed::MIN, Fixed::MAX] {
            for z in [Fixed::MIN, Fixed::MAX] {
                extreme.push(v(x, y, z));
            }
        }
    }
    assert_eq!(
        ConvexHull::from_points(&extreme).unwrap_err(),
        RigidError::InvalidShape
    );
    // A hull four kilometres long keeps its volume and centre.
    let mut slab = Vec::new();
    for x in [0, 4000] {
        for y in [-5, 5] {
            for z in [-5, 5] {
                slab.push(Vec3::from_ints(x, y, z));
            }
        }
    }
    let hull = Arc::new(ConvexHull::from_points(&slab).unwrap());
    assert_eq!(hull.vertices().len(), 8);
    let mut world = World::new(WorldConfig::default());
    let body = world.create_body(&BodyDesc::dynamic());
    // A density low enough that the body's inertia stays inside the range a body can store,
    // so the mass read back is the hull's volume times the density and nothing else.
    let mut desc = ColliderDesc::new(Shape::Convex(hull));
    desc.density = Fixed::from_ratio(1, 512);
    world.create_collider(body, &desc).unwrap();
    let body = world.body(body).unwrap();
    // 4000 x 10 x 10 m at 1/512 kg per cubic metre.
    assert!(
        near(body.mass(), Fixed::from_ratio(3125, 4), Fixed::ONE),
        "mass {}",
        body.mass().to_f32()
    );
    assert!(near(
        body.local_center_of_mass().x,
        Fixed::from_int(2000),
        Fixed::ONE
    ));
    // Meshes and height fields refuse geometry beyond their documented range too.
    let far = Fixed::from_int(1 << 30);
    assert!(
        TriMesh::new(
            vec![Vec3::ZERO, v(far, Fixed::ZERO, Fixed::ZERO), Vec3::Z],
            &[[0, 1, 2]]
        )
        .is_err()
    );
    assert!(HeightField::new(2, 2, v(far, Fixed::ONE, Fixed::ONE), vec![Fixed::ZERO; 4]).is_err());
    assert!(HeightField::new(2, 2, Vec3::splat(Fixed::ONE), vec![Fixed::MAX; 4]).is_err());
}

#[test]
fn a_swept_ball_never_ends_behind_an_oncoming_kinematic_wall() {
    for trial in 0..40 {
        let mut world = World::new(WorldConfig {
            gravity: Vec3::ZERO,
            ..WorldConfig::default()
        });
        // A wall one centimetre thick, five metres ahead, coming at 20 m/s.
        let wall = world.create_body(
            &BodyDesc::kinematic()
                .at(Vec3::from_ints(5, 1, 0))
                .with_velocity(Vec3::from_ints(-20, 0, 0), Vec3::ZERO),
        );
        world
            .create_collider(
                wall,
                &ColliderDesc::cuboid(v(f(5, 1000), Fixed::from_int(2), Fixed::from_int(2))),
            )
            .unwrap();
        let ball = world.create_body(
            &BodyDesc::dynamic()
                .at(v(-f(trial, 50), Fixed::ONE, Fixed::ZERO))
                .with_velocity(Vec3::from_ints(30, 0, 0), Vec3::ZERO)
                .with_ccd(true),
        );
        world
            .create_collider(ball, &ColliderDesc::sphere(f(1, 10)))
            .unwrap();
        for step in 0..30 {
            world.step(dt());
            let ball_x = world.body(ball).unwrap().position().x;
            let wall_x = world.body(wall).unwrap().position().x;
            assert!(
                ball_x + f(5, 100) < wall_x,
                "trial {trial}, step {step}: ball at {} is not in front of the wall at {}",
                ball_x.to_f32(),
                wall_x.to_f32()
            );
        }
        let wall_x = world.body(wall).unwrap().position().x;
        assert!(wall_x < Fixed::from_int(-4), "the wall must keep moving");
    }
}

#[test]
fn swept_bodies_meet_what_moves_toward_them() {
    let space = || {
        World::new(WorldConfig {
            gravity: Vec3::ZERO,
            ..WorldConfig::default()
        })
    };
    // A resting ball flagged for continuous collision and a thin wall arriving at 20 m/s:
    // the wall may not pass through it.
    for trial in 0..20 {
        let mut world = space();
        let wall = world.create_body(
            &BodyDesc::kinematic()
                .at(v(
                    Fixed::from_int(3) + f(trial, 60),
                    Fixed::ONE,
                    Fixed::ZERO,
                ))
                .with_velocity(Vec3::from_ints(-20, 0, 0), Vec3::ZERO),
        );
        world
            .create_collider(
                wall,
                &ColliderDesc::cuboid(v(f(5, 1000), Fixed::from_int(2), Fixed::from_int(2))),
            )
            .unwrap();
        let ball = world.create_body(
            &BodyDesc::dynamic()
                .at(Vec3::from_ints(0, 1, 0))
                .with_ccd(true)
                .with_sleep(false),
        );
        world
            .create_collider(ball, &ColliderDesc::sphere(f(1, 10)))
            .unwrap();
        for step in 0..30 {
            world.step(dt());
            let ball_x = world.body(ball).unwrap().position().x;
            let wall_x = world.body(wall).unwrap().position().x;
            assert!(
                ball_x < wall_x,
                "trial {trial}, step {step}: the wall at {} passed the ball at {}",
                wall_x.to_f32(),
                ball_x.to_f32()
            );
        }
    }
    // Two flagged balls fired at each other close at 60 m/s and may not swap sides.
    for trial in 0..20 {
        let mut world = space();
        let mut fire = |x: Fixed, speed: i32| {
            let ball = world.create_body(
                &BodyDesc::dynamic()
                    .at(v(x, Fixed::ZERO, Fixed::ZERO))
                    .with_velocity(Vec3::from_ints(speed, 0, 0), Vec3::ZERO)
                    .with_ccd(true),
            );
            world
                .create_collider(ball, &ColliderDesc::sphere(f(7, 100)))
                .unwrap();
            ball
        };
        let left = fire(-Fixed::from_int(3) - f(trial, 40), 30);
        let right = fire(Fixed::from_int(3), -30);
        for step in 0..30 {
            world.step(dt());
            let left_x = world.body(left).unwrap().position().x;
            let right_x = world.body(right).unwrap().position().x;
            assert!(
                left_x < right_x,
                "trial {trial}, step {step}: the balls passed through each other ({} and {})",
                left_x.to_f32(),
                right_x.to_f32()
            );
        }
    }
}

#[test]
fn a_hard_accelerated_body_keeps_the_contact_points_it_will_reach() {
    // A ball under forty times gravity, 3 cm above a box and moving down at 1 m/s: in the
    // step it falls 7 cm, which only its acceleration brings within reach. The points the
    // extended speculative reach finds must be kept, or it sinks into the box.
    let mut world = World::new(WorldConfig {
        allow_sleep: false,
        ..WorldConfig::default()
    });
    let block = world.create_body(&BodyDesc::fixed().at(v(Fixed::ZERO, -Fixed::HALF, Fixed::ZERO)));
    world
        .create_collider(
            block,
            &ColliderDesc::cuboid(v(Fixed::ONE, Fixed::HALF, Fixed::ONE)),
        )
        .unwrap();
    let ball = world.create_body(
        &BodyDesc::dynamic()
            .at(v(Fixed::ZERO, f(13, 100), Fixed::ZERO))
            .with_velocity(v(Fixed::ZERO, -Fixed::ONE, Fixed::ZERO), Vec3::ZERO)
            .with_gravity_scale(Fixed::from_int(40)),
    );
    world
        .create_collider(ball, &ColliderDesc::sphere(f(1, 10)))
        .unwrap();
    let mut lowest = Fixed::ONE;
    for _ in 0..30 {
        world.step(dt());
        lowest = lowest.min(world.body(ball).unwrap().position().y);
    }
    // Resting, its centre sits 0.1 m up, less the slop.
    assert!(lowest > f(9, 100), "the ball sank to {}", lowest.to_f32());
}
