//! The obstacle course: where every solid piece stands, built twice from
//! one description, once as colliders in the rigid world and once as
//! meshes, so what the figure walks on is what the picture shows.
//!
//! Plan (metres, +Y up). The circuit runs clockwise seen from above:
//! east along z = 0 up a flight of eight 0.2 m steps to deck A (1.6 m),
//! across a 4.9 m gap on a shuttle platform to deck B, where a crate
//! waits to be pushed off the far end; south down a 22 degree ramp to
//! the lawn; west along z = -7.4, pushing a second crate; north over a
//! low hurdle and back to the start.

use renew_fixed::{Fixed, Transform3, Vec3 as SimVec3};
use renew_geom::primitives;
use renew_math::{Mat4, Quat, Vec2, Vec3};
use renew_mesh::MeshData;
use renew_rigid::{
    BodyDesc, BodyHandle, ColliderDesc, ConvexHull, Filter, RigidError, Shape, World, WorldConfig,
};

use crate::common::{hash01, mix, place, tinted};

/// Collision layer of the fixed course (floor, decks, steps, ramp).
pub(super) const STATIC_LAYER: u32 = 1;
/// Collision layer of the shuttle platform.
pub(super) const PLATFORM_LAYER: u32 = 2;
/// Collision layer of the crates.
pub(super) const CRATE_LAYER: u32 = 4;

/// Height of both decks, millimetres.
pub(super) const DECK: i32 = 1600;
/// Where the stairs start (their foot), millimetres along x.
const STAIRS_FOOT: i32 = -4600;
/// Riser and tread of a step, millimetres.
const RISER: i32 = 200;
const TREAD: i32 = 350;
const STEPS: i32 = 8;
/// Half width of the stairs, millimetres.
const STAIRS_HALF_WIDTH: i32 = 1200;
/// The gap the shuttle crosses: from the end of deck A to deck B.
pub(super) const GAP_START: i32 = 1100;
pub(super) const GAP_END: i32 = 6000;
/// The far end of deck B, where the first crate goes over.
const DECK_B_END: i32 = 10_000;
/// The shuttle platform's half extents, millimetres.
pub(super) const SHUTTLE_HALF: [i32; 3] = [1100, 150, 1200];
/// The shuttle's centre docked at deck A and at deck B, millimetres.
pub(super) const DOCK_A: i32 = GAP_START + 20 + SHUTTLE_HALF[0];
pub(super) const DOCK_B: i32 = GAP_END - 20 - SHUTTLE_HALF[0];
/// The ramp: across x, from deck B's south face down to the floor.
const RAMP_X: [i32; 2] = [7400, 9800];
const RAMP_TOP_Z: i32 = -1400;
const RAMP_FOOT_Z: i32 = -5360;
/// A crate's half size, millimetres, and its mass, kilograms.
pub(super) const CRATE_HALF: i32 = 500;
const CRATE_MASS: i32 = 30;
/// Where the two crates start (centres), millimetres.
pub(super) const CRATES: [[i32; 3]; 2] = [[7300, DECK + CRATE_HALF, 0], [6600, CRATE_HALF, -7400]];

/// Millimetres to fixed-point metres.
pub(super) const fn mm(v: i32) -> Fixed {
    Fixed::from_milli(v)
}

/// A point in fixed point from millimetres.
pub(super) fn at(x: i32, y: i32, z: i32) -> SimVec3 {
    SimVec3::new(mm(x), mm(y), mm(z))
}

/// A fixed-point vector as a presentation vector.
pub(super) fn to_f32(v: SimVec3) -> Vec3 {
    Vec3::from_array(v.to_f32())
}

/// A solid block of the course: centre and half extents in millimetres,
/// and its paint (linear RGBA).
struct Block {
    center: [i32; 3],
    half: [i32; 3],
    paint: [f32; 4],
}

