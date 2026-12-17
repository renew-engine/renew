//! The chain's one uniform block: every effect's parameters, written once
//! a frame and read by every pass.
//!
//! The block is declared in `shaders/globals.glsl` as nothing but `mat4`
//! and `vec4` fields, so std140 packs it exactly as [`write`] emits it:
//! sixteen bytes per vector, in declaration order. [`write`] names each
//! field as it goes and a unit test holds the two lists to being equal.
//!
//! Parameters are the caller's and may be any number: [`write`] starts
//! from [`PostSettings::sanitized`] (every number finite and in its range,
//! NaN the field's default), and a NaN that the camera's matrices bring
//! into the block is written as zero, so no setting can turn a pixel into
//! NaN.

use renew_math::Mat4;
use renew_rhi::Extent;

use crate::settings::{
    ColorBlindMode, ExposureMode, FocusMode, FogMode, LutSpace, MAX_PALETTE_COLORS, Metering,
    PaletteMode, PostSettings, TonemapOperator,
};

/// Vectors in the block: four matrices, the named vectors, the palette.
pub(crate) const GLOBALS_VEC4S: usize = 16 + 58 + MAX_PALETTE_COLORS;
/// Bytes in the block.
pub(crate) const GLOBALS_BYTES: usize = GLOBALS_VEC4S * 16;

/// The reference picture height that "pixel" lengths are authored
/// against.
const REFERENCE_HEIGHT: f32 = 1080.0;

/// The largest light the chain carries (the largest finite half float).
const MAX_LIGHT: f32 = 65504.0;

/// The camera as the chain needs it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PostCamera {
    /// View to clip, in the engine's convention: reversed depth, clip Y
    /// down. Perspective or orthographic.
    pub projection: Mat4,
    /// World to view.
    pub view: Mat4,
    /// Last frame's `projection * view`, for camera motion blur. `None`
    /// on the first frame and across a cut.
    pub previous_view_projection: Option<Mat4>,
}

impl Default for PostCamera {
    fn default() -> Self {
        Self {
            projection: Mat4::IDENTITY,
            view: Mat4::IDENTITY,
            previous_view_projection: None,
        }
    }
}

/// What the block needs beyond settings and camera.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FrameState {
    pub output: Extent,
    pub scene: Extent,
    pub time: f32,
    pub frame_index: u32,
    pub dt: f32,
    /// 0 none, 1 view space, 2 world space.
    pub normal_mode: f32,
    /// Lattice size of the uploaded LUT, 0 for none.
    pub lut_size: u32,
    /// LUT slices per row of the uploaded image.
    pub lut_per_row: u32,
    /// One quantisation step of the output target.
    pub dither_step: f32,
    pub has_dirt: bool,
    pub history_valid: bool,
    pub target_encodes: bool,
}

struct Writer<'a> {
    bytes: &'a mut [u8; GLOBALS_BYTES],
    at: usize,
    names: Option<&'a mut Vec<&'static str>>,
}

impl Writer<'_> {
    fn vec4(&mut self, name: &'static str, v: [f32; 4]) {
        if let Some(names) = self.names.as_deref_mut() {
            names.push(name);
        }
        self.raw(v);
    }

    fn raw(&mut self, v: [f32; 4]) {
        for component in v {
            let component = if component.is_nan() { 0.0 } else { component };
            if let Some(slot) = self.bytes.get_mut(self.at..self.at + 4) {
                slot.copy_from_slice(&component.to_le_bytes());
            }
            self.at += 4;
        }
    }

    fn rgb(&mut self, name: &'static str, rgb: [f32; 3], w: f32) {
        self.vec4(name, [rgb[0], rgb[1], rgb[2], w]);
    }

    fn mat4(&mut self, name: &'static str, m: Mat4) {
        if let Some(names) = self.names.as_deref_mut() {
            names.push(name);
        }
        let a = m.to_cols_array();
        for column in a.as_chunks::<4>().0 {
            self.raw(*column);
        }
    }
}

fn flag(on: bool) -> f32 {
    if on { 1.0 } else { 0.0 }
}

/// The sRGB transfer function, for colours the shaders use in display
/// space.
pub(crate) fn srgb_encode(linear: f32) -> f32 {
    let c = if linear.is_nan() {
        0.0
    } else {
        linear.clamp(0.0, 1.0)
    };
    if c < 0.003_130_8 {
        c * 12.92
    } else {
        1.055 * c.powf(1.0 / 2.4) - 0.055
    }
}

fn srgb_encode3(rgb: [f32; 3]) -> [f32; 3] {
    [
        srgb_encode(rgb[0]),
        srgb_encode(rgb[1]),
        srgb_encode(rgb[2]),
    ]
}

type Mat3 = [[f32; 3]; 3];

/// Linear sRGB (BT.709 primaries, D65 white) to CIE XYZ, IEC 61966-2-1.
const RGB_TO_XYZ: Mat3 = [
    [0.4124, 0.3576, 0.1805],
    [0.2126, 0.7152, 0.0722],
    [0.0193, 0.1192, 0.9505],
];

