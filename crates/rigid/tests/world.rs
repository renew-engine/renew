//! Colliders, queries, events, continuous collision and body controls.
#![allow(
    clippy::unwrap_used,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::similar_names,
    clippy::field_reassign_with_default,
    clippy::too_many_lines,
    clippy::many_single_char_names
)]

use renew_fixed::{Angle, Fixed, Quat, Transform3, Vec3};
use renew_rigid::{
    AxisLocks, BodyDesc, BodyHandle, ColliderDesc, ContactPhase, ConvexHull, HeightField,
    QueryFilter, Shape, TriMesh, World, WorldConfig,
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

fn ground(world: &mut World) -> BodyHandle {
    let g = world.create_body(&BodyDesc::fixed());
    world.create_collider(g, &ColliderDesc::plane()).unwrap();
    g
}

fn quad_mesh(corners: [Vec3; 4]) -> Shape {
    Shape::Mesh(Arc::new(
        TriMesh::new(corners.to_vec(), &[[0, 3, 2], [0, 2, 1]]).unwrap(),
    ))
}

fn floor_mesh() -> Shape {
    quad_mesh([
        Vec3::from_ints(-5, 0, -5),
        Vec3::from_ints(5, 0, -5),
        Vec3::from_ints(5, 0, 5),
        Vec3::from_ints(-5, 0, 5),
    ])
}

fn settle(world: &mut World, steps: u32) {
    for _ in 0..steps {
        world.step(dt());
    }
}

#[test]
fn mass_comes_from_shape_and_density_and_compounds_shift_the_centre() {
    let mut world = World::new(WorldConfig::default());
    let ball = world.create_body(&BodyDesc::dynamic());
    world
        .create_collider(ball, &ColliderDesc::sphere(Fixed::HALF))
        .unwrap();
    // 1000 * 4/3 pi 0.125 = 523.6 kg
    let m = world.body(ball).unwrap().mass();
    assert!(
        near(m, f(5236, 10), Fixed::ONE),
        "sphere mass {}",
        m.to_f32()
    );
    // 2/5 m r^2 = 52.36
    let i = world.body(ball).unwrap().local_inertia().cols[0].x;
    assert!(
        near(i, f(5236, 100), f(2, 10)),
        "sphere inertia {}",
        i.to_f32()
    );

    let l = world.create_body(&BodyDesc::dynamic());
    let unit = ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)).with_mass(Fixed::from_int(2));
    world.create_collider(l, &unit).unwrap();
    world
        .create_collider(
            l,
            &unit
                .clone()
                .at(Transform3::from_translation(Vec3::from_ints(1, 0, 0))),
        )
        .unwrap();
    let body = world.body(l).unwrap();
    assert_eq!(body.mass(), Fixed::from_int(4));
    assert!(near(body.local_center_of_mass().x, Fixed::HALF, f(1, 1000)));
    // Two 2 kg unit cubes side by side: about Y, 2 * (2/6 + 2 * 0.25) = 1.667
    let iy = body.local_inertia().cols[1].y;
    assert!(
        near(iy, f(1667, 1000), f(1, 100)),
        "compound inertia {}",
        iy.to_f32()
    );
    // A tiny, light part still gets a usable inverse inertia.
    let chip = world.create_body(&BodyDesc::dynamic());
    world
        .create_collider(
            chip,
            &ColliderDesc::cuboid(Vec3::splat(f(1, 100))).with_mass(f(1, 100)),
        )
        .unwrap();
    assert!(near(
        world.body(chip).unwrap().inverse_mass(),
        Fixed::from_int(100),
        f(1, 10)
    ));
    let inertia = world.body(chip).unwrap().local_inertia().cols[0].x;
    // m (hy^2 + hz^2) / 3 = 0.01 * 0.0002 / 3: far below one step of the number format, yet not lost.
    assert_eq!(inertia, Fixed::ZERO);
    world.apply_angular_impulse(chip, v(f(1, 1000), Fixed::ZERO, Fixed::ZERO));
    let spin = world.body(chip).unwrap().angular_velocity().x;
    assert!(
        spin > Fixed::from_int(1000) && spin < Fixed::from_int(2000),
        "spin {}",
        spin.to_f32()
    );
}

#[test]
fn every_shape_rests_on_a_plane_and_on_a_mesh() {
    for use_mesh in [false, true] {
        let mut world = World::new(WorldConfig::default());
        if use_mesh {
            let g = world.create_body(&BodyDesc::fixed());
            world
                .create_collider(g, &ColliderDesc::new(floor_mesh()))
                .unwrap();
        } else {
            ground(&mut world);
        }
        let hull = {
            // A wedge: a box with one top edge removed.
            let mut points = Vec::new();
            for (x, y, z) in [
                (-1, 0, -1),
                (1, 0, -1),
                (1, 0, 1),
                (-1, 0, 1),
                (-1, 1, -1),
                (-1, 1, 1),
            ] {
                points.push(v(f(x, 2), f(y, 2), f(z, 2)));
            }
            Shape::Convex(Arc::new(ConvexHull::from_points(&points).unwrap()))
        };
        let shapes = [
            (Shape::Sphere { radius: f(3, 10) }, f(3, 10)),
            (
                Shape::Box {
                    half_extents: v(f(3, 10), f(2, 10), f(4, 10)),
                },
                f(2, 10),
            ),
            (
                Shape::Capsule {
                    half_height: f(3, 10),
                    radius: f(2, 10),
                },
                Fixed::HALF,
            ),
            (
                Shape::Cylinder {
                    half_height: f(3, 10),
                    radius: f(25, 100),
                },
                f(3, 10),
            ),
            (hull, Fixed::ZERO),
        ];
        let mut bodies = Vec::new();
        for (i, (shape, rest)) in shapes.iter().enumerate() {
            let at = v(
                Fixed::from_int(i as i32 * 2 - 4),
                *rest + f(3, 10),
                Fixed::ZERO,
            );
            let body = world.create_body(&BodyDesc::dynamic().at(at));
            world
                .create_collider(body, &ColliderDesc::new(shape.clone()))
                .unwrap();
            bodies.push((body, *rest));
        }
        settle(&mut world, 180);
        for (i, (body, rest)) in bodies.iter().enumerate() {
            let b = world.body(*body).unwrap();
            assert!(
                near(b.position().y, *rest, f(3, 100)),
                "mesh {use_mesh} shape {i} rests at {}",
                b.position().y.to_f32()
            );
            assert!(
                b.linear_velocity().length() < f(1, 10),
                "mesh {use_mesh} shape {i} still moving"
            );
        }
    }
}

