//! The headless run mode: no window, no device, a synthetic clock.
//!
//! One frame per tick, each exactly one timestep long, until the tick
//! bound. Nothing here reads a clock, so the run is a pure function of
//! the build, the seed, the flags and the input trace — which is what
//! lets two runs be compared by their digests.

use crate::error::AppError;
use crate::game::Game;
use crate::report::RunReport;
use crate::runner::{MakeGame, Parts, Runner};

/// Frames a paused run may spend beyond its tick bound before the run
/// is ended anyway: a game that pauses itself and never resumes must
/// not hang a test.
const PAUSED_FRAME_SLACK: u64 = 3600;

/// Run headless and report.
pub(crate) fn run<G: Game>(parts: Parts, make: MakeGame<G>) -> Result<RunReport, AppError> {
    let mut runner = Runner::new(parts, make, None)?;
    let outcome = drive(&mut runner);
    let closed = runner.shutdown();
    outcome?;
    closed?;
    Ok(runner.report())
}

fn drive<G: Game>(runner: &mut Runner<G>) -> Result<(), AppError> {
    runner.startup()?;
    let frame_bound = runner
        .tick_limit
        .unwrap_or(0)
        .saturating_mul(4)
        .saturating_add(PAUSED_FRAME_SLACK);
    while !runner.done() {
        if runner.ctx.time.frame() >= frame_bound {
            // A bounded run is a test or a capture: ending it short and
            // reporting success would hand back the wrong digest.
            return Err(AppError::Incomplete {
                ticks: runner.ctx.time.tick(),
                wanted: runner.tick_limit.unwrap_or(0),
            });
        }
        let pacing = runner.begin_frame();
        runner.update_phase(pacing)?;
        runner.finish_frame()?;
    }
    Ok(())
}
