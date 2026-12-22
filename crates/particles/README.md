# renew-particles

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/particles) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Presentation-side visual effects: particle emitters built from modules,
ribbons and trails, effects as saveable data, and the renderer that
draws them. The manifest in `Cargo.toml` is authoritative for maturity,
dependencies and core status.

Two things live here. The **effects system** is the general one: use it
for anything a game shows. The **seeded pool** underneath it is the
crate's original, much narrower type, kept because its arithmetic is
bit-identical on every platform; it is described at the end.

Units are metres, seconds and radians; +Y is up; colours are linear RGBA
with straight alpha. A spawn shape's own axis is its local +Y.

## The effects system

An `Effect` is plain data: a list of `EmitterDesc` and ribbons on one
timeline. Every numeric parameter is a `MinMaxCurve` or `MinMaxGradient`
from the curve crate — a constant, a random range, a curve, or a random
blend of two curves — so effects are authored with the same curves as
the rest of the engine (`value` holds a few shorthands).

What an emitter description holds:

- **Spawning** — rate over time, rate over distance moved, bursts with
  count ranges, cycles, intervals and probability; duration, looping,
  start delay, prewarm. Particles due in one step are spread along the
  emitter's path and across the step, so a fast emitter leaves an even
  stream rather than clumps. Prewarm happens on the first update that
  finds the emitter within its cull distance (so an effect placed out of
  range is full when the viewer arrives) and simulates only the end of a
  cycle — the longest life plus a margin — in at most 240 steps.
- **Shapes** — point, sphere and hemisphere (shell to full volume), cone
  (from a disc or a point, optionally through its length), box (volume
  or faces), circle and ring with an arc, line, and caller-supplied
  surface points with normals.
- **Birth values** — lifetime, speed, direction spread and randomising,
  size (square or per-axis), rotation, spin, colour (including a random
  pick from a palette), inherited emitter velocity.
- **Over lifetime** — colour gradient, alpha, size (uniform and
  per-axis), added velocity per axis, speed multiplier, spin.
- **By speed** — colour and size driven by how fast the particle moves.
- **Forces** — gravity scale, constant acceleration, linear and
  size-dependent drag, radial and orbital acceleration, vortices,
  curl-noise turbulence, attractors (with a kill radius), wind from the
  environment, a speed limit.
- **Collision** — planes, spheres, boxes and a ground-height callback
  (with an optional normal callback); bounce, dampen, lifetime loss,
  kill, minimum-speed kill. Each step's motion is traced against
  spheres and boxes, so a fast particle does not pass through a thin
  solid, including one that starts the step touching it. A particle
  approaching a surface no faster than its own weight (gravity at its
  own scale, plus the constant acceleration) pressing into that surface
  adds in a step is resting: it is held on the surface without being
  charged a hit, and slides with friction applied per second rather
  than per frame. Weight does not press into a wall or a ceiling, so a
  slow hit there is a hit. A killed particle is retired in the update
  that killed it.
- **Sub-emitters** — on birth, death or collision, another emitter of
  the same effect spawns at the particle, optionally taking its
  velocity and colour. Triggers are handed on after every sub-step of
  a long update, so a hitch neither drops a chain nor fires it all at
  the frame's end.
- **Trails** — a ribbon per particle, which can die with it or stay and
  fade; or one ribbon joined through all of the emitter's particles. A
  trail left behind is drawn, counts toward the emitter's bounds and
  keeps its instance alive until it has faded. A ribbon's or trail's
  tail retires continuously rather than a whole segment at a time, by
  age and, when its points are all in use, by count.
- **Drawing** — camera-facing, velocity-stretched, horizontal, vertical
  or fixed-facing quads, or instanced meshes; flipbook animation over
  lifetime, at a frame rate, from a random start frame, cross-faded;
  sorting by distance or age; alpha, additive or premultiplied; soft
  fade against scene depth; sun and ambient shading.
- **Space and culling** — world or local simulation, a wrap volume that
  keeps rain or snow at constant density around a moving camera,
  distance culling and spawn-rate level of detail.

Running it:

