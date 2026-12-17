//! Every number in [`PostSettings`] held to what the chain can evaluate,
//! in one place.
//!
//! Settings are the caller's and may be any numbers. Before anything
//! reads them, each field is made finite and held to its range: NaN reads
//! as the field's default, an infinity or an out-of-range number as the
//! nearest end of the range. The ranges are the documented ones where a
//! field documents one (`0..=1` strengths, `-1..=1` balances); elsewhere
//! they are far wider than any look needs and narrow enough that no
//! combination of extremes overflows a shader's arithmetic: light and
//! light-like colours up to 65504 (the largest half float), stops within
//! ±60, distances up to 10,000 km, gains up to 10,000. Angles and hues
//! are taken modulo a turn.

use crate::settings::{FocusMode, LutSpace, PostSettings};

/// The largest light, or light-like colour component, a setting carries:
/// the largest finite half float.
const LIGHT: f32 = 65504.0;
/// The farthest distance in metres a setting names.
const FAR: f32 = 1.0e7;
/// The largest gain or count-like amount a setting names.
const GAIN: f32 = 1.0e4;

/// The range one number is held to.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Bound {
    /// `low..=high`; NaN is the default.
    Range(f32, f32),
    /// A position on a circle of this period: whole periods do not
    /// matter. NaN and the infinities are the default.
    Period(f32),
}

impl Bound {
    /// `value` held to this bound, `default` standing in for NaN.
    pub(crate) fn apply(self, value: f32, default: f32) -> f32 {
        match self {
            Self::Range(low, high) => {
                if value.is_nan() {
                    default
                } else {
                    value.clamp(low, high)
                }
            }
            Self::Period(period) => {
                if value.is_finite() {
                    // Rounding can land a value just below zero on the
                    // period itself, which is zero again.
                    let wrapped = value.rem_euclid(period);
                    if wrapped < period { wrapped } else { 0.0 }
                } else {
                    default
                }
            }
        }
    }

    /// Whether `value` is one this bound can give.
    #[cfg(test)]
    pub(crate) fn holds(self, value: f32) -> bool {
        match self {
            Self::Range(low, high) => (low..=high).contains(&value),
            Self::Period(period) => (0.0..period).contains(&value),
        }
    }
}

/// One visited number: its name, the number, its default and its bound.
pub(crate) type Visitor<'a> = dyn FnMut(&'static str, &mut f32, f32, Bound) + 'a;

