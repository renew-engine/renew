//! Pictures that were once wrong, rendered and checked by number: bad
//! scene values, dithering behind the display passes, scene formats
//! without alpha, slow exposure adaptation, and orthographic fog.
//!
//! Skips, loudly, where no Vulkan runtime is present.

// A test harness: it stops at the first thing that fails, and its
// numbers (picture sizes, test values, byte counts) are small.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::trivially_copy_pass_by_ref
)]

use renew_math::{Mat4, Vec3};
use renew_post::{
    ExposureMode, FocusMode, FogMode, NormalSpace, PostCamera, PostDesc, PostError, PostInputs,
    PostSettings, PostStack, TonemapOperator,
};
use renew_rhi::{
    Color, ColorTarget, DepthTarget, Device, DeviceDesc, DeviceError, Extent, Format, Frame,
    FramePass, Image, ImageDesc, ImageRegion, Target, Validation,
};

const EXTENT: Extent = Extent {
    width: 64,
    height: 36,
};

fn device() -> Option<Device> {
    match Device::new(&DeviceDesc {
        app_name: "renew-post-regressions",
        validation: Validation::IfAvailable,
    }) {
        Ok(device) => Some(device),
        Err(DeviceError::LoaderUnavailable { message }) => {
            eprintln!("SKIP: no Vulkan runtime: {message}");
            None
        }
        Err(error) => panic!("device: {error}"),
    }
}

/// `value` as a half float (truncating; enough for test pictures), with
/// infinities and NaN kept as such.
fn half(value: f32) -> u16 {
    if value.is_nan() {
        return 0x7e00;
    }
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    if value.is_infinite() {
        return sign | 0x7c00;
    }
    let exponent = ((bits >> 23) & 0xff) as i32 - 127 + 15;
    if exponent <= 0 {
        return sign;
    }
    if exponent >= 31 {
        return sign | 0x7bff;
    }
    sign | ((exponent as u16) << 10) | ((bits & 0x007f_ffff) >> 13) as u16
}

/// A half-float scene colour texture filled by `texel(x, y)`.
fn scene_color(device: &Device, texel: impl Fn(u32, u32) -> [f32; 3]) -> Image {
    let image = device
        .create_image(&ImageDesc::texture(Format::Rgba16Float, EXTENT))
        .unwrap();
    let mut bytes = Vec::new();
    for y in 0..EXTENT.height {
        for x in 0..EXTENT.width {
            let [r, g, b] = texel(x, y);
            for channel in [r, g, b, 1.0] {
                bytes.extend_from_slice(&half(channel).to_le_bytes());
            }
        }
    }
    image
        .write(ImageRegion::level(&image, 0, 0), &bytes)
        .unwrap();
    image
}

fn perspective() -> PostCamera {
    PostCamera {
        projection: Mat4::perspective_infinite(1.0, 16.0 / 9.0, 0.1),
        view: Mat4::IDENTITY,
        previous_view_projection: None,
    }
}

/// Everything one picture needs besides the colour: depth (one flat
/// value), normals, the target and the stack.
struct Rig {
    target: renew_rhi::OffscreenTarget,
    depth: Image,
    normals: Image,
    post: PostStack,
}

impl Rig {
    fn new(device: &Device, desc: &PostDesc) -> Self {
        let target = device
            .create_offscreen_target_with(EXTENT, Format::Rgba8Unorm)
            .unwrap();
        let depth = device
            .create_image(&ImageDesc::render_target(Format::Depth32Float, EXTENT))
            .unwrap();
        let normals = device
            .create_image(&ImageDesc::render_target(Format::Rgba8Unorm, EXTENT))
            .unwrap();
        let post = PostStack::new(device, desc).unwrap();
        Self {
            target,
            depth,
            normals,
            post,
        }
    }

    fn bind(&mut self, color: &Image) {
        let inputs = PostInputs {
            color,
            depth: Some(&self.depth),
            normals: Some(&self.normals),
            normal_space: NormalSpace::View,
        };
        self.post.bind(&inputs, EXTENT).unwrap();
    }

