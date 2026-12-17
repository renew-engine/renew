//! The framework's command line: the flags every application built on
//! it understands, parsed into overrides for [`AppConfig`].
//!
//! Parsing is a pure function of the argument list — no environment, no
//! process state — so every rule here is a unit test.

use std::path::PathBuf;

use crate::config::{AppConfig, PresentMode, RunMode};
use crate::error::AppError;

/// The text `--help` prints: one line per flag.
pub const HELP: &str = "\
Framework flags:
  --headless            no window, no GPU: run the ticks, print the state digest
  --ticks N             stop after N simulation ticks (default 600 when headless or capturing)
  --frames N            windowed: close after N presented frames
  --shot PATH           no window: run the ticks, render the last frame, write PATH (PNG)
  --shot-every K        with --shot: also write a numbered frame every K ticks
  --size WxH            window size (logical pixels) or capture size (pixels)
  --seed N              the run's seed (decimal or 0x hex)
  --fullscreen          start filling the screen
  --windowed            start in a window
  --tick-rate HZ        simulation ticks per second
  --fps-limit N         limit frames per second (0 = no limit)
  --no-vsync            present without waiting for the display
  --mute                no audio output
  --time-scale X        start-up time scale
  --record PATH         write the run's input as a trace file
  --replay PATH         feed the run's input from a trace file
  --json                print the run report as JSON
  --log PATH            write diagnostics to a file
  --help                print this and exit
Anything else is passed to the application.";

/// The framework flags found on a command line, and everything that was
/// not one of them.
#[derive(Debug, Clone, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one field per switch on the command line"
)]
pub struct Args {
    /// `--headless`.
    pub headless: bool,
    /// `--ticks N`.
    pub ticks: Option<u64>,
    /// `--frames N`.
    pub frames: Option<u64>,
    /// `--shot PATH`.
    pub shot: Option<PathBuf>,
    /// `--shot-every K`.
    pub shot_every: Option<u64>,
    /// `--size WxH`.
    pub size: Option<(u32, u32)>,
    /// `--seed N`.
    pub seed: Option<u64>,
    /// `--fullscreen` (`Some(true)`) or `--windowed` (`Some(false)`).
    pub fullscreen: Option<bool>,
    /// `--tick-rate HZ`.
    pub tick_rate: Option<u32>,
    /// `--fps-limit N`; `Some(0)` removes a configured limit.
    pub fps_limit: Option<u32>,
    /// `--no-vsync`.
    pub no_vsync: bool,
    /// `--mute`.
    pub mute: bool,
    /// `--time-scale X`.
    pub time_scale: Option<f32>,
    /// `--record PATH`.
    pub record: Option<PathBuf>,
    /// `--replay PATH`.
    pub replay: Option<PathBuf>,
    /// `--json`.
    pub json: bool,
    /// `--log PATH`.
    pub log: Option<PathBuf>,
    /// `--help`.
    pub help: bool,
    /// Everything that was not a framework flag, in order — the
    /// application's own arguments.
    pub rest: Vec<String>,
}

