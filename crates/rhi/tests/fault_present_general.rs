//! Fault-injection scenarios for the window target's general frame path:
//! `render_frame` and `render_frame_captured`, driven through a real
//! window, with every driver failure the frame can meet — fence waits,
//! acquire, command recording, submit, present, and the capture buffer —
//! plus the arguments that refuse a target or a frame without a fault.
//!
//! `harness = false` because the OS event loop must own the main thread.
//! The window is mapped before the first redraw, and every scenario
//! builds its own device and target on that redraw, because the fault
//! layer arms at instance creation and fires each directive once.
//!
//! Skips (exit 0, SKIP line) without a display, a Vulkan runtime,
//! presentation support, or the fault layer; under `RENEW_FAULT_STRICT=1`
//! every one of those becomes a failure.

// Arming a fault is an environment write, `unsafe` since the 2024
// edition. Sound here: this binary is single-threaded (the event loop
// owns the main thread and every scenario runs on it).
#![allow(unsafe_code)]

use raw_window_handle::{
    DisplayHandle, HandleError, HasDisplayHandle, HasWindowHandle, WindowHandle,
};
use renew_platform::window::{
    LoopControl, NativeWindow, WindowApp, WindowConfig, WindowError, WindowEvent, WindowRef,
    run_window_app,
};
use renew_rhi::{
    Attachment, ClearValue, Color, ColorTarget, Device, DeviceDesc, DeviceError, Extent, Frame,
    FramePass, LoadOp, Pass, PresentMode, PresentOutcome, RenderDesc, RenderImageDesc,
    RenderImageKind, SamplerInfo, StoreOp, Target, TargetError, Validation, WindowTarget,
};

const RED: Color = Color::new(1.0, 0.0, 0.0, 1.0);
const ZERO: Extent = Extent {
    width: 0,
    height: 0,
};
/// Poll-loop iterations before declaring the run wedged.
const UPDATE_BUDGET: u32 = 20_000;

type Verdict = Result<(), String>;

fn strict() -> bool {
    std::env::var_os("RENEW_FAULT_STRICT").is_some_and(|value| value == "1")
}

/// Set `name` to `value`, or remove it when `value` is empty.
fn set_or_clear(name: &str, value: &str) {
    if value.is_empty() {
        // SAFETY: single-threaded binary; see the module note.
        unsafe { std::env::remove_var(name) };
    } else {
        // SAFETY: as above.
        unsafe { std::env::set_var(name, value) };
    }
}

/// Arm `fault` and `quirk` (either empty meaning "not armed") for the
/// duration of `run`, then clear both.
fn armed<T>(fault: &str, quirk: &str, run: impl FnOnce() -> T) -> T {
    set_or_clear("RENEW_FAULT", fault);
    set_or_clear("RENEW_QUIRK", quirk);
    let outcome = run();
    set_or_clear("RENEW_FAULT", "");
    set_or_clear("RENEW_QUIRK", "");
    outcome
}

fn new_device() -> Result<Device, DeviceError> {
    Device::new(&DeviceDesc {
        app_name: "renew-rhi-present-general-faults",
        validation: Validation::IfAvailable,
    })
}

