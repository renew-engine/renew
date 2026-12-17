//! What a finished run reports.

use core::fmt::Write as _;
use std::path::PathBuf;

use crate::config::RunMode;
use crate::pacing::FrameStats;

/// The summary of a run that ended normally.
#[derive(Debug, Clone, PartialEq)]
pub struct RunReport {
    /// The application's short name.
    pub name: &'static str,
    /// How the run was driven.
    pub mode: RunMode,
    /// Simulation ticks executed.
    pub ticks: u64,
    /// Frames begun.
    pub frames: u64,
    /// Frames drawn to the target (presented, in a window).
    pub frames_drawn: u64,
    /// Ticks the catch-up limit dropped.
    pub dropped_ticks: u64,
    /// [`crate::Game::digest`] at the end of the run.
    pub digest: u64,
    /// The run's seed.
    pub seed: u64,
    /// The simulation clock at the end, nanoseconds.
    pub sim_nanos: u64,
    /// Wall time the run took, nanoseconds. Zero in headless and capture
    /// runs, whose reports are compared byte for byte.
    pub wall_nanos: u64,
    /// Pictures written, in order (capture mode).
    pub shots: Vec<PathBuf>,
    /// The input trace written (`--record`).
    pub recorded: Option<PathBuf>,
    /// Frame statistics as the run ended.
    pub frame_stats: FrameStats,
}

impl RunReport {
    /// The one-line form [`crate::App::main`] prints:
    /// `renew-app name=… mode=… ticks=… frames=… dropped=… seed=… digest=…`
    /// with the digest as sixteen hexadecimal digits. Stable, and a pure
    /// function of the simulation for a headless run.
    #[must_use]
    pub fn line(&self) -> String {
        format!(
            "renew-app name={} mode={} ticks={} frames={} dropped={} seed={} digest={:016x}",
            self.name,
            self.mode.as_str(),
            self.ticks,
            self.frames,
            self.dropped_ticks,
            self.seed,
            self.digest
        )
    }

    /// The report as one JSON object (`schema_version` 1).
    #[must_use]
    pub fn to_json(&self) -> String {
        let shots: Vec<String> = self
            .shots
            .iter()
            .map(|path| json_string(&path.display().to_string()))
            .collect();
        let recorded = self.recorded.as_ref().map_or_else(
            || "null".to_string(),
            |path| json_string(&path.display().to_string()),
        );
        format!(
            "{{\"schema_version\":1,\"name\":{},\"mode\":\"{}\",\"ticks\":{},\"frames\":{},\
             \"frames_drawn\":{},\"dropped_ticks\":{},\"seed\":{},\"digest\":\"{:016x}\",\
             \"sim_nanos\":{},\"wall_nanos\":{},\"shots\":[{}],\"recorded\":{}}}",
            json_string(self.name),
            self.mode.as_str(),
            self.ticks,
            self.frames,
            self.frames_drawn,
            self.dropped_ticks,
            self.seed,
            self.digest,
            self.sim_nanos,
            self.wall_nanos,
            shots.join(","),
            recorded
        )
    }
}

/// A JSON string literal for `text`.
fn json_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if u32::from(c) < 0x20 => {
                // Writing to a `String` cannot fail.
                let _ = write!(out, "\\u{:04x}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> RunReport {
        RunReport {
            name: "demo",
            mode: RunMode::Headless,
            ticks: 600,
            frames: 600,
            frames_drawn: 0,
            dropped_ticks: 0,
            digest: 0xABCD,
            seed: 3,
            sim_nanos: 600 * 16_666_667,
            wall_nanos: 0,
            shots: vec![PathBuf::from("a\\b \"c\".png")],
            recorded: None,
            frame_stats: FrameStats::default(),
        }
    }

    #[test]
    fn the_line_is_stable_and_the_digest_is_sixteen_hex_digits() {
        assert_eq!(
            report().line(),
            "renew-app name=demo mode=headless ticks=600 frames=600 dropped=0 seed=3 digest=000000000000abcd"
        );
    }

    #[test]
    fn json_escapes_paths() {
        let json = report().to_json();
        assert!(json.starts_with("{\"schema_version\":1,\"name\":\"demo\""));
        assert!(json.contains("\"shots\":[\"a\\\\b \\\"c\\\".png\"]"));
        assert!(json.ends_with("\"recorded\":null}"));
    }

    #[test]
    fn json_escapes_control_characters_and_names_the_recording() {
        let mut report = report();
        report.name = "a\nb\rc\td\u{1}";
        report.shots.clear();
        report.recorded = Some(PathBuf::from("run.trace"));
        let json = report.to_json();
        assert!(json.contains("\"name\":\"a\\nb\\rc\\td\\u0001\""), "{json}");
        assert!(json.contains("\"shots\":[]"), "{json}");
        assert!(json.ends_with("\"recorded\":\"run.trace\"}"), "{json}");
    }
}