#[test]
fn a_ball_rolls_down_a_height_field() {
    let mut world = World::new(WorldConfig::default());
    let mut heights = Vec::new();
    for _z in 0..6 {
        for x in 0..6 {
            heights.push(f(x * 3, 10));
        }
    }
    let field = HeightField::new(6, 6, Vec3::splat(Fixed::ONE), heights).unwrap();
    assert!(near(
        field.height_at(f(5, 2), f(5, 2)).unwrap(),
        f(75, 100),
        f(1, 1000)
    ));
    let g = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(g, &ColliderDesc::new(Shape::HeightField(Arc::new(field))))
        .unwrap();
    let ball = world.create_body(&BodyDesc::dynamic().at(v(
        Fixed::from_int(4),
        Fixed::from_int(2),
        f(5, 2),
    )));
    world
        .create_collider(ball, &ColliderDesc::sphere(f(2, 10)))
        .unwrap();
    settle(&mut world, 90);
    let p = world.body(ball).unwrap().position();
    assert!(
        p.x < f(35, 10),
        "ball did not roll downhill: x = {}",
        p.x.to_f32()
    );
    // Still on the surface: height above the slope is about the radius over cos(slope).
    let surface = p.x * f(3, 10);
    assert!(
        p.y > surface && p.y < surface + f(3, 10),
        "ball at {} over surface {}",
        p.y.to_f32(),
        surface.to_f32()
    );
}

#[test]
fn friction_holds_a_box_on_a_slope_and_lets_it_slide_when_low() {
    let slide = |friction: Fixed| {
        let mut world = World::new(WorldConfig::default());
        let tilt = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(20));
        let g = world.create_body(&BodyDesc::fixed());
        let plane = ColliderDesc::plane()
            .at(Transform3::new(Vec3::ZERO, tilt))
            .with_friction(friction);
        world.create_collider(g, &plane).unwrap();
        let up = tilt.rotate(Vec3::Y);
        let body = world.create_body(&BodyDesc::dynamic().at(up * f(52, 100)).rotated(tilt));
        world
            .create_collider(
                body,
                &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)).with_friction(friction),
            )
            .unwrap();
        let start = world.body(body).unwrap().position();
        settle(&mut world, 120);
        (world.body(body).unwrap().position() - start).length()
    };
    let held = slide(f(8, 10));
    let slid = slide(f(1, 10));
    assert!(
        held < f(5, 100),
        "high friction box moved {}",
        held.to_f32()
    );
    // a = g (sin 20 - 0.1 cos 20) = 2.43 m/s^2, so 4.9 m in 2 s.
    assert!(
        near(slid, f(49, 10), f(6, 10)),
        "low friction box moved {}",
        slid.to_f32()
    );
}

#[test]
fn rays_hit_every_shape_where_expected() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let hull = Shape::Convex(Arc::new(
        ConvexHull::from_points(&[
            Vec3::from_ints(-1, -1, -1),
            Vec3::from_ints(1, -1, -1),
            Vec3::from_ints(1, -1, 1),
            Vec3::from_ints(-1, -1, 1),
            Vec3::from_ints(0, 1, 0),
        ])
        .unwrap(),
    ));
    let shapes = [
        Shape::Sphere { radius: Fixed::ONE },
        Shape::Box {
            half_extents: Vec3::splat(Fixed::ONE),
        },
        Shape::Capsule {
            half_height: Fixed::ONE,
            radius: Fixed::HALF,
        },
        Shape::Cylinder {
            half_height: Fixed::ONE,
            radius: Fixed::HALF,
        },
        hull,
    ];
    // Distance from a ray at height 5 going down the Z axis from z = -10 to each shape's surface.
    let expected = [
        Fixed::from_int(9),
        Fixed::from_int(9),
        f(19, 2),
        f(19, 2),
        f(19, 2),
    ];
    let mut handles = Vec::new();
    for (i, shape) in shapes.iter().enumerate() {
        let body = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(i as i32 * 10, 5, 0)));
        handles.push(
            world
                .create_collider(body, &ColliderDesc::new(shape.clone()))
                .unwrap(),
        );
    }
    let filter = QueryFilter::default();
    for (i, distance) in expected.iter().enumerate() {
        let origin = v(
            Fixed::from_int(i as i32 * 10),
            if i == 4 {
                Fixed::from_int(4)
            } else {
                Fixed::from_int(5)
            },
            Fixed::from_int(-10),
        );
        let hit = world
            .cast_ray(origin, Vec3::Z, Fixed::from_int(40), &filter)
            .unwrap();
        // The pyramid at height 4 (one below centre... its base is at 4, so aim there: half-width 1 at the base).
        let want = if i == 4 {
            Fixed::from_int(9)
        } else {
            *distance
        };
        assert_eq!(hit.collider, handles[i], "shape {i}");
        assert!(
            near(hit.fraction * Fixed::from_int(40), want, f(2, 100)),
            "shape {i} at {}",
            (hit.fraction * Fixed::from_int(40)).to_f32()
        );
        assert!(
            hit.normal.z < -f(4, 10),
            "shape {i} normal {:?}",
            hit.normal.to_f32()
        );
    }
    // Straight down onto the plane.
    let hit = world
        .cast_ray(
            Vec3::from_ints(-20, 3, 0),
            -Vec3::Y,
            Fixed::from_int(10),
            &filter,
        )
        .unwrap();
    assert!(near(hit.point.y, Fixed::ZERO, f(1, 100)) && hit.normal == Vec3::Y);
    assert_eq!(hit.fraction, f(3, 10));
    // All hits along X through the row of shapes come back nearest first.
    let mut all = Vec::new();
    world.cast_ray_all(
        Vec3::from_ints(-5, 5, 0),
        Vec3::X,
        Fixed::from_int(100),
        &filter,
        &mut all,
    );
    let order: Vec<_> = all.iter().map(|h| h.collider).collect();
    assert_eq!(order, handles);
    // Filters: ignore a body, and a mask that sees nothing.
    let ignore = QueryFilter {
        ignore_body: Some(world.collider(handles[0]).unwrap().body()),
        ..QueryFilter::default()
    };
    let hit = world
        .cast_ray(
            Vec3::from_ints(-5, 5, 0),
            Vec3::X,
            Fixed::from_int(100),
            &ignore,
        )
        .unwrap();
    assert_eq!(hit.collider, handles[1]);
    let blind = QueryFilter {
        mask: 0,
        ..QueryFilter::default()
    };
    assert!(
        world
            .cast_ray(
                Vec3::from_ints(-5, 5, 0),
                Vec3::X,
                Fixed::from_int(100),
                &blind
            )
            .is_none()
    );
    // A mesh is hit from the front only.
    let wall = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(0, 20, 0)));
    world
        .create_collider(wall, &ColliderDesc::new(floor_mesh()))
        .unwrap();
    let down = world
        .cast_ray(
            Vec3::from_ints(1, 23, 1),
            -Vec3::Y,
            Fixed::from_int(5),
            &filter,
        )
        .unwrap();
    assert!(near(down.point.y, Fixed::from_int(20), f(1, 100)));
    let up = world.cast_ray(
        Vec3::from_ints(1, 18, 1),
        Vec3::Y,
        Fixed::from_int(5),
        &filter,
    );
    assert!(up.is_none());
}

