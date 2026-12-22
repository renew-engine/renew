# renew-mesh

Optional crate in [renew 0.3.0](https://github.com/renew-engine/renew/releases/tag/v0.3.0) · [Source](https://github.com/renew-engine/renew/tree/v0.3.0/crates/mesh) · [All crates](https://github.com/renew-engine/renew/tree/main/crates) · [Guide](https://renew-engine.github.io/renew/)

Readers for the mesh files other tools write: STL, PLY and OBJ, the MTL
material libraries an OBJ refers to, the binary glTF container and
stand-alone glTF documents, plus a canonical blob for keeping what was
read without parsing the original again.
Bytes in, validated geometry out, and nothing else: this crate never opens a
file, never takes a path, and never reads a clock.

On top of the readers sits a model importer: a whole glTF 2.0 asset —
hierarchy, skins, animations, morph targets, materials, textures, cameras
and lights — read into one plain-data `Scene`, a cooked binary form of
that scene for fast loads, and a writer that turns a scene back into a
binary glTF. See *Importing a whole model* below.

That last promise is why OBJ's `mtllib` is read as a name and not
followed: a material library is a second file, and naming one is as far
as a reader that cannot open anything is able to go. `obj::materials`
hands those names back, as an entry point of its own rather than a
second return value from `obj::read` — the two questions have different
callers, and one of them wants to know what a file depends on before
deciding whether to load it at all.

```rust
use renew_mesh::stl;

let mesh = stl::read(&bytes)?;
println!("{} triangles", mesh.triangles());
```

## Importing a whole model

The readers above return what a file states. `import` returns what a
game loads: a `scene::Scene` in plain data, in the engine's conventions
(right-handed, `+Y` up, metres, linear colour, texture origin at the top
left).

```rust
use renew_mesh::import::{self, ImportOptions};

// A .glb, or a .gltf whose resources are embedded:
let scene = import::gltf(&bytes, &ImportOptions::default())?;

// A .gltf with a .bin and textures beside it. The caller reads the files.
// `name` is always a plain relative path inside `directory`: see below.
let scene = import::gltf_with(&bytes, &ImportOptions::default(), &mut |name| {
    std::fs::read(directory.join(name)).ok()
})?;

// Any format this crate reads (glTF, OBJ with its MTL, STL, PLY):
let scene = import::model(&bytes, &ImportOptions::default(), &mut resolver)?;
```

### A file cannot name its way out of its folder

A model is data from somewhere else, and the names of its external
buffers, images and material libraries are part of that data. Joining a
name onto a directory and reading the result reads whatever the file
asked for: an absolute path replaces the directory, a drive or network
prefix leaves the machine's own tree, and `..` climbs out of it.

So by default (`UriPolicy::Inside`) the resolver is only ever asked for a
name that stays inside the folder it reads from: relative, with no scheme
or drive (no `:`), no leading `/` or `\`, no control character or
wildcard, no name that ends in a dot or a space and no device name, and
not leading out of the folder once its `..` segments are folded
(`textures/../images/a.png` is asked for as `images/a.png`; `../a.png` is
not asked for). It is handed over with `/` separators and its empty and
`.` segments dropped. These are the rules the asset system applies to
every path that comes from content. `import::inside` is that check, for a
caller that wants to apply it elsewhere. A buffer named any other way
refuses the import; an image named any other way is left without bytes
and listed in `report.missing_images`, with a note.

**Textures in a sibling folder need the root.** Models are often kept
beside folders they share -- `../../parts/textures/rim.webp` from
`pack/cars/one/car.glb` -- and only the caller knows how far up the root
of that tree is. `UriPolicy::Within { levels }` says the document's
folder is `levels` folders below it (two, there): a name may then climb
that many folders and no further, and is handed over folded, with at most
that many leading `../`, so joining it onto the document's folder stays
inside the root. `import::within(name, levels)` is that check. A resolver
that is itself rooted, such as the asset server's load context, which
folds `..` against its own virtual root, can ask for the names exactly as
written with `UriPolicy::Verbatim`.

### Limits

`ImportOptions::limits` is an `ImportLimits`: the most bytes of imported
data the import may hold at one moment (`max_scene_bytes`, one gibibyte by
default) and the most bytes of encoded images the scene may keep
(`max_image_bytes`, half a gibibyte by default). Every allocation of
imported data is counted against them *before* it is made, at the
capacity it is made with -- every table is allocated once at its final
size, so capacity and length agree: accessors as they are decoded, each
primitive's streams, the joined mesh, line and point sets, morph targets,
tracks, the node table, images, names and `extras`. What was only needed
for a while is given back when it is freed. Two things are counted only
once they exist: a resource the caller's resolver returns, and the parsed
document, a small multiple of its own length.

Every byte allocated is also counted towards a second total that is never
given back, and an import may allocate at most eight times
`max_scene_bytes` in all. The first limit bounds memory; this one bounds
time, whatever the document does -- naming one large table from
thousands of places, or declaring thousands of large tables with no bytes
behind them.

An accessor is decoded once for the whole import, however many meshes,
primitives, skins, instanced nodes and animation channels name it, and
freed when the last of them is done; which keys of an animation input
move forward in time is worked out once too. So reading a model costs what
its tables hold, not how often the document names them.
`tests/real_memory.rs` imports every hostile document the reviews of this
crate built under a 64 MiB limit, each in a process of its own, and checks
the real peak the engine's counting allocator saw against it, and the
time of the documents that name one large table thousands of times.

An import that would pass a limit is refused with `GltfError::OverLimit`,
which says what was being counted, how much was needed and what the limit
was. Raise the limits for an asset that is simply large
(`ImportLimits::UNLIMITED` exists for files whose author is trusted);
lower them when reading files nobody vouches for. `report.peak_bytes`
says what an import needed, and `Scene::held_bytes` what its result
holds -- by capacity, so it is real memory, not a lower bound.

Reading a mesh costs what the file holds: each primitive takes only the
vertices its own indices name from the accessors it shares with its
neighbours, so many primitives over one large buffer cost their own
sizes, not their number times the buffer's.

### What a glTF 2.0 asset becomes

| In the file | In the scene |
|---|---|
| meshes and primitives | one `MeshData` per mesh; each triangle primitive is a `Submesh`. Strips and fans become lists; lines and points are kept beside the mesh in `MeshInfo` |
| `POSITION`, `NORMAL`, `TANGENT`, `TEXCOORD_0/1`, `COLOR_0` | the matching `MeshData` streams, from any component type, normalised integers included |
| `JOINTS_n` / `WEIGHTS_n` | four influences a vertex: the strongest four of up to sixteen, renormalised to sum to one |
| sparse accessors, accessors with no buffer view | applied; a missing view reads as zeros |
| morph targets | `MeshInfo::morph_targets` (position, normal and tangent deltas), default weights and names |
| nodes | `Node`: name, parent, children, translation / rotation / scale (a matrix is decomposed), and the mesh, skin, camera and light it carries |
| `EXT_mesh_gpu_instancing` | a node that draws its mesh many times becomes a node with one child for each instance |
| skins | joints, inverse bind matrices, skeleton root |
| animations | `Clip`s of raw float `Track`s per node: translation, rotation, scale, morph weights; step, linear and cubic spline. `Track::sample` and `Clip::apply` evaluate them |
| materials | metallic-roughness factors and textures, emissive strength, alpha mode and cutoff, double sided, `KHR_texture_transform`, `KHR_materials_unlit`; the factors of `KHR_materials_transmission`, `_ior`, `_clearcoat` and `_specular`; `KHR_materials_pbrSpecularGlossiness` is converted by solving for the metalness and base colour that reflect and scatter the same light (its combined texture has no equivalent and is reported) |
| buffer views compressed with `EXT_meshopt_compression` | decoded in place (`meshopt`): attribute, triangle and index streams, and the octahedral, quaternion and exponential filters |
| textures, samplers, images | index pairs, filter and wrap modes, and each image's encoded bytes with its media type, from buffer views, `data:` URIs or the resolver. A texture whose image sits behind an extension (WebP, KTX2, AVIF, DDS) keeps the plain image beside it as `fallback_image` |
| cameras, `KHR_lights_punctual` | `Camera` and `Light` tables |
| `extras` on nodes, meshes and materials | the raw JSON text, verbatim, so a game can tag colliders and spawn points |

Normals a primitive lacks are computed (flat by default, as the format
states; smooth on request), and tangents are computed where normals and a
first texture coordinate set exist. A unit scale is baked into the whole
model; a `+Z`-up source is stood up by turning the scene roots. A unit
scale that is zero, negative or not a finite number is refused by name.
A node matrix with an axis scaled to nothing still gives a proper
rotation, and one with skew, which translation, rotation and scale cannot
say, is read as the nearest transform they can, with a note.

An extension the importer does not implement is listed in
`Scene::report`, never dropped silently. Geometry compressed in a way
this crate does not decode (`KHR_draco_mesh_compression`,
`KHR_meshopt_compression`) is refused by name when the file requires it.
A shading value that is not a finite number is repaired and reported; a
position that is not finite refuses the file. Positions that fall outside
the `min` and `max` their accessor states are reported too, which is the
check that catches a decoder gone wrong.

Primitives that share one set of vertex accessors and differ only in
their indices are common, so each primitive keeps only the vertices its
own indices name.

### Working with the result

- `Scene::world_matrices`, `Scene::skin_matrices` — node world
  transforms and the joint palette a renderer skins with.
  `Scene::parents_first` and `Scene::skin_parents` give the hierarchy in
  the order and shape an animation system wants; `Clip::apply` poses a
  node table at a time. `Scene::find_node` and `find_clip` look up by
  name.
- `Scene::flatten`, `Scene::flatten_by_material` — a hierarchy baked to
  world space, grouped by material. A mesh drawn through a skin is placed
  where the skin puts it (each vertex by its weighted joint matrices, not
  by its own node's transform, which a skinned mesh ignores).
  `Scene::try_flatten` refuses before building a result larger than a
  stated size, and `Scene::flatten_bytes` says what that size would be.
- `Scene::bounds` — a box that contains everything the scene places:
  skinned meshes vertex by vertex through their skins, everything else by
  the corners of its own box, so the cost does not grow with mesh size.
- `Scene::apply_scale`, `Scene::validate` (linear in the size of the
  scene, however its nodes are arranged), and
  `Scene::from_mesh` to wrap a mesh built in code so it can be exported,
  cooked or previewed.
- `MeshData::compute_normals`, `compute_tangents`, `transform`, `weld`,
  `remove_unused_vertices`, `append` (in `ops`).
- `Mesh::to_mesh_data` — the triangle soup the OBJ, STL and PLY readers
  return, as an indexed and welded `MeshData`. `obj::read_mesh_data` also
  keeps the `usemtl` groups as submeshes and flips V to the top-left
  origin. `ply::read_mesh_data` keeps a PLY file's own vertices and the
  normals, texture coordinates and colours they carry.

### Writing a model out

`export::glb(&scene)?` writes a scene as a binary glTF 2.0 asset: every
vertex stream, morph targets, lines and points, materials with the
extensions the importer reads, textures, samplers and embedded images,
the hierarchy, skins, clips, cameras and lights. A scene that came from
the importer reads back equal after being written (an embedded image
loses the URI it was once fetched by), so a tool can load any format this
crate reads, change it, and hand it to anything that speaks the standard.
Vertex data is written as 32-bit floats and nothing is compressed. What
the format cannot say is left out rather than written wrongly: a submesh
with no triangles, a mesh with nothing to draw, `extras` text that is not
a JSON value. A result past the format's four-gibibyte lengths is an
`ExportError`.

### The cooked model

`cooked::write(&scene)` turns a scene into one binary file and
`cooked::read` turns it back: magic `RENEWMD\0`, a version, a length and
a CRC-32, then the scene's tables, little-endian. Reading checks the
length and checksum, bounds every count by the bytes that remain, refuses
floats that are not finite and validates the scene, so a damaged or
hand-made file gets a named `CookedError` rather than a panic. The layout
is documented at the top of `src/cooked.rs`.

A cooked file is larger than the asset it came from, because it holds
what the importer worked out: decompressed streams, computed normals and
tangents, 32-bit indices. **What that buys depends on how much the
importer had to work out.** Measured on real models in a release build on
one thread, checksum and validation included:

| source | import | cooked form | cooked load |
|---|---|---|---|
| 372 files, 41 MB, most of it compressed geometry | 0.31 s | 119 MB | 0.07 s |
| 574 files, 954 MB, mostly embedded images | 1.4 s | 1.24 GB | 0.8 s |
| plain uncompressed geometry, 171 MB (measured by a second reader of this crate) | 0.62 s | 433 MB | 0.61 s |

So a cooked model loads several times faster than a compressed source,
about twice as fast as one dominated by images, and no faster than a
plain uncompressed `.glb`, while being two to three times its size. It is
not compressed, has no table of sections and cannot be loaded in part.

### Seeing what was imported

`examples/preview.rs` imports a model and writes a shaded three-quarter
view of it as a PNG, using nothing but this crate:

```text
cargo run -p renew-mesh --example preview -- model.glb preview.png [size] [clip] [seconds] [yaw]
```

Back faces are culled, so a model whose winding or hierarchy came through
wrong is obvious at a glance. Naming a clip and a time poses the nodes by
that animation first. It also prints the import report.

### What is not there

- **FBX.** It is a closed format with no public specification. Export
  glTF 2.0 (`.glb`) from the authoring tool instead; every current tool
  can.
- Draco decompression, and the newer `KHR_meshopt_compression` streams.
  The meshopt filters and the index-sequence stream are implemented from
  the published description and covered by unit tests, but the real
  assets this was run against only used unfiltered attribute and
  triangle streams.
- `KHR_materials_variants`, sheen, volume, iridescence and anisotropy
  (reported, not read); the textures of the transmission, clearcoat and
  specular extensions (only their factors are read); more than two
  texture coordinate sets or one colour set.
- Image decoding. An image is its encoded bytes and media type; the
  image crates decode it.
- Tangents are accumulated per vertex from the texture coordinates. They
  are not guaranteed to match a baker that used a different tangent
  basis; a file that carries tangents keeps its own. The handedness
  convention is derived from the format's definition and unit-tested, but
  has not been checked against an authoring tool's output: none of the
  real models this was run against states tangents over texture
  coordinates that define one.
- Skins have been exercised on documents written by hand, not on real
  skinned characters: none of those models carries one.

## Why a crate that will not read a file

A caller that reads a file owns the file and owns the bound on reading
it. What arrives here is a byte string, which is what lets one reader
serve a file on disk, a member of an archive, and a chunk carved out of
the middle of something larger — and what keeps the whole untrusted-input
surface to one function per format, fuzzable with no filesystem at all.
The lints in `clippy.toml` are the tripwire: the path types and the
whole-file reads are refused at lint time, not by convention.

## Contract

- **No file is ever opened.** Readers take bytes and the writer returns
  them: no path, no handle, no clock. The caller that reads a file owns
  the file and owns the bound on reading it, which is what lets one
  reader serve a file on disk, a member of an archive and a slice out of
  the middle of something larger.
- **No input is trusted, and the readers repair nothing.** Every refusal
  names its place, and no reader guesses at what a malformed file meant.
  The model importer, whose job is to get a real asset into a game, makes
  three stated exceptions and records each in `Scene::report`: a shading
  value (normal, tangent, texture coordinate, colour, weight) that is not
  a finite number is replaced by a usable one, a material factor outside
  its range is brought back into it, and an animation key that does not
  advance in time is dropped. A position that is not finite, an index
  that names nothing and an offset that runs off its buffer are still
  refusals. Whatever the importer returns has passed `Scene::validate`.
- **A ceiling on geometry, not on files.** A reader refuses a model past
  `MAX_GEOMETRY_BYTES` of positions rather than trying to hold it. That
  is a bound on what this crate will allocate from a header's say-so; it
  is not a bound on how large a file the caller should have read, which
  the caller sets and this crate cannot see. The model importer answers
  to the caller's own `ImportLimits` instead, counted over every
  allocation of imported data before it is made.
- **`blob::write` and `blob::read` are inverses**, for every mesh the
  reader can produce, and the fuzz target asserts it on every accepted
  input. `cooked::write` and `cooked::read` are inverses for every valid
  scene, apart from the import report, which is not stored. No other
  format here is written by this repository, so no other can make the
  claim.

The three subsections below say what that means format by format.

### What a reader promises

Every reader here answers, one way or the other, for every byte string
it can be handed. It does not panic, it does not read past what it was
given, and when it refuses it says which of the named ways in `MeshError`
the file was wrong, with the numbers and the place. That vocabulary is
[`REFUSALS.md`](https://github.com/renew-engine/renew/blob/v0.3.0/REFUSALS.md), and a mesh file is where its first
two rules earn their keep: the caller is usually holding a file it did
not produce, exported by a tool it does not own, and "this STL is
malformed" sends that caller to a hex editor for what the reader already
knew.

### What a reader does not promise

**That the geometry is good, only that it is geometry.** Degenerate
triangles, inconsistent winding, a surface that is not closed — all of
those read successfully, because they are facts about a model rather
than about a file, and refusing them would refuse a great deal of real
art. What will not come back is a coordinate that is not a finite
number, because nothing downstream can bound one.

`Mesh::winding_disagreements` counts the triangles whose stored normal
points away from the face their corners wind. That is the most common
thing wrong with a real STL and it is reported rather than refused: a
few in a large model is an exporter's rounding, and *all* of them is a
file with its winding convention inverted, which is worth knowing before
it is drawn inside out.

## STL, and the one hard thing about it

The format has two encodings and a file does not label which it is. A
binary file's eighty-byte header is arbitrary, **so it can begin with the
word `solid`** — and exporters do exactly that, because the header is
often a comment. A reader that dispatches on that word reads binary files
as text and dies on the first byte of the first float. This is the
classic way to get STL wrong.

`stl::read` decides by arithmetic instead: a binary file is exactly
`84 + 50n` bytes for the `n` written at offset eighty, and a text file
has no reason to satisfy that. What is neither goes to the binary
reader, because the commonest way a real STL is wrong is a binary file
cut short, and that deserves an answer naming the count declared and the
bytes that arrived rather than "expected `solid`".

**The format has no magic number**, so "these are not STL bytes" and
"these are STL bytes that were cut short" are the same observation. This
reader does not pretend to the distinction; it reports the more useful of
the two.

## What the readers deliberately do not do

These are about `stl::read` and the other soup readers. The opt-in
conversion `Mesh::to_mesh_data` does weld and does compute normals,
because a caller asking for a drawable mesh has asked for both.

- **Weld vertices.** STL stores three full corners per triangle with no
  index buffer, so a cube arrives as thirty-six positions rather than
  eight. How near is the same point, and what becomes of the normals of
  the faces meeting there, are decisions for whoever knows the model's
  scale.
- **Correct winding.** Counted, not fixed — see above.
- **Compute a missing normal.** A derived normal in the array is a value
  the file did not contain, and a caller cannot then tell what the
  exporter said from what this crate guessed. Deriving belongs where a
  caller opts into it.
- **Read the attribute word** at the end of a binary record. It has no
  agreed meaning: some tools write zero, some a colour in one of two
  incompatible packings, some uninitialised memory. Reading it would
  mean choosing one of those.

## PLY, and what a self-describing format costs

A PLY opens with an ASCII header that is a **schema**: elements, how
many rows each has, what columns those rows carry and how wide each
column is. The body is rows against it, in ASCII or in binary of either
byte order. That is what makes the format worth reading — a file
describes its own layout, so a reader that follows the header reads
files nobody anticipated — and it is what makes it worth being careful
about, because every one of those numbers is written by whoever wrote
the file and they multiply into an offset.

So the ceilings are on the header rather than on the body: a bound on
how many elements and properties a schema may declare, and on how many
corners a face may name. Without them a twenty-byte header asks for four
billion of either. The binary cursor bounds-checks every read as it
takes it and never computes an offset ahead.

Coordinates are found **by name**, not by position, and everything else
in the file costs its own width in bytes and nothing more. Colours,
confidence values, per-vertex normals and elements this reader has never
heard of are skipped rather than parsed. Files from scanners look like
that; files from modellers do not; a reader that assumed column order
would work on half the PLY files in the world.

`IndexOutOfRange` is **the refusal this format adds over STL**, and it
is the one that matters: STL repeats every corner, so it has no index to
be wrong, while PLY numbers its vertices and a face pointing one past
the end is the difference between a mesh and a read past a buffer.

PLY does have a magic word, so `ply::looks_like` can say "not mine"
where the STL reader cannot.

Faces with more than three corners are fanned from the first, which is
correct for a convex polygon and wrong for a concave one. Real files are
overwhelmingly triangles and quads, both convex; anything more general
needs an ear-clipping pass and a decision about self-intersecting faces,
which is more than a reader should make alone.

## Testing

`tests/scene_import.rs` holds the model importer to small documents
written in the test itself: a skinned two-joint strip with a rotation
clip, sparse accessors, strips, fans, lines and points, eight skin
influences, morph weights on a cubic spline, materials with their
extensions, external and embedded buffers, a compressed asset, an OBJ
with its material library, and the cooked round trip. It tries every
single-byte change to two of those fixtures and to a cooked file, in a
build that turns arithmetic overflow into a panic, and asserts that
nothing panics and that whatever still imports is a valid scene.

The same file imports every `.glb` and `.gltf` under the directory the
environment variable `RENEW_MESH_MODELS` names, checks each against the
importer's promises (valid scene, unit normals, weights that sum to one,
positions inside the bounds their accessors state, an equal scene back
from the cooked form and from the exporter) and prints how long importing
and cooked loading took. It is skipped when the variable is unset; no model is kept in this
repository.

`tests/stl.rs` provokes every refusal the STL reader can make, checks
both dialects against the shapes exporters actually emit, and sweeps
random noise, single-byte corruptions and every prefix of a good file.
`tests/ply.rs` does the same for PLY, where the header is a schema rather
than a fixed layout, so it also reads every scalar type at its own width,
sign and byte order, and bounds the time a header is allowed to take.
`tests/obj.rs` does it for OBJ, where the whole input is a grammar: both
index spellings, the four ways a corner may name its streams, and the
line-by-line refusals a format with no header has instead of a size
check. `tests/mtl.rs` does it for the material libraries, where the
interesting cases are structural rather than numeric — a property before
the material it belongs to, two reciprocal spellings of one factor, a
map line whose options run past its file name. `tests/properties.rs` round-trips generated meshes through both
STL spellings and asserts that every byte string gets an answer.

**`tests/golden.rs` pins the whole path in one artifact.** The value
assertions in `tests/gltf.rs` each hold one layer to a fixture written
in the same file; this holds every layer at once to bytes that were
*committed*, so a change no single assertion covers still moves a byte.
What it catches that the corpus gates cannot is a reader that answers
confidently and wrongly: a document coming back with its second
primitive dropped, or its texture coordinates attributed to the wrong
corners, answers perfectly well.

So one generated model sits in `tests/goldens/` beside the exact bytes it
reads to. It reaches every layer of the document path this golden is
about: two primitives in one mesh so the appending path runs and each
primitive's corners resolve against its own accessors, a node transform
so positions move, indices, and the two optional streams a glTF document
can carry. It also states a material, a texture and an image, which
change no geometry — so the golden proves they stay out of the canonical
form.

**Exact comparison is legitimate for that document rather than for the
path in general**, and the provenance file says exactly why: its
every accessor it reads a coordinate through is `componentType: 5126`,
so those are copied out with `from_le_bytes` and never converted; its
node states a translation and a scale, both exact powers of two; and
every coordinate is a small dyadic rational whose product with that
matrix rounds to itself. The placement path does multiply and add —
`tests/place.rs` uses a tolerance for that reason — and this fixture is
chosen so it need not. The bytes travel between machines because
`blob::write` converts endianness explicitly, not because memory layout
is universal.

Refreshing it is one command — `cargo run -p renew-mesh --example
make_import_golden` — because unlike a rendered golden, where no two
adapters rasterize alike and candidates have to be adopted from a pinned
lane, any machine reproduces these files. **And that is checked**: the
gate holds the committed source to the code that describes it, so a
regeneration nobody committed fails rather than surprises.

**Each reader's census is a test, not a comment.** All five suites map
every `MeshError` variant to either a file in the suite that provokes it
or a sentence saying why this format cannot reach it, with no wildcard
arm —
so a new variant does not compile until someone says which it is, and a
refusal that stops being reachable cannot sit there unnoticed.

`fuzz/fuzz_targets/stl_read.rs`, `ply_read.rs`, `obj_read.rs`,
`mtl_read.rs` and `blob_read.rs` take bytes unfiltered — for STL the dispatch between the
two encodings is itself untrusted-input handling, for PLY the header is,
and for OBJ and MTL every line is — and each asserts the invariants its
own return type carries. `tests/corpus_replay.rs` replays all five
committed corpora on stable, on every merge, with a floor on the number
of distinct inputs and on the number of distinct answers they reach, plus
refusals named individually per format: four for each of the four
readers of somebody else's files, and six for the blob, which can be
held to more because every byte it accepts was written here. **The blob's replay checks
something the others cannot**: that every seed which reads writes itself
back to the same bytes, which is a claim only a format this crate also
writes can make. **MTL's outcome floor takes
one seed of slack where the others take two**: it can make only four
refusals, so the usual margin would be a hole rather than a margin.

**Every fixture is generated.** A model downloaded from a sample
repository would be a dependency with a licence, and a directory of them
would be a dependency nobody recorded — and a mesh, unlike a datagram, is
the kind of file that has an author. `examples/make_stl_corpus.rs` builds
the 25 STL seeds, `examples/make_ply_corpus.rs` the 24 PLY ones,
`examples/make_obj_corpus.rs` the 25 OBJ ones and
`examples/make_mtl_corpus.rs` the 21 MTL ones and
`examples/make_glb_corpus.rs` the 20 container ones and
`examples/make_accessor_corpus.rs` the 21 accessor ones and
`examples/make_gltf_corpus.rs` the 44 document-and-container ones; between them
every committed seed is built here rather than found. **The blob's 25 seeds
need no such argument at all**, because the format is this crate's own
and `examples/make_blob_corpus.rs` gets every byte from `blob::write`. **For OBJ that rule bites
hardest**: an OBJ is what a person exports out of a modelling tool, so
the obvious way to get one is to take somebody's model.

## The binary glTF container, and the rule that reads backwards

`glb::read` validates the framing of a `.glb` — a twelve-byte header and a
chain of chunks — and hands back the JSON chunk's bytes and the binary
chunk's bytes, borrowed, **parsing neither**. Everything that gives those
bytes meaning is a layer above, and the split is what lets the arithmetic
be fuzzed on its own, where every length in the file is hostile and none
of them has been read yet.

It has its own refusal type. `GlbError` is separate from `MeshError`
because a container fault and a geometry fault send a caller to different
places, and because folding eleven container-shaped variants into the
geometry enum would put an arm reading "not a container" in five readers'
refusal censuses.

**One rule here is the opposite of what every other reader in this crate
does, and it is the specification's requirement rather than leniency.**
The blob refuses a presence bit outside its vocabulary, on the argument
that guessing at an unknown construct means reading arrays at the wrong
offsets. The container specification says a client *must ignore* chunks
with unknown types, so that extensions can add their own. So this reader
**skips a chunk type it does not know and refuses a version it does
not**: a version is a claim about the whole file, and a chunk type is a
claim the format has promised is skippable. Skipping is safe only because
the chunk's own length is validated first — an unknown chunk is stepped
over, never read.

Two smaller consequences of reading the specification rather than
assuming: an **empty binary chunk is legal** (a container *should* omit
one, not *must*), so `Some(&[])` and `None` are different answers; and a
chunk's padding is counted **inside** its declared length, so a length
that is not a multiple of four is a writer that forgot to pad.

`Format::read` sends both `.glb` and `.gltf` through `gltf::read` for geometry.
Use `import::model` to load a full scene with external resources.

## Accessors, and a bound that is not the obvious one

`accessor::Accessor` is six numbers and two flags claiming that a
sequence of typed values lives in a range of bytes: a component type, an
element shape, a count, an offset, an optional stride, and whether
integers are fractions of their own range. `view` borrows the range as
attributes and `indices` borrows it as element addresses.

**Nothing here knows where the numbers came from**, which is what makes
the layer worth having on its own. An accessor over a container's binary
chunk and one over a file loaded beside it are the same arithmetic, and
neither needs a document parsed first — so the arithmetic can be fuzzed
where every length is hostile and nothing has to be got past to reach it.

**The bound is `offset + (count - 1) * stride + size`.** The last element
needs its own size, not a whole stride. `count * stride` is larger
exactly when the stride exceeds the element size — that is, whenever the
data is interleaved — so the wrong expression **refuses files that are
correct**, and only the interleaved ones. A suite with no interleaved
fixture cannot tell the two apart at all.

**Two entry points rather than one function with two answers.** A
component type that cannot address anything, and one marked normalised
where a fraction addresses nothing, are refused when `indices` is called.
What is left of `None` means out of range and nothing else.

Matrix shapes are absent. Their columns are padded to four-byte
boundaries, so their element size is not the product of their parts, and
they carry inverse bind matrices — which is skinning, which this reads
nothing of. They are unrepresentable rather than accepted and mis-sized.

## The document, which is where the indices are

`gltf::read` takes the bytes of a binary glTF, or of a document on
its own, and returns geometry. It is
the only layer here that knows the format has a document at all: the
container hands back two byte strings and parses neither, the accessor
layer is arithmetic over a range, and this is where the numbers that
drive both come from.

**A document is a handful of parallel arrays and a great many indices
into them.** A primitive names an accessor by number, an accessor names a
buffer view by number, a view names a buffer by number. A number naming a
row that is not there is the commonest thing wrong with a hand-edited or
truncated document, so it has one refusal that carries the table, the
index, and how many rows there were.

**A document reads every buffer it names.** A buffer with no source is
the container's own chunk, and only the first may be: the specification
leaves any other sourceless buffer undefined, and undefined is refused
here rather than guessed at. A buffer may instead embed its payload as a
`data:` URI, which is decoded in place. Anything else names a second
file, which this crate will not open.

**A buffer is its resource cut to the length it declares.** The
specification allows the resource to be longer and says only the first
`byteLength` bytes belong to the buffer — and that is not a
technicality, because the container pads its binary chunk to a four-byte
boundary, so the chunk is routinely longer than the buffer inside it.
Cutting is what stops a view reaching past the buffer into that padding.

**Both shapes of the format read through the same layers.** A binary
glTF wraps its document in a container beside a chunk of geometry; a
`.gltf` is that document on its own, carrying its geometry as embedded
payloads. `read` takes either, choosing on the four-byte magic, and
everything below the container layer is identical -- one shape has a
chunk to offer and the other has none.

**Its refusals name the layer that failed**, not just the fault: a
`GltfError` says whether the container, the document, a buffer, an
embedded payload, an accessor, a material, an image or the geometry objected, and the inner refusal's own numbers are one call away
through the value. A caller that only wants geometry can go
through `format::detect` and then `Format::read`, which wraps the same
answer in `MeshError`.

The scene walk is an explicit stack with a visited mark checked before
children are pushed, so a document whose nodes point at each other is a
refusal rather than a walk that never ends.

## Two material vocabularies, and why they are not one

`mtl::Material` holds the Phong vocabulary a material library carries —
ambient, diffuse, specular, a specular exponent. `pbr::Material` holds the
metallic-roughness vocabulary a glTF document carries — a base colour,
how metallic the surface is, how rough, and the maps that modulate those.

**They are not two spellings of one thing, and nothing here converts
between them.** Every mapping in circulation is a heuristic: there is no
specular exponent that *is* a roughness, only a formula somebody found
acceptable for their renderer. Applying one would hand back a material no
file contained, which is what this crate declines to do everywhere else.
A caller that wants one model out of both converts where the conversion
can be seen.

**A glTF material has no required members**, so an empty one is legal and
means every default — and the defaults are the format's, not this
crate's convenience. **A factor outside the range the schema states is
refused rather than clamped**, which is the opposite of what the material
library does with its specular exponent, and the two differ because the
formats do: that range is a convention files exceed, this one is stated
by the schema.

A primitive's material is **reported rather than stored**. Geometry and
the surface it wears are two facts, and the canonical form carries one of
them; `gltf::primitive_material` answers for the pairing without changing
what a mesh is.

## An image is bytes and one name for what they are

`gltf::images` reads the image table to the bytes a document carried and
the type it stated for them. **It decodes no image** — what those bytes
are is the caller's question, and answering it here would mean an image
decoder this layer has no need of.

**Exactly one source each.** The format's schema is a `oneOf` over `uri`
and `bufferView`, so an image names one or the other: both is a document
contradicting itself, neither describes nothing, and a reader that picked
between them would be answering a question the document did not settle.
A `uri` is a payload this reader decodes or a second file it will not
open — the same pair of answers a buffer's `uri` gets.

**`mimeType` wins where a document states one, and the two labels are
never compared** — the format relates neither to the other, and an
absence on either side reads as an absence rather than as an empty
string. The reasoning is on `gltf::Image::media_type`, which is where it
belongs and where it will stay correct.

`gltf::tables` reads the materials and the images together from either
shape of the asset, doing the container dispatch that `gltf::read` does
for geometry. Its images own their bytes, because the parsed document
lives inside the call and nothing pointing into it can be handed back; a
caller that wants to avoid that copy holds the parse itself and calls
`gltf::images`.

## `data:` URIs, and why a decoder is strict about spelling

`data_uri::read` turns a URI whose payload *is* the resource back into
bytes — RFC 2397, base64 — and does nothing else. It does not know what
the bytes are for and never touches the filesystem, so a URI naming a
second file is not its to refuse, because it is not its to fetch.

**The rule it is built on is that a difference which cannot change an
output byte is forgiven, and one that can is refused.** The `;base64`
marker is read in any letter case. Whitespace, the URL-safe alphabet, a
payload that is not whole four-character groups, padding anywhere but the
end — all refused, and the three that are about one character name
its offset.

**The one that is easy to miss is the last group's unused bits.** `QQ==`
and `QR==` would both decode to the single byte `A`: the last four bits
of the second character reach no output byte. A decoder that ignores them
lets two different texts name one resource, which is the same trade the
container refuses when it insists its declared length is exactly the
file's length rather than at most it. Refusing the second spelling keeps
text and bytes one to one — and the fuzz target holds that line from the
other side, re-encoding everything the decoder accepts and demanding the
input back character for character.

The media type is reported and never judged. Which types are acceptable
is a fact about what the caller is reading, and belongs where that is
known.

## Manifest

`Cargo.toml` is authoritative for maturity, core status, dependencies and
extension points. Contract lints live in `clippy.toml`: clock reads,
filesystem access, path types and thread spawning are rejected at lint
time.

## Using renew-mesh 0.3.0

To use the tagged source, add this entry to your game's `Cargo.toml`.

```toml
[dependencies]
renew-mesh = { git = "https://github.com/renew-engine/renew", tag = "v0.3.0" }
```

From the engine checkout, run `cargo doc --no-deps -p renew-mesh --open` for the API reference.
This crate is at `bootstrap` maturity. Its API can change between releases.
