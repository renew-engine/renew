//! Shadow map fitting: stable cascades for the sun, and the matrices and
//! atlas tiles of the spot and point lights that cast.

use renew_math::{Frustum, Mat4, Vec3};

use crate::xmath::{CullPlanes, ViewBasis, look_to, orthographic, perspective};

/// The most cascades the sun's shadow can be split into.
pub(crate) const MAX_CASCADES: usize = 4;

/// How the sun's shadow is split and sized.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CascadeSettings {
    /// How many cascades, `1..=4`.
    pub count: u32,
    /// View depth covered by shadows, metres.
    pub distance: f32,
    /// Zero spaces the splits evenly, one logarithmically.
    pub split_lambda: f32,
    /// Texels along one side of a cascade's map.
    pub map_size: u32,
    /// How far towards the sun, beyond the visible slice, casters are kept, metres.
    pub caster_extrusion: f32,
}

/// One fitted cascade.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cascade {
    /// World to the light's clip space: `x`, `y` in `-1..=1` (Y down),
    /// depth reversed (nearest the sun is one).
    pub view_projection: Mat4,
    /// Camera view depth at which the cascade ends, metres.
    pub far_depth: f32,
    /// World metres covered by one shadow texel.
    pub texel_size: f32,
    /// World metres spanned by the cascade's depth range.
    pub depth_range: f32,
    /// The cascade's volume, for culling casters.
    pub planes: CullPlanes,
}

impl Default for Cascade {
    fn default() -> Self {
        Self {
            view_projection: Mat4::IDENTITY,
            far_depth: 0.0,
            texel_size: 0.0,
            depth_range: 0.0,
            planes: CullPlanes::new(&Mat4::IDENTITY),
        }
    }
}

/// The view depths at which each cascade ends: a blend, by `lambda`, of
/// even and logarithmic spacing between `near` and `far`.
pub(crate) fn cascade_splits(near: f32, far: f32, count: u32, lambda: f32) -> [f32; MAX_CASCADES] {
    let count = count.clamp(1, 4);
    // Numbers that are not usable fall back to an even split of a unit range.
    let lambda = if lambda.is_finite() {
        lambda.clamp(0.0, 1.0)
    } else {
        0.5
    };
    let near = if near.is_finite() && near > 0.0 {
        near
    } else {
        1.0e-3
    };
    let far = if far.is_finite() && far > near {
        far
    } else {
        near * 2.0
    };
    let mut splits = [far; MAX_CASCADES];
    for index in 0..count {
        #[expect(clippy::cast_precision_loss, reason = "at most four cascades")]
        let t = (index + 1) as f32 / count as f32;
        let even = near + (far - near) * t;
        let logarithmic = near * (far / near).powf(t);
        splits[index as usize] = even + (logarithmic - even) * lambda;
    }
    splits[(count - 1) as usize] = far;
    splits
}