#[test]
fn shape_casts_overlaps_and_closest_points() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let wall = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(0, 2, 5)));
    let wall_collider = world
        .create_collider(
            wall,
            &ColliderDesc::cuboid(v(Fixed::from_int(2), Fixed::from_int(2), Fixed::HALF)),
        )
        .unwrap();
    let filter = QueryFilter::default();
    let start = Transform3::from_translation(Vec3::from_ints(0, 2, 0));
    let travel = Vec3::from_ints(0, 0, 10);
    // Sphere of radius 0.5: touches the wall face (z = 4.5) after 4.0 of 10.
    let ball = Shape::Sphere {
        radius: Fixed::HALF,
    };
    let hit = world.cast_shape(&ball, start, travel, &filter).unwrap();
    assert_eq!(hit.collider, wall_collider);
    assert!(
        near(hit.fraction, f(4, 10), f(1, 100)),
        "sphere fraction {}",
        hit.fraction.to_f32()
    );
    assert!(hit.normal.z < -f(99, 100));
    // Box and capsule sweeps stop at the same face.
    let cube = Shape::Box {
        half_extents: Vec3::splat(Fixed::HALF),
    };
    let hit = world.cast_shape(&cube, start, travel, &filter).unwrap();
    assert!(
        near(hit.fraction, f(4, 10), f(1, 100)),
        "box fraction {}",
        hit.fraction.to_f32()
    );
    let pill = Shape::Capsule {
        half_height: Fixed::HALF,
        radius: f(3, 10),
    };
    let hit = world.cast_shape(&pill, start, travel, &filter).unwrap();
    assert!(
        near(hit.fraction, f(42, 100), f(1, 100)),
        "capsule fraction {}",
        hit.fraction.to_f32()
    );
    // Downward onto the plane: the capsule's bottom is 0.8 below its centre.
    let hit = world
        .cast_shape(&pill, start, Vec3::from_ints(0, -4, 0), &filter)
        .unwrap();
    assert!(
        near(hit.fraction, f(3, 10), f(1, 100)),
        "plane fraction {}",
        hit.fraction.to_f32()
    );
    // Sideways, nothing in the way.
    assert!(
        world
            .cast_shape(&ball, start, Vec3::from_ints(10, 0, 0), &filter)
            .is_none()
    );

    let mut found = Vec::new();
    world.overlap_shape(
        &ball,
        Transform3::from_translation(v(Fixed::ZERO, Fixed::from_int(2), f(39, 10))),
        &filter,
        &mut found,
    );
    assert_eq!(found, vec![]);
    world.overlap_shape(
        &ball,
        Transform3::from_translation(v(Fixed::ZERO, Fixed::from_int(2), f(42, 10))),
        &filter,
        &mut found,
    );
    assert_eq!(found, vec![wall_collider]);
    world.overlap_point(Vec3::from_ints(1, 3, 5), &filter, &mut found);
    assert_eq!(found, vec![wall_collider]);

    // From (0, 3, 2) the wall face is 2.5 away and the ground 3 away.
    let closest = world
        .closest_point(Vec3::from_ints(0, 3, 2), Fixed::from_int(5), &filter)
        .unwrap();
    assert_eq!(closest.collider, wall_collider);
    assert!(
        near(closest.distance, f(5, 2), f(1, 100)),
        "closest distance {}",
        closest.distance.to_f32()
    );
    assert!(near(closest.point.z, f(9, 2), f(1, 100)) && closest.normal.z < -f(99, 100));
    // From lower down the ground is nearer.
    let closest = world
        .closest_point(Vec3::from_ints(0, 1, 2), Fixed::from_int(5), &filter)
        .unwrap();
    assert!(near(closest.distance, Fixed::ONE, f(1, 100)) && closest.normal == Vec3::Y);
    let mut contacts = Vec::new();
    world.shape_contacts(
        &ball,
        Transform3::from_translation(v(Fixed::ZERO, Fixed::from_int(2), f(42, 10))),
        f(1, 100),
        &filter,
        &mut contacts,
    );
    assert_ne!(contacts.len(), 0);
    assert!(contacts.iter().all(|c| c.collider == wall_collider
        && c.normal.z < -f(9, 10)
        && near(c.depth, f(2, 10), f(2, 100))));
}

#[test]
fn a_fast_ball_does_not_tunnel_when_flagged() {
    let shoot = |ccd: bool, net: bool| shoot_from(ccd, net, 1);
    assert!(
        shoot(false, false) > Fixed::from_int(6),
        "the scene must tunnel without the flag for the test to mean anything"
    );
    let wall = shoot(true, false);
    assert!(
        wall < f(495, 100),
        "ball reached z = {} through a thin wall",
        wall.to_f32()
    );
    let net = shoot(true, true);
    assert!(
        net < f(5, 1),
        "ball reached z = {} through a mesh",
        net.to_f32()
    );
    // A two-sided net also stops a ball coming from behind it.
    let behind = shoot_from(true, true, -1);
    assert!(
        behind < f(5, 1),
        "ball got {} past a two-sided net from behind",
        behind.to_f32()
    );
}

