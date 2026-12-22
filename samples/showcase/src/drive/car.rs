//! What the car looks like: a rally buggy built from `renew-geom`
//! primitives, sweeps and lofts. A lofted body in glossy metallic paint
//! under a tubular roll cage, a driver in a helmet behind dark glass,
//! headlamps and a roof light bar, tail lamps that brighten under
//! braking, a rear wing, and four wheels on exposed coil-over struts and
//! wishbones. The struts and wishbones are stretched between the chassis
//! and each wheel's hub every frame, so the suspension's travel shows.
//!
//! Chassis space: +Z forward, +Y up, +X to the car's left, the origin at
//! the middle of the chassis box (about 0.72 m above the road at rest).

use renew_app::{AppError, ErrorContext};
use renew_geom::path::Path;
use renew_geom::sweep::{Profile, SweepOptions, lathe, loft, sweep};
use renew_geom::{curve, ops, primitives};
use renew_math::{Mat4, Quat, Vec2, Vec3};
use renew_mesh::MeshData;
use renew_render::{Frame, Material, MaterialHandle, MeshHandle, Renderer};

use crate::common::place;

use super::sim::{WHEEL_RADIUS, WHEEL_WIDTH, WHEEL_X, WHEEL_Z};

/// Where a wheel is this frame, for drawing.
#[derive(Clone, Copy)]
pub(crate) struct WheelPose {
    /// The wheel: at its suspension length, steered and spun.
    pub(crate) transform: Mat4,
    /// Mount-to-hub length of the suspension, metres.
    pub(crate) length: f32,
    /// Steering angle, radians, positive to the left.
    pub(crate) steer: f32,
}

/// Where the car is this frame, for drawing.
#[derive(Clone, Copy)]
pub(crate) struct CarPose {
    /// The chassis body.
    pub(crate) chassis: Mat4,
    /// Wheels 0 front left, 1 front right, 2 rear left, 3 rear right.
    pub(crate) wheels: [WheelPose; 4],
    /// How hard the brakes are on, 0..1 (lights the tail lamps).
    pub(crate) braking: f32,
}

impl Default for CarPose {
    fn default() -> Self {
        let wheel = WheelPose {
            transform: Mat4::IDENTITY,
            length: 0.35,
            steer: 0.0,
        };
        Self {
            chassis: Mat4::IDENTITY,
            wheels: [wheel; 4],
            braking: 0.0,
        }
    }
}

/// The car's meshes and materials.
pub(crate) struct CarModel {
    body: MeshHandle,
    trim: MeshHandle,
    cage: MeshHandle,
    glass: MeshHandle,
    driver: MeshHandle,
    helmet: MeshHandle,
    lamps: MeshHandle,
    tail_lamps: MeshHandle,
    tyre: MeshHandle,
    rim: MeshHandle,
    spring: MeshHandle,
    damper: MeshHandle,
    rod: MeshHandle,
    knuckle: MeshHandle,
    paint: MaterialHandle,
    black: MaterialHandle,
    satin: MaterialHandle,
    dark_glass: MaterialHandle,
    suit: MaterialHandle,
    white: MaterialHandle,
    lamp: MaterialHandle,
    tail_dim: MaterialHandle,
    tail_bright: MaterialHandle,
    rubber: MaterialHandle,
    gold: MaterialHandle,
    coil: MaterialHandle,
    chrome: MaterialHandle,
}

/// Centimetres to metres.
fn cm(n: i32) -> f32 {
    n as f32 / 100.0
}

/// A unit cylinder standing on the origin, from y = 0 to y = 1, that
/// [`between`] stretches between two points.
fn unit_rod(radius: f32, segments: u32) -> MeshData {
    let mut rod = MeshData::default();
    place(
        &mut rod,
        &primitives::cylinder(radius, 1.0, segments, true),
        &Mat4::from_translation(Vec3::new(0.0, 0.5, 0.0)),
    );
    rod
}

/// The placement that stretches a unit part along +Y from `a` to `b`.
fn between(a: Vec3, b: Vec3) -> Mat4 {
    let span = b - a;
    let length = span.length().max(1e-4);
    Mat4::from_trs(
        a,
        Quat::from_rotation_arc(Vec3::Y, span / length),
        Vec3::new(1.0, length, 1.0),
    )
}