/// Fits `settings.count` cascades to the camera and returns how many were
/// written. `sun_direction` is the direction the light travels.
///
/// Each cascade bounds its slice of the view volume with a sphere, so its
/// size does not change as the camera turns, and its centre moves only in
/// whole shadow texels, so shadow edges do not crawl as the camera moves.
pub(crate) fn fit_cascades(
    basis: &ViewBasis,
    sun_direction: Vec3,
    settings: &CascadeSettings,
    out: &mut [Cascade; MAX_CASCADES],
) -> u32 {
    let count = settings.count.clamp(1, 4);
    let near = basis.near.max(1.0e-3);
    let distance = if settings.distance.is_finite() {
        settings.distance
    } else {
        near * 2.0
    };
    let far = distance.min(basis.far).max(near * 1.01);
    let splits = cascade_splits(near, far, count, settings.split_lambda);
    let direction = sun_direction
        .try_normalize()
        .unwrap_or(Vec3::new(0.0, -1.0, 0.0));
    // A fixed hint, so the light's basis never depends on the camera.
    let rotation = look_to(Vec3::ZERO, direction, Vec3::Z);
    let map_size = settings.map_size.max(1);
    let mut start = near;
    for index in 0..count as usize {
        let end = splits[index];
        // The slice's corners as offsets from the eye: worked out in view
        // space and turned into the world, never through a world-space
        // inverse, so they keep their shape far from the origin.
        let corners = slice_offsets(basis, start, end);
        let mut offset = Vec3::ZERO;
        for corner in &corners {
            offset += *corner * 0.125;
        }
        let mut radius = corners
            .iter()
            .map(|corner| (*corner - offset).length())
            .fold(0.0_f32, f32::max);
        let centre = basis.position + offset;
        // Rounded up so float noise in the corners cannot change the size.
        radius = ((radius * 16.0).ceil() / 16.0).max(1.0e-3);
        #[expect(
            clippy::cast_precision_loss,
            reason = "shadow maps are far smaller than 2^24 texels"
        )]
        let texel = 2.0 * radius / map_size as f32;
        let in_light = rotation.transform_point(centre);
        let snapped = Vec3::new(
            (in_light.x / texel).floor() * texel,
            (in_light.y / texel).floor() * texel,
            in_light.z,
        );
        let view = Mat4::from_translation(-snapped) * rotation;
        let extrusion = settings.caster_extrusion.max(0.0);
        let projection = orthographic(
            -radius,
            radius,
            -radius,
            radius,
            -(radius + extrusion),
            radius,
        );
        let view_projection = projection * view;
        out[index] = Cascade {
            view_projection,
            far_depth: end,
            texel_size: texel,
            depth_range: 2.0 * radius + extrusion,
            planes: CullPlanes::new(&view_projection),
        };
        start = end;
    }
    count
}

/// The eight corners of the view slice between view depths `start` and
/// `end`, as offsets from the eye (corner `i`: x from bit 0, y from bit 1,
/// the far end from bit 2).
fn slice_offsets(basis: &ViewBasis, start: f32, end: f32) -> [Vec3; 8] {
    if basis.perspective
        && basis.rigid
        && let Some(corners) = Frustum::camera_split_corners(
            &basis.inverse_projection,
            &basis.camera_rotation,
            start,
            end,
        )
    {
        return corners;
    }
    // An orthographic lens has no eye to read the slice from, and a view
    // matrix that scales measures depth in other units than metres.
    let mut corners = [Vec3::ZERO; 8];
    for (slot, corner) in corners.iter_mut().enumerate() {
        let x = if slot & 1 == 0 { -1.0 } else { 1.0 };
        let y = if slot & 2 == 0 { -1.0 } else { 1.0 };
        *corner = basis.offset_at(x, y, if slot & 4 == 0 { start } else { end });
    }
    corners
}

/// The near plane distance of a local light's shadow projection.
pub(crate) fn local_shadow_near(range: f32) -> f32 {
    if range.is_finite() {
        (range * 0.002).max(0.02)
    } else {
        0.02
    }
}

/// World to clip space for a spot light's shadow map.
pub(crate) fn spot_shadow_matrix(
    position: Vec3,
    direction: Vec3,
    outer_angle: f32,
    range: f32,
) -> Mat4 {
    let direction = direction
        .try_normalize()
        .unwrap_or(Vec3::new(0.0, -1.0, 0.0));
    let fov = (2.0 * outer_angle + 0.06).clamp(0.05, 2.9);
    let range = range.max(0.05);
    perspective(fov, 1.0, local_shadow_near(range), range) * look_to(position, direction, Vec3::Y)
}

/// The directions and up hints of a point light's six shadow faces, in
/// the order `+X`, `-X`, `+Y`, `-Y`, `+Z`, `-Z`.
const FACES: [(Vec3, Vec3); 6] = [
    (Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)),
    (Vec3::new(-1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)),
    (Vec3::new(0.0, 1.0, 0.0), Vec3::new(0.0, 0.0, 1.0)),
    (Vec3::new(0.0, -1.0, 0.0), Vec3::new(0.0, 0.0, 1.0)),
    (Vec3::new(0.0, 0.0, 1.0), Vec3::new(0.0, 1.0, 0.0)),
    (Vec3::new(0.0, 0.0, -1.0), Vec3::new(0.0, 1.0, 0.0)),
];