/// Paint of the course, linear RGBA.
const CHALK: [f32; 4] = [0.86, 0.84, 0.8, 1.0];
const TERRACOTTA: [f32; 4] = [0.8, 0.36, 0.24, 1.0];
const TEAL: [f32; 4] = [0.14, 0.5, 0.52, 1.0];
const MUSTARD: [f32; 4] = [0.9, 0.62, 0.16, 1.0];
const SHUTTLE_PAINT: [f32; 4] = [0.95, 0.78, 0.18, 1.0];
const HURDLE_RED: [f32; 4] = [0.82, 0.18, 0.14, 1.0];
const GRAPHITE: [f32; 4] = [0.16, 0.17, 0.19, 1.0];

/// The decks and the hurdle (the stairs and the ramp are built apart).
fn blocks() -> Vec<Block> {
    let mut list = vec![
        // Deck A, from the head of the stairs to the gap.
        Block {
            center: [
                i32::midpoint(STAIRS_FOOT + STEPS * TREAD, GAP_START),
                DECK / 2,
                0,
            ],
            half: [
                (GAP_START - STAIRS_FOOT - STEPS * TREAD) / 2,
                DECK / 2,
                1400,
            ],
            paint: TERRACOTTA,
        },
        // Deck B, from the gap to the drop.
        Block {
            center: [i32::midpoint(GAP_END, DECK_B_END), DECK / 2, 0],
            half: [(DECK_B_END - GAP_END) / 2, DECK / 2, 1400],
            paint: TEAL,
        },
    ];
    // The hurdle: a bar on two posts across the way back north.
    list.push(Block {
        center: [-9000, 520, -4000],
        half: [1150, 50, 50],
        paint: HURDLE_RED,
    });
    for x in [-10_100, -7900] {
        list.push(Block {
            center: [x, 300, -4000],
            half: [50, 300, 50],
            paint: GRAPHITE,
        });
    }
    list
}

/// One step of the stairs, numbered from the bottom.
fn step(index: i32) -> Block {
    let top = RISER * (index + 1);
    Block {
        center: [STAIRS_FOOT + TREAD * index + TREAD / 2, top / 2, 0],
        half: [TREAD / 2, top / 2, STAIRS_HALF_WIDTH],
        paint: CHALK,
    }
}

/// The ramp's six corners, millimetres.
fn ramp_corners() -> [[i32; 3]; 6] {
    [
        [RAMP_X[0], 0, RAMP_TOP_Z],
        [RAMP_X[1], 0, RAMP_TOP_Z],
        [RAMP_X[0], DECK, RAMP_TOP_Z],
        [RAMP_X[1], DECK, RAMP_TOP_Z],
        [RAMP_X[0], 0, RAMP_FOOT_Z],
        [RAMP_X[1], 0, RAMP_FOOT_Z],
    ]
}

/// The shuttle platform's centre at `x` millimetres.
pub(super) fn shuttle_pose(x: Fixed) -> Transform3 {
    Transform3::from_translation(SimVec3::new(x, mm(DECK - SHUTTLE_HALF[1]), Fixed::ZERO))
}

/// The bodies of the course the scene moves or reads back.
pub(super) struct Bodies {
    pub shuttle: BodyHandle,
    pub crates: [BodyHandle; 2],
}

/// A filter putting a collider on `layer`, colliding with everything.
fn on(layer: u32) -> Filter {
    Filter {
        layer,
        mask: u32::MAX,
    }
}