/// A tube of `radius` through `points` (chassis space), capped.
fn tube(points: &[Vec3], radius: f32) -> MeshData {
    let path = Path::from_points(points, Vec3::Y, false);
    sweep(
        &Profile::circle(radius, 12),
        &path,
        &SweepOptions {
            cap_start: true,
            cap_end: true,
            ..SweepOptions::default()
        },
    )
}

/// A cross-section of the body: a rounded box `half_width` either side
/// of the centre line from `bottom` to `top`, the same 20 points for
/// every section so the loft can join them.
fn section(half_width: f32, bottom: f32, top: f32) -> Profile {
    let middle = f32::midpoint(bottom, top);
    let half_height = (top - bottom) * 0.5;
    let points: Vec<Vec2> = (0..20)
        .map(|i| {
            let angle = i as f32 / 20.0 * core::f32::consts::TAU;
            let (sin, cos) = angle.sin_cos();
            // A superellipse: flat sides, rounded corners.
            let x = cos.signum() * cos.abs().powf(0.45);
            let y = sin.signum() * sin.abs().powf(0.45);
            Vec2::new(x * half_width, middle + y * half_height)
        })
        .collect();
    Profile::smooth_polygon(&points)
}

/// The painted body: a lofted tub from tail to nose, side pods and the
/// rear wing's board.
fn body() -> MeshData {
    let sections: Vec<(Profile, Mat4)> = [
        (-1.78, 0.46, -0.16, 0.26),
        (-1.55, 0.6, -0.26, 0.38),
        (-1.0, 0.64, -0.3, 0.4),
        (-0.62, 0.64, -0.3, 0.3),
        (0.2, 0.62, -0.3, 0.22),
        (0.9, 0.56, -0.28, 0.2),
        (1.5, 0.46, -0.24, 0.12),
        (1.9, 0.34, -0.16, 0.02),
        (2.0, 0.26, -0.1, -0.02),
    ]
    .iter()
    .map(|&(z, half_width, bottom, top)| {
        (
            section(half_width, bottom, top),
            Mat4::from_translation(Vec3::new(0.0, 0.0, z)),
        )
    })
    .collect();
    let mut all = loft(&sections, true, true);
    // The engine cover's hump behind the cockpit.
    place(
        &mut all,
        &primitives::rounded_box(Vec3::new(0.82, 0.26, 0.7), 0.1, 3),
        &Mat4::from_translation(Vec3::new(0.0, 0.42, -1.2)),
    );
    // The rear wing: a board on two struts.
    place(
        &mut all,
        &primitives::rounded_box(Vec3::new(1.5, 0.05, 0.42), 0.02, 2),
        &Mat4::from_trs(
            Vec3::new(0.0, 0.98, -1.58),
            Quat::from_rotation_x(0.12),
            Vec3::ONE,
        ),
    );
    for side in [-1.0, 1.0] {
        place(
            &mut all,
            &primitives::rounded_box(Vec3::new(0.03, 0.3, 0.46), 0.01, 1),
            &Mat4::from_translation(Vec3::new(side * 0.74, 0.92, -1.6)),
        );
    }
    all
}

/// Black trim: the floor, the bumpers, the seat, the wing struts and
/// the exhaust tips' surrounds.
fn trim() -> MeshData {
    let mut all = MeshData::default();
    place(
        &mut all,
        &primitives::rounded_box(Vec3::new(1.2, 0.08, 3.5), 0.03, 2),
        &Mat4::from_translation(Vec3::new(0.0, -0.31, 0.1)),
    );
    // The seat behind the driver.
    place(
        &mut all,
        &primitives::rounded_box(Vec3::new(0.5, 0.62, 0.14), 0.05, 2),
        &Mat4::from_trs(
            Vec3::new(0.0, 0.32, -0.6),
            Quat::from_rotation_x(-0.18),
            Vec3::ONE,
        ),
    );
    for side in [-1.0, 1.0] {
        place(
            &mut all,
            &unit_rod(0.025, 8),
            &between(
                Vec3::new(side * 0.4, 0.38, -1.45),
                Vec3::new(side * 0.4, 0.95, -1.56),
            ),
        );
    }
    // The dashboard.
    place(
        &mut all,
        &primitives::rounded_box(Vec3::new(0.9, 0.12, 0.2), 0.04, 2),
        &Mat4::from_translation(Vec3::new(0.0, 0.26, 0.32)),
    );
    all
}

