//! Fault-injection scenarios: device calls the renderer makes while
//! composing a frame or building a resource, failed for real, so the
//! refusal is shown to reach the caller and the renderer to recover.
//!
//! The fault layer (`tools/vk-fault-layer`) sits between the renderer and
//! the driver and fails the ordinal-th call of a named kind. The fault is
//! armed when the instance is created, so every scenario builds its own
//! device with the fault already in the environment, and counts calls
//! from there.
//!
//! The ordinals are counts of what the renderer does before the call a
//! scenario aims at: a renderer built with these settings makes twelve
//! pipelines and four descriptor-set allocations, and its first frame one
//! more allocation for its output images and two for its bind groups.
//! When construction changes, a scenario's refusal moves to a different
//! call and the assertion naming that call fails, which is the signal to
//! recount, not to loosen the check.
//!
//! Without the layer the suite skips loudly; under `RENEW_FAULT_STRICT`
//! (the CI lane) a skip is a failure, so the lane can never pass
//! vacuously.

// Arming a fault is an environment write, `unsafe` since the 2024
// edition. Sound here: this file is a single `#[test]`, so nothing in
// the process reads or writes the environment concurrently — the one
// reader is the layer, on this thread, inside the calls below.
#![allow(unsafe_code)]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::too_many_lines,
    reason = "test scaffolding: scenarios one after another, each failing the test when it cannot be set up"
)]

use renew_math::{Mat4, Vec3};
use renew_mesh::MeshData;
use renew_render::{
    Frame, Material, Phase, PhaseItems, RenderError, RenderExtension, Renderer, RendererDesc, View,
    ViewClear, ViewContext,
};
use renew_rhi::{
    Device, DeviceDesc, DeviceError, Extent, OffscreenTarget, PipelineError, TargetError,
    Validation,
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
        app_name: "renew-render-fault-tests",
        validation: Validation::IfAvailable,
    })
}

/// A device, target and renderer built under `directive`.
fn armed(directive: &str) -> (Device, OffscreenTarget, Renderer) {
    arm(directive);
    let device = new_device().expect("device");
    let target = device
        .create_offscreen_target(Extent {
            width: 16,
            height: 16,
        })
        .expect("target");
    let renderer = Renderer::new(
        &device,
        &RendererDesc {
            output_format: target.surface_format(),
            shadow_map_size: 64,
            local_shadow_size: 32,
            ..RendererDesc::default()
        },
    )
    .expect("the renderer is built before the armed call");
    (device, target, renderer)
}

fn wall() -> MeshData {
    MeshData {
        positions: vec![
            [-1.0, -1.0, 0.0],
            [1.0, -1.0, 0.0],
            [1.0, 1.0, 0.0],
            [-1.0, 1.0, 0.0],
        ],
        indices: vec![0, 1, 2, 0, 2, 3],
        ..MeshData::default()
    }
}

/// One view of a wall made of `material`.
fn scene(renderer: &mut Renderer, material: &Material) -> Frame {
    let mesh = renderer.create_mesh(&wall()).unwrap();
    let material = renderer.create_material(material).unwrap();
    let mut frame = Frame::new();
    let mut view = View::new(
        Mat4::look_at(Vec3::new(0.0, 0.0, 5.0), Vec3::ZERO, Vec3::Y),
        Mat4::perspective(0.9, 1.0, 0.1, 100.0),
    );
    view.clear = ViewClear::Color([0.0, 0.0, 0.0, 1.0]);
    frame.views.push(view);
    frame.draw(mesh, material, Mat4::IDENTITY);
    frame
}

/// Counts the frames it is told never ran.
#[derive(Default)]
struct Listener(u32);