/// Fires a 7 cm ball at 32 m/s at a thin wall (or a two-sided mesh "net") five metres away
/// along `direction` (+1 or -1 on Z) and returns how far along that direction it got.
fn shoot_from(ccd: bool, net: bool, direction: i32) -> Fixed {
    let mut config = WorldConfig::default();
    config.gravity = Vec3::ZERO;
    // Without the reach ahead that fast pairs get, so that this is about the sweep alone.
    config.max_speculative_travel = Fixed::ZERO;
    let mut world = World::new(config);
    let wall = world.create_body(&BodyDesc::fixed());
    let z = 5 * direction;
    if net {
        let corners = vec![
            Vec3::from_ints(-2, -1, z),
            Vec3::from_ints(2, -1, z),
            Vec3::from_ints(2, 3, z),
            Vec3::from_ints(-2, 3, z),
        ];
        let sheet = TriMesh::two_sided(corners, &[[0, 3, 2], [0, 2, 1]]).unwrap();
        assert_eq!(sheet.triangle_count(), 4);
        world
            .create_collider(wall, &ColliderDesc::new(Shape::Mesh(Arc::new(sheet))))
            .unwrap();
    } else {
        let thin = ColliderDesc::cuboid(v(Fixed::from_int(2), Fixed::from_int(2), f(1, 100)))
            .at(Transform3::from_translation(Vec3::from_ints(0, 1, z)));
        world.create_collider(wall, &thin).unwrap();
    }
    let ball = world.create_body(
        &BodyDesc::dynamic()
            .at(Vec3::from_ints(0, 1, 0))
            .with_velocity(Vec3::from_ints(0, 0, 32 * direction), Vec3::ZERO)
            .with_ccd(ccd),
    );
    world
        .create_collider(ball, &ColliderDesc::sphere(f(7, 100)).with_mass(f(43, 100)))
        .unwrap();
    let mut furthest = Fixed::ZERO;
    for _ in 0..30 {
        world.step(dt());
        furthest =
            furthest.max(world.body(ball).unwrap().position().z * Fixed::from_int(direction));
    }
    furthest
}

#[test]
fn contacts_and_sensors_raise_events_in_order() {
    let mut world = World::new(WorldConfig::default());
    let g = ground(&mut world);
    let zone = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(0, 3, 0)));
    let sensor = world
        .create_collider(
            zone,
            &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)).as_sensor(),
        )
        .unwrap();
    let ball = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(0, 5, 0)));
    let ball_collider = world
        .create_collider(ball, &ColliderDesc::sphere(f(2, 10)))
        .unwrap();
    let (mut entered, mut exited, mut began, mut persisted, mut ended) = (0, 0, 0, 0, 0);
    let mut impact = Fixed::ZERO;
    for step in 0..200 {
        if step == 150 {
            world.set_position(ball, Vec3::from_ints(0, 9, 0));
            world.set_linear_velocity(ball, Vec3::ZERO);
        }
        world.step(dt());
        for e in world.trigger_events() {
            assert_eq!((e.sensor, e.other), (sensor, ball_collider));
            if e.entered { entered += 1 } else { exited += 1 }
        }
        for e in world.contact_events() {
            assert_eq!(e.body_a, g);
            assert_eq!(e.body_b, ball);
            match e.phase {
                ContactPhase::Begin => {
                    began += 1;
                    assert!(e.normal.y > f(9, 10));
                    // Dropped 4.8 m: about 9.7 m/s at the ground.
                    assert!(
                        near(e.approach_speed, f(97, 10), f(3, 10)),
                        "approach {}",
                        e.approach_speed.to_f32()
                    );
                }
                ContactPhase::Persist => persisted += 1,
                ContactPhase::End => ended += 1,
            }
            impact = impact.max(e.impulse);
        }
    }
    assert_eq!(
        (entered, exited),
        (1, 1),
        "the ball passes through the sensor once before the teleport"
    );
    assert_eq!((began, ended), (1, 1));
    assert!(persisted > 10);
    // 33.5 kg arriving at about 9.7 m/s.
    assert!(
        impact > Fixed::from_int(100),
        "impact impulse {}",
        impact.to_f32()
    );
    // Removing a body that is touching something ends its contacts in the next step's events.
    for _ in 0..120 {
        world.step(dt());
    }
    assert_eq!(world.body_contacts(ball).count(), 1);
    assert_eq!(world.body_contacts(g).count(), 1);
    world.remove_body(ball);
    world.step(dt());
    let ends: Vec<_> = world
        .contact_events()
        .iter()
        .filter(|e| e.phase == ContactPhase::End)
        .collect();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].collider_b, ball_collider);
    assert_eq!(world.body_contacts(g).count(), 0);
}