/// The roll cage and the nudge bars: tubes in satin metal.
fn cage() -> MeshData {
    let mut all = MeshData::default();
    let v = Vec3::new;
    let radius = 0.032;
    // Main hoop behind the seat and the front hoop over the dash.
    for points in [
        vec![
            v(0.6, 0.2, -0.72),
            v(0.56, 0.95, -0.72),
            v(0.4, 1.1, -0.72),
            v(-0.4, 1.1, -0.72),
            v(-0.56, 0.95, -0.72),
            v(-0.6, 0.2, -0.72),
        ],
        vec![
            v(0.6, 0.15, 0.62),
            v(0.5, 0.82, 0.22),
            v(0.36, 0.96, 0.1),
            v(-0.36, 0.96, 0.1),
            v(-0.5, 0.82, 0.22),
            v(-0.6, 0.15, 0.62),
        ],
    ] {
        place(&mut all, &tube(&points, radius), &Mat4::IDENTITY);
    }
    for side in [-1.0, 1.0] {
        // Roof rails, the rear stays down to the tail and the side bars.
        for points in [
            vec![v(side * 0.4, 1.1, -0.72), v(side * 0.36, 0.96, 0.1)],
            vec![v(side * 0.52, 1.02, -0.72), v(side * 0.5, 0.36, -1.72)],
            vec![v(side * 0.62, 0.32, -0.72), v(side * 0.62, 0.3, 0.62)],
        ] {
            place(&mut all, &tube(&points, radius), &Mat4::IDENTITY);
        }
    }
    // A diagonal brace in the main hoop and the nudge bar on the nose.
    place(
        &mut all,
        &tube(&[v(0.56, 0.95, -0.72), v(-0.58, 0.3, -0.72)], radius),
        &Mat4::IDENTITY,
    );
    place(
        &mut all,
        &tube(
            &[
                v(0.38, -0.08, 1.9),
                v(0.36, 0.14, 2.08),
                v(-0.36, 0.14, 2.08),
                v(-0.38, -0.08, 1.9),
            ],
            0.028,
        ),
        &Mat4::IDENTITY,
    );
    // The light bar across the front hoop.
    place(
        &mut all,
        &tube(&[v(0.5, 1.02, 0.12), v(-0.5, 1.02, 0.12)], 0.022),
        &Mat4::IDENTITY,
    );
    all
}

/// The windscreen and the dark lens of the light pods' backs.
fn glass() -> MeshData {
    let mut all = MeshData::default();
    place(
        &mut all,
        &primitives::rounded_box(Vec3::new(1.0, 0.42, 0.025), 0.02, 2),
        &Mat4::from_trs(
            Vec3::new(0.0, 0.5, 0.38),
            Quat::from_rotation_x(-0.62),
            Vec3::ONE,
        ),
    );
    // The helmet's visor.
    place(
        &mut all,
        &primitives::uv_sphere(1.0, 24, 12),
        &Mat4::from_trs(
            Vec3::new(0.0, 0.79, -0.27),
            Quat::IDENTITY,
            Vec3::new(0.12, 0.065, 0.1),
        ),
    );
    all
}

/// The driver's suit: shoulders and arms reaching for the wheel, and
/// the steering wheel.
fn driver() -> MeshData {
    let mut all = MeshData::default();
    place(
        &mut all,
        &primitives::rounded_box(Vec3::new(0.46, 0.4, 0.26), 0.1, 3),
        &Mat4::from_trs(
            Vec3::new(0.0, 0.42, -0.46),
            Quat::from_rotation_x(-0.15),
            Vec3::ONE,
        ),
    );
    for side in [-1.0, 1.0] {
        place(
            &mut all,
            &unit_rod(0.055, 10),
            &between(
                Vec3::new(side * 0.2, 0.55, -0.42),
                Vec3::new(side * 0.15, 0.48, 0.05),
            ),
        );
    }
    place(
        &mut all,
        &primitives::torus(0.16, 0.022, 24, 8),
        &Mat4::from_trs(
            Vec3::new(0.0, 0.48, 0.1),
            Quat::from_rotation_x(1.15),
            Vec3::ONE,
        ),
    );
    all
}

