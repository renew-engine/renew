# renew-platform

Core crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/core/platform) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

The engine's only interface to the operating system: a monotonic clock,
files and directories, named threads, the window, game controllers,
audio output and UDP datagrams, each behind a thin, explicit API.

- `Clock` — a value the caller owns, anchored at `start()`, reporting
  integer nanoseconds (`elapsed_nanos`, saturating at ~584 years). No
  floating-point time exists in the engine.
- `fs` — whole-file operations (`read`, `read_to_string`,
  `read_to_string_bounded`, `write`, `exists`), every error naming its
  path with a classified kind. The bounded read exists because a parser
  can only validate a hostile file once it is already in memory, so a
  size limit has to be enforced here, before the allocation — and it is
  applied to the bytes actually read, never to the size the filesystem
  claims, which can be stale or a lie about a growing file.
  Beside them: directory listing and walking in a defined order,
  metadata, bounded and ranged reads, creating, removing, renaming and
  copying, synced and atomic writes, and the per-user data, config and
  cache directories (`user_data_dir`, `user_config_dir`,
  `user_cache_dir`).
- `thread` — `spawn_named` and `ThreadHandle`: every engine thread
  carries a name, and a *joined* thread's panic surfaces as an error
  naming it. Dropping the handle detaches the thread — deliberate, and
  the handle is `#[must_use]` so detaching is always a visible choice.
- `event` — a re-export of **`renew-event`**, which owns the vocabulary:
  `WindowEvent`, `KeyCode`, `PointerButton`, `TouchPhase`, and the shape
  table that forces a new variant to be handled. Naming a key is not the same as
  opening a window, and a consumer that speaks only the vocabulary — an
  input layer, a replay harness, a headless server — should take
  `renew-event` directly and not this crate at all.
  **It used to be a module here, kept out from behind the `window`
  feature deliberately.** That expressed the right intent through a
  mechanism the dependency graph cannot see: the consumer still took on
  a crate owning a clock, a filesystem and thread spawning. A crate
  boundary is the version of that promise a graph can read.
  `window` re-exports it too, so every existing path works.
- `window` (default-on feature) — one OS window, its event loop, and
  keyboard, mouse and touch input behind an engine-only vocabulary: the OS owns
  the loop, a `WindowApp` receives translated events and drives exit
  and redraws (`WindowApp` is the manifest's `window-app` extension
  point), and no windowing-library type crosses the boundary. The
  window's title can be changed after creation, which is how a sample
  puts a live number where a person can see it without a text renderer.
  Headless builds disable default features and compile the entire
  windowing stack out — the vocabulary in `event` survives that, which is
  the point of the split; headless environments at runtime get a
  recoverable `LoopUnavailable`. The loop runs on the main thread only
  (every desktop platform requires it).
  The window's lifetime is a **surface epoch**: `ready` fires once per
  epoch, and a platform that revokes the window (a mobile OS
  backgrounding the process) closes the epoch through
  `WindowApp::surface_lost`, where the application must drop every
  `NativeWindow` clone and renderer target before returning — verified
  by the loop, fatal in dev builds if a clone survives. Desktop
  platforms grant exactly one epoch, so nothing changes for them, and
  the defaulted no-op keeps desktop apps unwritten. On Android the loop
  can only be built around the activity handle the OS passes to
  `android_main`, so the entry point there is
  `window::android::run_window_app_android` — the plain entry reports a
  recoverable `LoopUnavailable` on that target, and the `AndroidApp`
  handle re-export is the one documented exception to the
  no-windowing-library-type rule, because the value exists before any
  engine code runs.
  **Losing the surface and losing the foreground are different events**,
  and `WindowApp` has a callback for each: `surface_lost` says the window
  is being destroyed, while `suspended` and `resumed` say only that
  nobody is attending to the application. Android sends both when it
  backgrounds an activity; iOS sends only the second pair, and sends it
  for every interruption — a call, the app switcher, a notification
  shade — with the surface still valid throughout. An application that
  pauses a clock wants the interruption pair; one that holds
  window-derived resources wants `surface_lost`. `resumed` fires only
  after a `suspended`, so a launch is not a return, and a platform that
  repeats itself gets one `suspended` per interruption rather than one
  per message. All three are defaulted, so an application that does not
  care writes nothing.
  **The cursor** can be held for mouse look (`hold_cursor`, with raw
  `PointerMotion` arriving whether or not it is held), hidden without
  being held (`set_cursor_visible`), and given one of seventeen system
  shapes (`set_cursor_shape`) — all three on `LoopControl` between
  events and on `WindowRef` at bring-up.
  **Events outside the recorded vocabulary** arrive through a second,
  defaulted callback, `WindowApp::extended_event`: a scroll in the unit
  the device reported (lines or pixels), the cursor entering or leaving,
  the window being covered. The recorded `WindowEvent` is exhaustive and
  its recorders match every shape, so it does not grow; a scroll is
  delivered in both.
  **The clipboard**, as text, is `window::clipboard::{get_text,
  set_text}`. Windows only: the other desktops keep theirs behind the
  windowing connection, and there both functions answer `Unsupported`.
  Each call opens the clipboard for a message-only window it makes and
  destroys (opening it for no window leaves a following write without an
  owner, which the system documents as failing), and waits up to about
  20 ms while another program holds the clipboard before answering
  `Busy`.
  **Keys held when focus returns** are not reported: the window system
  replays a press for each on focus gain, and those synthetic presses are
  dropped (synthetic releases on focus loss are kept), so a key held
  while the window regains focus fires nothing until pressed again.