#[test]
fn kinematic_bodies_push_locks_hold_and_resting_bodies_sleep() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let pusher = world.create_body(&BodyDesc::kinematic().at(v(
        Fixed::from_int(-2),
        Fixed::HALF,
        Fixed::ZERO,
    )));
    world
        .create_collider(pusher, &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)))
        .unwrap();
    let crate_body =
        world.create_body(&BodyDesc::dynamic().at(v(Fixed::ZERO, Fixed::HALF, Fixed::ZERO)));
    world
        .create_collider(crate_body, &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)))
        .unwrap();
    // A body locked to move only along Y, pushed sideways by an applied force.
    let rail = world.create_body(
        &BodyDesc::dynamic().at(Vec3::from_ints(5, 3, 0)).with_locks(
            AxisLocks::LIN_X
                .union(AxisLocks::LIN_Z)
                .union(AxisLocks::ALL_ANGULAR),
        ),
    );
    world
        .create_collider(rail, &ColliderDesc::sphere(Fixed::HALF))
        .unwrap();
    settle(&mut world, 60);
    assert!(
        world.body(crate_body).unwrap().is_sleeping()
            || world.body(crate_body).unwrap().linear_velocity().length() < f(1, 10)
    );
    for step in 1..=60 {
        let x = Fixed::from_int(-2) + f(step, 20);
        world.set_kinematic_target(
            pusher,
            Transform3::from_translation(v(x, Fixed::HALF, Fixed::ZERO)),
        );
        world.apply_force(rail, Vec3::from_ints(5000, 0, 0));
        world.apply_torque(rail, Vec3::from_ints(0, 500, 0));
        world.step(dt());
    }
    assert!(near(
        world.body(pusher).unwrap().position().x,
        Fixed::ONE,
        f(1, 1000)
    ));
    let pushed = world.body(crate_body).unwrap().position();
    assert!(
        pushed.x > f(19, 10),
        "crate only pushed to {}",
        pushed.x.to_f32()
    );
    assert!(near(pushed.y, Fixed::HALF, f(5, 100)));
    let r = world.body(rail).unwrap();
    assert_eq!(r.position().x, Fixed::from_int(5));
    assert_eq!(r.position().z, Fixed::ZERO);
    assert_eq!(r.angular_velocity(), Vec3::ZERO);
    assert!(near(r.position().y, Fixed::HALF, f(3, 100)));
    // Left alone, everything dynamic falls asleep; a nudge wakes it.
    settle(&mut world, 180);
    assert!(world.body(crate_body).unwrap().is_sleeping());
    let digest = world.digest();
    world.step(dt());
    assert_ne!(
        world.digest(),
        digest,
        "the tick counter is part of the digest"
    );
    world.apply_impulse(crate_body, Vec3::from_ints(0, 0, 4000));
    assert!(!world.body(crate_body).unwrap().is_sleeping());
    settle(&mut world, 10);
    assert!(world.body(crate_body).unwrap().position().z > f(1, 10));
}

#[test]
fn a_mixed_pile_settles_without_sinking_or_exploding() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let hull = Shape::Convex(Arc::new(
        ConvexHull::from_points(&[
            v(-f(3, 10), -f(2, 10), -f(3, 10)),
            v(f(3, 10), -f(2, 10), -f(3, 10)),
            v(f(3, 10), -f(2, 10), f(3, 10)),
            v(-f(3, 10), -f(2, 10), f(3, 10)),
            v(-f(2, 10), f(2, 10), -f(2, 10)),
            v(f(2, 10), f(2, 10), -f(2, 10)),
            v(f(2, 10), f(2, 10), f(2, 10)),
            v(-f(2, 10), f(2, 10), f(2, 10)),
        ])
        .unwrap(),
    ));
    let shapes = [
        Shape::Sphere { radius: f(25, 100) },
        Shape::Box {
            half_extents: v(f(3, 10), f(2, 10), f(25, 100)),
        },
        Shape::Capsule {
            half_height: f(25, 100),
            radius: f(15, 100),
        },
        Shape::Cylinder {
            half_height: f(2, 10),
            radius: f(25, 100),
        },
        hull,
    ];
    let mut bodies = Vec::new();
    for i in 0..30 {
        // Three loose columns that fall into each other.
        let column = i % 3;
        let at = v(
            f(column * 35 - 35, 100),
            Fixed::HALF + f(i / 3 * 7, 10),
            f((i * 7) % 5 - 2, 20),
        );
        let tilt = Quat::from_axis_angle(
            Vec3::new(f(3, 5), Fixed::ZERO, f(4, 5)),
            Angle::from_degrees(i * 37),
        );
        let body = world.create_body(&BodyDesc::dynamic().at(at).rotated(tilt));
        world
            .create_collider(body, &ColliderDesc::new(shapes[i as usize % 5].clone()))
            .unwrap();
        bodies.push(body);
    }
    let mut fastest = Fixed::ZERO;
    for _ in 0..480 {
        world.step(dt());
        for body in &bodies {
            fastest = fastest.max(world.body(*body).unwrap().linear_velocity().length());
        }
    }
    // Nothing was ever thrown: the fastest anything moved is about free-fall speed from the top.
    assert!(
        fastest < Fixed::from_int(14),
        "something reached {} m/s",
        fastest.to_f32()
    );
    for (i, body) in bodies.iter().enumerate() {
        let b = world.body(*body).unwrap();
        assert!(
            b.position().y > f(1, 10),
            "body {i} sank to {}",
            b.position().y.to_f32()
        );
        // Balls and cylinders may roll away across the open ground, but nothing is launched.
        assert!(
            b.position().x.abs() < Fixed::from_int(40)
                && b.position().z.abs() < Fixed::from_int(40),
            "body {i} flew off"
        );
        // Boxes and hulls have come to rest; round shapes may still be rolling away, without slipping.
        let speed = b.linear_velocity().length();
        match i % 5 {
            1 | 4 => assert!(
                speed < f(5, 100),
                "body {i} still moving at {}",
                speed.to_f32()
            ),
            0 => {
                // Spin about the vertical does not move a ball; only the horizontal part rolls it.
                let w = b.angular_velocity();
                let rolling = Vec3::new(w.x, Fixed::ZERO, w.z).length() * f(25, 100);
                assert!(
                    (speed - rolling).abs() < f(2, 10),
                    "ball {i} slides: {} against {}",
                    speed.to_f32(),
                    rolling.to_f32()
                );
            }
            _ => assert!(speed < Fixed::from_int(4)),
        }
    }
    // No pair is left deeply interpenetrating.
    for pair in world.contact_pairs() {
        for m in pair.manifolds() {
            for p in m.points() {
                assert!(
                    p.separation > -f(6, 100),
                    "overlap of {} left in the pile",
                    p.separation.to_f32()
                );
            }
        }
    }
}

fn grid_floor(cells: i32) -> Shape {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    for z in 0..=cells {
        for x in 0..=cells {
            vertices.push(Vec3::from_ints(x, 0, z));
        }
    }
    let row = (cells + 1) as u32;
    for z in 0..cells as u32 {
        for x in 0..cells as u32 {
            let a = z * row + x;
            indices.push([a, a + row, a + row + 1]);
            indices.push([a, a + row + 1, a + 1]);
        }
    }
    Shape::Mesh(Arc::new(TriMesh::new(vertices, &indices).unwrap()))
}