    /// One prepared and rendered frame, the scene's depth at `depth`.
    fn frame(
        &mut self,
        device: &Device,
        settings: &PostSettings,
        camera: &PostCamera,
        dt: f32,
        depth: f32,
    ) {
        self.post.prepare(device, settings, camera, dt).unwrap();
        let scene = FramePass::new(&[ColorTarget::clear(
            Target::image(&self.normals),
            Color::new(0.5, 0.5, 1.0, 1.0),
        )])
        .depth(DepthTarget::clear(&self.depth, depth));
        let mut passes = vec![scene];
        passes.extend_from_slice(self.post.passes(&Target::Surface).as_slice());
        self.target
            .render_frame(&Frame {
                writes: &[self.post.buffer_write()],
                passes: &passes,
            })
            .unwrap();
    }

    fn read(&mut self) -> Vec<u8> {
        let mut pixels = vec![0; self.target.byte_len()];
        self.target.read_back_into(&mut pixels);
        pixels
    }
}

/// The picture of `color` through a fresh stack after `frames` frames.
fn picture(
    device: &Device,
    desc: &PostDesc,
    color: &Image,
    settings: &PostSettings,
    camera: &PostCamera,
    depth: f32,
) -> Vec<u8> {
    let mut rig = Rig::new(device, desc);
    rig.bind(color);
    for _ in 0..2 {
        rig.frame(device, settings, camera, 0.016, depth);
    }
    rig.read()
}

/// How many pixels have a channel at or below `level`.
fn dark_pixels(pixels: &[u8], level: u8) -> usize {
    pixels
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[0].min(p[1]).min(p[2]) <= level)
        .count()
}

fn mean_difference(a: &[u8], b: &[u8]) -> f32 {
    let total: u64 = a
        .iter()
        .zip(b)
        .map(|(x, y)| u64::from(x.abs_diff(*y)))
        .sum();
    total as f32 / a.len() as f32
}