/// Build a device under `fault`/`quirk`, run `body` on it, and require
/// validation to be clean afterwards.
fn case(fault: &str, quirk: &str, body: impl FnOnce(&Device) -> Verdict) -> Verdict {
    armed(fault, quirk, || {
        let device = new_device().map_err(|error| format!("device bring-up: {error}"))?;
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
}

/// What a frame must come back as.
#[derive(Debug, Clone, Copy)]
enum Want {
    Creation(&'static str),
    Timeout(&'static str),
    Lost,
    Resize,
    Shown,
}

fn check(want: Want, got: &Result<PresentOutcome, TargetError>) -> Verdict {
    let matched = match (want, got) {
        (Want::Creation(call), Err(TargetError::Creation { call: got, .. }))
        | (Want::Timeout(call), Err(TargetError::Timeout { call: got })) => *got == call,
        // A compositor may report a fresh chain suboptimal: either answer
        // means the frame went through.
        (Want::Lost, Err(TargetError::DeviceLost))
        | (Want::Resize, Ok(PresentOutcome::NeedsResize))
        | (Want::Shown, Ok(_)) => true,
        _ => false,
    };
    if matched {
        Ok(())
    } else {
        Err(format!("expected {want:?}, got {got:?}"))
    }
}

fn target(device: &Device, window: &NativeWindow, size: Extent) -> Result<WindowTarget, String> {
    device
        .create_window_target(window.clone(), size)
        .map_err(|error| format!("target: {error}"))
}

/// The smallest general frame: clear the surface.
fn clear_frame(target: &mut WindowTarget) -> Result<PresentOutcome, TargetError> {
    target.render_frame(&Frame {
        writes: &[],
        passes: &[FramePass::new(&[ColorTarget::clear(Target::Surface, RED)])],
    })
}

/// The same frame, read back.
fn captured_frame(
    target: &mut WindowTarget,
    out: &mut Vec<u8>,
) -> Result<PresentOutcome, TargetError> {
    target.render_frame_captured(
        &Frame {
            writes: &[],
            passes: &[FramePass::new(&[ColorTarget::clear(Target::Surface, RED)])],
        },
        out,
    )
}

/// A window with no display handle at all.
struct NoDisplay;

impl HasDisplayHandle for NoDisplay {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Err(HandleError::Unavailable)
    }
}

impl HasWindowHandle for NoDisplay {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        Err(HandleError::Unavailable)
    }
}

/// A display that answers, and a window that does not.
struct NoWindow;

impl HasDisplayHandle for NoWindow {
    fn display_handle(&self) -> Result<DisplayHandle<'_>, HandleError> {
        Ok(DisplayHandle::web())
    }
}

impl HasWindowHandle for NoWindow {
    fn window_handle(&self) -> Result<WindowHandle<'_>, HandleError> {
        Err(HandleError::Unavailable)
    }
}