- `EffectInstance` plays one effect: `update(dt, &Environment)`,
  `set_transform` / `teleport`, `play` / `pause` / `stop`, `set_looping`,
  `set_emission_scale` and `set_tint` for tying an effect to gameplay
  (slip, surface colour), `set_scale` to reuse one effect at several
  sizes, `set_time_scale` for slow motion. `Environment` is what only the caller knows:
  gravity, wind (uniform or a field), ground height, solids, attractors
  and where the viewer is.
- `EffectPlayer` pools instances: register effects, `spawn` by id as a
  one-shot (released automatically when nothing is left) or a loop,
  `stop`, `release`. Released instances are reused.
- `EmitterInstance` is one emitter, usable on its own, and exposes its
  particles as parallel slices (`positions`, `sizes`, `colors`, ...) for
  a caller with its own drawing.
- `Ribbon` is a standalone strip laid behind a moving point — a tyre
  mark, a blade swing, a light streak: a live head, points laid by
  distance, a width curve, colour along length and over age, stretched
  or world-locked tiled mapping, camera-facing or lying against a
  surface normal, smoothed corners, a bright core, strip breaks.
  `RibbonPool` hands a fixed set out and lets released ones fade.
- `Effect::to_bytes` / `from_bytes` save and load an effect. The reader
  checks every length, tag and number (finite, and no larger than
  `MAX_MAGNITUDE` in magnitude), rebuilds every curve and refuses one
  whose resolved keys or tangents are not finite, and refuses an effect
  whose instance would allocate past `EffectLimits` (emitters, ribbons,
  summed particle capacity, points per ribbon or trail, and bytes per
  instance as `Effect::instance_bytes` counts them) or whose emitters
  list more colliders, vortices, attractors, bursts or sub-emitter links
  than it allows (each is walked every step); `from_bytes_with` takes
  other ceilings. Tangents a curve recomputes for itself (automatic,
  linear and clamped keys) are only required to be finite, so whatever
  loads saves to bytes that load again; `Effect::validate` tells a tool
  before it saves whether an effect built in code would load.
- `library` holds ready effects — smoke puff, dust kick-up, sparks,
  fire, snowfall, rain, confetti, exhaust flame, water splash, tyre
  smoke with a skid mark, debris, fireworks, a skid-mark and a
  light-streak ribbon — and the procedural atlas they sample.

### Contract

- **Replayable.** An instance is seeded; the same effect, seed and
  sequence of calls produce the same particles bit for bit on the same
  build and platform. Spawning uses trigonometry, so unlike the seeded
  pool below this is not promised identical *across* platforms. Nothing
  here is simulation state: data flows from the game into effects and
  out to pixels, never back.
- **Total.** Every public entry point accepts any number. A `dt` that
  is not finite or is negative counts as zero; one longer than
  `MAX_STEP` (0.1 s) is simulated in up to `MAX_SUBSTEPS` (16) equal
  sub-steps, so a stall neither tunnels collision nor fills a pool with
  particles that are already dead. A pose or tint that is not finite is
  ignored (a ribbon ignores a push to a position that is not finite; a
  player refuses to spawn at one and reads a broken rotation as the
  identity); description numbers the step divides by or treats as rates
  (drags, wind, collision response, burst intervals, fractions) are
  brought into range when the description is compiled. A particle
  whose position or velocity stops being finite (a NaN from a wind
  field) is dropped without triggering anything.
- **No allocation in steady state.** Pools, trail rings, ribbon points
  and packing buffers are allocated when built and reused; stepping,
  respawning pooled instances and packing a frame allocate nothing
  (held by a counting-allocator test). An emitter at capacity drops new
  particles.
- **Budget.** Fifty thousand live particles with gravity, drag,
  curl-noise turbulence and colour and size curves, sorted back to
  front: about 2 ms to simulate and 1 ms to sort and pack per frame at
  best on the development machine (release build); the mean over a run
  was 3 to 4 ms and 2.5 to 4 ms while the machine was busy with other
  work. `tests/effects.rs` holds the measurement
  (`--release -- --ignored --nocapture`).

### Drawing

`Packer` (always available, no device) turns instances into flat
records: it culls emitters by distance and against the view, sorts,
resolves flipbook frames, tessellates ribbons and trails, and writes
96-byte quad, 128-byte ribbon-segment and 80-byte mesh-instance records
plus a 208-byte view block. The layouts are documented in `src/pack.rs`
for anyone drawing them with their own pipeline.