/// Round lamps: two headlamps in the nose and four on the light bar,
/// facing forward.
fn lamps() -> MeshData {
    let mut all = MeshData::default();
    let facing = Quat::from_rotation_x(core::f32::consts::FRAC_PI_2);
    for x in [-0.24, 0.24] {
        place(
            &mut all,
            &primitives::cylinder(0.085, 0.06, 20, true),
            &Mat4::from_trs(Vec3::new(x, 0.02, 1.93), facing, Vec3::ONE),
        );
    }
    for x in [-0.36, -0.12, 0.12, 0.36] {
        place(
            &mut all,
            &primitives::cylinder(0.075, 0.07, 20, true),
            &Mat4::from_trs(Vec3::new(x, 1.07, 0.16), facing, Vec3::ONE),
        );
    }
    all
}

/// The tail lamps either side of the tail.
fn tail_lamps() -> MeshData {
    let mut all = MeshData::default();
    for x in [-0.32, 0.32] {
        place(
            &mut all,
            &primitives::rounded_box(Vec3::new(0.2, 0.08, 0.06), 0.02, 2),
            &Mat4::from_translation(Vec3::new(x, 0.12, -1.79)),
        );
    }
    all
}

/// A knobbly off-road tyre about the X axis, its outer side at +X.
fn tyre() -> MeshData {
    let radius = cm(WHEEL_RADIUS) - 0.025;
    let half = cm(WHEEL_WIDTH) * 0.5;
    let inner = 0.24;
    // (radius, axial) round the cross-section, clockwise: faces out.
    let profile = [
        Vec2::new(inner, half - 0.01),
        Vec2::new(radius - 0.05, half),
        Vec2::new(radius - 0.01, half - 0.03),
        Vec2::new(radius, half - 0.07),
        Vec2::new(radius, -half + 0.07),
        Vec2::new(radius - 0.01, -half + 0.03),
        Vec2::new(radius - 0.05, -half),
        Vec2::new(inner, -half + 0.01),
        Vec2::new(inner, half - 0.01),
    ];
    let mut all = lathe(&profile, 48, core::f32::consts::TAU);
    // Tread blocks in two staggered rows: they show the wheel turning.
    let block = primitives::rounded_box(Vec3::new(0.1, 0.05, 0.11), 0.015, 1);
    for i in 0..18 {
        let around = i as f32 / 18.0 * core::f32::consts::TAU;
        for (row, offset) in [(0, 0.0), (1, 0.5)] {
            let angle = around + offset / 18.0 * core::f32::consts::TAU;
            let axial = if row == 0 { half * 0.45 } else { -half * 0.45 };
            let turn = Quat::from_rotation_y(angle);
            place(
                &mut all,
                &block,
                &Mat4::from_trs(
                    turn.rotate(Vec3::new(radius + 0.005, 0.0, 0.0)) + Vec3::new(0.0, axial, 0.0),
                    turn * Quat::from_rotation_z(core::f32::consts::FRAC_PI_2),
                    Vec3::ONE,
                ),
            );
        }
    }
    // Lathed about +Y; turn the axle onto +X.
    ops::transform(
        &mut all,
        &Mat4::from_quat(Quat::from_rotation_z(-core::f32::consts::FRAC_PI_2)),
    );
    all
}

