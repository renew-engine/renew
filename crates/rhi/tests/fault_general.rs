//! Fault-injection scenarios for the general path: images, bind groups,
//! graphics pipelines, static buffers, device-local meshes, the upload
//! lane they share, and the frame a general target records.
//!
//! Same contract as the first-path suite beside it: the fault layer
//! (`tools/vk-fault-layer`) fails the named call of the device built
//! while it is armed, a fault fires once per directive, every scenario
//! ends validation-clean, and without the layer the suite skips loudly
//! unless `RENEW_FAULT_STRICT` makes that a failure.

// Arming a fault is an environment write, `unsafe` since the 2024
// edition. Sound here: this file is a single `#[test]`, so nothing in
// the process reads or writes the environment concurrently.
#![allow(unsafe_code)]

use std::sync::Mutex;

use renew_rhi::{
    BindEntry, Color, ColorTarget, ColorTargetState, Device, DeviceDesc, DeviceError, Draw,
    DrawList, Extent, Format, Frame, FramePass, GraphicsPipelineDesc, Image, ImageDesc,
    ImageRegion, ImageSlice, LayoutEntry, MeshDesc, OffscreenTarget, PipelineError, SamplerInfo,
    Stages, StaticBuffer, Target, TargetError, Validation, bytes,
};

static SOLID_VS: &[u8] = include_bytes!("../shaders/gen_solid.vert.spv");
static SOLID_FS: &[u8] = include_bytes!("../shaders/gen_solid.frag.spv");

const SIZE: Extent = Extent {
    width: 8,
    height: 8,
};
const BLACK: Color = Color::new(0.0, 0.0, 0.0, 1.0);
const UNORM: Format = Format::Rgba8Unorm;

/// Records the diag channel: a deferred upload that cannot get staging
/// memory reports only there.
struct Capture;

static CAPTURED: Mutex<Vec<String>> = Mutex::new(Vec::new());
static CAPTURE: Capture = Capture;

thread_local! {
    static REENTRANT: std::cell::RefCell<Option<StaticBuffer>> = const { std::cell::RefCell::new(None) };
}

impl renew_diag::Sink for Capture {
    fn write(&self, record: &renew_diag::Record<'_>) {
        let message = record.message().to_string();
        if message.contains("queued image uploads deferred again")
            && let Some(block) = REENTRANT.take()
        {
            assert!(
                block
                    .update(0, bytes::of_f32(&[0.0, 1.0, 0.0, 1.0]))
                    .is_ok()
            );
            assert!(block.write_deferred(8, bytes::of_f32(&[1.0])).is_ok());
        }
        if message.contains("wait-idle after an incomplete upload failed")
            && let Some(block) = REENTRANT.take()
        {
            assert!(block.write_deferred(0, bytes::of_f32(&[1.0])).is_ok());
        }
        if let Ok(mut captured) = CAPTURED.lock() {
            captured.push(format!("{} {message}", record.level()));
        }
    }
}

fn recorded(needle: &str) -> Verdict {
    match CAPTURED.lock() {
        Ok(captured) if captured.iter().any(|line| line.contains(needle)) => Ok(()),
        Ok(captured) => Err(format!(
            "no diagnostic contains {needle:?}; the channel carried {captured:?}"
        )),
        Err(_) => Err("the capture sink is poisoned".to_string()),
    }
}

/// A scenario failure, carrying its own name.
type Verdict = Result<(), String>;

fn strict() -> bool {
    std::env::var_os("RENEW_FAULT_STRICT").is_some_and(|value| value == "1")
}

/// Arm `spec` for the duration of `run`, then disarm.
fn with_fault<T>(spec: &str, run: impl FnOnce() -> T) -> T {
    // SAFETY: single-threaded by this suite's construction (one test).
    unsafe { std::env::set_var("RENEW_FAULT", spec) };
    let outcome = run();
    // SAFETY: as above.
    unsafe { std::env::remove_var("RENEW_FAULT") };
    outcome
}

fn new_device(validation: Validation) -> Result<Device, DeviceError> {
    Device::new(&DeviceDesc {
        app_name: "renew-rhi-general-fault-tests",
        validation,
    })
}

/// The device comes up (its fault targets a later call), the body runs
/// the repro, and validation must be clean afterwards.
fn case(name: &str, fault: &str, body: impl FnOnce(&Device) -> Verdict) -> Verdict {
    with_fault(fault, || {
        let device = new_device(Validation::IfAvailable)
            .map_err(|error| format!("device bring-up: {error}"))?;
        body(&device)?;
        let report = device.validation_report();
        if report.errors == 0 {
            Ok(())
        } else {
            Err(format!(
                "{} validation error(s); first: {:?}",
                report.errors, report.first_messages
            ))
        }
    })
    .map_err(|error| format!("{name} ({fault}): {error}"))
}