#[test]
fn sliding_over_a_triangulated_floor_does_not_catch_on_interior_edges() {
    for shape in [
        Shape::Box {
            half_extents: Vec3::splat(f(3, 10)),
        },
        Shape::Sphere { radius: f(3, 10) },
        Shape::Capsule {
            half_height: f(2, 10),
            radius: f(3, 10),
        },
    ] {
        let mut world = World::new(WorldConfig::default());
        let g = world.create_body(&BodyDesc::fixed());
        world
            .create_collider(
                g,
                &ColliderDesc::new(grid_floor(12)).with_friction(Fixed::ZERO),
            )
            .unwrap();
        let rest = match &shape {
            Shape::Capsule { .. } => Fixed::HALF,
            _ => f(3, 10),
        };
        let body = world.create_body(
            &BodyDesc::dynamic()
                .at(v(f(13, 10), rest, f(63, 10)))
                .with_velocity(Vec3::from_ints(3, 0, 0), Vec3::ZERO)
                .with_damping(Fixed::ZERO, Fixed::ZERO)
                .with_locks(AxisLocks::ALL_ANGULAR),
        );
        world
            .create_collider(
                body,
                &ColliderDesc::new(shape.clone()).with_friction(Fixed::ZERO),
            )
            .unwrap();
        let mut lowest_speed = Fixed::MAX;
        let mut highest = Fixed::MIN;
        for _ in 0..150 {
            world.step(dt());
            let b = world.body(body).unwrap();
            lowest_speed = lowest_speed.min(b.linear_velocity().x);
            highest = highest.max(b.position().y);
        }
        let b = world.body(body).unwrap();
        // 2.5 s at 3 m/s crosses seven or eight cell boundaries and many diagonals.
        assert!(
            near(b.position().x, f(88, 10), f(2, 10)),
            "{shape:?} got to {}",
            b.position().x.to_f32()
        );
        assert!(
            lowest_speed > f(29, 10),
            "{shape:?} was slowed to {}",
            lowest_speed.to_f32()
        );
        assert!(
            highest < rest + f(1, 100),
            "{shape:?} hopped to {}",
            highest.to_f32()
        );
        assert!(near(b.position().z, f(63, 10), f(2, 100)));
    }
}

#[test]
fn rolling_resistance_stops_a_ball_and_tall_stacks_stand() {
    let roll = |resistance: Fixed| {
        let mut world = World::new(WorldConfig::default());
        ground(&mut world);
        let ball = world.create_body(
            &BodyDesc::dynamic()
                .at(v(Fixed::ZERO, f(11, 100), Fixed::ZERO))
                .with_velocity(Vec3::from_ints(4, 0, 0), Vec3::ZERO)
                .with_damping(Fixed::ZERO, Fixed::ZERO),
        );
        let mut material = renew_rigid::Material::default();
        material.rolling_resistance = resistance;
        world
            .create_collider(
                ball,
                &ColliderDesc::sphere(f(11, 100))
                    .with_mass(f(43, 100))
                    .with_material(material),
            )
            .unwrap();
        settle(&mut world, 240);
        world.body(ball).unwrap().linear_velocity().x
    };
    let free = roll(Fixed::ZERO);
    let grass = roll(f(2, 100));
    // Sliding turns into rolling and then nothing slows the ball: it keeps 5/7 of its speed.
    assert!(
        near(free, f(286, 100), f(2, 10)),
        "free ball at {}",
        free.to_f32()
    );
    assert!(
        grass.abs() < f(1, 10),
        "resisted ball still at {}",
        grass.to_f32()
    );

    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let mut boxes = Vec::new();
    for i in 0..10 {
        let at = v(Fixed::ZERO, f(25, 100) + f(i, 2), Fixed::ZERO);
        let body = world.create_body(&BodyDesc::dynamic().at(at));
        world
            .create_collider(
                body,
                &ColliderDesc::cuboid(v(Fixed::HALF, f(25, 100), Fixed::HALF)),
            )
            .unwrap();
        boxes.push(body);
    }
    settle(&mut world, 300);
    for (i, body) in boxes.iter().enumerate() {
        let p = world.body(*body).unwrap().position();
        // Each resting contact sits at the allowed overlap plus a little compression under load.
        let sink = f(25, 100) + f(i as i32, 2) - p.y;
        assert!(
            sink > -f(1, 100) && sink < f(13, 1000) * Fixed::from_int(i as i32 + 1),
            "box {i} at {}",
            p.y.to_f32()
        );
        assert!(p.x.abs() < f(5, 100) && p.z.abs() < f(5, 100));
    }
    assert!(boxes.iter().all(|b| world.body(*b).unwrap().is_sleeping()));
}

#[test]
fn removing_things_mid_simulation_is_safe_and_reproducible() {
    let run = || {
        let mut world = World::new(WorldConfig::default());
        ground(&mut world);
        let mut bodies = Vec::new();
        for i in 0..8 {
            let body = world.create_body(&BodyDesc::dynamic().at(v(
                Fixed::ZERO,
                Fixed::HALF + Fixed::from_int(i),
                Fixed::ZERO,
            )));
            let collider = world
                .create_collider(body, &ColliderDesc::cuboid(Vec3::splat(Fixed::HALF)))
                .unwrap();
            bodies.push((body, collider));
        }
        let joint = world
            .create_joint(
                &renew_rigid::JointDesc::new(
                    bodies[6].0,
                    bodies[7].0,
                    renew_rigid::JointKind::Fixed,
                )
                .at_world(
                    &world,
                    Transform3::from_translation(v(Fixed::ZERO, Fixed::from_int(7), Fixed::ZERO)),
                ),
            )
            .unwrap();
        settle(&mut world, 60);
        // Pull a box out of the middle, a collider off another, and the joint.
        assert!(world.remove_body(bodies[2].0));
        assert!(!world.remove_body(bodies[2].0));
        assert!(world.remove_collider(bodies[4].1));
        assert!(world.remove_joint(joint));
        assert!(world.body(bodies[2].0).is_none() && world.collider(bodies[2].1).is_none());
        // A new body reuses the freed slot with a new generation; the old handle stays dead.
        let fresh = world.create_body(&BodyDesc::dynamic().at(Vec3::from_ints(3, 1, 0)));
        assert_eq!(fresh.index(), bodies[2].0.index());
        assert_ne!(fresh.generation(), bodies[2].0.generation());
        world
            .create_collider(fresh, &ColliderDesc::sphere(Fixed::HALF))
            .unwrap();
        assert!(!world.set_linear_velocity(bodies[2].0, Vec3::X));
        settle(&mut world, 120);
        // The stack above the hole dropped by one box; the collider-less box fell through everything.
        assert!(world.body(bodies[3].0).unwrap().position().y < f(27, 10));
        assert!(world.body(bodies[4].0).unwrap().position().y < -Fixed::ONE);
        world.digest()
    };
    assert_eq!(run(), run());
}