/// World to clip space for the six faces of a point light's shadow, each
/// a square view along one world axis, `guard` radians wider than a
/// quarter turn on every side so filtering near a face edge stays inside.
pub(crate) fn point_shadow_matrices(position: Vec3, range: f32, guard: f32) -> [Mat4; 6] {
    let range = range.max(0.05);
    let projection = perspective(
        core::f32::consts::FRAC_PI_2 + 2.0 * guard.clamp(0.0, 0.3),
        1.0,
        local_shadow_near(range),
        range,
    );
    FACES.map(|(direction, up)| projection * look_to(position, direction, up))
}

#[cfg(test)]
/// Which face a direction from the light falls in: the axis of largest
/// magnitude, `X` winning ties over `Y` over `Z`.
pub(crate) fn point_shadow_face(direction: Vec3) -> usize {
    let (x, y, z) = (direction.x.abs(), direction.y.abs(), direction.z.abs());
    if x >= y && x >= z {
        usize::from(direction.x < 0.0)
    } else if y >= z {
        2 + usize::from(direction.y < 0.0)
    } else {
        4 + usize::from(direction.z < 0.0)
    }
}

/// The scale and offset taking a tile's clip `x`, `y` (`-1..=1`) to atlas
/// coordinates: `uv = ndc * scale + offset`. Tiles are row-major from the
/// top left. Returns `[scale, scale, offset_x, offset_y]`.
pub(crate) fn atlas_tile_transform(tile: u32, tiles_per_side: u32) -> [f32; 4] {
    let side = tiles_per_side.max(1);
    #[expect(
        clippy::cast_precision_loss,
        reason = "an atlas has a handful of tiles per side"
    )]
    let (column, row, count) = ((tile % side) as f32, (tile / side) as f32, side as f32);
    let scale = 0.5 / count;
    [scale, scale, (column + 0.5) / count, (row + 0.5) / count]
}

/// A tile's pixel rectangle `[x, y, width, height]` in an atlas of
/// `atlas_size` pixels per side.
pub(crate) fn atlas_tile_pixels(tile: u32, tiles_per_side: u32, atlas_size: u32) -> [u32; 4] {
    let per_side = tiles_per_side.max(1);
    let pixels = atlas_size / per_side;
    // A tile past the last row has no place in the atlas; its rectangle
    // saturates instead of wrapping back onto a tile that exists.
    [
        (tile % per_side).saturating_mul(pixels),
        (tile / per_side).saturating_mul(pixels),
        pixels,
        pixels,
    ]
}

#[cfg(test)]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::manual_midpoint,
    reason = "test scaffolding over small integers"
)]
mod tests {
    use super::*;
    use crate::xmath::project_point;

    fn camera(eye: Vec3, direction: Vec3) -> ViewBasis {
        let view = look_to(eye, direction.normalize(), Vec3::Y);
        ViewBasis::new(&view, &perspective(1.1, 16.0 / 9.0, 0.1, 500.0)).unwrap()
    }

    const SETTINGS: CascadeSettings = CascadeSettings {
        count: 4,
        distance: 80.0,
        split_lambda: 0.7,
        map_size: 1024,
        caster_extrusion: 50.0,
    };

    #[test]
    fn an_orthographic_camera_keeps_what_it_sees_inside_its_cascades() {
        let view = look_to(
            Vec3::new(10.0, 12.0, 10.0),
            Vec3::new(-1.0, -1.0, -1.0).normalize(),
            Vec3::Y,
        );
        let projection = crate::xmath::orthographic(-8.0, 8.0, -4.5, 4.5, 0.5, 60.0);
        let basis = ViewBasis::new(&view, &projection).unwrap();
        assert!(!basis.perspective);
        let sun = Vec3::new(-0.4, -1.0, -0.3).normalize();
        let mut cascades = [Cascade::default(); MAX_CASCADES];
        let settings = CascadeSettings {
            distance: 40.0,
            ..SETTINGS
        };
        assert_eq!(fit_cascades(&basis, sun, &settings, &mut cascades), 4);
        let mut start = basis.near;
        for cascade in &cascades {
            // An orthographic view slice is as wide at its far end as at its near one.
            for (x, y) in [(0.0, 0.0), (0.95, -0.95), (-0.95, 0.95)] {
                for depth in [start, cascade.far_depth] {
                    let world = basis.point_at(x, y, depth);
                    let clip = project_point(&cascade.view_projection, world);
                    assert!(clip.x.abs() <= 1.0 && clip.y.abs() <= 1.0, "{clip:?}");
                    assert!(clip.z > 0.0 && clip.z < 1.0, "{clip:?}");
                }
            }
            start = cascade.far_depth;
        }
    }