/// CIE XYZ to the Bradford chromatic-adaptation cone space (Lam, 1985).
const BRADFORD: Mat3 = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

fn mat3_mul(a: &Mat3, b: &Mat3) -> Mat3 {
    std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| a[r][k] * b[k][c]).sum()))
}

fn mat3_apply(m: &Mat3, v: [f32; 3]) -> [f32; 3] {
    std::array::from_fn(|r| (0..3).map(|k| m[r][k] * v[k]).sum())
}

/// The inverse through the adjugate; the identity for a singular matrix
/// (the constant matrices above are all well conditioned).
fn mat3_inverse(m: &Mat3) -> Mat3 {
    let cofactor = |r: usize, c: usize| {
        let (r0, r1) = ((r + 1) % 3, (r + 2) % 3);
        let (c0, c1) = ((c + 1) % 3, (c + 2) % 3);
        m[r0][c0] * m[r1][c1] - m[r0][c1] * m[r1][c0]
    };
    let determinant: f32 = (0..3).map(|c| m[0][c] * cofactor(0, c)).sum();
    if determinant.abs() < 1e-12 || !determinant.is_finite() {
        return std::array::from_fn(|r| std::array::from_fn(|c| if r == c { 1.0 } else { 0.0 }));
    }
    std::array::from_fn(|r| std::array::from_fn(|c| cofactor(c, r) / determinant))
}

/// Chromaticity `(x, y)` of a black body at `kelvin`, from the cubic
/// approximations of the Planckian locus (Kim et al., 2002), valid from
/// 1667 K to 25000 K; `kelvin` is held to that range.
fn planckian_chromaticity(kelvin: f32) -> [f32; 2] {
    let t = kelvin.clamp(1667.0, 25_000.0);
    let (t2, t3) = (t * t, t * t * t);
    let x = if t <= 4000.0 {
        -0.266_123_9e9 / t3 - 0.234_358_9e6 / t2 + 0.877_695_6e3 / t + 0.179_910
    } else {
        -3.025_846_9e9 / t3 + 2.107_038e6 / t2 + 0.222_634_7e3 / t + 0.240_390
    };
    let (x2, x3) = (x * x, x * x * x);
    let y = if t <= 2222.0 {
        -1.106_381_4 * x3 - 1.348_110_2 * x2 + 2.185_558_3 * x - 0.202_196_83
    } else if t <= 4000.0 {
        -0.954_947_6 * x3 - 1.374_185_9 * x2 + 2.091_37 * x - 0.167_488_67
    } else {
        3.081_758 * x3 - 5.873_387 * x2 + 3.751_13 * x - 0.370_014_83
    };
    [x, y]
}

/// The colour temperature of the neutral setting, in mireds (6504 K).
const NEUTRAL_MIREDS: f32 = 153.75;
/// How far a whole step of `temperature` moves, in mireds.
const MIREDS_PER_STEP: f32 = 110.0;
/// How far a whole step of `tint` moves the white's `y` chromaticity.
const TINT_PER_STEP: f32 = 0.05;

/// The white-balance correction for a scene lit by a light of shifted
/// colour, as a matrix on linear sRGB (rows).
///
/// `temperature` moves the light's colour along the black-body locus,
/// `MIREDS_PER_STEP` mireds per unit toward blue (from 6504 K at zero);
/// `tint` moves it toward green (positive) or magenta, off the locus.
/// The correction is a von Kries adaptation in the Bradford cone space
/// from that light's white to the neutral one, so a surface that was white
/// under the light comes out neutral: positive temperature warms the
/// picture and positive tint turns it toward magenta. Zero and zero is the
/// identity. Arguments are held to `-1..=1`; NaN reads as zero.
pub(crate) fn white_balance_matrix(temperature: f32, tint: f32) -> Mat3 {
    let unit = |v: f32| if v.is_nan() { 0.0 } else { v.clamp(-1.0, 1.0) };
    let mireds = NEUTRAL_MIREDS - unit(temperature) * MIREDS_PER_STEP;
    let reference = planckian_chromaticity(1.0e6 / NEUTRAL_MIREDS);
    let mut light = planckian_chromaticity(1.0e6 / mireds);
    light[1] += unit(tint) * TINT_PER_STEP;
    // A white of luminance one at chromaticity (x, y), in XYZ.
    let white_xyz = |[x, y]: [f32; 2]| [x / y, 1.0, (1.0 - x - y) / y];
    let cone_reference = mat3_apply(&BRADFORD, white_xyz(reference));
    let cone_light = mat3_apply(&BRADFORD, white_xyz(light));
    let mut gains: Mat3 = [[0.0; 3]; 3];
    for (axis, row) in gains.iter_mut().enumerate() {
        row[axis] = cone_reference[axis] / cone_light[axis];
    }
    let to_cone = mat3_mul(&BRADFORD, &RGB_TO_XYZ);
    let from_cone = mat3_inverse(&to_cone);
    mat3_mul(&from_cone, &mat3_mul(&gains, &to_cone))
}