#[test]
fn every_convex_shape_rests_on_every_other() {
    let cube_hull = || {
        let mut points = Vec::new();
        for x in [-1, 1] {
            for y in [-1, 1] {
                for z in [-1, 1] {
                    points.push(Vec3::from_ints(x, y, z));
                }
            }
        }
        Shape::Convex(Arc::new(ConvexHull::from_points(&points).unwrap()))
    };
    let frustum = Shape::Convex(Arc::new(
        ConvexHull::from_points(&[
            v(-f(3, 10), -f(2, 10), -f(3, 10)),
            v(f(3, 10), -f(2, 10), -f(3, 10)),
            v(f(3, 10), -f(2, 10), f(3, 10)),
            v(-f(3, 10), -f(2, 10), f(3, 10)),
            v(-f(2, 10), f(2, 10), -f(2, 10)),
            v(f(2, 10), f(2, 10), -f(2, 10)),
            v(f(2, 10), f(2, 10), f(2, 10)),
            v(-f(2, 10), f(2, 10), f(2, 10)),
        ])
        .unwrap(),
    ));
    // Supports whose top face is at y = 1.
    let supports = [
        (
            "box",
            Shape::Box {
                half_extents: Vec3::splat(Fixed::ONE),
            },
        ),
        (
            "cylinder",
            Shape::Cylinder {
                half_height: Fixed::ONE,
                radius: Fixed::ONE,
            },
        ),
        ("hull", cube_hull()),
    ];
    let side = Quat::from_axis_angle(Vec3::Z, Angle::from_degrees(90));
    // (name, shape, orientation, height of the centre above what it rests on)
    let loads = [
        (
            "sphere",
            Shape::Sphere { radius: f(3, 10) },
            Quat::IDENTITY,
            f(3, 10),
        ),
        (
            "box",
            Shape::Box {
                half_extents: v(f(3, 10), f(2, 10), f(4, 10)),
            },
            Quat::IDENTITY,
            f(2, 10),
        ),
        (
            "capsule on its side",
            Shape::Capsule {
                half_height: f(3, 10),
                radius: f(2, 10),
            },
            side,
            f(2, 10),
        ),
        (
            "cylinder upright",
            Shape::Cylinder {
                half_height: f(3, 10),
                radius: f(25, 100),
            },
            Quat::IDENTITY,
            f(3, 10),
        ),
        (
            "cylinder on its side",
            Shape::Cylinder {
                half_height: f(3, 10),
                radius: f(25, 100),
            },
            side,
            f(25, 100),
        ),
        ("hull", frustum, Quat::IDENTITY, f(2, 10)),
    ];
    for (support_name, support) in &supports {
        for (load_name, load, orientation, rest) in &loads {
            let mut world = World::new(WorldConfig::default());
            let base = world.create_body(&BodyDesc::fixed());
            world
                .create_collider(base, &ColliderDesc::new(support.clone()))
                .unwrap();
            let start = v(f(1, 20), Fixed::ONE + *rest + f(15, 100), -f(1, 20));
            let body = world.create_body(&BodyDesc::dynamic().at(start).rotated(*orientation));
            world
                .create_collider(body, &ColliderDesc::new(load.clone()))
                .unwrap();
            settle(&mut world, 120);
            let b = world.body(body).unwrap();
            let height = b.position().y - Fixed::ONE;
            assert!(
                near(height, *rest, f(2, 100)),
                "{load_name} on {support_name}: centre {} above the top, expected {}",
                height.to_f32(),
                rest.to_f32()
            );
            assert!(
                b.linear_velocity().length() < f(5, 100) && b.position().x.abs() < f(3, 10),
                "{load_name} on {support_name} did not stay put"
            );
        }
    }
}