impl Args {
    /// Parse an argument list (without the program name).
    ///
    /// A value follows its flag as the next argument or after `=`
    /// (`--ticks 600`, `--ticks=600`); a next argument that is itself a
    /// flag (`--shot --ticks 5`) is not taken as a value. A switch takes
    /// no value (`--headless=yes` is refused). A lone `--` ends the
    /// framework's flags: everything after it goes to the application
    /// untouched, so a game can own an argument spelled like one of
    /// these. Arguments that are not framework flags are kept in
    /// [`Args::rest`] untouched.
    ///
    /// # Errors
    ///
    /// [`AppError::Args`] for a framework flag with a missing, empty or
    /// malformed value, a switch given a value, or flags that contradict
    /// each other.
    pub fn parse<I: IntoIterator<Item = String>>(args: I) -> Result<Self, AppError> {
        let mut parsed = Self::default();
        let mut iter = args.into_iter().peekable();
        while let Some(arg) = iter.next() {
            if arg == "--" {
                parsed.rest.extend(iter.by_ref());
                break;
            }
            let (flag, inline) = match arg.split_once('=') {
                Some((flag, value)) if flag.starts_with("--") => {
                    (flag.to_string(), Some(value.to_string()))
                }
                _ => (arg.clone(), None),
            };
            let switch = |name: &str| -> Result<(), AppError> {
                match &inline {
                    Some(_) => Err(bad(format!("{name} takes no value"))),
                    None => Ok(()),
                }
            };
            let mut value = |name: &str| -> Result<String, AppError> {
                if let Some(text) = &inline {
                    return Ok(text.clone());
                }
                iter.next_if(|next| !next.starts_with("--"))
                    .ok_or_else(|| bad(format!("{name} needs a value")))
            };
            let mut path = |name: &str| -> Result<PathBuf, AppError> {
                let text = value(name)?;
                if text.is_empty() {
                    return Err(bad(format!("{name} needs a path, not an empty one")));
                }
                Ok(PathBuf::from(text))
            };
            match flag.as_str() {
                "--headless" | "--fullscreen" | "--windowed" | "--no-vsync" | "--mute"
                | "--json" | "--help" | "-h" => {
                    switch(&flag)?;
                    match flag.as_str() {
                        "--headless" => parsed.headless = true,
                        "--fullscreen" => parsed.fullscreen = Some(true),
                        "--windowed" => parsed.fullscreen = Some(false),
                        "--no-vsync" => parsed.no_vsync = true,
                        "--mute" => parsed.mute = true,
                        "--json" => parsed.json = true,
                        _ => parsed.help = true,
                    }
                }
                "--ticks" => parsed.ticks = Some(number(&flag, &value(&flag)?)?),
                "--frames" => parsed.frames = Some(number(&flag, &value(&flag)?)?),
                "--shot" => parsed.shot = Some(path(&flag)?),
                "--shot-every" => {
                    let every = number(&flag, &value(&flag)?)?;
                    if every == 0 {
                        return Err(bad("--shot-every needs a count above zero".to_string()));
                    }
                    parsed.shot_every = Some(every);
                }
                "--size" => parsed.size = Some(size(&value(&flag)?)?),
                "--seed" => parsed.seed = Some(number(&flag, &value(&flag)?)?),
                "--tick-rate" => {
                    let hz = small(&flag, &value(&flag)?)?;
                    if hz == 0 {
                        return Err(bad("--tick-rate needs a rate above zero".to_string()));
                    }
                    parsed.tick_rate = Some(hz);
                }
                "--fps-limit" => parsed.fps_limit = Some(small(&flag, &value(&flag)?)?),
                "--time-scale" => {
                    let text = value(&flag)?;
                    let scale: f32 = text
                        .parse()
                        .map_err(|_| bad(format!("--time-scale: `{text}` is not a number")))?;
                    if !scale.is_finite() || scale < 0.0 {
                        return Err(bad(format!("--time-scale: `{text}` is not a usable scale")));
                    }
                    parsed.time_scale = Some(scale);
                }
                "--record" => parsed.record = Some(path(&flag)?),
                "--replay" => parsed.replay = Some(path(&flag)?),
                "--log" => parsed.log = Some(path(&flag)?),
                _ => parsed.rest.push(arg),
            }
        }
        parsed.check()?;
        Ok(parsed)
    }

    /// Refuse flags that contradict each other.
    fn check(&self) -> Result<(), AppError> {
        if self.headless && self.shot.is_some() {
            return Err(bad(
                "--headless has no GPU and --shot needs one; pick one".to_string()
            ));
        }
        if self.shot_every.is_some() && self.shot.is_none() {
            return Err(bad("--shot-every needs --shot".to_string()));
        }
        if self.record.is_some() && self.replay.is_some() {
            return Err(bad(
                "--record and --replay cannot be combined: a replay already has its trace"
                    .to_string(),
            ));
        }
        Ok(())
    }

    /// Apply these flags over a configuration: a flag that was given
    /// wins, everything else is left as the application set it.
    pub fn apply(&self, config: &mut AppConfig) {
        if self.headless {
            config.mode = RunMode::Headless;
        }
        if let Some(path) = &self.shot {
            config.mode = RunMode::Capture;
            config.shot = Some(path.clone());
        }
        if let Some(every) = self.shot_every {
            config.shot_every = Some(every);
        }
        if let Some(ticks) = self.ticks {
            config.ticks = Some(ticks);
        }
        if let Some(frames) = self.frames {
            config.frames = Some(frames);
        }
        if let Some((width, height)) = self.size {
            config.width = width;
            config.height = height;
        }
        if let Some(seed) = self.seed {
            config.seed = seed;
        }
        if let Some(fullscreen) = self.fullscreen {
            config.fullscreen = fullscreen;
        }
        if let Some(hz) = self.tick_rate {
            config.tick_rate = hz;
        }
        if let Some(limit) = self.fps_limit {
            config.frame_limit = (limit > 0).then_some(limit);
        }
        if self.no_vsync {
            config.present_mode = PresentMode::NoVsync;
        }
        if self.mute {
            config.mute = true;
        }
        if let Some(scale) = self.time_scale {
            config.time_scale = scale;
        }
        if let Some(path) = &self.record {
            config.record = Some(path.clone());
        }
        if let Some(path) = &self.replay {
            config.replay = Some(path.clone());
        }
        if self.json {
            config.json = true;
        }
        if let Some(path) = &self.log {
            config.log_file = Some(path.clone());
        }
    }
}

fn bad(message: String) -> AppError {
    AppError::Args { message }
}

