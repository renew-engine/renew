# hello_triangle

[Samples](../README.md) · [Source](src/lib.rs) · [Manifest](Cargo.toml) · [Android](#android) · [iOS](#ios)

The 0.3.0 triangle sample renders a frame in a window or an offscreen
image. Both modes use Vulkan 1.3. Run the commands from the workspace root.
The second command uses a synthetic clock and needs no window.

```sh
cargo run -p renew-sample-hello-triangle --bin hello_triangle -- --frames 600
cargo run -p renew-sample-hello-triangle --bin hello_triangle -- --headless --frames 600
```

```console
$ cargo run -p renew-sample-hello-triangle --bin hello_triangle -- --headless --frames 600
renew-frame sample=hello_triangle seed=0 frames=600 ticks=600 dropped=0 schedule_hash=0x55ce27c8dcb97c4d state_hash=0x5d3ec02c32278af9
```

That line is the same on every run, in every process, and in a build
with the whole windowing stack compiled out
(`--no-default-features`), which is what the sample is for.

## What it draws

![The triangle the sample renders: three vertex colours blended across it, on a dark backdrop](triangle.png)

Sixty-four pixels square, which is the size the headless run
uses -- shown at its own size rather than scaled up, because a blurred
enlargement would be a picture of something the sample never drew.

`--capture PATH` writes it:

```sh
cargo run -p renew-sample-hello-triangle -- --headless --frames 8 --capture triangle.png
```

**It is the same buffer the oracle compares**, read back the same way at
the same moment. A capture drawn through a second path would be a
picture of something no test looks at.

## What it does

`renew-frame` owns no loop. It answers one question (*given the
schedule so far and this instant, how many fixed steps are due, how many
did the budget refuse, and how far between steps is the renderer*), and
this sample is the other half of that arrangement. Both of its drivers
are the same three lines:

```rust
let plan = frame.begin_frame(now);
for step in plan.steps() { world.step(step); }
stats.absorb(&plan);
```

- **Windowed** (default): the OS owns the loop. The window seam calls
  `ready` once (device, swapchain target and pipeline are built there,
  the only place a live window exists), then `event` and `update`
  every iteration. The one clock read on the path is at the top of
  `update`; rendering happens on `RedrawRequested` and nowhere else.
  The title bar carries the frame-time readout (below).
- **Headless** (`--headless`): no window, no clock in the schedule. Time
  is synthetic (frame *k* happens at exactly `k × 16 666 667 ns`), so
  one step runs per frame and the whole run is a pure function of
  `(frames, seed)`.

The world advances one integer by a seeded stride. Its low three bytes
set the clear colour. The [offscreen tests](tests/headless_frame.rs)
check every pixel in a clear-only frame. With the triangle enabled,
they check its centre, a clear corner and a repeat draw of the same tick.

## Command line

| Flag | Meaning |
|---|---|
| `--headless` | No window: an offscreen image and a synthetic clock. |
| `--frames N` | Windowed, stop after N *presented* frames; headless, run N frames (default 600, ten seconds at 60 Hz). |
| `--seed N` | Selects the world's stride. |
| `--capture PATH` | Write the final offscreen frame as a PNG with `--headless`. |
| `--dump-stats PATH` | Write the JSON report there, after the run. |

Two output channels, on purpose. Stdout carries exactly one line: the
digest line above, which the cross-process determinism gate
string-compares, needing no JSON parser and staying readable in a CI
log. The state hash in that line fingerprints behaviour only: the
seed is not folded in, so two seeds hash alike exactly
when they move the world alike, and the matrix comparing them is
measuring the simulation rather than the arithmetic of the hash.
 `--dump-stats` carries the machine-readable document:

```json
{"schema_version":1,"sample":"hello_triangle","seed":0,
 "frame":{"frames":600,"ticks":600,"steps_dropped":0,"schedule_hash":"0x…"},
 "state_hash":"0x…",
 "timing":{"count":600,"min_ns":…,"max_ns":…,"sum_ns":…,"drawn":600,"skipped":0}}
```

Everything gated lives in `frame` and `state_hash`; everything measured
lives in `timing` and is recorded, never gated.

Exit codes: `0` for a completed run or a skip, `1` for a failure, `2`
for a command line this build cannot honour.

## The frame-time readout

The window title shows the frame time and rate, for example `16.67 ms (60.0 fps)`.
The display reuses the clock read from the frame loop.

- **The number is a mean over the last quarter second**, not over the
  run and not the last frame alone. A run average stops moving after a
  few seconds, which is exactly when a hitch starts being interesting;
  a single frame is noise. Four relabels a second is as fast as a
  changing number can still be read, and it keeps the OS call down to
  roughly one frame in fifteen instead of one per frame.
- **The first frame is labelled immediately**, so a short run still
  shows a number and a window does not sit blank for a quarter second
  looking broken.
- **It reads no clock of its own.** The interval is measured with the
  instant `update` already took for the frame loop; there is one time
  source in this sample and the readout is not a second one.
- **It allocates nothing.** The text is written into a fixed-capacity
  buffer the readout owns and handed to the window seam borrowed; a
  `format!` per frame would break the steady-state allocation gate.
- Both numbers round to nearest rather than down, because 60 Hz is
  16 666 667 ns and truncation would report it as 16.66 ms at 59.9 fps.
  A frame too fast for the clock to resolve reads `-- fps`: no rate
  divides out of no elapsed time, and inventing one would put the only
  lie on the window.

Headless runs have no window and no readout; their frame times live in
the `timing` section of `--dump-stats` and nowhere else.

## Contract

- **`--headless` implies a synthetic time source.** Nothing measured
  reaches the schedule, the state hash or the digest line. The one clock
  the headless driver reads brackets each frame for the timing summary,
  which is the frame-time readout the allocation gate below exists to
  keep out of the frame path.
- **The simulation is integer-only.** Bit-determinism is scoped to one
  platform, and the transcendental functions differ between platform
  math libraries; a world holding an angle would make the state
  hash a cross-platform promise the engine does not make. If the
  triangle ever spins, the angle is a tick count and the trig happens in
  the shader, on the render side.
- **Steady state is frames `[3, N)` of a headless run, and it allocates
  nothing.** Everything that allocates happens before frame zero:
  device, target, pipeline, and the readback buffer. Inside the boundary
  there is no file I/O, no logging and no serialization
  (`--dump-stats` writes after the loop exits), and the one thing that
  formats text, the title readout, formats into a buffer it owns.
- **An environment that cannot host the run is a skip, not a failure.**
  No GPU runtime and no display server are ordinary answers on ordinary
  machines: the binary prints `SKIP:` and exits zero. Set
  `RENEW_FRAME_STRICT=1` on a lane that exists to run this, and a skip
  becomes a failure, because a lane that passes by skipping proves nothing.
- **A dormant window is not an error.** A minimized window or a stale
  swapchain presents nothing; the frame is counted as skipped (so it
  cannot inflate the frame-time summary), the simulation keeps stepping,
  and the target is rebuilt at the size the app knows. A run that stops
  presenting altogether for five seconds ends by saying it is wedged,
  rather than spinning forever.

## Frame scheduling and presentation

- `update` runs *after* the event phase, so a redraw requested in
  iteration N arrives in N+1: the render lags the step phase by one
  iteration and draws with the alpha stored then. This is harmless: alpha is a
  hint, and an OS repaint with no intervening update correctly re-renders
  at the same alpha.
- `WindowApp::event` receives no loop control, so a close request cannot
  exit the loop where it arrives. It is latched and acted on in `update`.

## Removability

The `window` feature enables presentation. Disable it for offscreen use.
The resulting binary still needs the Vulkan runtime and rejects requests for
a window. It produces the same digest as the default build in headless mode.

```sh
cargo run -p renew-sample-hello-triangle --no-default-features -- --headless --frames 600
```

## Tests

Run `cargo test -p renew-sample-hello-triangle --test headless_frame` to
check the offscreen output. Set `RENEW_FRAME_STRICT=1` to require a device.

| File | What it proves |
|---|---|
| `tests/headless_frame.rs` | The readback holds the colour the world computed for the last tick; one more step is a different image; the triangle covers the middle and one tick drawn twice is the same bytes. |
| `tests/cli_determinism.rs` | Three separate processes print one digest line; a different frame count or seed prints a different one; four seeds each reproduce themselves and none of them hash alike; the stats file agrees with the line. |
| `tests/zero_alloc.rs` | The steady-state frame path performs no heap allocation, and neither does the title readout. |

The unit tests beside the source drive the window callbacks directly
(`event`, `update`, `surface_lost`, the draw and stall verdicts) with no
window at all. Only `ready` needs one, because it borrows a live OS
window. `surface_lost` is driven here of necessity: no desktop platform
emits a suspend, so this suite is the only place the gap between one
surface epoch and the next is exercised at all. The
readout's text is a pure function of two numbers, so it is tested
directly at both ends of the range: a frame too fast for the clock to
resolve, and one of `u64::MAX` nanoseconds.

## iOS

The same shape as Android, with a doorway that never returns.
`src/ios.rs` is entered from `main` when the run wants a window, and
hands to the event loop, which enters `UIApplicationMain` and owns the
process from then on. A run that asked for `--headless` takes the
command line instead: `simctl spawn` executes this binary directly, and
a windowed loop with no application around it traps.

**No Xcode project.** An iOS application is a directory: an executable
plus an `Info.plist` naming it, which [the bundle script](../../tools/ios-app-bundle.sh)
assembles. A *device* build would differ, because installing on
hardware needs signing and provisioning, and this sample does not do one.

```
bash tools/ios-app-bundle.sh renew-sample-hello-triangle hello_triangle com.renewengine.hellotriangle target/ios-present
xcrun simctl install booted target/ios-present/hello_triangle.app
runtime="$PWD/target/ios-present-runtime"
mkdir -p "$runtime"
cp third_party/moltenvk/ios-arm64_x86_64-simulator/libMoltenVK.dylib "$runtime/libvulkan.dylib"
SIMCTL_CHILD_DYLD_LIBRARY_PATH="$runtime" xcrun simctl launch booted com.renewengine.hellotriangle
```

Use macOS with a booted simulator and the `aarch64-apple-ios-sim` target.
The [simulator runtime](../../third_party/moltenvk/README.md) translates
Vulkan calls to Metal. The [presentation check](../../tools/ci/ios-present.sh)
loads that library as `libvulkan.dylib` through the simulator environment.
A simulator build needs no signing identity.

On high-density screens, check that the swapchain covers the full window.
Using logical dimensions for a physical surface can leave the image
against one edge.

## Android

The library builds a `cdylib` for Android. [The Android entry point](src/android.rs) defines
the `android_main` the activity looks up by name, wraps the sample in a
logging adapter, and sends every line the desktop prints to a log in
internal storage, ending with the same verdict the desktop prints.

What the triangle proves there is not the triangle: it is that the
renderer survives a platform that takes windows away. Backgrounding
closes the surface epoch, and the sample drops its pipeline, surface,
window handles and frame loop before the callback returns (the seam
verifies the release), while the device, the expensive half, survives
to serve the next epoch. Coming back rebuilds only what belonged to the
old surface.

Build a debug APK from the workspace root with both Android targets installed.

```sh
cargo ndk -t arm64-v8a -t x86_64 -o samples/hello_triangle/android/app/src/main/jniLibs build -p renew-sample-hello-triangle --release
samples/hello_triangle/android/gradlew -p samples/hello_triangle/android assembleDebug
```

`cargo-ndk` needs `ANDROID_NDK_HOME` pointing at an r28+ NDK; Gradle
needs `JAVA_HOME` and `ANDROID_HOME`. The artifact lands under
`samples/hello_triangle/android/app/build/outputs/apk/debug/` debug-signed, and the log is at
`adb shell run-as com.renewengine.hellotriangle cat files/hello_triangle.log`.

**The activity is orientation-locked on purpose.** A surface whose
panel is rotated reports a transform the swapchain declares and no
renderer folds yet, so unlocked rotation would present the scene
sideways. The window target reports that transform now
(`WindowTarget::transform`) and the fault layer can fake one, so the
fold is buildable and testable; it is not built yet. The lock
narrows when a rotation can appear; it does not promise none can, since
a panel whose natural orientation is the other one reports a quarter
turn even under a lock. That is precisely why the transform is reported
rather than assumed.