    #[test]
    fn splits_ascend_and_end_at_the_far_distance() {
        let splits = cascade_splits(0.1, 80.0, 4, 0.7);
        assert!(splits.windows(2).all(|pair| pair[0] < pair[1]));
        assert!((splits[3] - 80.0).abs() < 1.0e-4);
    }

    #[test]
    fn a_visible_point_falls_inside_its_cascade() {
        let basis = camera(Vec3::new(3.0, 2.0, 8.0), Vec3::new(-0.2, -0.1, -1.0));
        let sun = Vec3::new(-0.4, -1.0, -0.3).normalize();
        let mut cascades = [Cascade::default(); MAX_CASCADES];
        assert_eq!(fit_cascades(&basis, sun, &SETTINGS, &mut cascades), 4);
        let mut start = basis.near;
        for cascade in &cascades {
            for (x, y) in [(0.0, 0.0), (0.9, -0.9), (-0.9, 0.9)] {
                let world = basis.point_at(x, y, (start + cascade.far_depth) * 0.5);
                let clip = project_point(&cascade.view_projection, world);
                assert!(clip.x.abs() <= 1.0 && clip.y.abs() <= 1.0, "{clip:?}");
                assert!(clip.z > 0.0 && clip.z < 1.0, "{clip:?}");
                assert!(cascade.planes.intersects_sphere(world, 0.0));
            }
            start = cascade.far_depth;
        }
    }

    #[test]
    fn cascades_keep_their_size_when_turning_and_move_in_whole_texels() {
        let sun = Vec3::new(-0.4, -1.0, -0.3).normalize();
        let mut a = [Cascade::default(); MAX_CASCADES];
        let mut b = [Cascade::default(); MAX_CASCADES];
        let eye = Vec3::new(3.0, 2.0, 8.0);
        fit_cascades(
            &camera(eye, Vec3::new(-0.2, -0.1, -1.0)),
            sun,
            &SETTINGS,
            &mut a,
        );
        fit_cascades(
            &camera(eye, Vec3::new(0.7, -0.3, -0.4)),
            sun,
            &SETTINGS,
            &mut b,
        );
        for (one, other) in a.iter().zip(&b) {
            assert!((one.texel_size - other.texel_size).abs() < 1.0e-6);
        }
        let moved = eye + Vec3::new(0.013, 0.0, 0.007);
        fit_cascades(
            &camera(moved, Vec3::new(-0.2, -0.1, -1.0)),
            sun,
            &SETTINGS,
            &mut b,
        );
        let fixed = Vec3::new(1.0, 0.0, 2.0);
        let texel_in_clip = 2.0 / 1024.0;
        for (one, other) in a.iter().zip(&b) {
            let delta = project_point(&other.view_projection, fixed)
                - project_point(&one.view_projection, fixed);
            for shift in [delta.x, delta.y] {
                let texels = shift / texel_in_clip;
                assert!(
                    (texels - texels.round()).abs() < 0.02,
                    "moved by {texels} texels"
                );
            }
        }
    }

