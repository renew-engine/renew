# renew-fuzz

For renew 0.3.0, see the [reader coverage table](../REFUSALS.md) for the mapping from
formats to harnesses and recorded inputs. The tile map importers and the MP3 and Vorbis
decoders have malformed-input tests in the workspace but no dedicated fuzz targets.

The [17 harnesses](fuzz_targets) exercise the asset pack, trace, WAV, UI document,
UI text, network datagram, PNG and JSON readers. Mesh targets cover STL, PLY, OBJ,
MTL, GLB framing, accessors, binary glTF scenes, data URIs and the engine's mesh blob.

Most harnesses check more than whether a parser returns. For example, an accepted UI
document must instantiate, a cooked mesh must round-trip and an accepted data URI must
reproduce its original base64 payload when encoded independently.

**Fourteen targets accept raw bytes.** `trace_parse` and `ui_text` require valid UTF-8
and skip invalid input. [data_uri_read](fuzz_targets/data_uri_read.rs) replaces invalid
sequences with the Unicode replacement character before calling the text parser.
The JSON reader accepts byte slices, so malformed UTF-8 reaches it directly.

## Why this is a separate workspace

A libFuzzer target links a runtime needing the nightly toolchain and
sanitizer instrumentation. As a workspace member it would sit in the path
of `cargo build --workspace`, which runs on stable and gates every merge —
so the harness would break the build it exists to protect. The root
manifest excludes this directory by name.

The consequence worth knowing: the root licence check never resolves these
dependencies, so the [fuzz workflow](../.github/workflows/fuzz.yml) runs that check here instead.

## What these add over the existing suites

**Two of these parsers already assert the property their own target
tests, in their stable-workspace suites.** The pack
reader's suite says it "answers, one way or the other, for every byte
string it can be handed"; the codec has the same over arbitrary text, plus
a mutation property shaped like a real file.

**Those run a few hundred cases from a fixed seed. These are coverage
guided** — inputs reaching new branches are kept and mutated, so the
fuzzer works past the magic number and the header into the entry table,
where uniform random bytes essentially never land. That is the difference:
not a first line of defence, a deeper one.

## The committed corpus

`corpus/<target>/` is the fuzzers' memory: most committed inputs are ones
the coverage-guided search found worth keeping, minimized by
`cargo fuzz cmin`. **Ten corpora start differently** — `png_decode`'s
seeds are written by `cargo run -p renew-png --example make_png_corpus`,
`json_parse`'s by `cargo run -p renew-json --example make_json_corpus`,
and the eight `renew-mesh` corpora by `cargo run -p renew-mesh --example
make_stl_corpus`, `--example make_ply_corpus`, `--example
make_obj_corpus`, `--example make_mtl_corpus`, `--example
make_blob_corpus`, `--example make_glb_corpus`, `--example
make_accessor_corpus` and `--example make_gltf_corpus`, each of
which builds every byte it writes rather than copying a file from
anywhere, so no licence question arrives with the starting seeds.

**One target refuses a seed it could have had, and the reason is a
stall.** `gltf_read` carries no document whose node hierarchy contains a
cycle. The reader refuses one by entering each node at most once, but if
that guard were removed a cycle seed would make the fuzzer **and the
merge-time replay gate** stop making progress rather than fail — and a
stall is the one outcome neither can report. Probing the mutation
locally did exactly that: one test failed, the next stopped, and a
timeout ended the run. The cycle is pinned by a deterministic test
beside the crate, where a wedged run is a failed test.

**One target's input is not a file, and it is the only one that needed
an encoding invented for it.** `accessor_view` fuzzes a byte region plus
six parameters; a harness that could only vary the region would never
reach a single refusal about the parameters, so a nine-byte head carries
them. **That encoding is a fact three targets in two crates have to
agree on** — the fuzz target, the corpus generator and the merge-time
replay gate — so it lives in exactly one file,
`crates/mesh/tests/shared/accessor_seed.rs`, included by all three with
`#[path]`. A round-trip test in the replay gate holds its two halves
together, because `encode` has one caller and `decode` has three, and
nothing else in the tree would notice them drifting apart.

**Every one of those names carries its format, and that is load-bearing
rather than tidy.** Cargo writes an example to
`target/<profile>/examples/<name>` from the target's own name, ignoring
which package declared it, so three packages naming one example named one
file. Building the workspace then had two link steps writing one path;
on Windows the loser reported `LNK1104: cannot open file
'make_corpus.exe'` and the run went red on a tree that was fine. Cargo
warns about the collision and says it may become a hard error. A new
generator gets the format in its name. For
the mesh generators that is not only licensing: a mesh is the one format
here whose sample files are *art*, and art has an author.

**What is *not* gated is which of those seeds survive, and that is
deliberate.** None of the generators runs in CI, and no test compares the
committed directory against what a generator would produce today —
because `cargo fuzz cmin` renames what it keeps to a content hash and
drops what adds no coverage, so a check that demanded seed-for-seed
identity would forbid the minimisation the procedure requires. **The
property the merge gate holds instead is about reach, not identity:**
`corpus_replay.rs` beside each parser asserts a floor on the number of
*distinct* answers the surviving corpus provokes and names the individual
refusals that must stay reachable. A corpus can be minimised freely; it
cannot quietly stop exercising a guard. Running a generator after
changing it is a manual step, and nothing here will notice if it is
skipped — the reach floor is what would eventually catch the
consequence. Once a target's
corpus exists the rule below is the same for all of them: the fuzzer adds
its own finds, and nothing here deletes them. Runs start from it (locally
and in workflow runs),
and the [fuzz workflow](../.github/workflows/fuzz.yml) uploads the grown corpus as an artifact —
**re-commits are manual and event-driven, and every one carries the
same two steps as the first commit**: `cargo fuzz cmin <target>
corpus/<target>` to minimize, then a vocabulary sweep over the bytes
before staging — mutation inserts arbitrary bytes, so grown inputs are
treated as untrusted text until swept, every time, not just once. The stable workspace replays every committed input in a
merge-gating test beside each parser, so "zero known crashes over the
recorded corpus" is a claim a gating run makes. A crash input, when
one ever exists, additionally becomes a permanent named regression
test beside the parser it broke — independent of the corpus.

## Running one

```
cargo fuzz run asset_pack
cargo fuzz run trace_parse -- -max_total_time=60
```

Nightly is required. `cargo fuzz list` names the targets.

## What a finding looks like

A crash writes the offending input to `artifacts/<target>/`. That file is
the bug report: it reproduces with

```
cargo fuzz run <target> artifacts/<target>/<file>
```

Keep it. A crash without its input is an anecdote, which is why the
scheduled job uploads the directory when a run fails.

## What these targets deliberately do not assert

**That an accepted input is *meaningful*.** The targets check specific guarantees.
For example, the datagram re-encodes to its own bytes,
a UI document instantiates, compiled text reads back, a JSON document
answers every typed question, a mesh that reads has whole triangles,
finite coordinates and a normal count its format could have written, and
a glTF container that reads hands back slices *of the caller's own
buffer* whose lengths and headers fit inside what went in — but
each of those is a claim the parser itself makes about what it accepts,
checked only on inputs it accepted.

The container's is the odd one and worth the sentence. It asserts by
**address rather than by content**, because content equality would pass
for a copy and not copying is the whole promise: a container that read
but handed back a slice reaching past what it validated would look
exactly like one that read.
**None of them assert anything about a rejected input, and none assert
that a decoded value is the right value.** Whether the answer is correct
belongs to the round-trip properties beside each parser: a fuzz target
that asserted on content would fail on inputs that are legitimately
malformed, and the corpus would fill with noise.