#[test]
fn collision_switches_speed_caps_and_acceleration_helpers() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let shelf = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(0, 2, 0)));
    world
        .create_collider(
            shelf,
            &ColliderDesc::cuboid(v(Fixed::ONE, f(1, 10), Fixed::ONE)),
        )
        .unwrap();
    // Three balls above the shelf: one collides, one ignores the shelf by body pair, one by group.
    let group = world.new_collision_group();
    let shelf2 = world.create_body(&BodyDesc::fixed().at(Vec3::from_ints(6, 2, 0)));
    world
        .create_collider(
            shelf2,
            &ColliderDesc::cuboid(v(Fixed::ONE, f(1, 10), Fixed::ONE)).with_group(group),
        )
        .unwrap();
    let mut balls = Vec::new();
    for (x, g) in [(-f(1, 2), 0), (f(1, 2), 0), (Fixed::from_int(6), group)] {
        let ball =
            world.create_body(&BodyDesc::dynamic().at(v(x, Fixed::from_int(3), Fixed::ZERO)));
        world
            .create_collider(ball, &ColliderDesc::sphere(f(2, 10)).with_group(g))
            .unwrap();
        balls.push(ball);
    }
    assert!(world.set_bodies_collide(balls[1], shelf, false));
    settle(&mut world, 120);
    let heights: Vec<Fixed> = balls
        .iter()
        .map(|b| world.body(*b).unwrap().position().y)
        .collect();
    assert!(
        near(heights[0], f(23, 10), f(2, 100)),
        "first ball at {}",
        heights[0].to_f32()
    );
    assert!(
        near(heights[1], f(2, 10), f(2, 100)),
        "ignored ball at {}",
        heights[1].to_f32()
    );
    assert!(
        near(heights[2], f(2, 10), f(2, 100)),
        "grouped ball at {}",
        heights[2].to_f32()
    );
    // Switching the pair back on lets a new drop land on the shelf.
    assert!(world.set_bodies_collide(balls[1], shelf, true));
    world.set_position(balls[1], v(f(1, 2), Fixed::from_int(3), Fixed::ZERO));
    world.set_linear_velocity(balls[1], Vec3::ZERO);
    settle(&mut world, 120);
    assert!(near(
        world.body(balls[1]).unwrap().position().y,
        f(23, 10),
        f(2, 100)
    ));

    // Acceleration helpers ignore mass and inertia; a per-body cap limits the result.
    let mut config = WorldConfig::default();
    config.gravity = Vec3::ZERO;
    let mut world = World::new(config);
    let mut bodies = Vec::new();
    for mass in [1, 50] {
        // Well apart: the two bodies must not touch, or they would trade momentum.
        let at = Vec3::from_ints(0, 0, mass);
        let body = world.create_body(
            &BodyDesc::dynamic()
                .at(at)
                .with_damping(Fixed::ZERO, Fixed::ZERO),
        );
        world
            .create_collider(
                body,
                &ColliderDesc::cuboid(v(f(3, 10), f(1, 10), f(2, 10)))
                    .with_mass(Fixed::from_int(mass)),
            )
            .unwrap();
        bodies.push(body);
    }
    world.set_velocity_limits(bodies[1], Fixed::from_int(2), Fixed::ZERO);
    for _ in 0..60 {
        for body in &bodies {
            world.apply_acceleration(*body, Vec3::from_ints(3, 0, 0));
            world.apply_angular_acceleration(*body, Vec3::from_ints(0, 2, 0));
        }
        world.step(dt());
    }
    let light = world.body(bodies[0]).unwrap();
    let heavy = world.body(bodies[1]).unwrap();
    assert!(
        near(light.linear_velocity().x, Fixed::from_int(3), f(3, 100)),
        "{}",
        light.linear_velocity().x.to_f32()
    );
    assert!(
        near(heavy.linear_velocity().x, Fixed::from_int(2), f(1, 100)),
        "capped at {}",
        heavy.linear_velocity().x.to_f32()
    );
    assert!(
        near(light.angular_velocity().y, Fixed::from_int(2), f(5, 100)),
        "{}",
        light.angular_velocity().y.to_f32()
    );
    assert!(
        near(heavy.angular_velocity().y, Fixed::from_int(2), f(5, 100)),
        "{}",
        heavy.angular_velocity().y.to_f32()
    );

    // A mesh cannot ride on a dynamic body, by either route.
    let mut world = World::new(WorldConfig::default());
    let terrain = world.create_body(&BodyDesc::fixed());
    world
        .create_collider(terrain, &ColliderDesc::new(floor_mesh()))
        .unwrap();
    assert!(!world.set_body_kind(terrain, renew_rigid::BodyKind::Dynamic));
    let mover = world.create_body(&BodyDesc::dynamic());
    assert_eq!(
        world
            .create_collider(mover, &ColliderDesc::new(floor_mesh()))
            .unwrap_err(),
        renew_rigid::RigidError::ShapeNeedsStaticBody
    );
}

#[test]
fn a_turntable_carries_its_load_and_spin_dies_out_on_rough_ground() {
    let mut world = World::new(WorldConfig::default());
    ground(&mut world);
    let table = world.create_body(&BodyDesc::kinematic().at(v(Fixed::ZERO, f(1, 10), Fixed::ZERO)));
    world
        .create_collider(
            table,
            &ColliderDesc::cylinder(f(1, 10), Fixed::from_int(2)).with_friction(Fixed::ONE),
        )
        .unwrap();
    let cargo_box =
        world.create_body(&BodyDesc::dynamic().at(v(Fixed::ONE, f(45, 100), Fixed::ZERO)));
    world
        .create_collider(
            cargo_box,
            &ColliderDesc::cuboid(Vec3::splat(f(25, 100))).with_friction(Fixed::ONE),
        )
        .unwrap();
    settle(&mut world, 30);
    // Turn the table at 1 rad/s for a quarter turn.
    world.set_angular_velocity(table, Vec3::Y);
    let steps = 94; // pi / 2 seconds
    for _ in 0..steps {
        world.set_angular_velocity(table, Vec3::Y);
        world.step(dt());
    }
    let p = world.body(cargo_box).unwrap().position();
    // A quarter turn about +Y takes (1, 0) to (0, -1) in XZ.
    assert!(
        p.x.abs() < f(25, 100) && near(p.z, -Fixed::ONE, f(25, 100)),
        "cargo at {} {}",
        p.x.to_f32(),
        p.z.to_f32()
    );
    assert!(near(p.y, f(45, 100), f(3, 100)));

    // A ball spinning in place about the vertical: spinning resistance stops it, plain friction does not.
    let spin = |resistance: Fixed| {
        let mut world = World::new(WorldConfig::default());
        ground(&mut world);
        let ball = world.create_body(
            &BodyDesc::dynamic()
                .at(v(Fixed::ZERO, f(2, 10), Fixed::ZERO))
                .with_velocity(Vec3::ZERO, Vec3::from_ints(0, 20, 0))
                .with_damping(Fixed::ZERO, Fixed::ZERO)
                .with_sleep(false),
        );
        let mut material = renew_rigid::Material::default();
        material.spinning_resistance = resistance;
        world
            .create_collider(
                ball,
                &ColliderDesc::sphere(f(2, 10)).with_material(material),
            )
            .unwrap();
        settle(&mut world, 120);
        world.body(ball).unwrap().angular_velocity().y
    };
    assert!(spin(Fixed::ZERO) > Fixed::from_int(19));
    // A 1 cm arm under the ball's weight is 3.3 N·m on 0.54 kg·m²: 6.1 rad/s² for two seconds.
    let slowed = spin(f(1, 100));
    assert!(
        near(slowed, f(77, 10), Fixed::ONE),
        "slowed to {}",
        slowed.to_f32()
    );
    assert!(spin(f(5, 100)) < f(1, 10));
}