/// Call `visit` once for every number in `s`, in a fixed order, with the
/// matching number of `d` as the default (the numbers inside an enum
/// variant take the variant's documented defaults).
#[expect(
    clippy::too_many_lines,
    reason = "one line per field, in the settings' own order"
)]
pub(crate) fn visit_numbers(s: &mut PostSettings, d: &PostSettings, visit: &mut Visitor<'_>) {
    let unit = Bound::Range(0.0, 1.0);
    let signed_unit = Bound::Range(-1.0, 1.0);
    let light = Bound::Range(0.0, LIGHT);
    let signed_light = Bound::Range(-LIGHT, LIGHT);
    let stops = Bound::Range(-60.0, 60.0);
    let distance = Bound::Range(0.0, FAR);
    let gain = Bound::Range(0.0, GAIN);
    // Picture coordinates and directions: far outside the picture is
    // already "everywhere".
    let place = Bound::Range(-1.0e3, 1.0e3);
    let pixels = Bound::Range(0.0, 1.0e5);

    macro_rules! number {
        ($bound:expr, $($path:ident).+) => {
            visit(stringify!($($path).+), &mut s.$($path).+, d.$($path).+, $bound)
        };
    }
    macro_rules! numbers {
        ($bound:expr, $($path:ident).+) => {
            for (value, default) in s.$($path).+.iter_mut().zip(d.$($path).+) {
                visit(stringify!($($path).+), value, default, $bound);
            }
        };
    }

    number!(stops, exposure.ev);
    number!(stops, exposure.compensation);
    number!(stops, exposure.min_ev);
    number!(stops, exposure.max_ev);
    number!(gain, exposure.speed_to_light);
    number!(gain, exposure.speed_to_dark);

    number!(light, bloom.threshold);
    number!(unit, bloom.knee);
    number!(gain, bloom.intensity);
    number!(unit, bloom.scatter);
    numbers!(light, bloom.tint);
    number!(light, bloom.clamp);
    number!(gain, bloom.dirt_intensity);

    number!(light, streaks.threshold);
    number!(gain, streaks.intensity);
    number!(pixels, streaks.length);
    numbers!(place, streaks.direction);
    numbers!(light, streaks.tint);

    number!(Bound::Range(0.01, GAIN), tonemap.white_point);
    if let LutSpace::SceneLog2 { min_ev, max_ev } = &mut s.tonemap.lut_space {
        visit(
            "tonemap.lut_space.min_ev",
            min_ev,
            -10.0,
            Bound::Range(-64.0, 64.0),
        );
        visit(
            "tonemap.lut_space.max_ev",
            max_ev,
            6.5,
            Bound::Range(-64.0, 64.0),
        );
    }
    number!(unit, tonemap.lut_contribution);

    number!(stops, grading.post_exposure);
    number!(signed_unit, grading.temperature);
    number!(signed_unit, grading.tint);
    numbers!(light, grading.color_filter);
    number!(Bound::Range(0.0, 100.0), grading.contrast);
    number!(Bound::Range(0.0, 100.0), grading.saturation);
    number!(Bound::Period(std::f32::consts::TAU), grading.hue_shift);
    numbers!(signed_light, grading.lift);
    numbers!(Bound::Range(1.0e-3, 1.0e3), grading.gamma);
    numbers!(signed_light, grading.gain);
    numbers!(unit, grading.split_shadows);
    numbers!(unit, grading.split_highlights);
    number!(signed_unit, grading.split_balance);
    numbers!(signed_light, grading.mixer_red);
    numbers!(signed_light, grading.mixer_green);
    numbers!(signed_light, grading.mixer_blue);
    number!(unit, grading.accent_isolation);
    number!(Bound::Period(1.0), grading.accent_hue);
    number!(Bound::Range(0.0, 0.5), grading.accent_range);

    number!(unit, vignette.intensity);
    number!(Bound::Range(0.01, 1.0), vignette.smoothness);
    number!(unit, vignette.roundness);
    numbers!(light, vignette.color);
    numbers!(place, vignette.center);

    number!(unit, grain.intensity);
    number!(pixels, grain.size);
    number!(unit, grain.luminance_response);

    number!(unit, chromatic_aberration.intensity);
    number!(signed_unit, lens_distortion.intensity);

    number!(unit, fxaa.subpixel);
    number!(Bound::Range(0.03, 0.5), fxaa.edge_threshold);
    number!(Bound::Range(0.0, 0.2), fxaa.edge_threshold_min);
    number!(unit, sharpen.strength);

    // The occlusion falloff raises the radius to the sixth power.
    number!(Bound::Range(1.0e-3, 1.0e3), ambient_occlusion.radius);
    number!(gain, ambient_occlusion.intensity);
    number!(Bound::Range(0.0, 1.0e3), ambient_occlusion.bias);
    number!(Bound::Range(0.01, 100.0), ambient_occlusion.power);
    number!(gain, ambient_occlusion.blur_sharpness);
    number!(distance, ambient_occlusion.fade_start);
    number!(distance, ambient_occlusion.fade_end);
    numbers!(light, ambient_occlusion.color);

    numbers!(light, outline.color);
    number!(unit, outline.opacity);
    number!(Bound::Range(0.0, 1.0e3), outline.thickness);
    number!(Bound::Range(1.0e-5, 1.0e6), outline.depth_threshold);
    number!(Bound::Range(1.0e-3, 2.0), outline.normal_threshold);
    number!(unit, outline.softness);
    number!(distance, outline.fade_start);
    number!(distance, outline.fade_end);

    numbers!(light, fog.color);
    number!(gain, fog.density);
    number!(distance, fog.start);
    number!(distance, fog.end);
    number!(unit, fog.max_opacity);
    number!(gain, fog.height_density);
    number!(Bound::Range(-FAR, FAR), fog.height_base);
    number!(Bound::Range(1.0e-4, GAIN), fog.height_falloff);
    number!(unit, fog.sky_amount);
    number!(unit, fog.scatter_amount);
    numbers!(light, fog.scatter_color);
    numbers!(place, fog.scatter_direction);
    number!(Bound::Range(0.01, GAIN), fog.scatter_exponent);

    numbers!(place, radial_blur.center);
    number!(unit, radial_blur.strength);
    number!(Bound::Range(0.0, 1.0e3), radial_blur.inner_radius);
    number!(unit, radial_blur.line_intensity);
    number!(Bound::Range(4.0, 1024.0), radial_blur.line_density);
    numbers!(light, radial_blur.line_color);
    number!(Bound::Range(0.0, 1.0e3), radial_blur.line_start);
    number!(Bound::Range(0.0, 1.0e3), radial_blur.line_rate);

    number!(Bound::Range(0.0, 4096.0), stylise.pixel_size);
    number!(unit, stylise.dither);
    for (color, default) in s
        .stylise
        .palette
        .colors
        .iter_mut()
        .zip(d.stylise.palette.colors)
    {
        for (value, default) in color.iter_mut().zip(default) {
            visit("stylise.palette", value, default, light);
        }
    }
    number!(unit, stylise.scanlines);
    number!(unit, stylise.halftone);
    number!(Bound::Range(0.0, 1.0e3), stylise.halftone_size);

    numbers!(light, fade.color);
    number!(unit, fade.amount);
    numbers!(light, flash.color);
    number!(gain, flash.amount);

    number!(unit, color_blind.strength);

    if let FocusMode::TiltShift { center, half_width } = &mut s.depth_of_field.mode {
        visit("depth_of_field.mode.center", center, 0.5, place);
        visit(
            "depth_of_field.mode.half_width",
            half_width,
            0.1,
            Bound::Range(0.0, 1.0e3),
        );
    }
    number!(distance, depth_of_field.focus_distance);
    number!(Bound::Range(0.0, GAIN), depth_of_field.focal_length);
    number!(Bound::Range(0.0, GAIN), depth_of_field.aperture);
    number!(Bound::Range(0.0, GAIN), depth_of_field.sensor_height);
    number!(Bound::Range(0.0, GAIN), depth_of_field.max_blur);

    number!(unit, motion_blur.shutter);
    number!(pixels, motion_blur.max_length);
}

