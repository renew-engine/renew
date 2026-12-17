//! The stack's contract outside the picture itself: what it reports
//! before and after a frame is prepared, the inputs it refuses, and
//! normals bound in world space.
//!
//! Skips, loudly, where no Vulkan runtime is present.

#![allow(clippy::unwrap_used, clippy::panic, clippy::cast_precision_loss)]

use renew_math::{Mat4, Vec3};
use renew_post::{
    NormalSpace, PostCamera, PostDesc, PostError, PostInputs, PostSettings, PostStack,
};
use renew_rhi::{
    Color, ColorTarget, DepthTarget, Device, DeviceDesc, DeviceError, Extent, Format, Frame,
    FramePass, Image, ImageDesc, OffscreenTarget, Target, Validation,
};

const EXTENT: Extent = Extent {
    width: 48,
    height: 27,
};

fn device() -> Option<Device> {
    match Device::new(&DeviceDesc {
        app_name: "renew-post-stack",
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

fn image(device: &Device, format: Format) -> Image {
    device
        .create_image(&ImageDesc::render_target(format, EXTENT))
        .unwrap()
}

fn camera(view: Mat4) -> PostCamera {
    PostCamera {
        projection: Mat4::perspective_infinite(1.0, 16.0 / 9.0, 0.1),
        view,
        previous_view_projection: None,
    }
}

#[test]
fn the_stack_reports_nothing_until_a_frame_is_prepared() {
    let Some(device) = device() else { return };
    let desc = PostDesc::new(Format::Rgba8Unorm).scene_format(Format::Rg11b10Float);
    let mut post = PostStack::new(&device, &desc).unwrap();
    assert_eq!(post.desc(), &desc);
    assert_eq!(
        format!("{post:?}"),
        format!("PostStack {{ desc: {desc:?}, bound: false, passes: 0, .. }}")
    );
    let settings = PostSettings::default();
    assert!(matches!(
        post.prepare(&device, &settings, &camera(Mat4::IDENTITY), 0.016),
        Err(PostError::NotBound)
    ));

    let color = image(&device, Format::Rgba16Float);
    let depth = image(&device, Format::Depth32Float);
    let inputs = PostInputs {
        color: &color,
        depth: Some(&depth),
        normals: None,
        normal_space: NormalSpace::View,
    };
    post.bind(&inputs, EXTENT).unwrap();
    // Bound, not yet prepared: still no passes, no images, nothing to append.
    assert_eq!(post.pass_count(), 0);
    assert_eq!(post.frame_image_count(), 0);
    let passes = post.passes(&Target::Surface);
    assert!(passes.is_empty());
    assert_eq!(format!("{passes:?}"), "PostPasses { len: 0, .. }");
    assert!(format!("{post:?}").contains("bound: true, passes: 0"));

    post.prepare(&device, &settings, &camera(Mat4::IDENTITY), 0.016)
        .unwrap();
    // The default chain: one pass, reading the scene colour, into the output.
    assert_eq!(post.pass_count(), 1);
    assert_eq!(post.frame_image_count(), 1);
    let passes = post.passes(&Target::Surface);
    assert_eq!(passes.len(), 1);
    assert_eq!(format!("{passes:?}"), "PostPasses { len: 1, .. }");
    assert!(format!("{post:?}").contains("bound: true, passes: 1"));
    assert_eq!(device.validation_report().errors, 0);
}

#[test]
fn an_input_of_the_wrong_kind_is_refused_by_name() {
    let Some(device) = device() else { return };
    let mut post = PostStack::new(&device, &PostDesc::new(Format::Rgba8Unorm)).unwrap();
    let color = image(&device, Format::Rgba16Float);
    let depth = image(&device, Format::Depth32Float);
    let bind = |post: &mut PostStack, color: &Image, depth: &Image, normals: &Image| {
        post.bind(
            &PostInputs {
                color,
                depth: Some(depth),
                normals: Some(normals),
                normal_space: NormalSpace::View,
            },
            EXTENT,
        )
    };
    for (which, result) in [
        ("colour", bind(&mut post, &depth, &depth, &color)),
        ("depth", bind(&mut post, &color, &color, &color)),
        ("normal", bind(&mut post, &color, &depth, &depth)),
    ] {
        assert!(
            matches!(result, Err(PostError::WrongInputKind(named)) if named == which),
            "{which}: {result:?}"
        );
    }
    // A refused bind leaves nothing bound.
    assert!(matches!(
        post.prepare(
            &device,
            &PostSettings::default(),
            &camera(Mat4::IDENTITY),
            0.016
        ),
        Err(PostError::NotBound)
    ));
    assert_eq!(device.validation_report().errors, 0);
}

/// The picture of a flat wall facing the camera, its normals cleared to
/// `normal` and read in `space`, with ambient occlusion on.
fn occluded_wall(
    device: &Device,
    target: &mut OffscreenTarget,
    view: Mat4,
    normal: Vec3,
    space: NormalSpace,
) -> Vec<u8> {
    let color = image(device, Format::Rgba16Float);
    let depth = image(device, Format::Depth32Float);
    let normals = image(device, Format::Rgba8Unorm);
    let mut post = PostStack::new(device, &PostDesc::new(Format::Rgba8Unorm)).unwrap();
    post.bind(
        &PostInputs {
            color: &color,
            depth: Some(&depth),
            normals: Some(&normals),
            normal_space: space,
        },
        EXTENT,
    )
    .unwrap();
    let mut settings = PostSettings::default();
    settings.dither.enabled = false;
    settings.ambient_occlusion.enabled = true;
    settings.ambient_occlusion.intensity = 4.0;
    settings.ambient_occlusion.radius = 0.2;
    post.prepare(device, &settings, &camera(view), 0.016)
        .unwrap();
    let encoded = normal * 0.5 + Vec3::new(0.5, 0.5, 0.5);
    let scene = FramePass::new(&[
        ColorTarget::clear(Target::image(&color), Color::new(0.5, 0.5, 0.5, 1.0)),
        ColorTarget::clear(
            Target::image(&normals),
            Color::new(encoded.x, encoded.y, encoded.z, 1.0),
        ),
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
    let mut pixels = vec![0; target.byte_len()];
    target.read_back_into(&mut pixels);
    pixels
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
fn world_space_normals_are_turned_into_the_view_before_they_are_used() {
    let Some(device) = device() else { return };
    let mut target = device
        .create_offscreen_target_with(EXTENT, Format::Rgba8Unorm)
        .unwrap();
    // The camera turned sixty degrees: the wall faces it, so its normal is
    // +Z in view space and something else in the world.
    let view = Mat4::from_rotation_y(1.0);
    let facing = Vec3::new(0.0, 0.0, 1.0);
    let in_world = view.inverse().unwrap().transform_vector(facing);
    let reference = occluded_wall(&device, &mut target, view, facing, NormalSpace::View);
    let world = occluded_wall(&device, &mut target, view, in_world, NormalSpace::World);
    let difference = mean_difference(&reference, &world);
    assert!(difference < 1.0, "world normals differ by {difference}");
    // The same normal read as if it were in view space leans the wall
    // away from the camera, which occlusion shows: the test can tell.
    let misread = occluded_wall(&device, &mut target, view, in_world, NormalSpace::View);
    let difference = mean_difference(&reference, &misread);
    assert!(
        difference > 4.0,
        "a leaning normal changes only {difference}"
    );
    assert_eq!(device.validation_report().errors, 0);
}
