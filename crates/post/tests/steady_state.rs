//! The chain's frame-to-frame contracts that need a device but no eyes:
//! a frame whose plan has not changed allocates nothing, a resize and a
//! render scale are handled, and misuse is refused with an error.
//!
//! Skips, loudly, where no Vulkan runtime is present.

// A test harness: it stops at the first thing that fails.
#![allow(clippy::unwrap_used, clippy::panic)]

use renew_memory::{CountingAllocator, counters};
use renew_post::{
    ExposureMode, NormalSpace, PostCamera, PostDesc, PostError, PostInputs, PostSettings, PostStack,
};
use renew_rhi::{
    Color, ColorTarget, DepthTarget, Device, DeviceDesc, DeviceError, Extent, Format, Frame,
    FramePass, Image, ImageDesc, OffscreenTarget, Target, Validation,
};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

fn device() -> Option<Device> {
    match Device::new(&DeviceDesc {
        app_name: "renew-post-steady-state",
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

struct Scene {
    color: Image,
    normals: Image,
    depth: Image,
}

impl Scene {
    fn new(device: &Device, extent: Extent) -> Self {
        let image = |format| {
            device
                .create_image(&ImageDesc::render_target(format, extent))
                .unwrap()
        };
        Self {
            color: image(Format::Rgba16Float),
            normals: image(Format::Rgba8Unorm),
            depth: image(Format::Depth32Float),
        }
    }

    fn inputs(&self) -> PostInputs<'_> {
        PostInputs {
            color: &self.color,
            depth: Some(&self.depth),
            normals: Some(&self.normals),
            normal_space: NormalSpace::View,
        }
    }

    /// The pass that "renders the scene": a flat colour at the far plane.
    fn pass(&self) -> FramePass<'static> {
        FramePass::new(&[
            ColorTarget::clear(Target::image(&self.color), Color::new(0.4, 0.5, 0.6, 1.0)),
            ColorTarget::clear(Target::image(&self.normals), Color::new(0.5, 0.5, 1.0, 1.0)),
        ])
        .depth(DepthTarget::clear(&self.depth, 0.0))
    }
}

fn everything() -> PostSettings {
    let mut s = PostSettings::default();
    s.exposure.mode = ExposureMode::Automatic;
    s.bloom.enabled = true;
    s.streaks.enabled = true;
    s.grading.enabled = true;
    s.vignette.enabled = true;
    s.grain.enabled = true;
    s.chromatic_aberration.enabled = true;
    s.fxaa.enabled = true;
    s.sharpen.enabled = true;
    s.ambient_occlusion.enabled = true;
    s.outline.enabled = true;
    s.fog.enabled = true;
    s.depth_of_field.enabled = true;
    s.motion_blur.enabled = true;
    s.stylise.enabled = true;
    s
}

fn camera() -> PostCamera {
    let projection = renew_math::Mat4::perspective_infinite(1.0, 16.0 / 9.0, 0.1);
    PostCamera {
        projection,
        view: renew_math::Mat4::IDENTITY,
        previous_view_projection: Some(projection),
    }
}

fn render(target: &mut OffscreenTarget, scene: &Scene, post: &PostStack) {
    let mut passes = vec![scene.pass()];
    passes.extend_from_slice(post.passes(&Target::Surface).as_slice());
    target
        .render_frame(&Frame {
            writes: &[post.buffer_write()],
            passes: &passes,
        })
        .unwrap();
}

#[test]
fn an_unchanged_plan_allocates_nothing() {
    let Some(device) = device() else { return };
    let extent = Extent {
        width: 256,
        height: 144,
    };
    let mut target = device.create_offscreen_target(extent).unwrap();
    let scene = Scene::new(&device, extent);
    let mut post = PostStack::new(&device, &PostDesc::new(target.surface_format())).unwrap();
    post.bind(&scene.inputs(), extent).unwrap();
    let settings = everything();
    let camera = camera();

    // Warm up: both exposure parities record their draws.
    for _ in 0..4 {
        post.prepare(&device, &settings, &camera, 0.016).unwrap();
        render(&mut target, &scene, &post);
    }

    let mut passes = 0;
    let quiet = counters::quiet_window(8, || {
        for _ in 0..2 {
            post.prepare(&device, &settings, &camera, 0.016).unwrap();
            let list = post.passes(&Target::Surface);
            passes = list.len();
            std::hint::black_box(&list);
            std::hint::black_box(post.buffer_write());
        }
    });
    // Everything on; the default six bloom levels are asked of a
    // 1080-line picture, so a 144-line scene gets three and a fourth
    // faded in by the share of a doubling its height has covered.
    assert_eq!(passes, 28);
    if let Err(activity) = quiet {
        panic!("a steady-state frame touched the allocator: {activity}");
    }
    // The frames prepared inside the window are rendered, as the contract asks.
    render(&mut target, &scene, &post);
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn resize_and_render_scale_rebuild_the_chain() {
    let Some(device) = device() else { return };
    let extent = Extent {
        width: 256,
        height: 144,
    };
    let mut target = device.create_offscreen_target(extent).unwrap();
    let mut post = PostStack::new(&device, &PostDesc::new(target.surface_format())).unwrap();
    let settings = everything();
    let camera = camera();

    assert!(matches!(
        post.prepare(&device, &settings, &camera, 0.016),
        Err(PostError::NotBound)
    ));
    assert!(post.passes(&Target::Surface).is_empty());

    // The scene at the output's size, then at half of it, then at an odd
    // size that does not halve evenly, then tiny.
    for (width, height) in [(256, 144), (128, 72), (333, 187), (9, 5)] {
        let scene = Scene::new(&device, Extent { width, height });
        post.bind(&scene.inputs(), extent).unwrap();
        for _ in 0..3 {
            post.prepare(&device, &settings, &camera, 0.016).unwrap();
            render(&mut target, &scene, &post);
        }
        assert!(
            post.pass_count() >= 20,
            "{width}x{height}: {}",
            post.pass_count()
        );
    }

    // Wrong kinds and empty sizes are refused, and leave the stack usable.
    let scene = Scene::new(&device, extent);
    let swapped = PostInputs {
        color: &scene.depth,
        ..scene.inputs()
    };
    assert!(matches!(
        post.bind(&swapped, extent),
        Err(PostError::WrongInputKind("colour"))
    ));
    let no_depth = PostInputs {
        depth: Some(&scene.color),
        ..scene.inputs()
    };
    assert!(matches!(
        post.bind(&no_depth, extent),
        Err(PostError::WrongInputKind("depth"))
    ));
    let empty = Extent {
        width: 0,
        height: 144,
    };
    assert!(matches!(
        post.bind(&scene.inputs(), empty),
        Err(PostError::EmptyOutput)
    ));

    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn unorm_and_srgb_targets_show_the_same_picture() {
    let Some(device) = device() else { return };
    let extent = Extent {
        width: 64,
        height: 36,
    };
    let scene = Scene::new(&device, extent);
    let camera = camera();
    // Dithering off, so the two outputs differ only by how the target
    // stores what it is handed.
    let mut settings = PostSettings::default();
    settings.dither.enabled = false;
    settings.vignette.enabled = true;

    let mut pictures = Vec::new();
    for format in [Format::Rgba8Srgb, Format::Rgba8Unorm] {
        let mut target = device.create_offscreen_target_with(extent, format).unwrap();
        assert_eq!(target.surface_format(), format);
        let mut post = PostStack::new(&device, &PostDesc::new(format)).unwrap();
        post.bind(&scene.inputs(), extent).unwrap();
        post.prepare(&device, &settings, &camera, 0.016).unwrap();
        render(&mut target, &scene, &post);
        let mut pixels = vec![0; target.byte_len()];
        target.read_back_into(&mut pixels);
        pictures.push(pixels);
    }
    let worst = pictures[0]
        .iter()
        .zip(&pictures[1])
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap();
    assert!(worst <= 1, "the two targets differ by {worst} steps");
    // And it is a picture, not black: the flat scene colour, tone mapped.
    assert!(pictures[0][(18 * 64 + 32) * 4] > 60);
    assert_eq!(device.validation_report().errors, 0);
}