impl PostSettings {
    /// These settings as the chain uses them: every number finite and held
    /// to its range, NaN replaced by the field's default.
    ///
    /// The stack applies this itself each frame, so any numbers may be
    /// handed to it; call it to see what a look will actually do. Ranges:
    /// strengths, opacities and amounts documented as `0..=1` are held
    /// there, balances to `-1..=1`; exposures to ±60 stops; light and
    /// colours to `0..=65504` (lift, gain and the channel mixer to
    /// ±65504; split-toning colours to `0..=1`); distances to
    /// `0..=10_000_000` m; the occlusion radius to `0.001..=1000` m; the
    /// white point to `0.01..=10_000`; contrast and saturation to
    /// `0..=100`; intensities and gains to `0..=10_000`; hues and the
    /// hue shift wrap around a turn. Allocation-free.
    #[must_use]
    pub fn sanitized(&self) -> Self {
        let defaults = Self::default();
        let mut clean = self.clone();
        visit_numbers(&mut clean, &defaults, &mut |_, value, default, bound| {
            *value = bound.apply(*value, default);
        });
        clean
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings in which every number the type can hold is present: the
    /// enum variants that carry numbers are the ones chosen.
    fn every_field() -> PostSettings {
        let mut s = PostSettings::default();
        s.tonemap.lut_space = LutSpace::SceneLog2 {
            min_ev: -10.0,
            max_ev: 6.5,
        };
        s.depth_of_field.mode = FocusMode::TiltShift {
            center: 0.5,
            half_width: 0.1,
        };
        s
    }

    /// How many floating-point numbers the settings' debug text shows:
    /// a float always prints with a point, an exponent, `inf` or `NaN`;
    /// an integer never does.
    fn floats_in_debug(s: &PostSettings) -> usize {
        format!("{s:?}")
            .split(|c: char| c.is_whitespace() || ",[](){}:".contains(c))
            .filter(|token| token.parse::<f32>().is_ok() && token.contains(['.', 'e', 'i', 'N']))
            .count()
    }

    fn field_count() -> usize {
        let mut count = 0;
        visit_numbers(
            &mut every_field(),
            &PostSettings::default(),
            &mut |_, _, _, _| count += 1,
        );
        count
    }

    /// Settings `base` with its `index`th number set to `value`.
    fn with_number(base: &PostSettings, index: usize, value: f32) -> PostSettings {
        let mut s = base.clone();
        let mut at = 0;
        visit_numbers(&mut s, &PostSettings::default(), &mut |_, number, _, _| {
            if at == index {
                *number = value;
            }
            at += 1;
        });
        s
    }

    /// The name of the `index`th number.
    fn number_name(index: usize) -> &'static str {
        let mut at = 0;
        let mut name = "";
        visit_numbers(
            &mut every_field(),
            &PostSettings::default(),
            &mut |field, _, _, _| {
                if at == index {
                    name = field;
                }
                at += 1;
            },
        );
        name
    }