/// Builds the course's colliders into a fresh world.
pub(super) fn build_world() -> Result<(World, Bodies), RigidError> {
    let mut world = World::new(WorldConfig::default());
    let ground = world.create_body(&BodyDesc::fixed());
    world.create_collider(
        ground,
        &ColliderDesc::plane()
            .with_friction(Fixed::from_ratio(7, 10))
            .with_filter(on(STATIC_LAYER)),
    )?;
    let solid = |world: &mut World, block: &Block| -> Result<(), RigidError> {
        let [x, y, z] = block.center;
        let [hx, hy, hz] = block.half;
        let body = world.create_body(&BodyDesc::fixed().at(at(x, y, z)));
        world.create_collider(
            body,
            &ColliderDesc::cuboid(at(hx, hy, hz))
                .with_friction(Fixed::from_ratio(7, 10))
                .with_filter(on(STATIC_LAYER)),
        )?;
        Ok(())
    };
    for block in &blocks() {
        solid(&mut world, block)?;
    }
    for index in 0..STEPS {
        solid(&mut world, &step(index))?;
    }
    let corners = ramp_corners().map(|[x, y, z]| at(x, y, z));
    let ramp = world.create_body(&BodyDesc::fixed());
    world.create_collider(
        ramp,
        &ColliderDesc::new(Shape::Convex(std::sync::Arc::new(ConvexHull::from_points(
            &corners,
        )?)))
        .with_friction(Fixed::from_ratio(7, 10))
        .with_filter(on(STATIC_LAYER)),
    )?;

    let start = shuttle_pose(mm(DOCK_A));
    let shuttle = world.create_body(&BodyDesc::kinematic().at(start.translation));
    let [hx, hy, hz] = SHUTTLE_HALF;
    world.create_collider(
        shuttle,
        &ColliderDesc::cuboid(at(hx, hy, hz))
            .with_friction(Fixed::from_ratio(7, 10))
            .with_filter(on(PLATFORM_LAYER)),
    )?;

    let mut crates = [BodyHandle::INVALID; 2];
    for (slot, [x, y, z]) in crates.iter_mut().zip(CRATES) {
        let mut desc = BodyDesc::dynamic().at(at(x, y, z));
        desc.start_asleep = true;
        let body = world.create_body(&desc);
        world.create_collider(
            body,
            &ColliderDesc::cuboid(at(CRATE_HALF, CRATE_HALF, CRATE_HALF))
                .with_mass(Fixed::from_int(CRATE_MASS))
                .with_friction(Fixed::from_ratio(45, 100))
                .with_filter(on(CRATE_LAYER)),
        )?;
        *slot = body;
    }
    Ok((world, Bodies { shuttle, crates }))
}

/// A presentation vector from millimetres.
fn metres(v: [i32; 3]) -> Vec3 {
    Vec3::new(v[0] as f32, v[1] as f32, v[2] as f32) * 0.001
}

/// A block drawn as a body with a pale cap 6 cm deep on top, edges
/// softened by 1.5 cm: the same outer volume as its collider.
fn draw_block(into: &mut MeshData, block: &Block, capped: bool) {
    let center = metres(block.center);
    let size = metres(block.half) * 2.0;
    if capped {
        let cap = 0.06;
        let body = Vec3::new(size.x, size.y - cap, size.z);
        place(
            into,
            &tinted(primitives::rounded_box(body, 0.015, 2), block.paint),
            &Mat4::from_translation(center - Vec3::new(0.0, cap * 0.5, 0.0)),
        );
        place(
            into,
            &tinted(
                primitives::rounded_box(Vec3::new(size.x, cap, size.z), 0.015, 2),
                CHALK,
            ),
            &Mat4::from_translation(center + Vec3::new(0.0, (size.y - cap) * 0.5, 0.0)),
        );
    } else {
        place(
            into,
            &tinted(primitives::rounded_box(size, 0.015, 2), block.paint),
            &Mat4::from_translation(center),
        );
    }
}

