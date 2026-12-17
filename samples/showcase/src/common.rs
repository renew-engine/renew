//! What every scene shares: mesh colouring and placement, a soft glow
//! texture for light billboards, the camera, and the post-processing
//! looks.

use renew_geom::ops;
use renew_math::{Mat4, Vec3};
use renew_mesh::MeshData;
use renew_post::PostSettings;

/// Paints every vertex of `mesh` one colour (linear RGBA). The renderer
/// multiplies vertex colour into the material's base colour.
pub(crate) fn tint(mesh: &mut MeshData, color: [f32; 4]) {
    mesh.colors = vec![color; mesh.positions.len()];
}

/// Appends `mesh`, moved by `transform`, to `into`.
pub(crate) fn place(into: &mut MeshData, mesh: &MeshData, transform: &Mat4) {
    ops::merge(into, mesh, transform);
}

/// A tinted copy of `mesh`.
pub(crate) fn tinted(mut mesh: MeshData, color: [f32; 4]) -> MeshData {
    tint(&mut mesh, color);
    mesh
}

/// Linear interpolation between two colours.
pub(crate) fn mix(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let t = t.clamp(0.0, 1.0);
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

/// A cheap, stable hash of an integer to `[0, 1)`, for variety that
/// does not change between runs.
pub(crate) fn hash01(n: u32) -> f32 {
    let mut x = n.wrapping_mul(0x9E37_79B9) ^ 0x85EB_CA6B;
    x ^= x >> 15;
    x = x.wrapping_mul(0x2C1B_3C6D);
    x ^= x >> 12;
    (x >> 8) as f32 / 16_777_216.0
}

/// A white radial falloff, premultiplied-friendly, for light glows.
pub(crate) fn glow_pixels(size: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let dx = (x as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let dy = (y as f32 + 0.5) / size as f32 * 2.0 - 1.0;
            let falloff = (1.0 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
            pixels.extend_from_slice(&[255, 255, 255, (falloff * falloff * 255.0) as u8]);
        }
    }
    pixels
}

/// A camera circling `target` at `radius` and `height`, `angle` radians
/// round from +Z.
pub(crate) fn orbit(target: Vec3, radius: f32, height: f32, angle: f32) -> Mat4 {
    let eye = target + Vec3::new(angle.sin() * radius, height, angle.cos() * radius);
    Mat4::look_at(eye, target, Vec3::Y)
}

/// The daylight look: bloom on the bright parts, ambient occlusion in
/// the creases, a light vignette, a touch of grading and FXAA.
pub(crate) fn day_look() -> PostSettings {
    let mut post = PostSettings::default();
    post.bloom.enabled = true;
    post.ambient_occlusion.enabled = true;
    post.vignette.enabled = true;
    post.fxaa.enabled = true;
    post.grading.enabled = true;
    post.grading.saturation = 1.12;
    post.grading.contrast = 1.06;
    post
}

/// The night look: the day look with stronger bloom.
pub(crate) fn night_look() -> PostSettings {
    let mut post = day_look();
    post.bloom.intensity *= 1.6;
    post
}

/// `view` with its picture flipped left to right. The engine's
/// projection puts world +X on the left of the picture when looking down
/// -Z, a mirror image of the usual right-handed view; the model scenes
/// flip the view back so the models, and any lettering on them, show the
/// way their authors made them. The renderer handles a mirrored view:
/// it turns the winding and the screen axes round with it.
pub(crate) fn unmirrored(view: Mat4) -> Mat4 {
    Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)) * view
}

/// How far the camera has swayed at `turn` radians into the period:
/// -0.5 to 0.5 on an eased sine, once per period. Zero when the run was
/// given `--steady`, which holds the camera still (a still camera makes
/// a much smaller GIF: only what moves changes between frames).
pub(crate) fn sway(ctx: &renew_app::Context, turn: f32) -> f32 {
    if ctx.arg_flag("--steady") {
        0.0
    } else {
        renew_curve::ease::sine_in_out(0.5 + 0.5 * turn.sin()) - 0.5
    }
}