/// A gold rim: a dished face with six spokes and a hub cap, about the X
/// axis, its face at +X.
fn rim() -> MeshData {
    let half = cm(WHEEL_WIDTH) * 0.5;
    let mut all = MeshData::default();
    // The barrel inside the tyre and the lip round the face.
    place(
        &mut all,
        &primitives::tube(0.245, 0.215, half * 1.7, 40),
        &Mat4::IDENTITY,
    );
    place(
        &mut all,
        &primitives::torus(0.235, 0.018, 40, 8),
        &Mat4::from_translation(Vec3::new(0.0, half * 0.85, 0.0)),
    );
    // The face, set back, with six spokes out to the lip.
    place(
        &mut all,
        &primitives::cylinder(0.2, 0.02, 40, true),
        &Mat4::from_translation(Vec3::new(0.0, half * 0.1, 0.0)),
    );
    for i in 0..6 {
        let angle = i as f32 / 6.0 * core::f32::consts::TAU;
        place(
            &mut all,
            &primitives::rounded_box(Vec3::new(0.2, 0.05, 0.05), 0.012, 1),
            &Mat4::from_trs(
                Quat::from_rotation_y(angle).rotate(Vec3::new(0.13, half * 0.45, 0.0)),
                Quat::from_rotation_y(angle) * Quat::from_rotation_z(-0.35),
                Vec3::ONE,
            ),
        );
    }
    place(
        &mut all,
        &primitives::cylinder(0.065, 0.1, 24, true),
        &Mat4::from_translation(Vec3::new(0.0, half * 0.6, 0.0)),
    );
    ops::transform(
        &mut all,
        &Mat4::from_quat(Quat::from_rotation_z(-core::f32::consts::FRAC_PI_2)),
    );
    all
}

/// A coil spring along +Y from 0 to 1, stretched per frame.
fn spring() -> MeshData {
    let helix = curve::Helix {
        center: Vec3::ZERO,
        axis: Vec3::Y,
        start: Vec3::new(0.075, 0.0, 0.0),
        turns: 7.5,
        rise: 1.0,
    };
    let path = Path::from_curve(&helix, 360, Vec3::Y, false);
    sweep(
        &Profile::circle(0.015, 8),
        &path,
        &SweepOptions {
            cap_start: true,
            cap_end: true,
            ..SweepOptions::default()
        },
    )
}

impl CarModel {
    pub(crate) fn new(renderer: &mut Renderer) -> Result<Self, AppError> {
        let mut mesh =
            |data: &MeshData, what: &str| renderer.create_mesh(data).context(what.to_owned());
        let body = mesh(&body(), "car body")?;
        let trim = mesh(&trim(), "car trim")?;
        let cage = mesh(&cage(), "roll cage")?;
        let glass = mesh(&glass(), "glass")?;
        let driver = mesh(&driver(), "driver")?;
        let helmet = mesh(&primitives::uv_sphere(0.17, 32, 16), "helmet")?;
        let lamps = mesh(&lamps(), "lamps")?;
        let tail_lamps = mesh(&tail_lamps(), "tail lamps")?;
        let tyre = mesh(&tyre(), "tyre")?;
        let rim = mesh(&rim(), "rim")?;
        let spring = mesh(&spring(), "spring")?;
        let damper = mesh(&unit_rod(0.042, 16), "damper")?;
        let rod = mesh(&unit_rod(0.02, 10), "rod")?;
        let knuckle = mesh(
            &primitives::rounded_box(Vec3::new(0.08, 0.26, 0.12), 0.02, 1),
            "knuckle",
        )?;
        let mut material =
            |m: &Material, what: &str| renderer.create_material(m).context(what.to_owned());
        let lit = |color: [f32; 3], strength: f32, base: [f32; 4]| Material {
            emissive: color,
            emissive_strength: strength,
            ..Material::pbr(base, 0.0, 0.25)
        };
        Ok(Self {
            body,
            trim,
            cage,
            glass,
            driver,
            helmet,
            lamps,
            tail_lamps,
            tyre,
            rim,
            spring,
            damper,
            rod,
            knuckle,
            paint: material(&Material::pbr([0.04, 0.16, 0.62, 1.0], 0.55, 0.24), "paint")?,
            black: material(
                &Material::pbr([0.025, 0.025, 0.03, 1.0], 0.0, 0.55),
                "black",
            )?,
            satin: material(&Material::pbr([0.62, 0.63, 0.66, 1.0], 1.0, 0.32), "satin")?,
            dark_glass: material(
                &Material::pbr([0.01, 0.012, 0.016, 1.0], 0.0, 0.04),
                "glass",
            )?,
            suit: material(&Material::pbr([0.75, 0.12, 0.08, 1.0], 0.0, 0.7), "suit")?,
            white: material(&Material::pbr([0.9, 0.9, 0.88, 1.0], 0.0, 0.22), "helmet")?,
            lamp: material(&lit([1.0, 0.94, 0.82], 6.0, [0.9, 0.9, 0.9, 1.0]), "lamp")?,
            tail_dim: material(&lit([1.0, 0.06, 0.03], 1.5, [0.5, 0.02, 0.02, 1.0]), "tail")?,
            tail_bright: material(
                &lit([1.0, 0.06, 0.03], 9.0, [0.5, 0.02, 0.02, 1.0]),
                "brake",
            )?,
            rubber: material(&Material::pbr([0.03, 0.03, 0.032, 1.0], 0.0, 0.9), "rubber")?,
            gold: material(&Material::pbr([0.95, 0.68, 0.28, 1.0], 1.0, 0.28), "gold")?,
            coil: material(&Material::pbr([1.0, 0.42, 0.04, 1.0], 0.2, 0.35), "coil")?,
            chrome: material(&Material::pbr([0.92, 0.92, 0.94, 1.0], 1.0, 0.12), "chrome")?,
        })
    }