Two renderers draw those records (feature `render`), sharing the same
shaders:

- `EffectDrawer` speaks the rendering crate's general frame path and
  yields `Draw`s: mesh particles for a depth-writing pass, then ribbons
  and quads for a transparent one, plus the frame's buffer writes. This
  is the one a scene renderer hosts — its extension point takes exactly
  these draws — and it handles several views per frame. Depth is none,
  tested, or tested and sampled for soft particles (the pass attaches
  the scene depth read-only); `set_scene_depth` binds the depth image
  later or again, as when a target is resized.
- `EffectRenderer` speaks the older item path and yields `Item`s through
  `for_each_item` — ribbons, then meshes, then quads — for a pass the
  caller composes after the opaque world. Its soft mode samples a depth
  image rendered earlier in the frame, in a pass that then carries no
  depth attachment (the shader does the test).

Atlases are straight-alpha RGBA8. All three blends go through one
premultiplied pipeline, so quads of different blends in one layer need
no pipeline switch. In `Premultiplied` mode the texel is taken as
premultiplied and the instance colour as straight: its alpha scales the
whole contribution, so an alpha fade fades the light added too.
`PackLimits` are per frame: every view of a frame shares the same
streams, and a batch that does not fit is cut to what does. Whenever a
buffer is full, the records that would draw first — under distance
sorting, the farthest — are the ones dropped: within an emitter its
farthest particles, and across a player's instances the farthest
instances (`add_player` then packs nearest first and puts the instances
back in far-to-near order). `ViewParams::target_size` is the whole target's
size even for a view that fills part of it: it is what scene depth is
sampled over.

Shaders are in `shaders/`, with the compile commands in its README.

### What is not there

- No per-particle lights, no shadows cast or received, no distortion or
  refraction, no GPU simulation.
- Mesh particles are not sorted against each other without the pass's
  depth, and are not soft.
- No rotation by speed, no per-axis speed limit, no custom
  per-particle data streams.
- Quads are sorted within an emitter, and a player's instances are
  packed far to near; emitters of one instance, and anything added by
  hand, draw in the order given. Quads and ribbons are separate
  batches, so they are not sorted against each other.
- A trail left behind by a dead particle keeps the colour the particle
  died with; an emitter keeps at most as many such trails as it has
  particles (1024 at most), the oldest giving way.
- This crate does not depend on the scene renderer, so the few lines
  that forward `EffectDrawer`'s draws into its extension point live
  with the caller.
- Effects are saved as binary only; there is no text form. The format
  is positional under one version number: a future field means a new
  version and a reader for the old one.
- An effect's own colliders are in world space and do not travel with
  the instance; moving solids come through `Environment::colliders`.
- Over-lifetime and by-speed curves are baked into 255-segment tables:
  a curve feature narrower than about 1/255 of the range (a 4 ms flash
  on a one-second particle) is smoothed.

## The seeded pool

`ParticleSystem` and its companions predate the effects system and keep
working unchanged.

- `EffectDesc` / `VelocityCone` — what an effect is, as pure data a
  generic pool interprets, including — for an effect that turns — a
  birth angle and a spin, in turns. Authored in code in v0; a file
  format is a deliberate later step carrying its own validation
  obligations.
- `ParticleSystem` — the pool: `burst` spawns (saturating at capacity),
  `step` advances at the fixed cadence, `write_instances` packs live
  particles into 48-byte records with the count and the bytes derived
  from one walk so they cannot disagree.
- `burst_along` is `burst` with the cone pointed somewhere other than
  the effect's own axis. An effect says *how* matter leaves a surface
  and is authored once; only the caller knows *which* surface, and for
  anything knocked off a face that changes with every burst. `burst` is
  `burst_along` on the effect's axis, held to that by test.
- `burst_in` is the general burst: a `Shape` — a point, a segment or a
  box — and an axis. The draw count is pinned per variant, a point
  drawing nothing, a segment one unit, a box three in x, y, z order,
  in front of the cone's draws; so `burst` and `burst_along` are
  `burst_in` at a point, bit for bit, and the committed hash stood
  when the shapes arrived.