#[test]
fn an_infinite_or_nan_scene_value_is_never_a_black_hole() {
    let Some(device) = device() else { return };
    // A lit wall with one +Inf, one NaN and one -Inf texel.
    let color = scene_color(&device, |x, y| match (x, y) {
        (32, 18) => [f32::INFINITY; 3],
        (20, 10) => [f32::NAN, 0.5, f32::INFINITY],
        (44, 26) => [f32::NEG_INFINITY; 3],
        _ => [0.5, 0.45, 0.4],
    });
    let desc = PostDesc::new(Format::Rgba8Unorm);
    let mut looks: Vec<(&str, PostSettings)> = Vec::new();
    for (name, operator) in [
        ("aces", TonemapOperator::Aces),
        ("reinhard", TonemapOperator::Reinhard),
        ("hable", TonemapOperator::Hable),
        ("neutral", TonemapOperator::Neutral),
        ("agx", TonemapOperator::AgX),
        ("none", TonemapOperator::None),
    ] {
        let mut s = PostSettings::default();
        s.tonemap.operator = operator;
        s.grading.enabled = true;
        s.grading.temperature = 0.3;
        looks.push((name, s));
    }
    let mut bloom = PostSettings::default();
    bloom.bloom.enabled = true;
    bloom.bloom.intensity = 5.0;
    looks.push(("bloom", bloom));
    let mut dof = PostSettings::default();
    dof.depth_of_field.enabled = true;
    dof.depth_of_field.focus_distance = 10.0;
    dof.depth_of_field.aperture = 1.4;
    looks.push(("depth of field", dof));
    let mut lens = PostSettings::default();
    lens.chromatic_aberration.enabled = true;
    lens.chromatic_aberration.intensity = 1.0;
    lens.radial_blur.enabled = true;
    lens.radial_blur.strength = 0.5;
    looks.push(("chromatic aberration and radial blur", lens));
    let mut composite = PostSettings::default();
    composite.fog.enabled = true;
    composite.outline.enabled = true;
    composite.ambient_occlusion.enabled = true;
    composite.exposure.mode = ExposureMode::Automatic;
    composite.fxaa.enabled = true;
    looks.push(("fog, outline, occlusion, metering, fxaa", composite));
    let mut motion = PostSettings::default();
    motion.motion_blur.enabled = true;
    looks.push(("motion blur", motion));

    for (name, settings) in &looks {
        let mut camera = perspective();
        if settings.motion_blur.enabled {
            let moved = Mat4::from_translation(Vec3::new(0.05, 0.0, 0.0));
            camera.previous_view_projection = Some(camera.projection * moved);
        }
        let pixels = picture(&device, &desc, &color, settings, &camera, 0.5);
        // The wall is a mid-grey. NaN and -Inf are no light, so at most
        // their own two texels may be dark; nothing may spread.
        let dark = dark_pixels(&pixels, 20);
        assert!(dark <= 2, "{name}: {dark} pixels fell to black");
        // And the infinite texel is a light brighter than the wall, not a
        // hole (anti-aliasing may soften a lone pixel, so only that).
        let at = (18 * EXTENT.width as usize + 32) * 4;
        let lamp = pixels[at].max(pixels[at + 1]).max(pixels[at + 2]);
        let wall = pixels[(5 * EXTENT.width as usize + 5) * 4];
        assert!(
            lamp >= wall.saturating_add(10),
            "{name}: the infinite texel shows {lamp}, the wall {wall}"
        );
        if !settings.fxaa.enabled {
            assert!(lamp > 200, "{name}: the infinite texel shows {lamp}");
        }
    }
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn dithering_survives_fxaa_sharpen_and_stylise() {
    let Some(device) = device() else { return };
    // A shallow ramp: a handful of 8-bit levels across the picture, the
    // case dithering exists for.
    let color = scene_color(&device, |x, _| [0.12 + x as f32 * 0.0006; 3]);
    let desc = PostDesc::new(Format::Rgba8Unorm);
    let camera = perspective();
    let plain = picture(
        &device,
        &desc,
        &color,
        &PostSettings::default(),
        &camera,
        0.5,
    );

    let mut fxaa = PostSettings::default();
    fxaa.fxaa.enabled = true;
    let mut sharpen = PostSettings::default();
    sharpen.sharpen.enabled = true;
    let mut stylise = PostSettings::default();
    stylise.stylise.enabled = true;
    stylise.stylise.pixel_size = 0.0;
    for (name, settings) in [("fxaa", fxaa), ("sharpen", sharpen), ("stylise", stylise)] {
        let pixels = picture(&device, &desc, &color, &settings, &camera, 0.5);
        // On a ramp with no edges these passes change nothing, so the
        // dither must land exactly as it does without them: the same
        // noise on unquantised values. Dithering after an 8-bit
        // intermediate moves about half the pixels.
        let moved = pixels.iter().zip(&plain).filter(|(a, b)| a != b).count();
        let worst = pixels
            .iter()
            .zip(&plain)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap();
        assert!(
            moved * 20 < pixels.len() && worst <= 1,
            "{name}: {moved} of {} channels differ (worst {worst})",
            pixels.len()
        );
    }
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn a_scene_format_without_alpha_gives_the_same_picture() {
    let Some(device) = device() else { return };
    // A fine checker, so a picture blurred by mistake cannot pass.
    let color = scene_color(&device, |x, y| {
        if (x + y) % 2 == 0 {
            [0.6, 0.5, 0.4]
        } else {
            [0.1, 0.12, 0.15]
        }
    });
    let camera = perspective();
    let mut metered = PostSettings::default();
    metered.exposure.mode = ExposureMode::Automatic;
    metered.bloom.enabled = true;
    let mut focused = PostSettings::default();
    focused.depth_of_field.enabled = true;
    // The wall is at 0.2 m (depth 0.5 under a 0.1 m near plane): in focus.
    focused.depth_of_field.focus_distance = 0.2;
    let reference = PostDesc::new(Format::Rgba8Unorm);
    let compact = PostDesc::new(Format::Rgba8Unorm).scene_format(Format::Rg11b10Float);
    let ten_bit = PostDesc::new(Format::Rgba8Unorm).scene_format(Format::Rgb10a2Unorm);
    for (name, settings) in [("metered bloom", &metered), ("depth of field", &focused)] {
        let want = picture(&device, &reference, &color, settings, &camera, 0.5);
        for desc in [&compact, &ten_bit] {
            let got = picture(&device, desc, &color, settings, &camera, 0.5);
            let difference = mean_difference(&want, &got);
            assert!(
                difference < 2.0,
                "{name} in {:?}: mean difference {difference}",
                desc.scene_format
            );
        }
    }
    // Formats without three colour channels are refused by name.
    for format in [Format::R16Float, Format::Rg16Float, Format::Depth32Float] {
        let desc = PostDesc::new(Format::Rgba8Unorm).scene_format(format);
        assert!(matches!(
            PostStack::new(&device, &desc),
            Err(PostError::SceneFormat(refused)) if refused == format
        ));
    }
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn slow_exposure_adaptation_keeps_moving_from_either_side() {
    let Some(device) = device() else { return };
    let grey = scene_color(&device, |_, _| [0.18; 3]);
    let bright = scene_color(&device, |_, _| [0.18 * std::f32::consts::SQRT_2; 3]);
    let dark = scene_color(&device, |_, _| [0.18 / std::f32::consts::SQRT_2; 3]);
    let desc = PostDesc::new(Format::Rgba8Unorm);
    let camera = perspective();
    let mut settings = PostSettings::default();
    settings.exposure.mode = ExposureMode::Automatic;
    settings.dither.enabled = false;
    // A slow eye at a high frame rate: each frame moves 1/2200 of the
    // remaining half stop, far less than an 8-bit-packed history can hold.
    settings.exposure.speed_to_light = 0.027;
    settings.exposure.speed_to_dark = 0.027;
    let dt = 1.0 / 60.0;
    let frames = 400;
    let centre = (18 * EXTENT.width as usize + 32) * 4;

    for (name, changed) in [("brighter", &bright), ("darker", &dark)] {
        let mut rig = Rig::new(&device, &desc);
        rig.bind(&grey);
        rig.frame(&device, &settings, &camera, dt, 0.5);
        // The scene changes by half a stop; the eye starts to follow.
        rig.bind(changed);
        rig.frame(&device, &settings, &camera, dt, 0.5);
        let start = i32::from(rig.read()[centre]);
        for _ in 0..frames {
            rig.frame(&device, &settings, &camera, dt, 0.5);
        }
        let end = i32::from(rig.read()[centre]);
        rig.post.reset_history();
        rig.frame(&device, &settings, &camera, dt, 0.5);
        let settled = i32::from(rig.read()[centre]);
        // (1 - f)^400 leaves 83 % of the gap in stops: at least a tenth of
        // the byte distance must have been covered, toward the target.
        let gap = settled - start;
        assert!(gap.abs() >= 4, "{name}: the half stop shows as {gap} steps");
        let covered = (end - start) * gap.signum();
        assert!(
            covered * 10 >= gap.abs(),
            "{name}: start {start}, after {frames} frames {end}, settled {settled}"
        );
    }
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn orthographic_fog_is_flat_on_a_wall_facing_the_camera() {
    let Some(device) = device() else { return };
    let color = scene_color(&device, |_, _| [0.5; 3]);
    let desc = PostDesc::new(Format::Rgba8Unorm);
    // Forty metres wide, 0.1 to 90 m deep; depth 0.5 is a wall facing the
    // camera, every pixel the same distance along its parallel ray.
    let aspect = 16.0 / 9.0;
    let camera = PostCamera {
        projection: Mat4::orthographic(-20.0 * aspect, 20.0 * aspect, -20.0, 20.0, 0.1, 90.0),
        view: Mat4::IDENTITY,
        previous_view_projection: None,
    };
    let mut settings = PostSettings::default();
    settings.fog.enabled = true;
    settings.fog.mode = FogMode::Linear;
    settings.fog.start = 40.0;
    settings.fog.end = 60.0;
    settings.fog.color = [1.0, 1.0, 1.0];
    settings.dither.enabled = false;
    let pixels = picture(&device, &desc, &color, &settings, &camera, 0.5);
    let at = |x: usize, y: usize| pixels[(y * EXTENT.width as usize + x) * 4];
    let centre = at(32, 18);
    for (x, y) in [(0, 18), (32, 0), (0, 0), (63, 35)] {
        assert!(
            at(x, y).abs_diff(centre) <= 1,
            "fog at ({x}, {y}) is {}, at the centre {centre}",
            at(x, y)
        );
    }
    // And a tilt-shift band still works under the same camera.
    settings.depth_of_field.enabled = true;
    settings.depth_of_field.mode = FocusMode::TiltShift {
        center: 0.5,
        half_width: 0.1,
    };
    let _ = picture(&device, &desc, &color, &settings, &camera, 0.5);
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn a_black_or_white_frame_stays_clean_under_dither() {
    let Some(device) = device() else { return };
    let color = scene_color(&device, |x, _| [0.05 + x as f32 * 0.01; 3]);
    let desc = PostDesc::new(Format::Rgba8Unorm);
    let camera = perspective();
    // A full fade to black, then to white, with dithering on: no speckle.
    for (fade, want) in [([0.0; 3], 0_u8), ([1.0; 3], 255_u8)] {
        let mut settings = PostSettings::default();
        settings.fade.color = fade;
        settings.fade.amount = 1.0;
        let pixels = picture(&device, &desc, &color, &settings, &camera, 0.5);
        let stray = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[..3].iter().any(|c| *c != want))
            .count();
        assert_eq!(stray, 0, "fade to {want}: {stray} speckled pixels");
    }
    assert_eq!(device.validation_report().errors, 0);
}

/// Most effects on at once, as a demanding look turns them on.
fn everything(exposure: ExposureMode) -> PostSettings {
    let mut s = PostSettings::default();
    s.exposure.mode = exposure;
    s.bloom.enabled = true;
    s.streaks.enabled = true;
    s.grading.enabled = true;
    s.vignette.enabled = true;
    s.grain.enabled = true;
    s.chromatic_aberration.enabled = true;
    s.lens_distortion.enabled = true;
    s.fxaa.enabled = true;
    s.sharpen.enabled = true;
    s.ambient_occlusion.enabled = true;
    s.outline.enabled = true;
    s.fog.enabled = true;
    s.radial_blur.enabled = true;
    s.stylise.enabled = true;
    s.depth_of_field.enabled = true;
    s.motion_blur.enabled = true;
    s
}

#[test]
fn switching_effects_off_gives_their_images_back() {
    let Some(device) = device() else { return };
    let color = scene_color(&device, |x, _| [0.1 + x as f32 * 0.01; 3]);
    let desc = PostDesc::new(Format::Rgba8Unorm);
    let mut camera = perspective();
    camera.previous_view_projection = Some(camera.projection);
    // The default chain is one pass from the scene to the output: it
    // holds no image of its own, whatever ran before it. Automatic
    // exposure alternates two recorded plans; leaving it must release
    // the second one's images too.
    for exposure in [ExposureMode::Manual, ExposureMode::Automatic] {
        let mut rig = Rig::new(&device, &desc);
        rig.bind(&color);
        for _ in 0..3 {
            rig.frame(&device, &everything(exposure), &camera, 0.016, 0.5);
        }
        let busy = rig.post.held_image_bytes();
        assert!(busy > 0, "{exposure:?}: everything on holds no images");
        for _ in 0..2 {
            rig.frame(&device, &PostSettings::default(), &camera, 0.016, 0.5);
        }
        assert_eq!(
            rig.post.held_image_bytes(),
            0,
            "{exposure:?}: the default chain still holds images ({busy} bytes with everything on)"
        );
        // And the chain comes back whole when the effects return.
        rig.frame(&device, &everything(exposure), &camera, 0.016, 0.5);
        assert!(rig.post.held_image_bytes() > 0);
    }
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn hable_reaches_white_at_its_white_point() {
    let Some(device) = device() else { return };
    let desc = PostDesc::new(Format::Rgba8Unorm);
    let camera = perspective();
    let mut settings = PostSettings::default();
    settings.tonemap.operator = TonemapOperator::Hable;
    settings.tonemap.white_point = 4.0;
    settings.dither.enabled = false;
    let level = |value: f32| {
        let color = scene_color(&device, |_, _| [value; 3]);
        picture(&device, &desc, &color, &settings, &camera, 0.5)[0]
    };
    // White at the white point, short of it at half of it (the curve used
    // to reach white at half the field's value).
    assert_eq!(level(4.0), 255);
    let half = level(2.0);
    assert!(half < 245, "half the white point shows {half}");
    assert_eq!(device.validation_report().errors, 0);
}
