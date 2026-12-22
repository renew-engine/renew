# renew-replay

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/replay) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Deterministic input replay: translation between the engine's event
vocabulary and the trace format (both directions), a tick-indexed loader
for stored traces, and the recorder that produces them.

## Why it is a crate

Any game shipping a replay, a demo mode, or a deterministic regression
harness needs exactly this. The code lived inside one sample until a
second consumer was committed; copying it would have meant maintaining a
correctness property in two places, and the property is load-bearing: an
unknown event **refuses** loudly, because silently dropping one makes a
replay diverge from its recording in a way no test would catch.

## Contract

**This crate does no I/O and reaches no OS capability, at any dependency
depth.** It declares the determinism marker, so the workspace structure
check refuses it a path to the platform crate; its lint file bans the
filesystem, the clock, threads and self-seeding collections by name.
Text in, events out; events in, text out. Where bytes come from and
where they go is the caller's business.

**Events are indexed by tick, counted from zero** — the trace format's
own meaning. Frame numbering is a driver convention; drivers apply their
own shift. The one driver that numbers frames from one does exactly
that, on its own side of the boundary.

## What is here

- `convert` — `to_trace` / `from_trace` between the window vocabulary and
  trace events, with `Unencodable` carrying the shape index a refusal
  names; `extended_to_trace` for the one extended event recorded (the
  cursor leaving, `leave`); `decode` into either vocabulary (`Decoded`).
  `from_trace` is `None` for a `leave` line, which is not a window event.
- `events(name, text)` — a stored trace's window events as
  `(tick, WindowEvent)` pairs (`leave` lines left out); the header is
  provenance and is not read here.
- `Recorder` — collects events against the tick they were delivered
  before, refusing once, at `finish`, so a recording failure does not
  abandon a run in progress.

## Testing

Unit tests from first commit. Determinism-test row: **N/A with
reasoning** — this crate is a stateless translator with no simulation to
run; the round-trip properties here and the committed-trace fixed-point
test in its consumer are the determinism evidence that exists. Fuzz row:
the text parser lives in `renew-trace`, which carries the fuzz target;
this crate consumes the parsed structure.

## Manifest

`Cargo.toml` is authoritative for maturity, core status, dependencies
and extension points. Read it there rather than here.

## Using renew-replay 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-replay = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-replay --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