- `Emitter` — spawn at a rate: `advance(dt)` says how many particles
  fall due this step and carries the fraction, never drifting from
  `rate · elapsed` by more than one. It lives outside the pool and
  draws nothing, so several may feed one pool and adding one moves no
  hash.
- `particles()` — the live pool, particle by particle, in the order
  `write_instances` packs: a `Particle` (centre, velocity, size, colour,
  progress, rotation) per entry, exact-size so a caller can size a
  batch before pushing, allocating nothing. The same arrays read by the
  same progress and the same lerps as the packer, held slot by slot by
  test.

### Contract of the pool

- **Nothing here is simulation state.** No particle value is digested
  and no simulation system reads one back; the flow is one-way, from
  digested observables into the seed and bursts, out to pixels. Floats
  are the medium because nothing flows back.
- **Reproducible anyway.** Same effect, seed, bursts and step count →
  same bytes: a repeated-run test proves it on one machine, and a
  committed hash asserted by the ordinary suite proves it on every
  platform the engine builds for. The update restricts itself to IEEE
  correctly-rounded operations — add, subtract, multiply, divide, min,
  max, square root; no transcendental function runs per particle, which
  is why the cone takes a jitter radius rather than an angle and drag
  is a per-step factor rather than a per-second power. Aiming a burst
  does not touch this: the jitter is drawn before the axis is used, so
  which axis arrives cannot change how many values the generator gives
  out; a shape adds a fixed count per variant, stated on the type, in
  front of the cone's draws, and an emitter draws nothing. An effect
  whose angle and spin ranges are both `(0.0, 0.0)` draws nothing for
  them, so every effect authored before those fields existed replays
  the same bytes.
- **All allocation happens at construction** — `burst`, `step`,
  `write_instances` and the `particles()` walk, each gate-tested from
  its own first commit; a burst past capacity saturates.

### The pool's renderer, behind the `render` feature

`ParticleRenderer` draws what the pool packed: camera-facing quads
through a billboard pipeline, the camera and its right/up basis pushed
per draw, depth tested without writing so particles respect the world
and leave no footprint for each other. `CameraPush` packs the
ninety-six bytes; `ParticleBlend` chooses additive (light that
accumulates — order-independent, the recommended mode where sorting has
not been paid for) or premultiplied alpha (media that occlude, accepted
unsorted in v0). The atlas bytes are premultiplied RGBA8 — the same
caller obligation every blending path in this engine carries. One
renderer owns one per-frame buffer and yields one item per frame, which
is the rendering crate's contract for per-frame bytes. The feature
exists so a consumer that only steps pools never compiles a graphics
API — the pure half stays device-free.

### Drawing the pool through a 2D sprite batch

A consumer with its own atlas and its own draw order — a sprite batch
rather than the billboard pipeline — reads the pool through
`particles()` and pushes one of its own sprites per entry. `position`
is the particle's centre, so a square sprite of side `size` sits at
`(x - size / 2, y - size / 2)` with `.size(size, size)`, where `x` and
`y` are the first two components of `position`; the third component
and the sign of the pool's axes are the effect's own — an effect drawn
on a canvas whose y grows downward is authored with its gravity along
`+y`, or the caller maps the axes. `color` is premultiplied and goes
straight into a premultiplied tint (`.tint(color)`); whether a tint can
add light without occluding is the sprite renderer's contract to state,
not this crate's. The source rectangle is the caller's, chosen from its
own atlas (by `progress`, if a flip-book by age is wanted), because
`EffectDesc::tile` is the billboard atlas's and is not carried here;
multiplies alpha in gets fringes. `rotation` is the particle's angle in
turns, the unit the sprite renderer's own turn takes, so it goes
straight into a sprite's rotation. `velocity` is exposed so a sprite
can be aligned or stretched along its motion; the view costs a walk
over the same arrays the packer walks and writes nothing.

### What the pool deliberately is not

No tile ranges:
each lands with the first consumer that needs it, because surface built
ahead of use is the pattern this repository's own register warns about.
Through the view a particle's `rotation` is the pool's, in turns; a flip
and the 2D placement stay the caller's. The billboard record carries no
rotation — a spinning billboard lands with a 3D consumer that needs
one.
No sorting: additive blending is order-independent by
arithmetic, and the alpha mode documents its unsorted artifact where
the choice is made.

## Using renew-particles 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-particles = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-particles --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