/// Hue rotation about the grey axis followed by saturation about
/// luminance, as the rows of one matrix.
pub(crate) fn hue_saturation_rows(hue: f32, saturation: f32) -> [[f32; 3]; 3] {
    let (sin, cos) = hue.sin_cos();
    let third = 1.0 / 3.0;
    let root = (1.0_f32 / 3.0).sqrt();
    // Rodrigues' rotation about (1, 1, 1) / sqrt(3).
    let diagonal = cos + (1.0 - cos) * third;
    let plus = (1.0 - cos) * third + sin * root;
    let minus = (1.0 - cos) * third - sin * root;
    let rotation = [
        [diagonal, minus, plus],
        [plus, diagonal, minus],
        [minus, plus, diagonal],
    ];
    let luma = [0.2126, 0.7152, 0.0722];
    let mut rows = [[0.0_f32; 3]; 3];
    for (r, row) in rows.iter_mut().enumerate() {
        for (c, cell) in row.iter_mut().enumerate() {
            // S = saturation * I + (1 - saturation) * (ones * luma^T)
            let grey: f32 = (0..3).map(|k| luma[k] * rotation[k][c]).sum();
            *cell = saturation * rotation[r][c] + (1.0 - saturation) * grey;
        }
    }
    rows
}

fn normalize3(v: [f32; 3]) -> [f32; 3] {
    let length = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    if length > 1e-6 && length.is_finite() {
        [v[0] / length, v[1] / length, v[2] / length]
    } else {
        [0.0, 1.0, 0.0]
    }
}

/// A number of stops as the block carries it: sixty either way is far
/// past any scene and keeps `2^stops` finite; NaN is no change (zero).
fn stops(value: f32) -> f32 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(-60.0, 60.0)
    }
}

/// Per-second rate to the fraction covered this frame.
fn adaptation(rate: f32, dt: f32) -> f32 {
    1.0 - (-rate.max(0.0) * dt.max(0.0)).exp()
}