    const HOSTILE: [f32; 7] = [
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        1.0e30,
        -1.0e30,
        f32::MAX,
        0.0,
    ];

    /// Fields whose extreme legitimately darkens most of the picture,
    /// with the side that does it: almost no light (exposure at its lower
    /// limit), contrast of 100 crushing everything below middle grey, a
    /// full vignette (or one centred far off), full scanlines, a full
    /// fade to the default black.
    fn may_darken(name: &str, value: f32) -> bool {
        let low = value <= 0.0;
        match name {
            "exposure.compensation" | "exposure.max_ev" | "grading.post_exposure" => low,
            "grading.contrast" | "vignette.intensity" | "stylise.scanlines" | "fade.amount" => !low,
            "vignette.center" => true,
            _ => false,
        }
    }

    #[test]
    #[expect(
        clippy::cast_precision_loss,
        clippy::too_many_lines,
        reason = "a test rig: a few small counts; one picture after another"
    )]
    fn no_hostile_number_blackens_the_picture() {
        use crate::{ExposureMode, NormalSpace, PostCamera, PostDesc, PostInputs, PostStack};
        use renew_math::Mat4;
        use renew_rhi::{
            Color, ColorTarget, DepthTarget, Device, DeviceDesc, DeviceError, Extent, Format,
            Frame, FramePass, ImageDesc, Target, Validation,
        };

        let device = Device::new(&DeviceDesc {
            app_name: "renew-post-sanitize",
            validation: Validation::IfAvailable,
        });
        if let Err(DeviceError::LoaderUnavailable { message }) = &device {
            #[allow(clippy::print_stderr, reason = "a skipped GPU test says so")]
            {
                eprintln!("SKIP: no Vulkan runtime: {message}");
            }
            return;
        }
        let device = device.unwrap();
        let extent = Extent {
            width: 48,
            height: 27,
        };
        let mut target = device
            .create_offscreen_target_with(extent, Format::Rgba8Unorm)
            .unwrap();
        let color = device
            .create_image(&ImageDesc::render_target(Format::Rgba16Float, extent))
            .unwrap();
        let depth = device
            .create_image(&ImageDesc::render_target(Format::Depth32Float, extent))
            .unwrap();
        let normals = device
            .create_image(&ImageDesc::render_target(Format::Rgba8Unorm, extent))
            .unwrap();
        let mut post = PostStack::new(&device, &PostDesc::new(Format::Rgba8Unorm)).unwrap();
        post.bind(
            &PostInputs {
                color: &color,
                depth: Some(&depth),
                normals: Some(&normals),
                normal_space: NormalSpace::View,
            },
            extent,
        )
        .unwrap();
        let projection = Mat4::perspective_infinite(1.0, 16.0 / 9.0, 0.1);
        let camera = PostCamera {
            projection,
            view: Mat4::IDENTITY,
            previous_view_projection: Some(
                projection * Mat4::from_translation(renew_math::Vec3::new(0.02, 0.0, 0.0)),
            ),
        };
        let mut pixels = vec![0; target.byte_len()];
        let mut shoot = |settings: &PostSettings, pixels: &mut Vec<u8>| {
            // Each picture on its own: exposure snaps instead of carrying
            // the last picture's into this one.
            post.reset_history();
            post.prepare(&device, settings, &camera, 0.016).unwrap();
            // A mid-grey wall at 0.2 m, its normal facing the camera.
            let scene = FramePass::new(&[
                ColorTarget::clear(Target::image(&color), Color::new(0.3, 0.28, 0.25, 1.0)),
                ColorTarget::clear(Target::image(&normals), Color::new(0.5, 0.5, 1.0, 1.0)),
            ])
            .depth(DepthTarget::clear(&depth, 0.5));
            let mut passes = vec![scene];
            passes.extend_from_slice(post.passes(&Target::Surface).as_slice());
            target
                .render_frame(&Frame {
                    writes: &[post.buffer_write()],
                    passes: &passes,
                })
                .unwrap();
            target.read_back_into(pixels);
            let dark = pixels
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|p| p[0].max(p[1]).max(p[2]) <= 8)
                .count();
            dark as f32 / (pixels.len() / 4) as f32
        };

        // Every effect on, metering included.
        let mut look = every_field();
        look.exposure.mode = ExposureMode::Automatic;
        look.bloom.enabled = true;
        look.streaks.enabled = true;
        look.grading.enabled = true;
        look.vignette.enabled = true;
        look.grain.enabled = true;
        look.chromatic_aberration.enabled = true;
        look.lens_distortion.enabled = true;
        look.fxaa.enabled = true;
        look.sharpen.enabled = true;
        look.ambient_occlusion.enabled = true;
        look.outline.enabled = true;
        look.fog.enabled = true;
        look.radial_blur.enabled = true;
        look.radial_blur.line_intensity = 0.5;
        look.stylise.enabled = true;
        look.stylise.pixel_size = 2.0;
        look.depth_of_field.enabled = true;
        look.motion_blur.enabled = true;
        look.color_blind.mode = crate::ColorBlindMode::Deuteranopia;
        let reference = shoot(&look, &mut pixels);
        assert!(reference < 0.05, "the look itself is {reference} black");

        // Every picture first, then the verdict, so a failure names every
        // number that blackened the picture rather than only the first.
        let mut shots = Vec::new();
        for index in 0..field_count() {
            for value in HOSTILE {
                let dark = shoot(&with_number(&look, index, value), &mut pixels);
                shots.push((number_name(index), index, value, dark));
            }
        }
        let failures: Vec<_> = shots
            .iter()
            .filter(|(name, _, value, dark)| !may_darken(name, *value) && *dark > reference + 0.2)
            .collect();
        assert!(
            failures.is_empty(),
            "(name, index, value, black share): {failures:?}"
        );
        assert_eq!(device.validation_report().errors, 0);
    }

    #[test]
    fn every_number_of_the_settings_is_visited() {
        // A field added to the settings and not to the visitor would be
        // left unbounded; the debug text counts the fields independently.
        assert_eq!(field_count(), floats_in_debug(&every_field()));
    }

    #[test]
    fn every_number_is_finite_and_bounded_and_nan_is_the_default() {
        let base = every_field();
        for index in 0..field_count() {
            for value in HOSTILE {
                let clean = with_number(&base, index, value).sanitized();
                let mut at = 0;
                let mut check = clean.clone();
                visit_numbers(
                    &mut check,
                    &PostSettings::default(),
                    &mut |name, number, default, bound| {
                        assert!(
                            number.is_finite() && bound.holds(*number),
                            "{name} = {value} gives {number}"
                        );
                        if at == index && value.is_nan() {
                            assert!(
                                number.to_bits() == default.to_bits(),
                                "{name} = NaN gives {number}, not the default {default}"
                            );
                        }
                        at += 1;
                    },
                );
                // Finite numbers in range are left alone.
                assert_eq!(clean.sanitized(), clean);
            }
        }
        // In range, nothing changes at all.
        assert_eq!(base.sanitized(), base);
        assert_eq!(PostSettings::default().sanitized(), PostSettings::default());
    }
}