/// What a target-side failure must look like.
#[derive(Debug, Clone, Copy)]
enum Want {
    Creation(&'static str),
    Timeout(&'static str),
    Lost,
}

fn check<T>(want: Want, got: Result<T, TargetError>) -> Verdict {
    match (want, got) {
        (Want::Creation(call), Err(TargetError::Creation { call: got, .. })) if got == call => {
            Ok(())
        }
        (Want::Timeout(call), Err(TargetError::Timeout { call: got })) if got == call => Ok(()),
        (Want::Lost, Err(TargetError::DeviceLost)) => Ok(()),
        (want, Err(other)) => Err(format!("expected {want:?}, got {other:?}")),
        (want, Ok(_)) => Err(format!("expected {want:?}, the call succeeded")),
    }
}

fn check_pipeline<T>(call: &str, got: Result<T, PipelineError>) -> Verdict {
    match got {
        Err(PipelineError::Creation { call: got, .. }) if got == call => Ok(()),
        Err(other) => Err(format!("expected Creation({call}), got {other:?}")),
        Ok(_) => Err(format!("expected Creation({call}), the call succeeded")),
    }
}

fn texels(value: u8) -> Vec<u8> {
    vec![value; (SIZE.width * SIZE.height * 4) as usize]
}

/// Write `value` everywhere in `image`, then read it back: the proof the
/// image and the upload lane both work after a failure.
fn round_trip(image: &Image, value: u8) -> Verdict {
    image
        .write(ImageRegion::level(image, 0, 0), &texels(value))
        .map_err(|error| format!("write after the fault: {error}"))?;
    let mut out = Vec::new();
    image
        .read_back(0, 0, &mut out)
        .map_err(|error| format!("readback after the fault: {error}"))?;
    if out == texels(value) {
        Ok(())
    } else {
        Err("the image does not hold what was written".to_string())
    }
}

fn texture(device: &Device) -> Result<Image, String> {
    device
        .create_image(&ImageDesc::texture(UNORM, SIZE))
        .map_err(|error| format!("texture: {error}"))
}

fn target(device: &Device) -> Result<OffscreenTarget, String> {
    device
        .create_offscreen_target_with(SIZE, UNORM)
        .map_err(|error| format!("target: {error}"))
}

/// A clear of the surface, the smallest frame there is.
fn clear_frame(target: &mut OffscreenTarget) -> Result<(), TargetError> {
    target.render_frame(&Frame {
        writes: &[],
        passes: &[FramePass::new(&[ColorTarget::clear(
            Target::Surface,
            BLACK,
        )])],
    })
}

/// Draw the updated uniform. A stale queued write shows up as the
/// wrong channel even if the driver reported every later call a success.
fn check_uniform(
    device: &Device,
    target: &mut OffscreenTarget,
    block: &StaticBuffer,
    expected: [u8; 4],
) -> Verdict {
    let layout = device
        .create_bind_group_layout(&[LayoutEntry::uniform(0, Stages::FRAGMENT)])
        .map_err(|error| format!("layout: {error}"))?;
    let group = device
        .create_bind_group(&layout, &[BindEntry::uniform_static(0, block, 0, 16)])
        .map_err(|error| format!("group: {error}"))?;
    let fill = device
        .create_graphics_pipeline(
            &GraphicsPipelineDesc::new(
                include_bytes!("../shaders/gen_fullscreen.vert.spv"),
                include_bytes!("../shaders/gen_block.frag.spv"),
            )
            .bind_groups(&[&layout])
            .color_targets(&[ColorTargetState::opaque(UNORM)]),
        )
        .map_err(|error| format!("pipeline: {error}"))?;
    let mut list = DrawList::new();
    list.push(Draw::new(&fill).bind(0, &group).vertices(0, 3));
    target
        .render_frame(&Frame {
            writes: &[],
            passes: &[FramePass::new(&[ColorTarget::clear(Target::Surface, BLACK)]).draws(&list)],
        })
        .map_err(|error| format!("frame: {error}"))?;
    let mut pixels = vec![0; target.byte_len()];
    target.read_back_into(&mut pixels);
    if pixels
        .as_chunks::<4>()
        .0
        .iter()
        .all(|pixel| *pixel == expected)
    {
        Ok(())
    } else {
        Err(format!("expected {expected:?}, got {:?}", &pixels[..4]))
    }
}

/// The whole suite, serial by construction: arming a fault is process
/// state, so exactly one test owns it.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one scenario table; splitting it would scatter the ladder it walks"
)]
fn every_general_path_failure_is_reported_and_recovered() {
    // Implicit layers (overlays, vendor shims) can retry a failed call
    // and paper over the fault; the loader reads this per instance.
    // SAFETY: single-threaded; see the module note.
    unsafe { std::env::set_var("VK_LOADER_LAYERS_DISABLE", "~implicit~") };
    renew_diag::install(&CAPTURE);

    // ---- canary: is the layer in the chain? ---------------------------
    let armed = with_fault(
        "vkCreateSampler=ERROR_OUT_OF_HOST_MEMORY",
        || match new_device(Validation::IfAvailable) {
            Ok(device) => Some(device.create_sampler_with(&SamplerInfo::nearest()).is_err()),
            Err(DeviceError::LoaderUnavailable { message }) => {
                eprintln!("no Vulkan runtime: {message}");
                None
            }
            Err(error) => {
                eprintln!("canary: device bring-up failed: {error}");
                Some(false)
            }
        },
    );
    if armed != Some(true) {
        assert!(
            !strict(),
            "RENEW_FAULT_STRICT=1 but fault injection is not active (canary: {armed:?})"
        );
        eprintln!("SKIP: fault injection not active (canary: {armed:?})");
        return;
    }

    let mut verdicts: Vec<Verdict> = Vec::new();

    // ---- bring-up without validation ------------------------------------
    // The early unwinder with no debug messenger to destroy.
    verdicts.push(with_fault(
        "vkEnumeratePhysicalDevices=ERROR_OUT_OF_HOST_MEMORY",
        || match new_device(Validation::Off) {
            Err(DeviceError::Creation {
                call: "vkEnumeratePhysicalDevices",
                ..
            }) => Ok(()),
            Err(other) => Err(format!("V1: expected Creation, got {other:?}")),
            Ok(_) => Err("V1: bring-up succeeded despite the fault".to_string()),
        },
    ));

    // ---- static buffers and the upload lane they use -------------------
    // A fresh device has made none of these calls: the static buffer's
    // own buffer and memory come first, then the lane's pool, command
    // buffer and fence, then its staging buffer.
    let static_ladder: [(&str, &str, Want); 14] = [
        (
            "S1",
            "vkCreateBuffer=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkCreateBuffer(static)"),
        ),
        (
            "S2",
            "vkAllocateMemory=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkAllocateMemory(static)"),
        ),
        (
            "S3",
            "vkBindBufferMemory=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkBindBufferMemory(static)"),
        ),
        (
            "S4",
            "vkCreateCommandPool=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkCreateCommandPool(upload)"),
        ),
        (
            "S5",
            "vkAllocateCommandBuffers=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkAllocateCommandBuffers(upload)"),
        ),
        (
            "S6",
            "vkCreateFence=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkCreateFence(upload)"),
        ),
        (
            "S7",
            "vkCreateBuffer=ERROR_OUT_OF_HOST_MEMORY@2",
            Want::Creation("vkCreateBuffer(staging)"),
        ),
        (
            "S8",
            "vkAllocateMemory=ERROR_OUT_OF_HOST_MEMORY@2",
            Want::Creation("vkAllocateMemory(staging)"),
        ),
        (
            "S9",
            "vkMapMemory=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkMapMemory(staging)"),
        ),
        (
            "S10",
            "vkResetCommandBuffer=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkResetCommandBuffer(upload)"),
        ),
        (
            "S11",
            "vkBeginCommandBuffer=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkBeginCommandBuffer(upload)"),
        ),
        (
            "S12",
            "vkEndCommandBuffer=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkEndCommandBuffer(upload)"),
        ),
        (
            "S13",
            "vkQueueSubmit2=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkQueueSubmit2(upload)"),
        ),
        (
            "S14",
            "vkWaitForFences=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkWaitForFences(upload)"),
        ),
    ];
    for (name, fault, want) in static_ladder {
        verdicts.push(case(name, fault, |device| {
            check(want, device.create_static_buffer(&[1u8; 16]))?;
            // The fault is spent: the lane recovers and the next buffer
            // is whole.
            device
                .create_static_buffer(&[2u8; 16])
                .map(drop)
                .map_err(|error| format!("the next buffer: {error}"))
        }));
    }
    // A reset that fails after a completed wait wedges the lane; the
    // next use waits for idle and carries on.
    verdicts.push(case(
        "S15",
        "vkResetFences=ERROR_OUT_OF_HOST_MEMORY",
        |device| {
            check(
                Want::Creation("vkResetFences(upload)"),
                device.create_static_buffer(&[1u8; 16]),
            )?;
            let buffer = device
                .create_static_buffer(&[2u8; 16])
                .map_err(|error| format!("the next buffer: {error}"))?;
            buffer
                .update(0, &[3u8; 16])
                .map_err(|error| format!("an update: {error}"))
        },
    ));
    // A timed-out wait wedges the lane, and the lane waits for idle
    // before it reports, so the caller may drop what the copy touched
    // (validation, the case's last check, would see a buffer destroyed
    // in use otherwise). The next use recovers, or says why it cannot:
    // the second wait-idle is the recovery's own.
    verdicts.push(case("S16", "vkWaitForFences=TIMEOUT", |device| {
        check(
            Want::Timeout("vkWaitForFences(upload)"),
            device.create_static_buffer(&[1u8; 16]),
        )?;
        device
            .create_static_buffer(&[2u8; 16])
            .map(drop)
            .map_err(|error| format!("recovery from the wedge: {error}"))
    }));
    verdicts.push(case(
        "S17",
        "vkWaitForFences=TIMEOUT,vkDeviceWaitIdle=ERROR_OUT_OF_HOST_MEMORY@2",
        |device| {
            check(
                Want::Timeout("vkWaitForFences(upload)"),
                device.create_static_buffer(&[1u8; 16]),
            )?;
            check(
                Want::Timeout("upload lane wedged by an earlier incomplete submission"),
                device.create_static_buffer(&[2u8; 16]),
            )?;
            device
                .create_static_buffer(&[3u8; 16])
                .map(drop)
                .map_err(|error| format!("recovery once idle: {error}"))
        },
    ));
    verdicts.push(case(
        "S18",
        "vkWaitForFences=TIMEOUT,vkResetFences=ERROR_OUT_OF_HOST_MEMORY",
        |device| {
            check(
                Want::Timeout("vkWaitForFences(upload)"),
                device.create_static_buffer(&[1u8; 16]),
            )?;
            check(
                Want::Creation("vkResetFences(upload)"),
                device.create_static_buffer(&[2u8; 16]),
            )
        },
    ));
    verdicts.push(case(
        "S19",
        "vkWaitForFences=TIMEOUT,vkDeviceWaitIdle=ERROR_DEVICE_LOST@2",
        |device| {
            check(
                Want::Timeout("vkWaitForFences(upload)"),
                device.create_static_buffer(&[1u8; 16]),
            )?;
            check(Want::Lost, device.create_static_buffer(&[2u8; 16]))
        },
    ));

    // The wait-idle before the report can fail too: logged, and the
    // image the copy wrote is still the caller's, so it is kept alive
    // until the recovery's own wait-idle proves the copy over.
    verdicts.push(case(
        "S20",
        "vkWaitForFences=TIMEOUT,vkDeviceWaitIdle=ERROR_OUT_OF_HOST_MEMORY",
        |device| {
            let image = texture(device)?;
            if let Ok(mut captured) = CAPTURED.lock() {
                captured.clear();
            }
            check(
                Want::Timeout("vkWaitForFences(upload)"),
                image.write(ImageRegion::level(&image, 0, 0), &texels(1)),
            )?;
            recorded("wait-idle after an incomplete upload failed")?;
            round_trip(&image, 3)
        },
    ));

    // ---- a lost device refuses everything after it ----------------------
    verdicts.push(case(
        "L1",
        "vkWaitForFences=ERROR_DEVICE_LOST@2",
        |device| {
            let mut early = target(device)?;
            let image = texture(device)?;
            let kept = device
                .create_static_buffer(&[1u8; 16])
                .map_err(|error| format!("static buffer before the loss: {error}"))?;
            check(
                Want::Lost,
                image.write(ImageRegion::level(&image, 0, 0), &texels(1)),
            )?;
            check(Want::Lost, device.create_static_buffer(&[1u8; 16]))?;
            check(Want::Lost, kept.update(0, &[2u8; 16]))?;
            check(
                Want::Lost,
                device.create_image(&ImageDesc::texture(UNORM, SIZE)),
            )?;
            check(
                Want::Lost,
                device.create_mesh(&MeshDesc::new(&[0u8; 12], 12, &[0]).device_local()),
            )?;
            check(Want::Lost, device.create_offscreen_target_with(SIZE, UNORM))?;
            check(Want::Lost, clear_frame(&mut early))?;
            if device.load_pipeline_cache(&device.pipeline_cache_data()) {
                return Err("a lost device took a pipeline cache".to_string());
            }
            Ok(())
        },
    ));
    verdicts.push(case("L2", "vkQueueSubmit2=ERROR_DEVICE_LOST", |device| {
        check(Want::Lost, device.create_static_buffer(&[1u8; 16]))
    }));

    // ---- device-local meshes ---------------------------------------------
    let mesh_vertices = [0u8; 36];
    let mesh_indices = [0u32, 1, 2];
    let mesh = MeshDesc::new(&mesh_vertices, 12, &mesh_indices).device_local();
    for (name, fault, call) in [
        (
            "M1",
            "vkCreateBuffer=ERROR_OUT_OF_HOST_MEMORY",
            "vkCreateBuffer(mesh)",
        ),
        (
            "M2",
            "vkAllocateMemory=ERROR_OUT_OF_HOST_MEMORY",
            "vkAllocateMemory(mesh)",
        ),
        (
            "M3",
            "vkBindBufferMemory=ERROR_OUT_OF_HOST_MEMORY",
            "vkBindBufferMemory(mesh)",
        ),
        (
            "M4",
            "vkCreateCommandPool=ERROR_OUT_OF_HOST_MEMORY",
            "vkCreateCommandPool(upload)",
        ),
    ] {
        verdicts.push(case(name, fault, |device| {
            check(Want::Creation(call), device.create_mesh(&mesh))?;
            device
                .create_mesh(&mesh)
                .map(drop)
                .map_err(|error| format!("the next mesh: {error}"))
        }));
    }

    // ---- images ------------------------------------------------------------
    for (name, fault, call, render_target) in [
        (
            "I1",
            "vkCreateImage=ERROR_OUT_OF_HOST_MEMORY",
            "vkCreateImage",
            false,
        ),
        (
            "I2",
            "vkAllocateMemory=ERROR_OUT_OF_HOST_MEMORY",
            "vkAllocateMemory(image)",
            false,
        ),
        (
            "I3",
            "vkBindImageMemory=ERROR_OUT_OF_HOST_MEMORY",
            "vkBindImageMemory",
            false,
        ),
        (
            "I4",
            "vkCreateImageView=ERROR_OUT_OF_HOST_MEMORY",
            "vkCreateImageView",
            false,
        ),
        (
            "I5",
            "vkCreateImageView=ERROR_OUT_OF_HOST_MEMORY@2",
            "vkCreateImageView(attachment)",
            true,
        ),
    ] {
        verdicts.push(case(name, fault, |device| {
            let desc = if render_target {
                ImageDesc::render_target(UNORM, SIZE)
            } else {
                ImageDesc::texture(UNORM, SIZE)
            };
            check(Want::Creation(call), device.create_image(&desc))?;
            round_trip(&texture(device)?, 7)
        }));
    }
    // An upload that fails before it is submitted leaves the image's
    // tracked layouts as they were: the next upload and a readback are
    // exact, and validation (the case's last check) agrees.
    verdicts.push(case(
        "I6",
        "vkCreateCommandPool=ERROR_OUT_OF_HOST_MEMORY",
        |device| {
            let image = texture(device)?;
            check(
                Want::Creation("vkCreateCommandPool(upload)"),
                image.write(ImageRegion::level(&image, 0, 0), &texels(1)),
            )?;
            round_trip(&image, 9)
        },
    ));
    // A readback whose submission fails says so, and the next one works.
    verdicts.push(case(
        "I7",
        "vkQueueSubmit2=ERROR_OUT_OF_HOST_MEMORY@2",
        |device| {
            let image = texture(device)?;
            image
                .write(ImageRegion::level(&image, 0, 0), &texels(4))
                .map_err(|error| format!("write: {error}"))?;
            let mut out = Vec::new();
            check(
                Want::Creation("vkQueueSubmit2(upload)"),
                image.read_back(0, 0, &mut out),
            )?;
            round_trip(&image, 5)
        },
    ));
    // Mip generation that fails before its submit restores the levels it
    // had moved; one that times out after it leaves them where the blit
    // puts them. Either way the chain is generated on the next call.
    for (name, fault, want) in [
        (
            "I8",
            "vkQueueSubmit2=ERROR_OUT_OF_HOST_MEMORY@2",
            Want::Creation("vkQueueSubmit2(upload)"),
        ),
        (
            "I9",
            "vkWaitForFences=TIMEOUT@2",
            Want::Timeout("vkWaitForFences(upload)"),
        ),
    ] {
        verdicts.push(case(name, fault, |device| {
            let image = device
                .create_image(&ImageDesc::texture(UNORM, SIZE).full_mips())
                .map_err(|error| format!("mipped texture: {error}"))?;
            image
                .write(ImageRegion::level(&image, 0, 0), &texels(200))
                .map_err(|error| format!("level 0: {error}"))?;
            check(want, image.generate_mips())?;
            image
                .generate_mips()
                .map_err(|error| format!("the next generation: {error}"))?;
            let mut out = Vec::new();
            image
                .read_back(3, 0, &mut out)
                .map_err(|error| format!("last level: {error}"))?;
            if out == [200; 4] {
                Ok(())
            } else {
                Err(format!("the last level holds {out:?}"))
            }
        }));
    }

    // ---- samplers, bind groups, graphics pipelines --------------------------
    verdicts.push(case(
        "P1",
        "vkCreateSampler=ERROR_OUT_OF_HOST_MEMORY",
        |device| {
            check_pipeline(
                "vkCreateSampler",
                device.create_sampler_with(&SamplerInfo::nearest()),
            )
        },
    ));
    let pipeline_ladder: [(&str, &str, &str); 4] = [
        (
            "P2",
            "vkCreatePipelineLayout=ERROR_OUT_OF_HOST_MEMORY",
            "vkCreatePipelineLayout",
        ),
        (
            "P3",
            "vkCreateShaderModule=ERROR_OUT_OF_HOST_MEMORY",
            "vkCreateShaderModule(vertex)",
        ),
        (
            "P4",
            "vkCreateShaderModule=ERROR_OUT_OF_HOST_MEMORY@2",
            "vkCreateShaderModule(fragment)",
        ),
        (
            "P5",
            "vkCreateGraphicsPipelines=ERROR_OUT_OF_HOST_MEMORY",
            "vkCreateGraphicsPipelines",
        ),
    ];
    for (name, fault, call) in pipeline_ladder {
        verdicts.push(case(name, fault, |device| {
            let targets = [ColorTargetState::opaque(UNORM)];
            let desc = GraphicsPipelineDesc::new(SOLID_VS, SOLID_FS)
                .push_constants(48)
                .color_targets(&targets);
            check_pipeline(call, device.create_graphics_pipeline(&desc))?;
            device
                .create_graphics_pipeline(&desc)
                .map(drop)
                .map_err(|error| format!("the next pipeline: {error}"))
        }));
    }
    // The bind-group ladder. The layout call's ordinal counts the two
    // layouts bring-up makes for the first path.
    let group_ladder: [(&str, &str, &str); 4] = [
        (
            "G1",
            "vkCreateDescriptorSetLayout=ERROR_OUT_OF_HOST_MEMORY@3",
            "vkCreateDescriptorSetLayout",
        ),
        (
            "G2",
            "vkCreateDescriptorPool=ERROR_OUT_OF_HOST_MEMORY",
            "vkCreateDescriptorPool",
        ),
        (
            "G3",
            "vkAllocateDescriptorSets=ERROR_OUT_OF_HOST_MEMORY",
            "vkAllocateDescriptorSets",
        ),
        (
            "G4",
            "vkCreateImageView=ERROR_OUT_OF_HOST_MEMORY@2",
            "vkCreateImageView(slice)",
        ),
    ];
    for (name, fault, call) in group_ladder {
        verdicts.push(case(name, fault, |device| {
            let image = texture(device)?;
            let sampler = device
                .create_sampler_with(&SamplerInfo::nearest())
                .map_err(|error| format!("sampler: {error}"))?;
            let entries = [LayoutEntry::sampled(0, Stages::FRAGMENT)];
            let slice = [BindEntry::image_slice(
                0,
                &image,
                ImageSlice::layer(0),
                &sampler,
            )];
            let layout = match device.create_bind_group_layout(&entries) {
                Ok(layout) => layout,
                Err(error) => {
                    check_pipeline::<()>(call, Err(error))?;
                    return device
                        .create_bind_group_layout(&entries)
                        .map(drop)
                        .map_err(|error| format!("the next layout: {error}"));
                }
            };
            check_pipeline(call, device.create_bind_group(&layout, &slice))?;
            device
                .create_bind_group(&layout, &slice)
                .map(drop)
                .map_err(|error| format!("the next group: {error}"))
        }));
    }

    // ---- the general target and its frame -------------------------------
    verdicts.push(case(
        "O1",
        "vkCreateImage=ERROR_OUT_OF_HOST_MEMORY",
        |device| {
            check(
                Want::Creation("vkCreateImage"),
                device.create_offscreen_target_with(SIZE, UNORM),
            )?;
            target(device).map(drop)
        },
    ));
    let frame_ladder: [(&str, &str, Want); 6] = [
        (
            "O2",
            "vkResetCommandBuffer=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkResetCommandBuffer"),
        ),
        (
            "O3",
            "vkBeginCommandBuffer=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkBeginCommandBuffer"),
        ),
        (
            "O4",
            "vkEndCommandBuffer=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkEndCommandBuffer"),
        ),
        (
            "O5",
            "vkQueueSubmit2=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkQueueSubmit2"),
        ),
        (
            "O6",
            "vkResetFences=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkResetFences"),
        ),
        (
            "O7",
            "vkWaitForFences=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkWaitForFences"),
        ),
    ];
    for (name, fault, want) in frame_ladder {
        verdicts.push(case(name, fault, |device| {
            let mut target = target(device)?;
            check(want, clear_frame(&mut target))?;
            match want {
                // A failure before the submit rolls back: the next frame
                // renders.
                Want::Creation(
                    "vkResetCommandBuffer"
                    | "vkBeginCommandBuffer"
                    | "vkEndCommandBuffer"
                    | "vkQueueSubmit2",
                ) => clear_frame(&mut target).map_err(|error| format!("next frame: {error}")),
                // One after it wedges the target.
                _ => check(
                    Want::Timeout("target wedged by an earlier incomplete frame"),
                    clear_frame(&mut target),
                ),
            }
        }));
    }
    verdicts.push(case("O8", "vkQueueSubmit2=ERROR_DEVICE_LOST", |device| {
        let mut target = target(device)?;
        check(Want::Lost, clear_frame(&mut target))
    }));
    verdicts.push(case("O9", "vkWaitForFences=TIMEOUT", |device| {
        let mut target = target(device)?;
        check(Want::Timeout("vkWaitForFences"), clear_frame(&mut target))?;
        check(
            Want::Timeout("target wedged by an earlier incomplete frame"),
            clear_frame(&mut target),
        )
    }));
    verdicts.push(case("O10", "vkWaitForFences=ERROR_DEVICE_LOST", |device| {
        let mut target = target(device)?;
        check(Want::Lost, clear_frame(&mut target))
    }));

    // ---- deferred uploads whose frame staging cannot be had ------------
    // The frame still renders, the queue is kept and logged, and the
    // next synchronous operation applies it. The target's own buffer,
    // memory and mapping come first; the frame's staging is the second
    // of each.
    for (name, fault) in [
        ("F1", "vkCreateBuffer=ERROR_OUT_OF_HOST_MEMORY@2"),
        ("F2", "vkAllocateMemory=ERROR_OUT_OF_HOST_MEMORY@5"),
        ("F3", "vkMapMemory=ERROR_OUT_OF_HOST_MEMORY@2"),
    ] {
        verdicts.push(case(name, fault, |device| {
            let mut target = target(device)?;
            let image = texture(device)?;
            image
                .write_deferred(ImageRegion::level(&image, 0, 0), &texels(77))
                .map_err(|error| format!("queue: {error}"))?;
            if let Ok(mut captured) = CAPTURED.lock() {
                captured.clear();
            }
            clear_frame(&mut target).map_err(|error| format!("frame: {error}"))?;
            recorded("queued image uploads deferred again")?;
            let mut out = Vec::new();
            image
                .read_back(0, 0, &mut out)
                .map_err(|error| format!("readback: {error}"))?;
            if out == texels(77) {
                Ok(())
            } else {
                Err("the queued upload was lost".to_string())
            }
        }));
    }

    // A buffer can supply vertex or index data on its first use.
    // Failure must stop that draw rather than expose uninitialised
    // storage. No staging, recording or submission failure consumes
    // the queued bytes. The retry commits them and frees the budget.
    for (name, fault, call) in [
        (
            "F4",
            "vkCreateBuffer=ERROR_OUT_OF_HOST_MEMORY@3",
            "vkCreateBuffer(frame staging)",
        ),
        (
            "F5",
            "vkEndCommandBuffer=ERROR_OUT_OF_HOST_MEMORY",
            "vkEndCommandBuffer",
        ),
        (
            "F6",
            "vkQueueSubmit2=ERROR_OUT_OF_HOST_MEMORY",
            "vkQueueSubmit2",
        ),
    ] {
        verdicts.push(case(name, fault, |device| {
            let mut target = target(device)?;
            let _buffer = device
                .create_static_buffer_deferred(&[4; 16])
                .map_err(|error| format!("queue buffer: {error}"))?;
            check(Want::Creation(call), clear_frame(&mut target))?;
            let budget = 32 * 1024 * 1024;
            if device.can_defer_buffer_write(budget) {
                return Err("unsubmitted frame consumed a pending buffer".to_string());
            }
            clear_frame(&mut target).map_err(|error| format!("retry: {error}"))?;
            if !device.can_defer_buffer_write(budget) {
                return Err("submitted frame kept a pending buffer".to_string());
            }
            Ok(())
        }));
    }

    // The target, static buffer and its frame staging come first. A
    // failed image staging allocation invokes a sink which replaces red
    // with green synchronously and queues blue for the next frame.
    verdicts.push(case(
        "F7",
        "vkCreateBuffer=ERROR_OUT_OF_HOST_MEMORY@4",
        |device| {
            let mut target = target(device)?;
            let block = device
                .create_static_buffer_deferred(bytes::of_f32(&[1.0, 0.0, 0.0, 1.0]))
                .map_err(|error| format!("block: {error}"))?;
            let image = texture(device)?;
            image
                .write_deferred(ImageRegion::level(&image, 0, 0), &texels(77))
                .map_err(|error| format!("queue: {error}"))?;
            REENTRANT.set(Some(block.clone()));
            clear_frame(&mut target).map_err(|error| format!("frame: {error}"))?;
            if REENTRANT.take().is_some() {
                return Err("diagnostic never fired".to_string());
            }
            check_uniform(device, &mut target, &block, [0, 255, 255, 255])
        },
    ));

    // A failed submit leaves the older deferred red intact. Failing
    // after submission still supersedes it with the newer green.
    for (name, fault, want, expected) in [
        (
            "F8",
            "vkQueueSubmit2=ERROR_OUT_OF_HOST_MEMORY@2",
            Want::Creation("vkQueueSubmit2(upload)"),
            [255, 0, 0, 255],
        ),
        (
            "F9",
            "vkWaitForFences=TIMEOUT@2",
            Want::Timeout("vkWaitForFences(upload)"),
            [0, 255, 0, 255],
        ),
        (
            "F10",
            "vkResetFences=ERROR_OUT_OF_HOST_MEMORY@2",
            Want::Creation("vkResetFences(upload)"),
            [0, 255, 0, 255],
        ),
    ] {
        verdicts.push(case(name, fault, |device| {
            let mut target = target(device)?;
            let block = device
                .create_static_buffer(bytes::of_f32(&[0.0, 0.0, 0.0, 1.0]))
                .map_err(|error| format!("block: {error}"))?;
            block
                .write_deferred(0, bytes::of_f32(&[1.0]))
                .map_err(|error| format!("red: {error}"))?;
            check(want, block.update(0, bytes::of_f32(&[0.0, 1.0, 0.0, 1.0])))?;
            check_uniform(device, &mut target, &block, expected)
        }));
    }

    // One-byte writes exhaust the count limit well before the byte
    // budget. The refused allocation must never reach the driver.
    verdicts.push(case(
        "F11",
        "vkCreateBuffer=ERROR_OUT_OF_HOST_MEMORY@2",
        |device| {
            let block = device
                .create_static_buffer_deferred(&[0])
                .map_err(|error| format!("block: {error}"))?;
            for _ in 1..65_536 {
                block
                    .write_deferred(0, &[1])
                    .map_err(|error| format!("queue: {error}"))?;
            }
            if device.can_defer_buffer_write(1)
                || !matches!(
                    device.create_static_buffer_deferred(&[1]),
                    Err(TargetError::Unsupported { .. })
                )
                || !matches!(
                    block.write_deferred(0, &[1]),
                    Err(TargetError::Unsupported { .. })
                )
                || block.write_deferred(1, &[]).is_err()
            {
                return Err("wrong refusal at the deferred write count limit".to_string());
            }
            check(
                Want::Creation("vkCreateBuffer(static)"),
                device.create_static_buffer(&[1]),
            )
        },
    ));

    // The failed wait-idle reports synchronously. A red channel
    // queued by its sink comes after the green submitted above it.
    verdicts.push(case(
        "F12",
        "vkWaitForFences=TIMEOUT@2,vkDeviceWaitIdle=ERROR_OUT_OF_HOST_MEMORY",
        |device| {
            let mut target = target(device)?;
            let block = device
                .create_static_buffer(bytes::of_f32(&[0.0, 0.0, 0.0, 1.0]))
                .map_err(|error| format!("block: {error}"))?;
            REENTRANT.set(Some(block.clone()));
            check(
                Want::Timeout("vkWaitForFences(upload)"),
                block.update(0, bytes::of_f32(&[0.0, 1.0, 0.0, 1.0])),
            )?;
            if REENTRANT.take().is_some() {
                return Err("diagnostic never fired".to_string());
            }
            check_uniform(device, &mut target, &block, [255, 255, 0, 255])
        },
    ));

    let failures: Vec<String> = verdicts.into_iter().filter_map(Result::err).collect();
    assert!(
        failures.is_empty(),
        "{} fault scenario(s) failed:\n{}",
        failures.len(),
        failures.join("\n")
    );
}