/// The fixed course as one mesh: decks, stairs, ramp, hurdle, and the
/// shapes around the circuit that dress the set.
pub(super) fn course_mesh() -> MeshData {
    let mut all = MeshData::default();
    for block in &blocks() {
        draw_block(&mut all, block, block.half[1] >= 500);
    }
    // The stairs, climbing toward +X: the geom stairs climb toward +Z,
    // so turn them a quarter round. A riser line of pale nosing on each
    // tread edge reads the steps at a distance.
    let run = (STEPS * TREAD) as f32 * 0.001;
    let rise = (STEPS * RISER) as f32 * 0.001;
    let width = (2 * STAIRS_HALF_WIDTH) as f32 * 0.001;
    let stairs = tinted(
        primitives::stairs(Vec3::new(width, rise, run), STEPS as u32),
        [0.93, 0.91, 0.87, 1.0],
    );
    place(
        &mut all,
        &stairs,
        &Mat4::from_trs(
            Vec3::new(STAIRS_FOOT as f32 * 0.001 + run * 0.5, rise * 0.5, 0.0),
            Quat::from_rotation_y(core::f32::consts::FRAC_PI_2),
            Vec3::ONE,
        ),
    );
    for index in 0..STEPS {
        let x = (STAIRS_FOOT + TREAD * index) as f32 * 0.001;
        let top = (RISER * (index + 1)) as f32 * 0.001;
        place(
            &mut all,
            &tinted(
                primitives::cuboid(Vec3::new(0.05, 0.012, width - 0.02)),
                MUSTARD,
            ),
            &Mat4::from_translation(Vec3::new(x + 0.03, top + 0.004, 0.0)),
        );
    }
    // The ramp: the geom wedge climbs toward +Z, as this one does.
    let [x0, x1] = RAMP_X;
    let ramp_size = Vec3::new(
        (x1 - x0) as f32 * 0.001,
        DECK as f32 * 0.001,
        (RAMP_TOP_Z - RAMP_FOOT_Z) as f32 * 0.001,
    );
    place(
        &mut all,
        &tinted(primitives::wedge(ramp_size), MUSTARD),
        &Mat4::from_translation(Vec3::new(
            (x0 + x1) as f32 * 0.0005,
            DECK as f32 * 0.0005,
            (RAMP_TOP_Z + RAMP_FOOT_Z) as f32 * 0.0005,
        )),
    );
    dress(&mut all);
    all
}

/// Shapes around the circuit, kept clear of the band the camera flies
/// through on the outside of the loop.
fn dress(all: &mut MeshData) {
    let coral = [0.9, 0.42, 0.36, 1.0];
    let sky = [0.36, 0.58, 0.82, 1.0];
    let sage = [0.48, 0.62, 0.46, 1.0];
    let cream = [0.92, 0.88, 0.8, 1.0];
    // Inside the loop, close to the decks: a big sphere and an upright
    // ring, low enough to keep the far legs clear.
    place(
        all,
        &tinted(primitives::uv_sphere(1.1, 48, 24), coral),
        &Mat4::from_translation(Vec3::new(-1.0, 1.1, -3.3)),
    );
    place(
        all,
        &tinted(primitives::torus(1.2, 0.24, 64, 20), sky),
        &Mat4::from_trs(
            Vec3::new(5.2, 1.44, -3.0),
            Quat::from_rotation_y(0.35) * Quat::from_rotation_x(core::f32::consts::FRAC_PI_2),
            Vec3::ONE,
        ),
    );
    for (index, (x, z, height)) in [(1.7, -3.4, 1.2), (2.5, -3.1, 0.7)].into_iter().enumerate() {
        let paint = mix(cream, sage, hash01(index as u32 + 3));
        place(
            all,
            &tinted(primitives::cylinder(0.4, height, 32, true), paint),
            &Mat4::from_translation(Vec3::new(x, height * 0.5, z)),
        );
    }
    // Trees in round planters, inside the loop and far outside it.
    let tree_spots = [
        (-3.4, -3.2),
        (5.4, -5.2),
        (-15.0, 11.0),
        (-6.0, 13.0),
        (4.0, 14.0),
        (14.0, 12.0),
        (20.0, 2.0),
        (21.0, -9.0),
        (14.0, -17.0),
        (2.0, -18.0),
        (-10.0, -17.0),
        (-23.0, -10.0),
        (-24.0, 4.0),
    ];
    for (index, (x, z)) in tree_spots.into_iter().enumerate() {
        let seed = index as u32 * 7 + 1;
        let size = 0.85 + hash01(seed) * 0.5;
        place(
            all,
            &tree(seed),
            &Mat4::from_trs(
                Vec3::new(x, 0.0, z),
                Quat::from_rotation_y(hash01(seed + 2) * core::f32::consts::TAU),
                Vec3::splat(size),
            ),
        );
    }
    // Big soft shapes far out, for depth behind the set.
    let far = [
        (-22.0, -20.0, 3.0, coral),
        (26.0, 14.0, 2.4, sky),
        (-24.0, 16.0, 2.0, MUSTARD),
        (28.0, -18.0, 3.4, sage),
    ];
    for (x, z, radius, paint) in far {
        place(
            all,
            &tinted(primitives::hemisphere(radius, 48, 16, true), paint),
            &Mat4::from_translation(Vec3::new(x, 0.0, z)),
        );
    }
}