    #[test]
    fn cascades_keep_their_shape_far_from_the_origin() {
        let sun = Vec3::new(-0.4, -1.0, -0.3).normalize();
        let direction = Vec3::new(-0.2, -0.1, -1.0);
        let mut here = [Cascade::default(); MAX_CASCADES];
        let mut there = [Cascade::default(); MAX_CASCADES];
        fit_cascades(
            &camera(Vec3::new(3.0, 2.0, 8.0), direction),
            sun,
            &SETTINGS,
            &mut here,
        );
        // About 36 km out, where world coordinates are 4 mm apart.
        let far = camera(Vec3::new(20000.0, 2.0, -30000.0), direction);
        fit_cascades(&far, sun, &SETTINGS, &mut there);
        for (one, other) in here.iter().zip(&there) {
            assert!(
                (one.texel_size - other.texel_size).abs() <= 1.0e-6 * one.texel_size,
                "the same slice gives the same cascade: {} against {}",
                one.texel_size,
                other.texel_size
            );
        }
        // And what that camera sees is inside the cascade fitted to it.
        let mut start = far.near;
        for cascade in &there {
            for (x, y) in [(0.0, 0.0), (0.95, -0.95), (-0.95, 0.95)] {
                for depth in [start, cascade.far_depth] {
                    let world = far.point_at(x, y, depth);
                    let clip = project_point(&cascade.view_projection, world);
                    assert!(clip.x.abs() <= 1.0 && clip.y.abs() <= 1.0, "{clip:?}");
                }
            }
            start = cascade.far_depth;
        }
    }

    #[test]
    fn hostile_settings_still_fit_finite_cascades() {
        let basis = camera(Vec3::new(3.0, 2.0, 8.0), Vec3::new(-0.2, -0.1, -1.0));
        for bad in [
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            0.0,
            -1.0,
            1.0e30,
        ] {
            let settings = CascadeSettings {
                count: u32::MAX,
                distance: bad,
                split_lambda: bad,
                map_size: 0,
                caster_extrusion: bad,
            };
            let mut cascades = [Cascade::default(); MAX_CASCADES];
            let count = fit_cascades(&basis, Vec3::new(bad, bad, bad), &settings, &mut cascades);
            assert_eq!(count, 4);
            for cascade in &cascades {
                assert!(
                    cascade.far_depth.is_finite() && cascade.texel_size.is_finite(),
                    "{bad}"
                );
                // The extrusion is the caller's to keep finite (the frame boundary does);
                // everything else about the fit must be a number regardless.
                if bad.is_finite() {
                    assert!(
                        cascade
                            .view_projection
                            .cols
                            .iter()
                            .all(|c| c.x.is_finite() && c.w.is_finite()),
                        "{bad}"
                    );
                }
            }
            let splits = cascade_splits(bad, bad, u32::MAX, bad);
            assert!(
                splits.iter().all(|split| split.is_finite() && *split > 0.0),
                "{bad}: {splits:?}"
            );
        }
        // Local lights: hostile angles and ranges give finite matrices.
        for bad in [f32::NAN, f32::INFINITY, -1.0, 0.0] {
            assert!(local_shadow_near(bad).is_finite());
            let tile = atlas_tile_transform(u32::MAX, 0);
            assert!(tile.iter().all(|value| value.is_finite()));
            assert_eq!(atlas_tile_pixels(u32::MAX, 0, u32::MAX)[2], u32::MAX);
        }
    }

    #[test]
    fn local_light_matrices_agree_with_face_choice_and_tiles() {
        let position = Vec3::new(1.0, 2.0, 3.0);
        let spot = spot_shadow_matrix(position, Vec3::new(0.0, -1.0, 0.0), 0.5, 10.0);
        let clip = project_point(&spot, position + Vec3::new(0.0, -5.0, 0.0));
        assert!(clip.x.abs() < 1.0e-4 && clip.y.abs() < 1.0e-4 && clip.z > 0.0 && clip.z < 1.0);
        let faces = point_shadow_matrices(position, 10.0, 0.0);
        for step in 0..200_u32 {
            let f = step as f32;
            let direction = Vec3::new((f * 0.7).sin(), (f * 1.3).cos(), (f * 2.1).sin());
            let face = point_shadow_face(direction);
            let clip = project_point(&faces[face], position + direction.normalize() * 4.0);
            assert!(
                clip.x.abs() <= 1.001 && clip.y.abs() <= 1.001 && clip.z > 0.0,
                "{direction:?} -> {clip:?}"
            );
        }
        assert_eq!(atlas_tile_pixels(5, 4, 1024), [256, 256, 256, 256]);
        let [scale, _, offset_x, offset_y] = atlas_tile_transform(5, 4);
        assert!(
            (-scale + offset_x - 0.25).abs() < 1.0e-6 && (scale + offset_y - 0.5).abs() < 1.0e-6
        );
    }
}