- `gamepad` (default-on feature, no dependency) — game controllers in
  the standard layout, polled: `Gamepads::poll` appends connect,
  disconnect, button and axis events since the last call, and the same
  value answers state, capabilities and battery and takes rumble
  requests that expire by themselves. It needs no window. No third-party
  code: on **Windows** the system's `XInput` library is loaded at run
  time (`xinput1_4.dll`, then `xinput9_1_0.dll`, from the system
  directory only) — four pads, rumble, and battery on 1.4. The guide
  button is read through `xinput1_4.dll`'s unnamed export 100, the
  extended state reader: widely relied on but not a documented contract,
  so a future system library could drop it, in which case the guide
  button reads as never pressed and everything else works through the
  documented reader. On **Linux**
  the kernel's joystick devices (`/dev/input/js*`) are read as files and
  mapped from the capability bitmaps in sysfs — four pads, battery where
  sysfs has it, and **no rumble**, which needs device-control calls. A
  pad plugged in on Linux takes the lowest free slot.
  **macOS and every other platform are unsupported**: `Gamepads::new`
  succeeds, `backend()` answers `Unsupported`, and polling reports
  nothing, exactly as a machine with no controller does. Not there:
  controllers that speak neither interface (on Windows, pads without an
  `XInput` driver), per-device names, gyroscopes, touchpads, trigger
  motors.
- `audio` (default-**off** `audio-out` feature) — the default output
  device, a negotiated stream shape, and a fill callback the OS audio
  thread drives. Bring-up is two phases because the shape has to be
  known before anything can be built to produce it: `open` reports
  channels and sample rate, `start` takes the callback. `f32` only, no
  device enumeration, and no audio-library type in any signature. A
  machine with no sound card gets a recoverable `Unavailable`, and
  `healthy()` reports whether the stream is still playing — a route
  change or an underrun leaves it true, because those are survivable
  and reporting a muted run over audible sound would be a lie. The
  feature is off by default: a build that plays nothing compiles no
  audio stack at all.

## Contract

- **Doorway, not hallway.** The rest of the engine never touches
  `std::time`/`std::fs`/`std::thread` directly — thread creation belongs
  in this crate alone, and even the error-kind vocabulary is re-exported
  here so consumers never import `std::io`.
- **The surface-epoch release obligation.** When the platform closes a
  surface epoch (`WindowApp::surface_lost`), the application must drop
  every `NativeWindow` clone and every renderer target built from one
  before the callback returns. The loop verifies the release; a
  survivor is a contract violation, fatal in dev builds. Desktop
  platforms close no epochs, so desktop-only applications inherit no
  obligation.
- **A window's icon is the application's picture.** `WindowApp::icon`
  is asked once per surface epoch, immediately before the window is
  created, and defaults to nothing. It is on the trait rather than in
  `WindowConfig` because an icon arrives from a decoder or an asset
  pack, where the config is a handful of settings written by hand; the
  bytes are checked against the dimensions when the `WindowIcon` is
  built, so nothing has to be reported from inside a platform callback.
  A platform with no notion of a window icon ignores it.
- **A window can be given a floor.** `WindowConfig::min_logical_width`
  and `min_logical_height` are the smallest the user may drag the window
  to; nought is no floor and is the default. A layout can always be
  checked against the live size — `WindowRef::physical_size` and the
  `Resized` event both give it — and against the size the window opened
  at. What a floor adds is a size the user cannot take away, so a check
  made once still holds later.

  Two things happen here rather than on three platforms differently. A
  floor above the opening size **raises the opening size**, because the
  backends disagree about that and "no smaller than this" should mean
  the same everywhere. And a floor that is not a size — negative, NaN,
  infinite — is **read as no floor**: passed on, NaN and infinity fail an
  assertion inside the windowing library during window creation, which
  is not a failure this seam can report. Both are enforced here and
  tested at the creation call.

  Passed on whatever `resizable` says: what a fixed-size window does with
  a floor is the platform's business, and the three differ. Unsupported
  on iOS, Android and Orbital, where the windowing library ignores it —
  the same way a platform with no notion of a window icon ignores one.