impl RenderExtension for Listener {
    fn contribute(&mut self, _phase: Phase, _view: &ViewContext, _out: &mut PhaseItems<'_>) {}

    fn frame_dropped(&mut self) {
        self.0 += 1;
    }
}

fn refused_in(outcome: &Result<renew_render::FrameStats, RenderError>, call: &str) -> bool {
    matches!(
        outcome,
        Err(RenderError::Pipeline(PipelineError::Creation { call: failed, .. })
            | RenderError::Post(renew_post::PostError::Pipeline(PipelineError::Creation {
                call: failed,
                ..
            })))
            if *failed == call
    )
}

#[test]
fn device_refusals_while_composing_reach_the_caller_and_the_next_frame_draws() {
    // Canary: if a fence fault does not stop a target, the layer is not in
    // the loader's path and every scenario below would pass by succeeding.
    arm("vkCreateFence=ERROR_OUT_OF_HOST_MEMORY");
    let active = match new_device() {
        Ok(device) => matches!(
            device.create_offscreen_target(Extent {
                width: 4,
                height: 4,
            }),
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
    if !active {
        assert!(
            !strict(),
            "RENEW_FAULT_STRICT=1 but fault injection is not active"
        );
        eprintln!("SKIP: fault injection not active");
        return;
    }

    // F1 — the first pipeline a frame needs is made while the frame is
    // planned. Refused, the frame is abandoned before anything is bound:
    // the caller gets the device's refusal, extensions hear the frame
    // never ran, and the next frame builds the pipeline and draws.
    let (device, mut target, mut renderer) =
        armed("vkCreateGraphicsPipelines=ERROR_OUT_OF_HOST_MEMORY@13");
    let frame = scene(&mut renderer, &Material::unlit([1.0, 0.0, 0.0, 1.0]));
    let mut listener = Listener::default();
    let outcome = renderer.render_offscreen(&mut target, &frame, &mut [&mut listener]);
    assert!(
        refused_in(&outcome, "vkCreateGraphicsPipelines"),
        "F1: {outcome:?}"
    );
    assert_eq!(listener.0, 1, "F1: the abandoned frame is reported");
    let stats = renderer
        .render_offscreen(&mut target, &frame, &mut [&mut listener])
        .expect("F1: the next frame draws");
    assert_eq!((stats.draw_calls > 0, listener.0), (true, 1));
    drop(renderer);
    drop(device);

    // F2 — a shadow caster's pipeline comes third, after its lit and its
    // prepass pipelines: its refusal is reported in the same way.
    let (device, mut target, mut renderer) =
        armed("vkCreateGraphicsPipelines=ERROR_OUT_OF_HOST_MEMORY@15");
    let frame = scene(&mut renderer, &Material::default());
    let outcome = renderer.render_offscreen(&mut target, &frame, &mut []);
    assert!(
        refused_in(&outcome, "vkCreateGraphicsPipelines"),
        "F2: {outcome:?}"
    );
    renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .expect("F2: the next frame draws");
    drop(renderer);
    drop(device);

    // F3 — the frame's own bind groups are made after it is planned: a
    // refusal there abandons it too.
    let (device, mut target, mut renderer) =
        armed("vkAllocateDescriptorSets=ERROR_OUT_OF_HOST_MEMORY@7");
    let mut frame = scene(&mut renderer, &Material::unlit([0.0, 1.0, 0.0, 1.0]));
    // The material above took the fifth allocation; the frame's output
    // images the sixth.
    let mut listener = Listener::default();
    let outcome = renderer.render_offscreen(&mut target, &frame, &mut [&mut listener]);
    assert!(
        refused_in(&outcome, "vkAllocateDescriptorSets"),
        "F3: {outcome:?}"
    );
    assert_eq!(listener.0, 1);
    renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .expect("F3: the next frame draws");
    drop(renderer);
    drop(device);

    // F4 — a material's texture bindings are made when it is created.
    let (device, _target, mut renderer) =
        armed("vkAllocateDescriptorSets=ERROR_OUT_OF_HOST_MEMORY@5");
    let refused = renderer.create_material(&Material::default());
    assert!(
        matches!(
            refused,
            Err(RenderError::Pipeline(PipelineError::Creation {
                call: "vkAllocateDescriptorSets",
                ..
            }))
        ),
        "F4: {refused:?}"
    );
    renderer
        .create_material(&Material::default())
        .expect("F4: the next material is made");
    drop(renderer);
    drop(device);

    // F5 — the post chain prepares its own bindings for the frame last:
    // its refusal is the chain's, and the frame after it draws.
    let (device, mut target, mut renderer) =
        armed("vkAllocateDescriptorSets=ERROR_OUT_OF_HOST_MEMORY@9");
    frame = scene(&mut renderer, &Material::unlit([0.0, 0.0, 1.0, 1.0]));
    frame.post = Some(renew_post::PostSettings::default());
    let outcome = renderer.render_offscreen(&mut target, &frame, &mut []);
    assert!(
        matches!(outcome, Err(RenderError::Post(_)))
            && refused_in(&outcome, "vkAllocateDescriptorSets"),
        "F5: {outcome:?}"
    );
    renderer
        .render_offscreen(&mut target, &frame, &mut [])
        .expect("F5: the next frame draws");
    drop(renderer);
    drop(device);
    arm("");
}