/// A planter with a rounded tree: a pot, a trunk and three stacked
/// cones, varied a little by `seed`.
fn tree(seed: u32) -> MeshData {
    let leaf = mix(
        [0.22, 0.46, 0.2, 1.0],
        [0.4, 0.56, 0.22, 1.0],
        hash01(seed + 5),
    );
    let mut all = tinted(
        primitives::frustum(0.42, 0.5, 0.55, 32, 1, true),
        [0.92, 0.9, 0.86, 1.0],
    );
    ops_shift(&mut all, 0.275);
    place(
        &mut all,
        &tinted(
            primitives::cylinder(0.08, 1.0, 12, true),
            [0.36, 0.24, 0.15, 1.0],
        ),
        &Mat4::from_translation(Vec3::new(0.0, 1.0, 0.0)),
    );
    for (index, (radius, height, y)) in [(0.85, 1.3, 1.2), (0.68, 1.1, 1.75), (0.48, 0.9, 2.25)]
        .into_iter()
        .enumerate()
    {
        place(
            &mut all,
            &tinted(
                primitives::cone(radius, height, 24, true),
                mix(leaf, [0.55, 0.66, 0.3, 1.0], index as f32 * 0.18),
            ),
            &Mat4::from_translation(Vec3::new(0.0, y + height * 0.5, 0.0)),
        );
    }
    all
}

/// Lifts every vertex of `mesh` by `dy` metres.
fn ops_shift(mesh: &mut MeshData, dy: f32) {
    renew_geom::ops::transform(mesh, &Mat4::from_translation(Vec3::new(0.0, dy, 0.0)));
}

/// The pool under the shuttle's gap, a hair above the floor.
pub(super) fn pool_mesh() -> MeshData {
    let width = (GAP_END - GAP_START) as f32 * 0.001;
    let mut water = primitives::plane(Vec2::new(width - 0.02, 2.78));
    renew_geom::ops::transform(
        &mut water,
        &Mat4::from_translation(Vec3::new((GAP_START + GAP_END) as f32 * 0.0005, 0.012, 0.0)),
    );
    water
}

/// The shuttle platform, centred on its body: a yellow deck on a dark
/// underframe, with a pale edge band.
pub(super) fn shuttle_mesh() -> MeshData {
    let size = metres(SHUTTLE_HALF) * 2.0;
    let mut all = tinted(
        primitives::rounded_box(Vec3::new(size.x, size.y * 0.6, size.z), 0.02, 2),
        GRAPHITE,
    );
    ops_shift(&mut all, -size.y * 0.2);
    place(
        &mut all,
        &tinted(
            primitives::rounded_box(Vec3::new(size.x, size.y * 0.4, size.z), 0.02, 2),
            SHUTTLE_PAINT,
        ),
        &Mat4::from_translation(Vec3::new(0.0, size.y * 0.3, 0.0)),
    );
    all
}