    /// Draws the car at `pose`.
    pub(crate) fn draw(&self, frame: &mut Frame, pose: &CarPose) {
        let chassis = pose.chassis;
        frame.draw(self.body, self.paint, chassis);
        frame.draw(self.trim, self.black, chassis);
        frame.draw(self.cage, self.satin, chassis);
        frame.draw(self.glass, self.dark_glass, chassis);
        frame.draw(self.driver, self.suit, chassis);
        frame.draw(
            self.helmet,
            self.white,
            chassis * Mat4::from_translation(Vec3::new(0.0, 0.78, -0.33)),
        );
        frame.draw(self.lamps, self.lamp, chassis);
        let tail = if pose.braking > 0.05 {
            self.tail_bright
        } else {
            self.tail_dim
        };
        frame.draw(self.tail_lamps, tail, chassis);
        for (index, wheel) in pose.wheels.iter().enumerate() {
            // Wheels 0 and 2 are on the left (+X).
            let side = if index % 2 == 0 { 1.0 } else { -1.0 };
            let z = if index < 2 { cm(WHEEL_Z) } else { -cm(WHEEL_Z) };
            let x = side * cm(WHEEL_X);
            let outward = Mat4::from_scale(Vec3::new(side, 1.0, 1.0));
            frame.draw(self.tyre, self.rubber, wheel.transform * outward);
            frame.draw(self.rim, self.gold, wheel.transform * outward);
            // The hub, in chassis space: below the mount by the length.
            let hub = Vec3::new(x, -wheel.length, z);
            let inboard = Vec3::new(-side, 0.0, 0.0);
            let knuckle_at = hub + inboard * 0.21;
            frame.draw(
                self.knuckle,
                self.black,
                chassis * Mat4::from_trs(knuckle_at, Quat::from_rotation_y(wheel.steer), Vec3::ONE),
            );
            // The coil-over: from a mount high on the chassis down to the
            // knuckle, leaning in at the top.
            let top = Vec3::new(side * 0.5, 0.5, z);
            let bottom = knuckle_at + Vec3::new(0.0, 0.08, 0.0);
            let axis = (top - bottom).normalize();
            let span = (top - bottom).length();
            frame.draw(
                self.damper,
                self.black,
                chassis * between(top - axis * 0.36, top),
            );
            frame.draw(
                self.rod,
                self.chrome,
                chassis * between(bottom, bottom + axis * (span - 0.1)),
            );
            frame.draw(
                self.spring,
                self.coil,
                chassis * between(bottom + axis * 0.06, top - axis * 0.12),
            );
            // The lower wishbone: two legs from the floor to the knuckle.
            let foot = knuckle_at - Vec3::new(0.0, 0.1, 0.0);
            for leg in [-0.22, 0.22] {
                frame.draw(
                    self.rod,
                    self.satin,
                    chassis * between(Vec3::new(side * 0.5, -0.26, z + leg), foot),
                );
            }
            // The upper link, short and level.
            frame.draw(
                self.rod,
                self.satin,
                chassis
                    * between(
                        Vec3::new(side * 0.56, 0.16, z),
                        knuckle_at + Vec3::new(0.0, 0.1, 0.0),
                    ),
            );
        }
    }
}
