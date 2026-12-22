# hello-engine

This example drives the [fixed-timestep frame loop](../crates/frame/README.md)
with a repeating sequence of synthetic frame times. It needs no clock,
window, graphics device or assets. Run it from the [workspace root](../README.md).

```sh
cargo run -p hello-engine
cargo test -p hello-engine
```

The 0.3.0 binary prints the following tally.

```text
hello-engine 0.3.0
fixed timestep: 16666667 ns
frames simulated: 60
time submitted: 1245000015 ns
ticks executed: 74
time pending: 11666657 ns
```

The [driver](src/main.rs) repeats four frame durations 15 times. Each call to
`FrameLoop::begin_frame` receives the accumulated timestamp. A long frame
can schedule several ticks, while a short one can leave time for the next
frame. Here, 74 whole ticks plus 11,666,657 pending nanoseconds account for
all the submitted time.

The program accepts no arguments. A flag, including `--help`, prints usage
on stderr and exits with code 2. To vary the input or frame count, try
[input echo](../samples/input_echo/README.md) or [hello triangle](../samples/hello_triangle/README.md).
