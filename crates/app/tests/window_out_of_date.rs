//! A swapchain that goes out of date mid-run is rebuilt at the window's
//! size, and the run goes on to present every frame it was asked for.
//!
//! A desktop display reports a stale swapchain when the window changes
//! under it; a test cannot make one do that, so the fault layer
//! (`tools/vk-fault-layer`) answers one image acquire with
//! `ERROR_OUT_OF_DATE_KHR` instead. That frame presents nothing, and the
//! next one rebuilds the chain before it draws — the framework's half of
//! the contract, which no ordinary run ever reaches.
//!
//! Its own harness (`harness = false`): the window loop must own the
//! main thread and starts once per process. Where the machine cannot
//! run it — no display, no Vulkan runtime or no presentation for the
//! window, or no fault layer in the loader's path — the test prints why
//! and passes, unless `RENEW_FAULT_STRICT=1` (the lane that loads the
//! layer), where each of those is a failure.

// Arming the fault is an environment write, `unsafe` since the 2024
// edition. Sound here: it happens at the top of `main`, before the
// window loop or anything else in the process has started a thread.
#![allow(unsafe_code)]

use std::process::ExitCode;

use renew_app::{App, AppError, Context, Game, RunMode, RunReport};

/// Frames the run must present before it ends.
const FRAMES: u64 = 6;

/// The acquire the layer answers with "out of date": the third frame's,
/// so two frames have presented normally before the chain goes stale.
const STALE_ACQUIRE: u32 = 3;

/// What one update saw: frames presented so far, the swapchain's size,
/// and the window's.
type Seen = (u64, [u32; 2], [u32; 2]);

/// Every update's [`Seen`], in order.
#[derive(Default)]
struct Watch {
    seen: Vec<Seen>,
}

impl Game for Watch {
    fn update(&mut self, ctx: &mut Context, _dt: f32) -> Result<(), AppError> {
        let Some(gpu) = ctx.gpu.as_ref() else {
            return Err(AppError::msg("a window run started with no device"));
        };
        let extent = gpu.extent();
        self.seen.push((
            gpu.frames_rendered(),
            [extent.width, extent.height],
            ctx.window.size(),
        ));
        Ok(())
    }

    fn shutdown(&mut self, _ctx: &mut Context) {
        // The run's record, read back by `main` once the loop is over.
        SEEN.with(|seen| seen.replace(core::mem::take(&mut self.seen)));
    }
}

thread_local! {
    static SEEN: core::cell::RefCell<Vec<Seen>> =
        const { core::cell::RefCell::new(Vec::new()) };
}

fn strict() -> bool {
    std::env::var_os("RENEW_FAULT_STRICT").is_some_and(|value| value == "1")
}

/// Why this machine cannot run a window session, when that is what the
/// error says.
fn unavailable(error: &AppError) -> Option<String> {
    match error {
        AppError::Window { message }
            if message.starts_with("no window is available")
                || message.contains("window creation failed") =>
        {
            Some(message.clone())
        }
        AppError::Device {
            context: "bringing up the GPU device" | "creating the window target",
            message,
        } => Some(message.clone()),
        _ => None,
    }
}

fn skip(why: &str) -> ExitCode {
    if strict() {
        eprintln!("FAIL: RENEW_FAULT_STRICT=1 but the scenario cannot run here: {why}");
        return ExitCode::FAILURE;
    }
    println!("SKIP window out-of-date: {why}");
    ExitCode::SUCCESS
}

/// The claim, checked against what the run reported and what its
/// updates saw. `Err` names what broke.
fn check(report: &RunReport, seen: &[Seen]) -> Result<(), String> {
    if report.frames_drawn != FRAMES {
        return Err(format!(
            "the run must still present every frame it was asked for: {report:?}"
        ));
    }
    if report.frames != FRAMES + 1 {
        return Err(format!(
            "exactly one frame — the stale one — presents nothing: {report:?}"
        ));
    }
    // The presented count, update by update: it climbs by one each
    // frame except across the stale one, where it holds once.
    let counts: Vec<u64> = seen.iter().map(|&(count, _, _)| count).collect();
    let held = counts.windows(2).filter(|pair| pair[1] == pair[0]).count();
    let climbed = counts
        .windows(2)
        .filter(|pair| pair[1] == pair[0] + 1)
        .count();
    if held != 1 || climbed + 1 != counts.len().saturating_sub(1) {
        return Err(format!(
            "presentation must stall for exactly the stale frame: {counts:?}"
        ));
    }
    if let Some(&(_, chain, window)) = seen.iter().find(|&&(_, chain, window)| chain != window) {
        return Err(format!(
            "the rebuilt swapchain must be the window's size: {chain:?} against {window:?}"
        ));
    }
    Ok(())
}

fn main() -> ExitCode {
    // SAFETY: the process is still single-threaded — see the note at
    // the top of the file.
    unsafe {
        std::env::set_var(
            "RENEW_FAULT",
            format!("vkAcquireNextImageKHR=ERROR_OUT_OF_DATE_KHR@{STALE_ACQUIRE}"),
        );
    }
    let mut app = App::new("window-out-of-date")
        .title("swapchain out of date")
        .size(160, 90)
        .frames(Some(FRAMES))
        .mode(RunMode::Windowed);
    app.config_mut().mute = true;
    let outcome = app.run(Watch::default());
    let seen = SEEN.with(core::cell::RefCell::take);
    let report = match outcome {
        Ok(report) => report,
        Err(error) => {
            if let Some(why) = unavailable(&error) {
                return skip(&why);
            }
            eprintln!("FAIL: the run did not survive a stale swapchain: {error}");
            return ExitCode::FAILURE;
        }
    };
    // The canary: with the layer absent, no frame went stale.
    if report.frames == report.frames_drawn {
        return skip("fault injection is not active (no frame went stale)");
    }
    match check(&report, &seen) {
        Ok(()) => {
            println!(
                "window out-of-date: {} frames, {} presented, the stale chain rebuilt",
                report.frames, report.frames_drawn
            );
            ExitCode::SUCCESS
        }
        Err(why) => {
            eprintln!("FAIL: {why}");
            ExitCode::FAILURE
        }
    }
}