/// Every scenario, in order, with its name.
#[expect(
    clippy::too_many_lines,
    reason = "one scenario table; splitting it would scatter the ladder it walks"
)]
fn scenarios(window: &NativeWindow, size: Extent) -> Vec<(String, Verdict)> {
    let mut verdicts: Vec<(String, Verdict)> = Vec::new();
    let mut push = |name: &str, verdict: Verdict| verdicts.push((name.to_string(), verdict));

    // ---- refusals without a fault ---------------------------------------
    // The loader enumerates device extensions itself during device
    // creation, a driver-dependent number of times, so the target's own
    // enumeration is found rather than assumed: the first ordinal at
    // which the device comes up and the target is refused by that call.
    push(
        "G1 extension enumeration fails at target creation",
        (1..=8)
            .find_map(|ordinal| {
                let fault = format!(
                    "vkEnumerateDeviceExtensionProperties=ERROR_OUT_OF_HOST_MEMORY@{ordinal}"
                );
                let mut reached = false;
                let verdict = armed(&fault, "", || {
                    let Ok(device) = new_device() else {
                        return Ok(());
                    };
                    reached = matches!(
                        device.create_window_target(window.clone(), size),
                        Err(TargetError::Creation {
                            call: "vkEnumerateDeviceExtensionProperties",
                            ..
                        })
                    );
                    // The fault is spent: the next target builds.
                    target(&device, window, size).map(drop)
                });
                reached.then_some(verdict)
            })
            .unwrap_or_else(|| Err("no ordinal reached the target's enumeration".to_string())),
    );
    push(
        "G2 a window without handles is no surface",
        case("", "", |device| {
            let refused = |what: &str, got: Result<WindowTarget, TargetError>| {
                if matches!(got, Err(TargetError::SurfaceCreation { code: 0 })) {
                    Ok(())
                } else {
                    Err(format!(
                        "{what}: expected SurfaceCreation, got {:?}",
                        got.err()
                    ))
                }
            };
            refused("no display", device.create_window_target(NoDisplay, size))?;
            refused("no window", device.create_window_target(NoWindow, size))
        }),
    );
    push(
        "G3 a malformed frame is refused and the next one presents",
        case("", "", |device| {
            let mut target = target(device, window, size)?;
            let refused = target.render_frame(&Frame {
                writes: &[],
                passes: &[FramePass::new(&[])],
            });
            if !matches!(refused, Err(TargetError::InvalidFrame { .. })) {
                return Err(format!("expected InvalidFrame, got {refused:?}"));
            }
            check(Want::Shown, &clear_frame(&mut target))
        }),
    );
    push(
        "G4 a dormant target renders nothing and keeps a present mode",
        case("", "", |device| {
            let mut target = target(device, window, ZERO)?;
            check(Want::Resize, &clear_frame(&mut target))?;
            let mut out = vec![1u8; 4];
            check(Want::Resize, &captured_frame(&mut target, &mut out))?;
            if !out.is_empty() {
                return Err("a dormant capture left bytes behind".to_string());
            }
            let mode = target
                .set_present_mode(PresentMode::Vsync)
                .map_err(|error| format!("present mode while dormant: {error}"))?;
            if mode == PresentMode::Vsync {
                Ok(())
            } else {
                Err(format!("vsync came back as {mode:?}"))
            }
        }),
    );
    push(
        "G4b a target parked by a zero resize renders nothing",
        case("", "", |device| {
            let mut target = target(device, window, size)?;
            check(Want::Shown, &clear_frame(&mut target))?;
            target
                .resize(ZERO)
                .map_err(|error| format!("parking resize: {error}"))?;
            check(Want::Resize, &clear_frame(&mut target))?;
            target
                .resize(size)
                .map_err(|error| format!("waking resize: {error}"))?;
            check(Want::Shown, &clear_frame(&mut target))
        }),
    );
    // A frame failure whose quiesce also fails proves nothing about the
    // GPU, so the target parks: frames answer NeedsResize until a
    // resize rebuilds it.
    push(
        "G4c a failed frame with a failed quiesce parks the target",
        case(
            "vkQueueSubmit2=ERROR_OUT_OF_HOST_MEMORY,vkDeviceWaitIdle=ERROR_OUT_OF_HOST_MEMORY",
            "",
            |device| {
                let mut target = target(device, window, size)?;
                check(Want::Creation("vkQueueSubmit2"), &clear_frame(&mut target))?;
                check(Want::Resize, &clear_frame(&mut target))?;
                target
                    .resize(size)
                    .map_err(|error| format!("waking resize: {error}"))?;
                check(Want::Shown, &clear_frame(&mut target))
            },
        ),
    );
    push(
        "G5 asking for the mode already in use rebuilds nothing",
        case("", "", |device| {
            let mut target = target(device, window, size)?;
            for _ in 0..2 {
                let mode = target
                    .set_present_mode(PresentMode::Vsync)
                    .map_err(|error| format!("present mode: {error}"))?;
                if mode != PresentMode::Vsync {
                    return Err(format!("vsync came back as {mode:?}"));
                }
            }
            check(Want::Shown, &clear_frame(&mut target))
        }),
    );
    push(
        "G6 two captures read back what was drawn",
        case("", "", |device| {
            let mut target = target(device, window, size)?;
            let mut out = Vec::new();
            for _ in 0..2 {
                let outcome = captured_frame(&mut target, &mut out);
                check(Want::Shown, &outcome)?;
                let extent = target.extent();
                let len = (extent.width * extent.height * 4) as usize;
                if out.len() != len {
                    return Err(format!("captured {} bytes, expected {len}", out.len()));
                }
                if out[..4] != [255, 0, 0, 255] {
                    return Err(format!("captured {:?}, expected red", &out[..4]));
                }
            }
            Ok(())
        }),
    );
    push(
        "G7 one render image drawn by two passes of a frame",
        case("", "", |device| {
            let mut target = target(device, window, size)?;
            let image = device
                .create_render_image(&RenderImageDesc::new(
                    RenderImageKind::Color,
                    Extent {
                        width: 8,
                        height: 8,
                    },
                ))
                .map_err(|error| format!("render image: {error}"))?;
            let clear = Attachment::new(LoadOp::Clear(ClearValue::Color(RED)), StoreOp::Store);
            let surface = [clear];
            let passes = [
                Pass::render_to(&image, clear, &[]),
                Pass::render_to(&image, clear, &[]),
                Pass::new(&surface, &[]),
            ];
            check(Want::Shown, &target.render(&RenderDesc::new(&passes)))
        }),
    );

    // ---- the frame's own driver calls -----------------------------------
    let first_frame: [(&str, &str, Want); 12] = [
        (
            "G8",
            "vkResetCommandBuffer=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkResetCommandBuffer"),
        ),
        (
            "G9",
            "vkBeginCommandBuffer=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkBeginCommandBuffer"),
        ),
        (
            "G10",
            "vkEndCommandBuffer=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkEndCommandBuffer"),
        ),
        (
            "G11",
            "vkQueueSubmit2=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkQueueSubmit2"),
        ),
        ("G12", "vkQueueSubmit2=ERROR_DEVICE_LOST", Want::Lost),
        (
            "G13",
            "vkAcquireNextImageKHR=ERROR_OUT_OF_DATE_KHR",
            Want::Resize,
        ),
        (
            "G14",
            "vkAcquireNextImageKHR=TIMEOUT",
            Want::Timeout("vkAcquireNextImageKHR"),
        ),
        ("G15", "vkAcquireNextImageKHR=ERROR_DEVICE_LOST", Want::Lost),
        (
            "G16",
            "vkAcquireNextImageKHR=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkAcquireNextImageKHR"),
        ),
        (
            "G17",
            "vkQueuePresentKHR=ERROR_OUT_OF_DATE_KHR",
            Want::Resize,
        ),
        (
            "G18",
            "vkQueuePresentKHR=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkQueuePresentKHR"),
        ),
        ("G19", "vkQueuePresentKHR=ERROR_DEVICE_LOST", Want::Lost),
    ];
    for (name, fault, want) in first_frame {
        push(
            &format!("{name} {fault}"),
            case(fault, "", |device| {
                let mut target = target(device, window, size)?;
                check(want, &clear_frame(&mut target))?;
                if matches!(want, Want::Lost) {
                    // A lost device refuses every frame after it, of
                    // either kind.
                    check(Want::Lost, &clear_frame(&mut target))?;
                    let mut out = Vec::new();
                    return check(Want::Lost, &captured_frame(&mut target, &mut out));
                }
                Ok(())
            }),
        );
    }
    push(
        "G20 an acquired index past the chain",
        case("", "acquire-out-of-range-index", |device| {
            let mut target = target(device, window, size)?;
            check(
                Want::Creation("vkAcquireNextImageKHR(index)"),
                &clear_frame(&mut target),
            )
        }),
    );

    // ---- the wait for a frame slot's previous submission -----------------
    // Two frames are in flight, so the third frame is the first to wait.
    let third_frame: [(&str, &str, Want); 4] = [
        (
            "G21",
            "vkWaitForFences=TIMEOUT",
            Want::Timeout("vkWaitForFences"),
        ),
        (
            "G22",
            "vkWaitForFences=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkWaitForFences"),
        ),
        ("G23", "vkWaitForFences=ERROR_DEVICE_LOST", Want::Lost),
        (
            "G24",
            "vkResetFences=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkResetFences"),
        ),
    ];
    for (name, fault, want) in third_frame {
        push(
            &format!("{name} {fault}"),
            case(fault, "", |device| {
                let mut target = target(device, window, size)?;
                for _ in 0..2 {
                    check(Want::Shown, &clear_frame(&mut target))?;
                }
                check(want, &clear_frame(&mut target))
            }),
        );
    }

    // ---- the capture buffer and the capture's own wait -------------------
    let capture: [(&str, &str, Want); 5] = [
        (
            "G25",
            "vkCreateBuffer=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkCreateBuffer(capture)"),
        ),
        (
            "G26",
            "vkMapMemory=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkMapMemory(capture)"),
        ),
        (
            "G27",
            "vkWaitForFences=TIMEOUT",
            Want::Timeout("vkWaitForFences(capture)"),
        ),
        (
            "G28",
            "vkWaitForFences=ERROR_OUT_OF_HOST_MEMORY",
            Want::Creation("vkWaitForFences(capture)"),
        ),
        ("G29", "vkWaitForFences=ERROR_DEVICE_LOST", Want::Lost),
    ];
    for (name, fault, want) in capture {
        push(
            &format!("{name} {fault}"),
            case(fault, "", |device| {
                let mut target = target(device, window, size)?;
                let mut out = Vec::new();
                check(want, &captured_frame(&mut target, &mut out))
            }),
        );
    }
    // The capture's memory: its ordinal follows the chain's depth images,
    // whose number is the driver's image count, so it is found rather
    // than assumed — the first ordinal whose target builds and whose
    // capture is refused by the capture's own allocation.
    push(
        "G30 capture memory allocation fails",
        (1..=16)
            .find_map(|ordinal| {
                let fault = format!("vkAllocateMemory=ERROR_OUT_OF_HOST_MEMORY@{ordinal}");
                let mut reached = false;
                let verdict = case(&fault, "", |device| {
                    let Ok(mut target) = device.create_window_target(window.clone(), size) else {
                        return Ok(());
                    };
                    let mut out = Vec::new();
                    let got = captured_frame(&mut target, &mut out);
                    reached = check(Want::Creation("vkAllocateMemory(capture)"), &got).is_ok();
                    Ok(())
                });
                reached.then_some(verdict)
            })
            .unwrap_or_else(|| Err("no ordinal reached the capture's allocation".to_string())),
    );
    verdicts
}