/// A `u64`, decimal or `0x` hexadecimal, with `_` separators allowed.
fn number(flag: &str, text: &str) -> Result<u64, AppError> {
    let clean: String = text.chars().filter(|c| *c != '_').collect();
    let parsed = match clean
        .strip_prefix("0x")
        .or_else(|| clean.strip_prefix("0X"))
    {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => clean.parse::<u64>(),
    };
    parsed.map_err(|_| bad(format!("{flag}: `{text}` is not a whole number")))
}

/// A `u32` by the same rules.
fn small(flag: &str, text: &str) -> Result<u32, AppError> {
    u32::try_from(number(flag, text)?).map_err(|_| bad(format!("{flag}: `{text}` is too large")))
}

/// `WxH`, both above zero. `x`, `X` and `*` all separate.
fn size(text: &str) -> Result<(u32, u32), AppError> {
    let refuse = || bad(format!("--size: `{text}` is not WIDTHxHEIGHT"));
    let (width, height) = text.split_once(['x', 'X', '*']).ok_or_else(refuse)?;
    let width: u32 = width.trim().parse().map_err(|_| refuse())?;
    let height: u32 = height.trim().parse().map_err(|_| refuse())?;
    if width == 0 || height == 0 {
        return Err(refuse());
    }
    Ok((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Args, AppError> {
        Args::parse(line.split_whitespace().map(str::to_string))
    }

    #[test]
    fn every_flag_reads_its_value_in_both_spellings() {
        let args = parse(
            "--headless --ticks 120 --frames=9 --size 640x360 --seed 0xFF --tick-rate=120 \
             --fps-limit 144 --no-vsync --mute --time-scale 0.5 --record a.trace --json --log=l.txt",
        )
        .unwrap();
        assert!(args.headless && args.no_vsync && args.mute && args.json);
        assert_eq!(args.ticks, Some(120));
        assert_eq!(args.frames, Some(9));
        assert_eq!(args.size, Some((640, 360)));
        assert_eq!(args.seed, Some(255));
        assert_eq!(args.tick_rate, Some(120));
        assert_eq!(args.fps_limit, Some(144));
        assert_eq!(args.time_scale, Some(0.5));
        assert_eq!(args.record, Some(PathBuf::from("a.trace")));
        assert_eq!(args.log, Some(PathBuf::from("l.txt")));
        assert_eq!(args.rest, Vec::<String>::new());
    }

    #[test]
    fn unknown_arguments_are_kept_for_the_application_in_order() {
        let args = parse("--level 3 --ticks 5 --debug extra").unwrap();
        assert_eq!(args.ticks, Some(5));
        assert_eq!(args.rest, ["--level", "3", "--debug", "extra"]);
    }

    #[test]
    fn malformed_values_and_contradictions_are_refused_by_name() {
        for line in [
            "--ticks",
            "--ticks many",
            "--size 640",
            "--size 0x480",
            "--tick-rate 0",
            "--shot-every 0 --shot a.png",
            "--shot-every 4",
            "--headless --shot a.png",
            "--record a --replay b",
            "--time-scale -1",
            "--seed 0xZZ",
            "--headless=yes",
            "--mute=1",
            "--shot --ticks 5",
            "--record=",
            "--shot=",
            "--replay",
            "--log= ",
        ] {
            let error = parse(line).expect_err(line);
            assert!(matches!(error, AppError::Args { .. }), "{line}: {error}");
            assert_eq!(error.exit_code(), 2);
        }
    }

    #[test]
    fn a_double_dash_hands_everything_after_it_to_the_application() {
        let args = parse("--ticks 5 -- --ticks 9 --size big").unwrap();
        assert_eq!(args.ticks, Some(5));
        assert_eq!(args.rest, ["--ticks", "9", "--size", "big"]);
    }

    #[test]
    fn flags_override_the_configuration_and_silence_leaves_it_alone() {
        let mut config = AppConfig::new("t");
        config.frame_limit = Some(60);
        config.seed = 7;
        parse("--shot out.png --shot-every 10 --size 320x200 --fps-limit 0 --fullscreen")
            .unwrap()
            .apply(&mut config);
        assert_eq!(config.mode, RunMode::Capture);
        assert_eq!(config.shot, Some(PathBuf::from("out.png")));
        assert_eq!(config.shot_every, Some(10));
        assert_eq!((config.width, config.height), (320, 200));
        assert_eq!(config.frame_limit, None);
        assert!(config.fullscreen);
        assert_eq!(config.seed, 7, "no --seed: the application's stands");

        parse("--headless --windowed --seed 1_000")
            .unwrap()
            .apply(&mut config);
        assert_eq!(config.mode, RunMode::Headless);
        assert!(!config.fullscreen);
        assert_eq!(config.seed, 1000);
    }
}
