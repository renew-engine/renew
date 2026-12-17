//! The capture run mode: a device and an offscreen target, no window.
//!
//! The same synthetic clock as a headless run — one frame per tick — and
//! the same game, drawn into an image instead of a swapchain. The frames
//! that are asked for are read back and written as PNG, which is how a
//! change to anything visual is looked at without opening a window.

use std::path::{Path, PathBuf};

use renew_rhi::{Device, DeviceDesc, Extent, Validation};

use crate::error::AppError;
use crate::game::Game;
use crate::gpu::{Gpu, Target};
use crate::report::RunReport;
use crate::runner::{MakeGame, Parts, Runner};

/// Frames a paused run may spend beyond its tick bound before the run
/// is ended anyway.
const PAUSED_FRAME_SLACK: u64 = 3600;

/// Run offscreen, write the pictures, and report.
pub(crate) fn run<G: Game>(parts: Parts, make: MakeGame<G>) -> Result<RunReport, AppError> {
    let mut runner = Runner::new(parts, make, None)?;
    let outcome = drive(&mut runner);
    let closed = runner.shutdown();
    outcome?;
    closed?;
    Ok(runner.report())
}

/// Bring up a device with no window behind it.
pub(crate) fn device(name: &'static str, validation: bool) -> Result<Device, AppError> {
    Device::new(&DeviceDesc {
        app_name: name,
        validation: if validation {
            Validation::IfAvailable
        } else {
            Validation::Off
        },
    })
    .map_err(|error| AppError::device("bringing up the GPU device", &error))
}

fn drive<G: Game>(runner: &mut Runner<G>) -> Result<(), AppError> {
    let config = runner.config.clone();
    let Some(shot) = config.shot.clone() else {
        return Err(AppError::Config {
            message: "a capture run needs somewhere to write its picture (`--shot PATH`)"
                .to_string(),
        });
    };
    let device = device(config.name, config.validation)?;
    // The checked form: an extent past what the adapter renders is an
    // error to report, not a contract violation to assert on. (The run
    // already refused sizes past `MAX_CAPTURE_SIDE` and
    // `MAX_CAPTURE_BYTES`; the adapter may allow less.)
    let target = device
        .create_offscreen_target_with(
            Extent {
                width: config.width,
                height: config.height,
            },
            renew_rhi::Format::Rgba8Srgb,
        )
        .map_err(|error| AppError::Config {
            message: format!(
                "a {}x{} capture cannot be rendered here: {error}",
                config.width, config.height
            ),
        })?;
    runner.ctx.gpu = Some(Gpu::new(
        device,
        Target::Offscreen(target),
        config.clear_color,
    ));
    runner.startup()?;

    let frame_bound = runner
        .tick_limit
        .unwrap_or(0)
        .saturating_mul(4)
        .saturating_add(PAUSED_FRAME_SLACK);
    let mut pixels = Vec::new();
    let mut sequence: u64 = 0;
    let mut last_shot_tick = None;
    loop {
        let pacing = runner.begin_frame();
        runner.update_phase(pacing)?;
        let tick = runner.ctx.time.tick();
        let ending = runner.done() || runner.ctx.time.frame() >= frame_bound;
        // A sequence frame is due each time the tick count reaches a
        // multiple of the interval — once, even if a paused game holds
        // the count there for several frames.
        let due = config.shot_every.is_some_and(|every| {
            tick > 0 && tick.is_multiple_of(every) && last_shot_tick != Some(tick)
        });
        if due || ending {
            runner.render_phase()?;
            if let Some(gpu) = &runner.ctx.gpu {
                gpu.read_back(&mut pixels);
            }
            if due {
                last_shot_tick = Some(tick);
                let path = numbered(&shot, sequence);
                sequence += 1;
                write_png(&path, config.width, config.height, &pixels)?;
                runner.shots.push(path);
            }
            if ending {
                write_png(&shot, config.width, config.height, &pixels)?;
                runner.shots.push(shot.clone());
            }
        }
        runner.finish_frame()?;
        if ending {
            if !runner.done() {
                // Held short of its ticks by a pause: the picture was
                // written (it is what the run reached), the run failed.
                return Err(AppError::Incomplete {
                    ticks: runner.ctx.time.tick(),
                    wanted: runner.tick_limit.unwrap_or(0),
                });
            }
            return Ok(());
        }
    }
}

/// `dir/stem_00042.ext` for the 42nd frame of a sequence whose final
/// picture is `dir/stem.ext`.
pub(crate) fn numbered(path: &Path, index: u64) -> PathBuf {
    let stem = path.file_stem().map_or_else(
        || "frame".to_string(),
        |stem| stem.to_string_lossy().into_owned(),
    );
    let extension = path.extension().map_or_else(
        || "png".to_string(),
        |ext| ext.to_string_lossy().into_owned(),
    );
    path.with_file_name(format!("{stem}_{index:05}.{extension}"))
}

/// Encode tightly packed RGBA8 rows and write them.
pub(crate) fn write_png(path: &Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), AppError> {
    let io = |message: String| AppError::Io {
        path: path.to_path_buf(),
        message,
    };
    let bytes = renew_png::encode(width, height, rgba).map_err(|error| io(error.to_string()))?;
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        renew_platform::fs::create_dir_all(parent).map_err(|error| io(error.to_string()))?;
    }
    renew_platform::fs::write(path, &bytes).map_err(|error| io(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sequence_frames_are_numbered_beside_the_final_picture() {
        assert_eq!(
            numbered(Path::new("out/shot.png"), 7),
            PathBuf::from("out/shot_00007.png")
        );
        assert_eq!(
            numbered(Path::new("shot"), 0),
            PathBuf::from("shot_00000.png")
        );
        // A path that names no file: the frames are called `frame`.
        assert_eq!(
            numbered(Path::new("out/.."), 2),
            PathBuf::from("out/../frame_00002.png")
        );
    }

    #[test]
    fn a_picture_path_with_no_directory_part_is_written_as_given() {
        // The root is such a path, and no picture can be written there.
        let root = Path::new("/");
        let error = write_png(root, 1, 1, &[0, 0, 0, 255]).unwrap_err();
        assert!(
            matches!(&error, AppError::Io { path, .. } if path == root),
            "{error}"
        );
    }
}