struct App {
    window: Option<NativeWindow>,
    size: Extent,
    skip: Option<String>,
    done: bool,
    verdicts: Vec<(String, Verdict)>,
    updates: u32,
}

impl WindowApp for App {
    fn ready(&mut self, window: &WindowRef<'_>) {
        // The canary: a fault armed at bring-up must reach a later call.
        let canary = armed(
            "vkCreateSampler=ERROR_OUT_OF_HOST_MEMORY",
            "",
            || match new_device() {
                Ok(device) => Ok(device.create_sampler_with(&SamplerInfo::nearest()).is_err()),
                Err(error) => Err(format!("device bring-up: {error}")),
            },
        );
        match canary {
            Ok(true) => {}
            Ok(false) => {
                self.skip = Some("fault injection not active".to_string());
                return;
            }
            Err(message) => {
                self.skip = Some(message);
                return;
            }
        }
        let (width, height) = window.physical_size();
        self.size = Extent { width, height };
        self.window = Some(window.native());
    }

    fn event(&mut self, event: WindowEvent) {
        match event {
            WindowEvent::Resized { width, height } if width > 0 && height > 0 => {
                self.size = Extent { width, height };
            }
            WindowEvent::RedrawRequested if !self.done => {
                if let Some(window) = self.window.clone() {
                    self.verdicts = scenarios(&window, self.size);
                }
                self.done = true;
            }
            _ => {}
        }
    }

