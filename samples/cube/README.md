# renew-sample-cube

[Samples](../README.md) · [Simulation](world/README.md) · [Manifest](Cargo.toml)

Run a scripted walk through a closed voxel arena. Jump, break and place
blocks, then inspect the final grid as text or JSON. Optional features add
[offscreen rendering](#drawing-it) and [keyboard and mouse controls](#playing-it).

Run the 0.3.0 sample from the workspace root.

```sh
cargo run -p renew-sample-cube --bin cube -- --script build --ticks 900 --json
```

## Running it

The examples below use `cube` for the compiled binary.

```sh
cube                                    # the stand script, 600 ticks
cube --script patrol --ticks 2000       # walk a loop around the arena
cube --script build --ticks 900         # walk, jump, dig and place
cube --script stand --ticks 100 --show  # draw what it left behind
cube --script build --ticks 900 --json  # the same answer, for a machine
```

To use the [workspace CLI](../../tools/cli/README.md), run
`cargo run -p renew-cli --bin renew -- run cube -- --help` and replace
`--help` with the arguments above.

Every run prints one line last:

```console
$ cube --script build --ticks 900
cube script=build source=script ticks=900 digest=0xce632722e5698fa1 solids=5020 broken=2 placed=10 grounded=false
```

Two runs of the same script and tick count print identical lines, in
one process and in separate ones. The binary exists to show this.
The world is a pure function and its own tests assert its digest,
which proves it reproduces on **one** machine; the obligation is
across machines, and comparing this line is how that gets checked.
The digest covers everything that can change future behaviour, the
terrain included: a world whose blocks differ plays differently from
the next tick on.

`--json` prints the same report as one document instead, carrying a
`schema_version` from its first release so a consumer can tell a shape it
understands from one it does not. Version 2 added `source`: a scripted run
is a pure function of its inputs and a played one is driven by a person
against a wall clock, so their digests are not comparable, and
comparing digests is a job for machines.

```console
$ cube --script build --ticks 900 --json
{"schema_version":2,"sample":"cube","script":"build","source":"script","ticks":900,"digest":"0xce632722e5698fa1","solids":5020,"broken":2,"placed":10,"grounded":false}
```

`--show` draws a plan and an elevation, each sliced through the cell
the player is standing in and labelled with where it cut:

```console
$ cube --script stand --ticks 100 --show
elevation, looking along z, at z=0
  11 #########################################
  10 #.......................................#
   9 #.......................................#
   8 #.......................................#
   7 #.......................................#
   6 #.......................................#
   5 #.......................................#
   4 #.......................................#
   3 #.......................................#
   2 #.....................#####.............#
   1 #...................@.#####.............#
   0 #########################################
     x from -20, y up the side
cube script=stand source=script ticks=100 digest=0x1d07e6e9840ed836 solids=5012 broken=0 placed=0 grounded=true
```

Both views are the whole grid rather than a window onto it, so two
runs can be read column for column. `@` is the player, `#` a solid
block, `.` air; height increases upward in the elevation, because a
picture drawn the other way is still a correct slice and an
unreadable one. The pictures come before the summary line: a reader
scanning a terminal wants the summary nearest the prompt.

With `--json`, the driver accepts `--show` and suppresses the pictures
to keep the output a single JSON document. The default build draws
text. The `render` feature adds a renderer and the `window` feature
enables interactive play.

## The arena

Forty-one cells across, twelve high and forty-one deep (x and z from
−20 to 20, y from 0 to 11), and it is a **closed box, solid on every
face**.

That is not decoration. Outside the grid is neither solid nor air:
the grid answers "I do not know" past its edge rather than guessing,
so a player who leaves it falls forever with nothing to land on. The
shell refuses to be turned back into air, and the boundary it refuses
is the boundary in all three axes, so there is no direction left to
leave by. Weaker enclosures were tried first and are recorded in
[`world/README.md`](world/README.md) beside the rule itself.

Drawing the world is what exposed the problem. The first picture of it
showed the player twenty-five blocks below a floor at y = 0 after a
four-hundred-tick run: the building script had dug through the floor
and spent most of its run outside the world, and its digest described
a fall. Every test passed, because they all asked whether the run
reproduced rather than whether it made sense. [`tests/view.rs`](tests/view.rs) now runs
every script at six lengths and asserts the player is still inside the
grid, which is the assertion that was missing.

Closing the box also made the floor unbreakable, which turned
the digging script into a script that reaches for the shell and is
refused. So the arena has a mound (x 2 to 6, y 1 to 2, z −2 to 2)
sitting in front of the start along the direction the player looks,
and a test keeps it there.

During a scripted run the player looks down and forward throughout.
Walking determines which blocks the script can reach. That is why `build` edits less than its button presses suggest.
Over nine hundred ticks it breaks two blocks and places ten, all
within the first four hundred and fifty; after that it has walked into
a corner where the only thing in reach is shell. It also ends most
runs with `grounded=false`, which is a jump in progress rather than a
fall: a jump clears about five blocks, and the script presses jump
every seventeenth tick.

## Meshing the world

`mesh::faces` turns the grid into the block faces a renderer would draw:
one quad per solid cell face whose neighbour is air. It is pure, it holds
no renderer, and it runs on a machine with no GPU -- the same position
the platformer's `scene` module occupies, for the same reason.

**The rule is "the neighbour is air *inside* the grid", not "the neighbour
is not solid".** Those sound identical and differ by more than half the
mesh.

`Grid::is_solid` answers `false` for cells outside the grid, on purpose:
a player who walks out of the world should fall, so the void is not
something to stand on. But a mesher written against that answer emits a
face wherever the neighbour is not solid -- including every cell of the
surrounding void -- so it also emits the box's entire **outer skin**. The
faces are all behind the walls, so the picture from inside looks perfectly
correct while the mesh is twice the size it should be, and the pipeline
culls nothing, so those backfaces rasterize rather than being free.

`Grid::get` answers with three cases where `is_solid` answers with two,
and the third is the one that matters: `None` means outside. Meshing
against `get` makes the distinction structural instead of something a
reader has to remember.

**The budget, computed before the mesher was written:**

| | |
|---|---|
| Solid cells | 41x12x41 shell minus its 39x10x39 interior, plus a 5x2x5 mound = **5012** |
| Cavity skin | 2(39x39) + 4(39x10) = **4602** |
| Mound | +65 exposed, -25 floor faces it covers |
| **Visible faces** | **4642** |
| Outer skin, if the rule is wrong | **5330** more, for **9972** total |

Both numbers are asserted. Swapping the emission rule to the naive one
makes the arena mesh to exactly 9972, which is how the test knows it is
testing something: the figures were derived from the arena's dimensions
first, so a mesher that agreed with itself rather than with the arithmetic
would fail.

Faces are shaded by direction -- brightest up, dimmest down, the two
horizontal axes distinguished. No light shades a face by which way it
points (the sun casts shadows and does nothing else), so a world drawn
in one colour per block type reads as a single silhouette with an
outline; varying the colour by which way a face points is the cheapest
thing that makes an edge visible, and it is free at runtime because the
colour is baked into the vertex. A block type with no colour of its own
comes out magenta rather than a plausible grey.

Corners are wound counter-clockwise seen from outside, on every face, and
a test says so -- even though the pipeline culls nothing today and a
reversed quad draws identically. That is exactly why: the mistake is
invisible until culling is switched on, and then half the world disappears
with no recent change to blame.

## Writing the picture out

[`renew_png::encode`](../../crates/png/README.md) turns RGBA bytes into a PNG. A PNG is
four chunks, two checksums and a deflate stream -- and deflate's *fixed*
Huffman tables are published constants, so a compressor good enough for
pictures of geometry needs no tables of its own.

It matches against three candidates: the pixel to the left, the pixel
above, and the byte before. Those are what a rendered picture is made of.
A 256x256 flat image comes out at about **two kilobytes** against 256 KiB
raw. Data with no such structure comes out slightly *larger* than raw,
because fixed Huffman spends nine bits on half the byte values, a
reasonable trade for an encoder meant for renders rather than photographs.

That matters because these pictures are committed: an uncompressed render
would add a quarter of a megabyte to the repository's history every time
it changed.

**How it is checked, and why that is not a formality.** The tests assert
the layout against the format and pin the length and distance symbol
tables to the published ones. But a deflate stream packs everything
low-bit-first *except* Huffman codes, and a file that gets that backwards
decodes into plausible garbage rather than failing -- so the output is
also handed to an independent decoder across flat, banded, striped and
incompressible images, each checked for exact pixels.

**It caught a real defect.** The length-symbol arithmetic was off by one,
so every match of eleven bytes or more encoded as the wrong symbol. The
file was still small, still structurally a PNG, still had a valid header,
and every test in the crate passed. Only a decoder refused it.

## The picture is compared with a committed reference

Everything above asks structural questions about a render: is it a PNG,
is it the right size, did more than one colour appear. Those catch a
projection that stopped projecting and nothing finer. A change that
moved every block three pixels, or lost a shadow, or swapped two atlas
tiles would have passed all of them.

[`tests/golden.rs`](tests/golden.rs) compares the frame **byte for byte** against a
committed image, on one pinned software-rasterizer lane and nowhere
else -- a real GPU and a software rasterizer disagree legitimately, and
a golden that flakes is worse than no golden. Two checkpoints: the arena
as it is built, and the same arena four hundred ticks into the building
script, by which point blocks have been broken and placed. A separate
test asserts those two are different pictures, because two goldens of
the same frame look like coverage and are not.

The comparison is exact rather than tolerant, and that was decided
before the first image was recorded. This frame has no blending --
opaque geometry resolved by a depth test, one unfiltered shadow tap, no
multisampling -- so no stage in it depends on the order fragments
arrive, which is the thing that forces a tolerance elsewhere in this
repository.

**A golden can never enter the tree through a passing run.** When the
committed image is missing the test writes `*.candidate.rgba` and a
viewable `.ppm` beside it, records what drew them in a provenance
sidecar, and fails. Someone looks at the picture and renames it. The
refresh ritual is the same path run on purpose: delete the committed
image, re-render on the pinned lane, inspect, commit.

## Playing it

The commands beginning with `renew` use the [CLI](../../tools/cli/README.md).
From the workspace root you can replace `renew` with
`cargo run -p renew-cli --bin renew --`. Both render modes require Vulkan 1.3.

![From the player's eyes, mid-build: the crosshair centred on a lit floor tile about to be dug, a placed reddish-brown block in the foreground, the flagstone floor running to the arena wall](playing.png)

The picture is a still from the build script, at the tick where the
player's aim rests on the block the next tick digs, which is why that
tile is lit:

```
renew --features render run cube -- --script build --ticks 230 --view player --render playing.png
```

A crosshair marks where you are pointing, and the block you are aiming at
is lit. Both are needed and neither replaces the other: the highlight says
*which block*, and says nothing at all when nothing is in reach, which is
most of the time in an open room, and exactly when you are trying to line
a shot up. The crosshair is where the aim ray goes whether or not it hits
anything.

```
renew --features window run cube -- --window
cargo run -p renew-sample-cube --features window --bin cube -- --window
```

| | |
|---|---|
| **W A S D** | walk, relative to where you are looking |
| **arrow keys** | turn left and right, look up and down |
| **space** | jump |
| **enter** *or* **left click** | break the block you are looking at, which is lit while you aim at it |
| **tab** *or* **right click** | place one against it |
| **mouse** | look around |
| **escape** | stop |

**Walking is camera-relative, in eight directions.** The world takes
whole steps on its own axes, clamped to -1, 0 or +1, so the driver
rotates the key you pressed into a world direction and rounds it to the
nearest step the world can express. Press forward while facing north-east
and you walk north-east. It is steppy: a smoother walk needs a
fixed-point vector in the world's own vocabulary, which is a change to the
simulation rather than to the driver.

**Every one of the eight directions is the same speed.** Scaling each
axis by the walk speed independently would make a diagonal `sqrt(2)` times
faster (about forty per cent), so both axes are scaled by `1/sqrt(2)`
when both are moving. The world does this rather than the driver, because
it is the world that decides what a step covers.

**Turning is fixed point, and that is not fussiness.** Yaw and pitch feed
`Angle::sin_cos`, which is fixed point and identical on every platform,
and the result reaches the world as a direction. A float here would make
the world's digest depend on the platform's maths library, and the world's
whole claim is that it depends on nothing but its inputs. A turn and its
opposite return the view *exactly* where it began, which a test asserts
and a float would lose without notice.

**The digest line says `source=window`.** A played run is driven by a
person against a wall clock; a scripted one is a pure function of its
inputs. Their digests are not comparable, and a line that did not say
which it was would invite exactly that comparison.

**The block you are aiming at is lit.** Without it the game is played
blind: every block is made of the same stone, so you could not tell which one the
next keypress would break until it was already gone. The colour lives in
the vertices, so moving the aim rebuilds the geometry -- which happens
when the aim crosses from one block to another, not every time you turn.

**A named script can drive it instead of you.** `--window --script
build` watches the world build itself, with the camera on the player's
head; `--script` alone with no window runs the same script headless and
prints its digest. `stand` is idle, so it is both the default and the
way to say "no script, I am playing", and watching needs no flag of its
own.

**Look with the mouse, or with the arrows.** The cursor is held inside
the window so a turn does not stop when the pointer reaches the edge of
the screen. Where a platform will not hold it (cursor confinement is one
of the places the three desktops differ), the mouse does not turn the
view, the arrows still do, and nothing is lost.

**Escape stops the game, and the window takes the cursor with it.** Tab
away and the cursor is freed too, by the same event that drops whatever
keys were held.

**The mouse's float never reaches the world.** Deltas arrive as `f64`;
they are scaled into hundredths of a degree, accumulated in an integer,
and only whole degrees are handed to the angle. The remainder stays for
the next movement, so a slow drag turns the view rather than rounding
away to nothing, and a played run's digest stays a function of its
inputs rather than of the platform's floating-point behaviour.

**Pitch stops short of vertical.** At exactly straight up the look
direction is parallel to world up, the camera basis has no unique answer,
and the picture would roll on its own axis for no input.

**The geometry is uploaded once and redrawn from every angle.** Turning
does not rebuild it -- that is what putting the camera matrix on the GPU
bought. Only breaking or placing a block does.

### Dust when a block breaks

![From the player's eyes, thirty ticks into the build script: a freshly dug hole in the arena floor with a puff of stone-grey dust rising out of it, the placed reddish-brown block at the lower right](digging.png)

The still is from the build script three ticks after its second dig, so
the burst is young enough to still be climbing out of the hole:

```
renew --features render run cube -- --script build --ticks 30 --view player --render digging.png
```

Breaking a block throws a one-shot burst of dust, coloured from the
stone palette and blended as media rather than light: overlapping quads
converge to the stone's own colour instead of summing toward a white
orb. The dust falls gently, on purpose: a plume has to climb out of a
one-unit hole before its lifetime ends, and an early, earth-weighted
tuning never cleared the rim: every burst died inside the hole its
block left, where nobody sees it.

The world never learns any of this happened. The driver watches the
aimed cell before each step and the broken-block count after it; when
the count rises, the pool bursts at the watched cell. The pool reads
the world and never writes it, so the digest of a watched run is
bit-identical to an unwatched one, and a test compares the two.
The still's dust comes from the very run its report counts: one world,
watched from outside. The window runs the same watch on its own play,
so a windowed dig bursts the same way: a test breaks a block through
the keys and finds the dust alive.

## Seeing it from inside

![The room in perspective: floor, two walls meeting at a corner, the ceiling above, and the mound standing on the floor](room.png)

A real camera, with a real perspective divide. `--eye` and `--look-at`
place it; `--view player` uses the player's own eyes.

```
renew --features render run cube -- --ticks 1 --eye -8,6,-10 --look-at 4,1.5,0 --render room.png
renew --features render run cube -- --view player --render eyes.png
```

The `--ticks 1` matters for reproducing the picture above: the world is
in it, so the tick count is part of the recipe, and the committed bytes
were drawn at tick one. Without it the default six hundred ticks produce
a subtly different image of the same room.

**`--view player` is not the default, and the reason is the picture it
draws.** The player spawns a step from the mound, so a still from their
eyes is one grey filling the frame. It would pass a check that geometry
drew while showing nothing a reader could compare against the world. The
view from inside is worth having; it is worth asking for, from a
viewpoint that shows something. The picture above is `--eye`/`--look-at`
for exactly that reason.

**The matrix goes to the GPU as a push-constant block.** It rode the
per-instance channel first, when that was the only route a matrix could
take; the engine grew a vertex-stage push-constant range since, built
for this kind of per-draw constant, and the camera moved onto it:
sixty-four bytes recorded into the command stream each draw,
costing no buffer and freeing the instance channel for things that
come in instances.

Either way the transform belongs on the GPU. `gl_Position` carries a real `w`,
so the hardware performs the perspective divide and the clipper handles
geometry behind the eye. Transforming vertices on the way in would mean
**clipping polygons against the near plane in this sample**, because a
triangle crossing `w = 0` cannot be divided at all, and inside a room,
with walls behind you, that is not a corner case. It also means the mesh
never re-uploads when the camera moves.

## What you build looks like something you built

![The arena from outside: a staircase of reddish-brown blocks climbing away from the grey stone mound, plainly placed rather than part of the terrain](built.png)

```
renew --features render run cube -- --script build --ticks 900 --eye -8,6,-10 --look-at 4,1.5,0 --render built.png
```

**A placed block is a different kind from the world's own.** Breaking and
placing is the whole of what this game does, and half of it used to be
invisible: a block put back into a mound of the same stone is
indistinguishable from the mound, so the world knew something had changed
and the player could not see it.

It is a *placed* block rather than a chosen material: there is no
inventory and nothing to choose between. When there is, this becomes one
of several.

**Every digest that places moved, and exactly those.** `stand` places
nothing and its digest is untouched; `build` places ten and its digest is
new. The README's example lines are checked against the binary by a test,
so a digest that moves without the document following it is a failing
build rather than a stale page.

## The blocks have a texture, and it is generated

![The block atlas: two sixteen-texel tiles, one with a narrow joint and one with a wide one](blocks.png)

```
renew --features render run cube -- --atlas blocks.png
```

**An image in the tree would be a dependency with a licence.** It needs
provenance, an entry saying where it came from, and a reason it could not
have been built instead. A function needs a test, and this one has seven.

**What a tile buys that shading cannot.** Faces are already shaded by
which way they point and corners by how enclosed they are, and neither
says anything about a *flat* surface: forty floor blocks in a row share an
orientation and have no enclosed corners between them, so they drew as one
unbroken plane. A tile with a darker joint is what makes the blocks
countable.

Two tiles, not six. An edge looks the same whichever way a face points, so
orientation stays with the shading; the top is separate because a floor is
what a player looks at most, and a wider joint there reads as flagstones
rather than as the same wall laid down.

**The texture multiplies the vertex colour rather than replacing it.** The
colour is where face shading and corner darkening live. A fragment stage
that returned the texel alone would draw an evenly lit world with a
pattern on it, which is flat again.

**The first version speckled each texel, and measuring killed it.** The
reasoning was that a flat tile reads as synthetic. Rendered and compared,
it was worse on both counts that matter: at the size a block is drawn a
sixteen-texel tile is minified, so the speckle became high-frequency noise
competing with the edges it was meant to complement, and the room render
went from 208 kB to 592 kB, because noise is exactly what a deflate stream
cannot compress and these pictures are committed. The tiles are flat
colours with a bevelled joint.

**Coordinates are inset half a texel.** Sampling exactly at a tile's
boundary lets the filter reach into its neighbour, which shows as a
one-pixel fringe of the wrong tile along every block edge, and only at
some distances, so a still can look perfect while the game does not.

**Corners darken where blocks enclose them.** Two walls of the same colour
meeting at an inner corner are indistinguishable from one flat wall.
Face-direction shading cannot help, because it varies between faces that
point *differently* and an inner corner is where two same-facing walls
meet a third. Each corner of each face is dimmed by how many of the three
blocks touching it are solid, which is a property of the geometry rather
than of the surface, so it survives whatever textures arrive later instead
of being replaced by them.

It is baked into the vertices at mesh time, so it costs nothing per frame
and nothing in the vertex format. The two blocks that share an edge with a
corner are the dark case whatever sits diagonally behind them: they close
the corner off between them, and what is behind that cannot be seen from
here.

**Distance fades toward the horizon colour.** Without it a near wall and
a far one are the same grey and the space reads as a paper cut-out: no
per-vertex shading can tell them apart, because they are the same geometry
at different distances. It is computed from clip `w`, not from depth: after a
perspective projection `w` is the distance along the view direction while
depth spends nearly its whole value range within the first few blocks (it
is hyperbolic in distance under either depth convention), so a fade driven
by it saturates almost immediately and turns the whole room to fog. That is
not a hypothetical; it was the first picture.

**The free camera is explicit, never accumulated.** Two points on a
command line, not mouse deltas: a picture that depended on how somebody
moved their hand could not be compared, and these pictures are committed.

## Drawing it

Every world-space picture, and the windowed game itself, is lit by
the arena's sun: a fixed directional light, tilted so every cast
shadow leans the same way. The arena is a closed box, so the one thing
that makes this work is that **the roof does not cast**: the shadow
map is built from the world minus its ceiling layer, and the sun
shines in as though the roof were glass. The walls, the mound and
anything a player builds all cast onto the floor.

The light's box is fitted to the arena's bounding sphere rather than
to its corners, which is not fussiness: a frustum that clips a caster
does not merely lose that shadow, it draws the clip plane itself as a
straight shadow edge across the floor that no geometry explains. A
test walks all eight corners through the light's matrix and fails if
any of them leaves the box. The sun is a constant of those corners, so
the same world always casts the same shadows and these pictures stay
reproducible byte for byte.

The map is a single 2048-texel depth image sampled once per fragment,
with no filtering: clean at block scale, and still stepped where the
light grazes a surface. The size was chosen by comparing pictures
(half of it stepped visibly in `digging.png`), and filtering rather
than a bigger map is what would fix the rest.

![The arena, drawn isometrically: the floor and two inner walls, with the mound at the centre](arena.png)

`cube --render arena.png` draws the world through the 3D renderer and
writes the picture above. The `render` feature builds it in; without the
feature the flag is refused by name rather than ignored, and the game a
player runs carries no graphics crate at all.

```
renew --features render run cube -- --view iso --render arena.png
cargo run -p renew-sample-cube --features render --bin cube -- --view iso --render arena.png
```

Both commands request an isometric still. Use `--view player` to see through
the eyes of the player.

**The isometric view samples the same atlas as the game**, through the
plain mesh pipeline rather than the camera one: its positions are already
clip space, so that pair has no matrix and no distance fade. Two pictures
of one world that disagreed about what the world is made of would be
worse than either alone.

The isometric projection uses a fixed 45 degree turn and 35.264 degree tilt.
The player and free views use a perspective camera.
Every entry of that basis is a square root rather than a sine, which is
not a style choice: `sqrt` is required by IEEE 754 to be correctly
rounded and is therefore identical on every platform, while `sin` and
`cos` are not, and this picture is committed and compared.

**Half the faces are dropped before drawing, and that is the picture.**
The arena is a closed box, so every face the mesher emits points inward.
Drawn from outside, the nearest surface along every ray is the underside
of the near wall, which fills the frame -- a technically correct render
of the world and useless to look at. Nothing culls it, because the
pipeline draws both sides of everything. So the render drops the faces
turned away from the eye, which cuts the near walls off and leaves a view
*into* the room: 2321 quads of the 4642 the world has, exactly half,
since for each pair of opposite directions one faces the viewer.

That split is a fact about where the viewer stands rather than about the
world, which is why it lives in the render and not in the mesher.

**What the picture shows.** The bright diamond is the floor, whose faces
point up and take the brightest shade. The two darker bands are the inner
faces of the east and north walls. The small notch at the centre is the
mound -- its top is the same shade as the floor, because both point up
and nothing lights the scene, so only its two side faces separate it.
That is the limit of flat shading, and what a texture atlas or a
light would change.

## Shape

Two crates. `world/` is the simulation: a fixed-step pure function of
terrain and per-tick intent, with no clock, no file and no randomness;
see [`world/README.md`](world/README.md). This crate is the driver.
It builds the arena, owns the scripts, runs the loop, and owns
everything printed.

The scripts are built in and named rather than read from a file,
because the binary exists to be run identically on three
platforms and compared, and a file is one more thing that can differ
between them.

Everything the binary does (parsing, running, drawing, choosing the
exit code) lives in the library, so it can be driven by a test
without spawning a process; the parts most worth testing are the
refusals, and a spawned process is what makes those hardest to
inspect. `tests/binary.rs` spawns one anyway, because the process
shell, the argument plumbing and the exit codes are only exercised as
a caller meets them.

Exit codes: `0` for a completed run and for `--help`, `1` for a
command line this sample cannot honour. A refusal goes to the error
stream, prints nothing on the output stream, and names the thing at
fault; an unknown script also lists the real ones.

## Manifest

[Cargo.toml](Cargo.toml) is authoritative for maturity, core status, dependencies
and extension points.
