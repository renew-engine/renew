//! Fault-injection scenarios: the device refusing what the chain asks
//! for, for real, so the error arms are executed rather than trusted.
//!
//! The fault layer (`tools/vk-fault-layer`) sits between this crate and
//! the driver and fails one named call per run, armed when the instance
//! is created, so every scenario builds its own device.
//!
//! Without the layer the suite skips loudly; under `RENEW_FAULT_STRICT`
//! (the CI lane) a skip is a failure, so the lane can never pass
//! vacuously.

// Arming a fault is an environment write, `unsafe` since the 2024
// edition. Sound here: this file is a single `#[test]`, so nothing in
// the process reads or writes the environment concurrently — the one
// reader is the layer, on this thread, inside the calls below.
#![allow(unsafe_code, clippy::unwrap_used, clippy::panic)]

use renew_math::Mat4;
use renew_post::{
    Lut3d, NormalSpace, PostCamera, PostDesc, PostError, PostInputs, PostSettings, PostStack,
};
use renew_rhi::{
    Device, DeviceDesc, DeviceError, Extent, Format, ImageDesc, Target, TargetError, Validation,
};

const EXTENT: Extent = Extent {
    width: 32,
    height: 18,
};

/// The CI lane sets this: a skip becomes a failure.
fn strict() -> bool {
    std::env::var_os("RENEW_FAULT_STRICT").is_some_and(|value| value == "1")
}

fn arm(directive: &str) {
    // SAFETY: single-test binary; no concurrent environment access —
    // see the file-top note.
    unsafe { std::env::set_var("RENEW_FAULT", directive) };
}

fn new_device() -> Result<Device, DeviceError> {
    Device::new(&DeviceDesc {
        app_name: "renew-post-fault-tests",
        validation: Validation::IfAvailable,
    })
}

fn camera() -> PostCamera {
    PostCamera {
        projection: Mat4::perspective_infinite(1.0, 16.0 / 9.0, 0.1),
        view: Mat4::IDENTITY,
        previous_view_projection: None,
    }
}

/// A stack on `device` with a scene bound.
fn bound_stack(device: &Device) -> PostStack {
    let color = device
        .create_image(&ImageDesc::render_target(Format::Rgba16Float, EXTENT))
        .unwrap();
    let mut post = PostStack::new(device, &PostDesc::new(Format::Rgba8Unorm)).unwrap();
    post.bind(
        &PostInputs {
            color: &color,
            depth: None,
            normals: None,
            normal_space: NormalSpace::View,
        },
        EXTENT,
    )
    .unwrap();
    post
}

fn bloom() -> PostSettings {
    let mut settings = PostSettings::default();
    settings.bloom.enabled = true;
    settings
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario after another, each on its own device"
)]
fn every_refusal_reaches_the_caller_and_leaves_no_half_built_frame() {
    // Canary: arm a fence fault and bring up a target. If the target
    // builds anyway, the layer is not in the loader's path and every
    // scenario below would "pass" by succeeding.
    arm("vkCreateFence=ERROR_OUT_OF_HOST_MEMORY");
    let armed = match new_device() {
        Ok(device) => matches!(
            device.create_offscreen_target(EXTENT),
            Err(TargetError::Creation {
                call: "vkCreateFence",
                ..
            })
        ),
        Err(DeviceError::LoaderUnavailable { message }) => {
            assert!(
                !strict(),
                "RENEW_FAULT_STRICT=1 but no Vulkan runtime: {message}"
            );
            eprintln!("SKIP: no Vulkan runtime: {message}");
            return;
        }
        Err(error) => panic!("canary: device bring-up failed: {error}"),
    };
    if !armed {
        assert!(
            !strict(),
            "RENEW_FAULT_STRICT=1 but fault injection is not active"
        );
        eprintln!("SKIP: fault injection not active");
        return;
    }

    // P1: a pipeline is refused while the stack is built.
    arm("vkCreateGraphicsPipelines=ERROR_OUT_OF_HOST_MEMORY@5");
    let device = new_device().unwrap();
    match PostStack::new(&device, &PostDesc::new(Format::Rgba8Unorm)) {
        Err(error @ PostError::Pipeline(_)) => assert!(
            error
                .to_string()
                .starts_with("post-processing pipeline creation failed: "),
            "P1: {error}"
        ),
        other => panic!("P1: expected the Pipeline arm, got {other:?}"),
    }
    drop(device);

    // P2: the stack's own white texel is refused.
    arm("vkCreateImage=ERROR_OUT_OF_HOST_MEMORY");
    let device = new_device().unwrap();
    match PostStack::new(&device, &PostDesc::new(Format::Rgba8Unorm)) {
        Err(error @ PostError::Target(_)) => assert!(
            error
                .to_string()
                .starts_with("post-processing resource creation failed: "),
            "P2: {error}"
        ),
        other => panic!("P2: expected the Target arm, got {other:?}"),
    }
    drop(device);

    // P3: an image the bloom chain needs for the first time is refused
    // (the white texel and the bound scene are images one and two). The
    // frame is not prepared, and the next one builds what is missing.
    arm("vkCreateImage=ERROR_OUT_OF_HOST_MEMORY@3");
    let device = new_device().unwrap();
    let mut post = bound_stack(&device);
    match post.prepare(&device, &bloom(), &camera(), 0.016) {
        Err(PostError::Target(_)) => {}
        other => panic!("P3: expected the Target arm, got {other:?}"),
    }
    assert_eq!(post.pass_count(), 0, "P3: a failed frame has passes");
    assert!(post.passes(&Target::Surface).is_empty());
    post.prepare(&device, &bloom(), &camera(), 0.016).unwrap();
    assert!(
        post.pass_count() > 1,
        "P3: the retry did not build the chain"
    );
    drop(post);
    drop(device);

    // P4: a pass's binding is refused after a plain frame was prepared:
    // the older frame's passes are not handed out with the new plan.
    arm("vkCreateDescriptorPool=ERROR_OUT_OF_HOST_MEMORY@2");
    let device = new_device().unwrap();
    let mut post = bound_stack(&device);
    post.prepare(&device, &PostSettings::default(), &camera(), 0.016)
        .unwrap();
    assert_eq!(post.pass_count(), 1);
    match post.prepare(&device, &bloom(), &camera(), 0.016) {
        Err(error @ PostError::Pipeline(_)) => assert!(
            error
                .to_string()
                .starts_with("post-processing pipeline creation failed: "),
            "P4: {error}"
        ),
        other => panic!("P4: expected the Pipeline arm, got {other:?}"),
    }
    assert_eq!(post.pass_count(), 0, "P4: a failed frame has passes");
    assert!(post.passes(&Target::Surface).is_empty());
    post.prepare(&device, &bloom(), &camera(), 0.016).unwrap();
    assert!(
        post.pass_count() > 1,
        "P4: the retry did not build the chain"
    );
    drop(post);
    drop(device);

    // P5: the LUT's image is refused; the stack keeps working without it.
    arm("vkCreateImage=ERROR_OUT_OF_DEVICE_MEMORY@3");
    let device = new_device().unwrap();
    let mut post = bound_stack(&device);
    match post.set_lut(&device, Some(&Lut3d::identity(17))) {
        Err(PostError::Target(_)) => {}
        other => panic!("P5: expected the Target arm, got {other:?}"),
    }
    post.prepare(&device, &PostSettings::default(), &camera(), 0.016)
        .unwrap();
    assert_eq!(post.pass_count(), 1);
}