    fn update(&mut self, control: &mut LoopControl) {
        self.updates += 1;
        if self.done || self.skip.is_some() || self.updates > UPDATE_BUDGET {
            control.exit();
        } else {
            control.request_redraw();
        }
    }
}

fn main() {
    // SAFETY: single-threaded binary; see the module note. Implicit
    // layers can retry a failed call and paper over the fault.
    unsafe { std::env::set_var("VK_LOADER_LAYERS_DISABLE", "~implicit~") };
    let mut app = App {
        window: None,
        size: Extent {
            width: 1,
            height: 1,
        },
        skip: None,
        done: false,
        verdicts: Vec::new(),
        updates: 0,
    };
    let config = WindowConfig {
        title: "renew general presentation faults".to_string(),
        logical_width: 320.0,
        logical_height: 180.0,
        resizable: false,
        ..WindowConfig::default()
    };
    if let Err(error) = run_window_app(&config, &mut app) {
        match error {
            WindowError::LoopUnavailable { message } if !strict() => {
                println!("SKIP: window loop unavailable: {message}");
                return;
            }
            other => {
                eprintln!("FAIL: window loop: {other}");
                std::process::exit(1);
            }
        }
    }
    if let Some(message) = app.skip {
        if strict() {
            eprintln!("FAIL: RENEW_FAULT_STRICT=1 but scenarios could not run: {message}");
            std::process::exit(1);
        }
        println!("SKIP: {message}");
        return;
    }
    if !app.done {
        eprintln!("FAIL: no redraw arrived within {UPDATE_BUDGET} updates");
        std::process::exit(1);
    }
    let mut failures = 0usize;
    for (name, verdict) in &app.verdicts {
        match verdict {
            Ok(()) => println!("ok: {name}"),
            Err(message) => {
                failures += 1;
                println!("FAIL: {name}: {message}");
            }
        }
    }
    if failures > 0 {
        eprintln!("FAIL: {failures} general presentation scenario(s)");
        std::process::exit(1);
    }
    println!("OK: {} general presentation scenarios", app.verdicts.len());
}