/// A wooden crate centred on its body: a core box and a frame of
/// slightly proud battens along its twelve edges.
pub(super) fn crate_mesh() -> MeshData {
    let edge = CRATE_HALF as f32 * 0.002;
    let plank = [0.74, 0.5, 0.28, 1.0];
    let batten = [0.5, 0.31, 0.16, 1.0];
    let mut all = tinted(
        primitives::rounded_box(Vec3::splat(edge - 0.03), 0.01, 1),
        plank,
    );
    let bar = 0.09;
    let offset = edge * 0.5 - bar * 0.5;
    for axis in 0..3 {
        for a in [-1.0_f32, 1.0] {
            for b in [-1.0_f32, 1.0] {
                let (size, position) = match axis {
                    0 => (
                        Vec3::new(edge, bar, bar),
                        Vec3::new(0.0, a * offset, b * offset),
                    ),
                    1 => (
                        Vec3::new(bar, edge, bar),
                        Vec3::new(a * offset, 0.0, b * offset),
                    ),
                    _ => (
                        Vec3::new(bar, bar, edge),
                        Vec3::new(a * offset, b * offset, 0.0),
                    ),
                };
                place(
                    &mut all,
                    &tinted(primitives::rounded_box(size, 0.012, 1), batten),
                    &Mat4::from_translation(position),
                );
            }
        }
    }
    // A diagonal brace on each edge face.
    let brace = (edge - 2.0 * bar) * core::f32::consts::SQRT_2;
    for (normal, spin) in [
        (Vec3::X, Quat::from_rotation_y(core::f32::consts::FRAC_PI_2)),
        (
            -Vec3::X,
            Quat::from_rotation_y(core::f32::consts::FRAC_PI_2),
        ),
        (Vec3::Z, Quat::IDENTITY),
        (-Vec3::Z, Quat::IDENTITY),
    ] {
        place(
            &mut all,
            &tinted(
                primitives::rounded_box(Vec3::new(brace, bar * 0.8, 0.03), 0.01, 1),
                batten,
            ),
            &Mat4::from_trs(
                normal * (edge * 0.5 - 0.012),
                spin * Quat::from_rotation_z(core::f32::consts::FRAC_PI_4),
                Vec3::ONE,
            ),
        );
    }
    all
}

/// The lawn: 16 m across 1024 texels (the pattern repeats every 16 m),
/// soft patches of lusher and drier green a few metres across and a
/// fine speckle of blades, so the ground reads as grass at every
/// distance and dithers cleanly in a GIF rather than banding.
pub(super) fn floor_pixels() -> Vec<u8> {
    const SIZE: u32 = 1024;
    let lush = [0.15, 0.37, 0.09];
    let dry = [0.24, 0.43, 0.12];
    let tau = core::f32::consts::TAU;
    let mut pixels = Vec::with_capacity((SIZE * SIZE * 4) as usize);
    for y in 0..SIZE {
        for x in 0..SIZE {
            // Whole periods across the tile, so it repeats without a seam.
            let (u, v) = (x as f32 / SIZE as f32 * tau, y as f32 / SIZE as f32 * tau);
            let patch = ((u * 3.0).sin() * (v * 2.0).cos()
                + (u * 2.0 + v * 5.0).sin() * 0.6
                + (u * 7.0 - v * 4.0).cos() * 0.3)
                * 0.25
                + 0.5;
            let blade = (hash01(x * 7 + y * 131) - 0.5) * 0.12;
            for (index, (a, b)) in lush.into_iter().zip(dry).enumerate() {
                let tint = if index == 1 { 1.0 } else { 0.7 };
                let value = (a + (b - a) * patch.clamp(0.0, 1.0)) * (1.0 + blade * tint);
                pixels.push((value.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0) as u8);
            }
            pixels.push(255);
        }
    }
    pixels
}