/// Fill `bytes` with the block for this frame. `names`, when given,
/// receives every field name in the order written.
#[expect(
    clippy::too_many_lines,
    clippy::cast_precision_loss,
    reason = "one field after another, in the block's own order; extents and counts are far below f32's exact range"
)]
pub(crate) fn write(
    bytes: &mut [u8; GLOBALS_BYTES],
    settings: &PostSettings,
    camera: &PostCamera,
    state: &FrameState,
    names: Option<&mut Vec<&'static str>>,
) {
    // Every number finite and in range before anything below reads it
    // (NaN is the field's default); the bounds that follow only derive
    // what each shader needs from numbers that are already sane.
    let settings = &settings.sanitized();
    let mut w = Writer {
        bytes,
        at: 0,
        names,
    };
    let out_w = state.output.width.max(1) as f32;
    let out_h = state.output.height.max(1) as f32;
    let scene_h = state.scene.height.max(1) as f32;
    let pixel_scale = out_h / REFERENCE_HEIGHT;
    let scene_pixel_scale = scene_h / REFERENCE_HEIGHT;

    let inv_projection = camera.projection.inverse().unwrap_or(Mat4::IDENTITY);
    let inv_view = camera.view.inverse().unwrap_or(Mat4::IDENTITY);
    let view_projection = camera.projection * camera.view;
    let reprojection = match (camera.previous_view_projection, view_projection.inverse()) {
        (Some(previous), Some(inverse)) => previous * inverse,
        _ => Mat4::IDENTITY,
    };
    w.mat4("inv_projection", inv_projection);
    w.mat4("inv_view", inv_view);
    w.mat4("view", camera.view);
    w.mat4("reprojection", reprojection);

    w.vec4("screen", [out_w, out_h, 1.0 / out_w, 1.0 / out_h]);
    w.vec4(
        "frame",
        [
            state.time,
            (state.frame_index % 4096) as f32,
            pixel_scale,
            state.normal_mode,
        ],
    );

    let exposure = &settings.exposure;
    w.vec4(
        "exposure",
        [
            stops(exposure.ev).exp2(),
            stops(exposure.min_ev.min(exposure.max_ev)),
            stops(exposure.max_ev.max(exposure.min_ev)),
            stops(exposure.compensation),
        ],
    );
    w.vec4(
        "exposure_adapt",
        [
            adaptation(exposure.speed_to_light, state.dt),
            adaptation(exposure.speed_to_dark, state.dt),
            flag(exposure.metering == Metering::CenterWeighted),
            flag(state.history_valid && exposure.mode == ExposureMode::Automatic),
        ],
    );

    let bloom = &settings.bloom;
    w.vec4(
        "bloom",
        [
            bloom.threshold.max(0.0),
            bloom.knee.clamp(0.0, 1.0),
            bloom.clamp.clamp(0.0, MAX_LIGHT),
            bloom.scatter.clamp(0.0, 1.0),
        ],
    );
    let glow = bloom.intensity.max(0.0);
    w.vec4(
        "bloom_tint",
        [
            bloom.tint[0] * glow,
            bloom.tint[1] * glow,
            bloom.tint[2] * glow,
            if state.has_dirt {
                bloom.dirt_intensity.max(0.0)
            } else {
                0.0
            },
        ],
    );

    let streaks = &settings.streaks;
    let direction_length = streaks.direction[0].hypot(streaks.direction[1]);
    let direction = if direction_length > 1e-6 && direction_length.is_finite() {
        [
            streaks.direction[0] / direction_length,
            streaks.direction[1] / direction_length,
        ]
    } else {
        [1.0, 0.0]
    };
    // Three passes of eight taps, each four times the reach of the last:
    // 7 * (1 + 4 + 16) first-pass steps end to end, at half resolution.
    let streak_step = (streaks.length.max(0.0) * scene_pixel_scale * 0.5 / 147.0).max(0.05);
    w.vec4(
        "streak",
        [
            streaks.threshold.max(0.0),
            0.5,
            streak_step,
            flag(streaks.both_ways),
        ],
    );
    let streak_gain = streaks.intensity.max(0.0);
    w.vec4(
        "streak_tint",
        [
            streaks.tint[0] * streak_gain,
            streaks.tint[1] * streak_gain,
            streaks.tint[2] * streak_gain,
            0.0,
        ],
    );
    w.vec4("streak_dir", [direction[0], direction[1], 0.0, 0.0]);

    let tonemap = &settings.tonemap;
    let operator = match tonemap.operator {
        TonemapOperator::None => 0.0,
        TonemapOperator::Reinhard => 1.0,
        TonemapOperator::Hable => 2.0,
        TonemapOperator::Aces => 3.0,
        TonemapOperator::AgX => 4.0,
        TonemapOperator::Neutral => 5.0,
    };
    w.vec4(
        "tonemap",
        [
            operator,
            tonemap.white_point.max(0.01),
            state.lut_size as f32,
            tonemap.lut_contribution.clamp(0.0, 1.0),
        ],
    );
    let per_row = state.lut_per_row.max(1) as f32;
    let lut_space = match tonemap.lut_space {
        LutSpace::Display => [0.0, 0.0, 1.0, per_row],
        // Both ends are finite here (NaN is -10 and 6.5 stops).
        LutSpace::SceneLog2 { min_ev, max_ev } => [1.0, min_ev, max_ev.max(min_ev + 1e-3), per_row],
    };
    w.vec4("lut_space", lut_space);

    let grading = &settings.grading;
    let balance = white_balance_matrix(grading.temperature, grading.tint);
    w.rgb("white_balance_r", balance[0], flag(grading.enabled));
    w.rgb("white_balance_g", balance[1], 0.0);
    w.rgb("white_balance_b", balance[2], 0.0);
    let post_exposure = stops(grading.post_exposure).exp2();
    w.vec4(
        "color_filter",
        [
            grading.color_filter[0] * post_exposure,
            grading.color_filter[1] * post_exposure,
            grading.color_filter[2] * post_exposure,
            grading.contrast.max(0.0),
        ],
    );
    w.rgb("lift", grading.lift, grading.split_balance.clamp(-1.0, 1.0));
    w.rgb(
        "inv_gamma",
        [
            1.0 / grading.gamma[0].max(1e-3),
            1.0 / grading.gamma[1].max(1e-3),
            1.0 / grading.gamma[2].max(1e-3),
        ],
        0.0,
    );
    w.rgb("gain", grading.gain, 0.0);
    w.rgb("split_shadows", grading.split_shadows, 0.0);
    w.rgb("split_highlights", grading.split_highlights, 0.0);
    w.rgb("mixer_r", grading.mixer_red, 0.0);
    w.rgb("mixer_g", grading.mixer_green, 0.0);
    w.rgb("mixer_b", grading.mixer_blue, 0.0);
    let hue_sat = hue_saturation_rows(grading.hue_shift, grading.saturation.max(0.0));
    w.rgb("hue_sat_r", hue_sat[0], 0.0);
    w.rgb("hue_sat_g", hue_sat[1], 0.0);
    w.rgb("hue_sat_b", hue_sat[2], 0.0);
    w.vec4(
        "accent",
        [
            if grading.enabled {
                grading.accent_isolation.clamp(0.0, 1.0)
            } else {
                0.0
            },
            grading.accent_hue.rem_euclid(1.0),
            grading.accent_range.clamp(0.0, 0.5),
            0.0,
        ],
    );

    let vignette = &settings.vignette;
    w.vec4(
        "vignette",
        [
            vignette.intensity.clamp(0.0, 1.0) * 3.0,
            vignette.smoothness.clamp(0.01, 1.0) * 5.0,
            vignette.roundness.clamp(0.0, 1.0),
            flag(vignette.enabled),
        ],
    );
    w.rgb("vignette_color", vignette.color, 0.0);
    w.vec4(
        "vignette_center",
        [vignette.center[0], vignette.center[1], 0.0, 0.0],
    );

    let grain = &settings.grain;
    w.vec4(
        "grain",
        [
            grain.intensity.clamp(0.0, 1.0),
            (grain.size * pixel_scale).max(1.0),
            grain.luminance_response.clamp(0.0, 1.0),
            flag(grain.enabled),
        ],
    );

    let chroma = &settings.chromatic_aberration;
    let fringe = if chroma.enabled {
        chroma.intensity.clamp(0.0, 1.0) * 0.02
    } else {
        0.0
    };
    w.vec4("chroma", [fringe, 0.0, 0.0, 0.0]);
    let lens = &settings.lens_distortion;
    // Pinching is held to the range where the mapping still runs outward
    // all the way to the corners; past it the picture would fold over.
    let amount = if lens.enabled {
        lens.intensity.clamp(-1.0, 1.0)
    } else {
        0.0
    };
    let bend = if amount >= 0.0 {
        amount * 0.5
    } else {
        amount * 0.16
    };
    // A barrel reads beyond the frame at the corners (where the squared
    // radius is two); shrinking by that much keeps the picture filled.
    let lens_scale = if bend > 0.0 {
        1.0 / (1.0 + 2.0 * bend)
    } else {
        1.0
    };
    w.vec4("lens", [bend, lens_scale, 0.0, 0.0]);

    let radial = &settings.radial_blur;
    w.vec4(
        "radial",
        [
            radial.center[0],
            radial.center[1],
            if radial.enabled {
                radial.strength.clamp(0.0, 1.0)
            } else {
                0.0
            },
            radial.samples.clamp(2, 32) as f32,
        ],
    );
    w.vec4(
        "radial_lines",
        [
            radial.inner_radius.max(0.0),
            if radial.enabled {
                radial.line_intensity.clamp(0.0, 1.0)
            } else {
                0.0
            },
            radial.line_density.clamp(4.0, 1024.0),
            (state.time * radial.line_rate.max(0.0)).floor() % 1024.0,
        ],
    );
    w.rgb(
        "radial_line_color",
        srgb_encode3(radial.line_color),
        radial.line_start.max(0.0),
    );

    let fxaa = &settings.fxaa;
    w.vec4(
        "fxaa",
        [
            fxaa.subpixel.clamp(0.0, 1.0),
            fxaa.edge_threshold.clamp(0.03, 0.5),
            fxaa.edge_threshold_min.clamp(0.0, 0.2),
            0.0,
        ],
    );
    w.vec4(
        "sharpen",
        [settings.sharpen.strength.clamp(0.0, 1.0), 0.0, 0.0, 0.0],
    );

    let ao = &settings.ambient_occlusion;
    w.vec4(
        "ao",
        [
            ao.radius.max(1e-3),
            ao.intensity.max(0.0),
            ao.bias.max(0.0),
            ao.power.max(0.01),
        ],
    );
    w.vec4(
        "ao_shape",
        [
            ao.samples.clamp(4, 32) as f32,
            ao.blur_sharpness.max(0.0),
            ao.fade_start.max(0.0),
            ao.fade_end.max(ao.fade_start + 1e-3),
        ],
    );
    w.rgb("ao_color", ao.color, 0.0);

    let outline = &settings.outline;
    w.vec4(
        "outline",
        [
            (outline.thickness * scene_pixel_scale * 0.5).max(1.0),
            outline.depth_threshold.max(1e-5),
            outline.normal_threshold.clamp(1e-3, 2.0),
            outline.opacity.clamp(0.0, 1.0),
        ],
    );
    w.rgb("outline_color", outline.color, 0.0);
    w.vec4(
        "outline_fade",
        [
            outline.fade_start.max(0.0),
            outline.fade_end.max(outline.fade_start + 1e-3),
            outline.softness.clamp(0.0, 1.0),
            0.0,
        ],
    );

    let fog = &settings.fog;
    let fog_mode = if fog.enabled {
        match fog.mode {
            FogMode::Linear => 1.0,
            FogMode::Exponential => 2.0,
            FogMode::ExponentialSquared => 3.0,
        }
    } else {
        0.0
    };
    w.vec4(
        "fog",
        [
            fog_mode,
            fog.density.max(0.0),
            fog.start.max(0.0),
            fog.end.max(fog.start + 1e-3),
        ],
    );
    w.rgb("fog_color", fog.color, fog.max_opacity.clamp(0.0, 1.0));
    w.vec4(
        "fog_height",
        [
            fog.height_base,
            fog.height_falloff.max(1e-4),
            fog.height_density.max(0.0),
            fog.sky_amount.clamp(0.0, 1.0),
        ],
    );
    w.rgb(
        "fog_scatter",
        fog.scatter_color,
        fog.scatter_amount.clamp(0.0, 1.0),
    );
    let toward_light = normalize3([
        -fog.scatter_direction[0],
        -fog.scatter_direction[1],
        -fog.scatter_direction[2],
    ]);
    w.rgb("fog_light", toward_light, fog.scatter_exponent.max(0.01));

    let stylise = &settings.stylise;
    w.vec4(
        "stylise",
        [
            // A whole number of output pixels, so every block is the same.
            (stylise.pixel_size * pixel_scale)
                .round()
                .clamp(1.0, 4096.0),
            stylise.dither.clamp(0.0, 1.0),
            if stylise.levels >= 2 {
                stylise.levels.min(256) as f32
            } else {
                0.0
            },
            stylise.palette.colors().len() as f32,
        ],
    );
    let palette_mode = match stylise.palette_mode {
        PaletteMode::Nearest => 0.0,
        PaletteMode::LuminanceRamp => 1.0,
        PaletteMode::LuminanceSteps => 2.0,
    };
    w.vec4(
        "stylise_more",
        [
            palette_mode,
            stylise.scanlines.clamp(0.0, 1.0),
            stylise.halftone.clamp(0.0, 1.0),
            (stylise.halftone_size * pixel_scale).max(2.0),
        ],
    );
    if let Some(names) = w.names.as_deref_mut() {
        names.push("palette");
    }
    for index in 0..MAX_PALETTE_COLORS {
        let color = stylise
            .palette
            .colors()
            .get(index)
            .copied()
            .unwrap_or([0.0; 3]);
        let encoded = srgb_encode3(color);
        w.raw([encoded[0], encoded[1], encoded[2], 1.0]);
    }

    w.rgb(
        "fade",
        srgb_encode3(settings.fade.color),
        settings.fade.amount.clamp(0.0, 1.0),
    );
    w.rgb(
        "flash",
        settings.flash.color,
        settings.flash.amount.max(0.0),
    );

    let blind = &settings.color_blind;
    let blind_mode = match blind.mode {
        ColorBlindMode::Off => 0.0,
        ColorBlindMode::Protanopia => 1.0,
        ColorBlindMode::Deuteranopia => 2.0,
        ColorBlindMode::Tritanopia => 3.0,
    };
    w.vec4(
        "color_blind",
        [
            blind_mode,
            blind.strength.clamp(0.0, 1.0),
            flag(blind.simulate),
            0.0,
        ],
    );

    let dof = &settings.depth_of_field;
    let half_height = (scene_h * 0.5).max(1.0);
    let focal = (dof.focal_length * 0.001).max(1e-4);
    let focus = dof.focus_distance.max(focal + 1e-3);
    // Thin lens: blur-circle diameter on the sensor is
    // f^2 (z - s) / (N z (s - f)); as a radius in half-resolution texels
    // it is `coc_scale * (z - s) / z`.
    let coc_scale = 0.5 * focal * focal
        / (dof.aperture.max(0.1) * (focus - focal))
        / (dof.sensor_height * 0.001).max(1e-4)
        * half_height;
    let (focus_mode, tilt) = match dof.mode {
        FocusMode::Lens => (0.0, [0.5, 0.2]),
        FocusMode::TiltShift { center, half_width } => (1.0, [center, half_width.max(0.0)]),
    };
    w.vec4(
        "dof",
        [
            focus,
            coc_scale,
            // No floor of a texel: as the blur fades to nothing (a blend
            // fading the effect out) the picture returns smoothly.
            (dof.max_blur * scene_pixel_scale * 0.5).clamp(1e-3, 512.0),
            focus_mode,
        ],
    );
    w.vec4("dof_tilt", [tilt[0], tilt[1], 0.0, 0.0]);

    let motion = &settings.motion_blur;
    w.vec4(
        "motion",
        [
            motion.shutter.clamp(0.0, 1.0),
            motion.samples.clamp(2, 32) as f32,
            motion.max_length.max(0.0) / REFERENCE_HEIGHT,
            0.0,
        ],
    );

    w.vec4(
        "target",
        [
            flag(state.target_encodes),
            flag(settings.dither.enabled),
            state.dither_step,
            0.0,
        ],
    );

    debug_assert_eq!(
        w.at, GLOBALS_BYTES,
        "the block and its writer disagree on size"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Field names of the GLSL block, in declaration order.
    fn declared() -> Vec<String> {
        let source = include_str!("../shaders/globals.glsl");
        let start = source.find("uniform Globals {").unwrap();
        let end = start + source[start..].find("} g;").unwrap();
        source[start..end]
            .lines()
            .skip(1)
            .filter_map(|line| {
                let line = line.trim();
                let rest = line
                    .strip_prefix("vec4 ")
                    .or_else(|| line.strip_prefix("mat4 "))?;
                let name = rest.split([';', '[']).next()?;
                Some(name.to_owned())
            })
            .collect()
    }

    #[test]
    fn the_writer_and_the_shader_block_list_the_same_fields() {
        let mut bytes = [0_u8; GLOBALS_BYTES];
        let mut names = Vec::new();
        let state = FrameState {
            output: Extent {
                width: 1920,
                height: 1080,
            },
            scene: Extent {
                width: 1920,
                height: 1080,
            },
            time: 0.0,
            frame_index: 0,
            dt: 0.016,
            normal_mode: 0.0,
            lut_size: 0,
            lut_per_row: 1,
            dither_step: 1.0 / 255.0,
            has_dirt: false,
            history_valid: false,
            target_encodes: true,
        };
        write(
            &mut bytes,
            &PostSettings::default(),
            &PostCamera::default(),
            &state,
            Some(&mut names),
        );
        assert_eq!(names, declared());
    }

    #[test]
    fn neutral_grading_is_the_identity() {
        let balance = white_balance_matrix(0.0, 0.0);
        for (r, row) in balance.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                let expected = if r == c { 1.0 } else { 0.0 };
                assert!((cell - expected).abs() < 1e-4, "{balance:?}");
            }
        }
        let rows = hue_saturation_rows(0.0, 1.0);
        for (r, row) in rows.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                let expected = if r == c { 1.0 } else { 0.0 };
                assert!((cell - expected).abs() < 1e-6, "{rows:?}");
            }
        }
        // Full desaturation maps every colour to its luminance.
        let grey = hue_saturation_rows(0.0, 0.0);
        assert!((grey[0][1] - 0.7152).abs() < 1e-6 && (grey[2][1] - 0.7152).abs() < 1e-6);
        // A warm balance raises red against blue on grey; a positive tint
        // takes green out (toward magenta); both keep grey's brightness
        // close; NaN is neutral.
        let grey = |m: Mat3| mat3_apply(&m, [0.5; 3]);
        let warm = grey(white_balance_matrix(0.5, 0.0));
        assert!(warm[0] > 0.5 && warm[2] < 0.5, "{warm:?}");
        let cool = grey(white_balance_matrix(-1.0, 0.0));
        assert!(cool[2] > cool[0], "{cool:?}");
        let magenta = grey(white_balance_matrix(0.0, 1.0));
        assert!(
            magenta[1] < magenta[0] && magenta[1] < magenta[2],
            "{magenta:?}"
        );
        assert_eq!(white_balance_matrix(f32::NAN, f32::NAN), balance);
    }

    #[test]
    fn hostile_parameters_write_no_nan() {
        // Every float field NaN, then infinite, then huge and negative:
        // the block must carry only numbers the shaders can evaluate.
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -1e30, 1e30, 0.0] {
            let mut settings = PostSettings::default();
            settings.exposure.ev = value;
            settings.exposure.compensation = value;
            settings.exposure.min_ev = value;
            settings.bloom.clamp = value;
            settings.bloom.threshold = value;
            settings.tonemap.white_point = value;
            settings.tonemap.lut_space = LutSpace::SceneLog2 {
                min_ev: value,
                max_ev: -value,
            };
            settings.grading.temperature = value;
            settings.grading.tint = value;
            settings.grading.post_exposure = value;
            settings.grading.contrast = value;
            settings.depth_of_field.max_blur = value;
            settings.stylise.pixel_size = value;
            settings.fog.density = value;
            settings.outline.thickness = value;
            let camera = PostCamera {
                projection: Mat4::from_cols_array(&[value; 16]),
                view: Mat4::IDENTITY,
                previous_view_projection: Some(Mat4::from_cols_array(&[value; 16])),
            };
            let mut bytes = [0_u8; GLOBALS_BYTES];
            write(&mut bytes, &settings, &camera, &state(), None);
            for (index, chunk) in bytes.as_chunks::<4>().0.iter().enumerate() {
                let number = f32::from_le_bytes(*chunk);
                assert!(
                    !number.is_nan(),
                    "{value}: float {index} of the block is NaN"
                );
            }
            // The exposure multiplier and the bloom clamp stay finite.
            let exposure =
                f32::from_le_bytes(bytes[16 * 4 * 4 + 32..16 * 4 * 4 + 36].try_into().unwrap());
            assert!(exposure.is_finite(), "{value}: exposure {exposure}");
            if value.is_nan() {
                // NaN stops are no change, not a black picture.
                assert!((exposure - 1.0).abs() < 1e-6, "NaN ev gives {exposure}");
            }
        }
    }

    /// The four floats of the block's field `name`.
    fn field(settings: &PostSettings, frame: &FrameState, name: &str) -> [f32; 4] {
        let mut bytes = [0_u8; GLOBALS_BYTES];
        let mut names = Vec::new();
        write(
            &mut bytes,
            settings,
            &PostCamera::default(),
            frame,
            Some(&mut names),
        );
        let index = names.iter().position(|field| *field == name);
        let index = index.unwrap_or_else(|| panic!("no field {name}"));
        let at: usize = names[..index]
            .iter()
            .map(|field| match *field {
                "inv_projection" | "inv_view" | "view" | "reprojection" => 64,
                "palette" => 16 * MAX_PALETTE_COLORS,
                _ => 16,
            })
            .sum();
        std::array::from_fn(|i| {
            let start = at + i * 4;
            f32::from_le_bytes(bytes[start..start + 4].try_into().unwrap())
        })
    }

    #[test]
    fn hostile_settings_reach_the_block_as_their_defaults_or_bounds() {
        // A NaN exposure limit is its default, not the other limit (NaN
        // used to vanish in a min/max and pin exposure at one end).
        for (min_ev, max_ev) in [(f32::NAN, 6.0), (-6.0, f32::NAN), (f32::NAN, f32::NAN)] {
            let mut s = PostSettings::default();
            s.exposure.min_ev = min_ev;
            s.exposure.max_ev = max_ev;
            let block = field(&s, &state(), "exposure");
            assert_eq!([block[1], block[2]], [-6.0, 6.0], "{min_ev} / {max_ev}");
        }
        // A non-finite hue shift is no shift; infinite saturation and
        // colours are finite; a huge white point stays where Hable's
        // curve can be evaluated.
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut s = PostSettings::default();
            s.grading.hue_shift = value;
            let rows = field(&s, &state(), "hue_sat_r");
            assert!(
                (rows[0] - 1.0).abs() < 1e-6 && rows[1].abs() < 1e-6,
                "{value}: {rows:?}"
            );
            s.grading.saturation = value;
            s.tonemap.white_point = value;
            s.outline.color = [value; 3];
            s.fog.color = [value; 3];
            s.ambient_occlusion.radius = value;
            for name in [
                "hue_sat_r",
                "hue_sat_g",
                "tonemap",
                "outline_color",
                "fog_color",
                "ao",
            ] {
                let block = field(&s, &state(), name);
                assert!(
                    block.iter().all(|v| v.is_finite()),
                    "{value}: {name} {block:?}"
                );
            }
            assert!(field(&s, &state(), "tonemap")[1] <= 1.0e4);
            assert!(field(&s, &state(), "ao")[0] <= 1.0e3);
        }
    }

    #[test]
    fn a_fading_depth_of_field_shrinks_to_nothing_and_blocks_are_whole_pixels() {
        // Blending depth of field away scales its largest blur toward
        // zero; it must follow all the way instead of stopping at a texel.
        let mut settings = PostSettings::default();
        settings.depth_of_field.max_blur = 0.01;
        let dof = field(&settings, &state(), "dof");
        assert!(dof[2] < 0.01, "largest blur {}", dof[2]);
        // A 4 px block at 1440 lines is a whole number of pixels.
        settings.stylise.pixel_size = 4.0;
        let mut tall = state();
        tall.output.height = 1440;
        let block = field(&settings, &tall, "stylise")[0];
        assert!((block - 5.0).abs() < 1e-6, "block {block}");
    }

    fn state() -> FrameState {
        FrameState {
            output: Extent {
                width: 64,
                height: 36,
            },
            scene: Extent {
                width: 64,
                height: 36,
            },
            time: 0.0,
            frame_index: 0,
            dt: 0.016,
            normal_mode: 0.0,
            lut_size: 0,
            lut_per_row: 1,
            dither_step: 1.0 / 255.0,
            has_dirt: false,
            history_valid: false,
            target_encodes: false,
        }
    }

    #[test]
    fn a_third_of_a_turn_cycles_the_primaries() {
        let rows = hue_saturation_rows(2.0 * std::f32::consts::PI / 3.0, 1.0);
        // Red input (column 0) lands on exactly one output channel.
        let column: Vec<f32> = rows.iter().map(|row| row[0]).collect();
        let ones = column.iter().filter(|v| (**v - 1.0).abs() < 1e-5).count();
        let zeros = column.iter().filter(|v| v.abs() < 1e-5).count();
        assert_eq!((ones, zeros), (1, 2), "{column:?}");
    }

    #[test]
    fn a_candle_warm_black_body_lies_on_the_planckian_locus() {
        // The CIE 1931 chromaticity of a 2000 K black body is about
        // (0.5267, 0.4133); below 1667 K the curve is held, not extended.
        let [x, y] = planckian_chromaticity(2000.0);
        assert!(
            (x - 0.5267).abs() < 1e-3 && (y - 0.4133).abs() < 1e-3,
            "{x}, {y}"
        );
        assert_eq!(
            planckian_chromaticity(1000.0),
            planckian_chromaticity(1667.0)
        );
    }

    #[test]
    fn the_block_helpers_turn_nan_into_no_change() {
        // NaN light encodes as black, and the encode holds to 0..=1.
        assert_eq!(srgb_encode(f32::NAN), 0.0);
        assert_eq!(srgb_encode(-1.0), 0.0);
        assert!((srgb_encode(2.0) - 1.0).abs() < 1e-6);
        // NaN stops are no change; huge ones are held to sixty.
        assert_eq!(stops(f32::NAN), 0.0);
        assert_eq!(stops(1.0e9), 60.0);
        assert_eq!(stops(-1.0e9), -60.0);
    }

    #[test]
    fn a_singular_matrix_inverts_to_the_identity() {
        let identity: Mat3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
        // Rank one: every row the same.
        assert_eq!(mat3_inverse(&[[1.0, 2.0, 3.0]; 3]), identity);
        assert_eq!(mat3_inverse(&[[f32::NAN; 3]; 3]), identity);
        // A regular one round-trips.
        let product = mat3_mul(&RGB_TO_XYZ, &mat3_inverse(&RGB_TO_XYZ));
        for (r, row) in product.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                let want = if r == c { 1.0 } else { 0.0 };
                assert!((cell - want).abs() < 1e-5, "{product:?}");
            }
        }
    }
}