- **Fullscreen is asked for between events, not at bring-up.**
  `LoopControl::set_fullscreen` fills the screen or gives a window back,
  borderless, on whichever monitor the window is on. It is a runtime
  request for the same reason the cursor grab is one: an application
  learns whether it wants the screen long after the window opened — it
  is a line in a settings menu and a key on the keyboard — and a flag
  readable only at bring-up gives a player no way out of a fullscreen
  they turned on. Exclusive fullscreen would need a monitor handle and a
  video mode, two windowing-library types this seam exists to keep out.
- **No ambient state.** No global clock, and no environment reads with
  one stated exception — `fs::user_*_dir` asks the environment where
  per-user files belong; everything else is a value or an explicit call.
- **Errors carry context** — paths and thread names, in crate-local
  enums.
- **Nothing here is simulation state.** The clock serves frame pacing and
  diagnostics; simulation time is fixed-step by construction.

## Thread safety and ownership

`Clock` is `Copy + Send + Sync`; copies share the anchor, monotonicity
holds per program-ordered call sequence, and no cross-thread ordering
is claimed beyond the caller's own synchronization. `ThreadHandle<T>`
is `Send` and structurally `Sync` — ownership of the join may move
threads, and shared references are harmless because `&self` offers
only the name while `join` consumes the handle, so exactly one owner
observes the result. Dropping a handle detaches the
thread: deliberate, documented at the type, and `#[must_use]` so it is
always a visible choice; a detached thread's panic never reaches the
engine's error model. The `fs` functions are stateless; concurrent
callers get whatever ordering the operating system gives them.

## Testing note

This crate is a set of thin, safe OS wrappers — not a job system, so
the stress-test regime for threaded systems belongs to the future jobs
crate, not here; not a parser of external data, so fuzzing does not
apply. Its obligations are the unit and integration suites (error
classification injected per kind, real-filesystem round trips with
drop-guarded scratch files, spawn/join/panic surfacing) plus the
scheduled sanitizer workflow, all present.

## Status

Settled enough to depend on: these seams are what other crates in this
workspace build against, and breaking them is avoided; surfaces still
grow when a consumer needs them (streaming I/O arrives with the asset
pipeline; dynamic-library loading stays deferred until something loads
one) — examples and a performance narrative are still to come. The
`[package.metadata.renew]` table in [Cargo.toml](https://github.com/renew-engine/renew/blob/main/crates/core/platform/Cargo.toml) is
authoritative for maturity and manifest metadata.

**`unsafe` lives in exactly two modules**, each calling the operating
system directly because nothing else can: `gamepad_xinput.rs` (loading
the controller library and calling its four entry points) and the
`clipboard` module inside `window.rs` (the Windows clipboard). Each
allows the lint at module level, argues every block in a `SAFETY:`
comment, and exposes only safe functions. The Linux controller backend
and everything else in the crate is safe code.

**What was run where.** The controller seam's polling logic —
connection, change, disconnection, the one-slot-per-interval scan and
rumble expiry — is driven by a scripted backend on every platform, and
so is the backend of a platform that has none. On Windows the tests
also run against the real system library, including every path a
machine with no controller takes; **no physical controller has been
part of any test run**. The Linux backend's logic — rebuilding the kernel's
numbering, decoding records, seating a device — is driven by the same
tests against a directory of ordinary files on any platform; opening a
real device node without blocking is the one part only a Linux machine
exercises. The clipboard's read path runs in the suite; its write path
changes the user's clipboard, so that test runs only when
`RENEW_TEST_CLIPBOARD` is set and only when the clipboard holds nothing
but text.

## Key decisions

- **Integer nanoseconds only** — matches the fixed-timestep vocabulary
  and keeps time bit-exact in every context that touches it.
- **Whole files or one stated range, no streaming handles** — the asset
  pipeline decides what streaming looks like; guessing now would
  speculate its API.
- **Named threads or no threads** — a nameless thread in a profiler or a
  panic message is a debugging tax nobody needs to pay.
- **An icon is validated where the caller is, not where the window is**
  — four bytes a pixel is an assumption every caller makes and none of
  them states, and a window is created at the one moment there is
  nowhere useful to report a mistake to.

## Using renew-platform 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-platform = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-platform --open` for the API reference.
This crate is at `internal` maturity. Its API can change between releases.
