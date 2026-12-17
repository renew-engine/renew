//! **What an import really allocates**, measured by the allocator rather
//! than taken from the importer's own count.
//!
//! Every hostile document the reviews of this importer built is read
//! here under a small limit: shared accessors named by many primitives,
//! meshes, skins and animation channels; tables with no bytes behind
//! them; tracks of keys that never advance; very wide instanced nodes;
//! an image larger than the limit; and many large tables each used once.
//! For each, the most the process held while importing is read from the
//! engine's counting allocator and held to the limit the caller gave. A
//! counter inside the importer can only agree with itself; this cannot be
//! fooled by an allocation the importer forgot to count, or by a table
//! that keeps capacity it does not use.
//!
//! The allocator's peak is a high-water mark for the whole process, so
//! each document is imported in a process of its own: this test runs its
//! own binary once per document, which reads the document from a file
//! (so nothing but the document is held when the import begins), imports
//! it and reports what it cost.

// An integration test is its own crate, so the `allow-*-in-tests`
// switches do not reach it. Handing each document to a child process
// through a file is this file's job, which the library's own
// filesystem ban does not cover.
#![allow(
    clippy::panic,
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::disallowed_methods,
    clippy::disallowed_types,
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    reason = "a test, its fixture sizes and coordinates are small and exact, and the hostile documents are one list"
)]

use std::path::PathBuf;
use std::time::Instant;

use renew_memory::CountingAllocator;
use renew_memory::counters::snapshot;
use renew_mesh::gltf::GltfError;
use renew_mesh::import::{self, ImportLimits, ImportOptions};

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Set in a child process to the file of the one document it imports.
const CASE: &str = "RENEW_MESH_MEMORY_CASE";

const MIB: usize = 1 << 20;
/// The limit every document is read under.
const LIMIT: usize = 64 * MIB;

/// A binary glTF: a buffer grown one view at a time, and the document.
#[derive(Default)]
struct Builder {
    bytes: Vec<u8>,
    views: Vec<String>,
}

impl Builder {
    fn floats(&mut self, values: &[f32]) -> usize {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
        let start = self.bytes.len();
        self.bytes
            .extend(values.iter().flat_map(|v| v.to_le_bytes()));
        self.views.push(format!(
            r#"{{"buffer":0,"byteOffset":{start},"byteLength":{}}}"#,
            values.len() * 4
        ));
        self.views.len() - 1
    }

    fn indices(&mut self, values: &[u32]) -> usize {
        let start = self.bytes.len();
        self.bytes
            .extend(values.iter().flat_map(|v| v.to_le_bytes()));
        self.views.push(format!(
            r#"{{"buffer":0,"byteOffset":{start},"byteLength":{}}}"#,
            values.len() * 4
        ));
        self.views.len() - 1
    }

    fn glb(mut self, rest: &str) -> Vec<u8> {
        if self.bytes.is_empty() {
            self.bytes.extend([0; 4]);
            self.views.push(r#"{"buffer":0,"byteLength":4}"#.to_owned());
        }
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
        let mut json = format!(
            r#"{{"asset":{{"version":"2.0"}},"buffers":[{{"byteLength":{}}}],"bufferViews":[{}],{rest}}}"#,
            self.bytes.len(),
            self.views.join(",")
        )
        .into_bytes();
        while !json.len().is_multiple_of(4) {
            json.push(b' ');
        }
        let total = 12 + 8 + json.len() + 8 + self.bytes.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&json);
        out.extend_from_slice(&(self.bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&self.bytes);
        out
    }
}

fn repeat(text: &str, times: usize) -> String {
    vec![text; times].join(",")
}

/// A buffer of `vertices` distinct positions.
fn shared_vertices(b: &mut Builder, vertices: usize) -> usize {
    let mut positions = Vec::with_capacity(vertices * 3);
    for at in 0..vertices {
        positions.extend([at as f32, (at % 7) as f32, 0.0]);
    }
    b.floats(&positions)
}

/// One hostile document and what it may cost beyond the limit's rules.
struct Case {
    name: &'static str,
    bytes: Vec<u8>,
    /// When set, the longest the import may take: a document whose cost
    /// must follow what its tables hold, not how often it names them.
    /// Each of these took the old code many times as long, because it
    /// decoded a large table once for every one of thousands of readers.
    seconds_at_most: Option<f32>,
}

fn cases() -> Vec<Case> {
    let mut out = Vec::new();

    // First review, B1: two hundred line primitives of one segment each,
    // all naming one large accessor (each used to keep a whole copy).
    let mut b = Builder::default();
    let positions = shared_vertices(&mut b, 210_000);
    let segment = b.indices(&[5, 9]);
    out.push(Case {
        name: "line primitives sharing an accessor",
        bytes: b.glb(&format!(
            r#""accessors":[
                {{"bufferView":{positions},"componentType":5126,"count":210000,"type":"VEC3"}},
                {{"bufferView":{segment},"componentType":5125,"count":2,"type":"SCALAR"}}],
            "meshes":[{{"primitives":[{}]}}]"#,
            repeat(
                r#"{"mode":1,"indices":1,"attributes":{"POSITION":0,"COLOR_0":0}}"#,
                200
            )
        )),
        seconds_at_most: None,
    });

    // First review, B1: sixteen morph targets naming one accessor, on one
    // triangle and on every vertex (which really is too large).
    for every in [false, true] {
        let mut b = Builder::default();
        let positions = shared_vertices(&mut b, 210_000);
        let order: Vec<u32> = if every {
            (0..210_000).collect()
        } else {
            vec![3, 4, 5]
        };
        let count = order.len();
        let order = b.indices(&order);
        out.push(Case {
            name: if every {
                "morph targets on every vertex of a shared accessor"
            } else {
                "morph targets on one triangle of a shared accessor"
            },
            bytes: b.glb(&format!(
                r#""accessors":[
                    {{"bufferView":{positions},"componentType":5126,"count":210000,"type":"VEC3"}},
                    {{"bufferView":{order},"componentType":5125,"count":{count},"type":"SCALAR"}}],
                "meshes":[{{"primitives":[{{"indices":1,"attributes":{{"POSITION":0}},
                    "targets":[{}]}}]}}]"#,
                repeat(r#"{"POSITION":0}"#, 16)
            )),
            seconds_at_most: None,
        });
    }

    // First review, B1: an accessor with no bytes behind it, claiming
    // forty million vertices, in a document of a few hundred bytes.
    out.push(Case {
        name: "a viewless forty-million-vertex accessor",
        bytes: Builder::default().glb(
            r#""accessors":[{"componentType":5126,"count":40000000,"type":"VEC3"}],
            "meshes":[{"primitives":[{"attributes":{"POSITION":0}}]}]"#,
        ),
        seconds_at_most: None,
    });

    // First review, M1: two thousand one-triangle primitives over three
    // hundred thousand shared vertices.
    let mut b = Builder::default();
    let positions = shared_vertices(&mut b, 300_000);
    let mut order = Vec::new();
    for primitive in 0..2000_u32 {
        order.extend([primitive * 100, primitive * 100 + 1, primitive * 100 + 8]);
    }
    let order = b.indices(&order);
    let mut accessors = vec![format!(
        r#"{{"bufferView":{positions},"componentType":5126,"count":300000,"type":"VEC3"}}"#
    )];
    let mut primitives = Vec::new();
    for primitive in 0..2000 {
        accessors.push(format!(
            r#"{{"bufferView":{order},"byteOffset":{},"componentType":5125,"count":3,"type":"SCALAR"}}"#,
            primitive * 12
        ));
        primitives.push(format!(
            r#"{{"indices":{},"attributes":{{"POSITION":0,"NORMAL":0}}}}"#,
            primitive + 1
        ));
    }
    out.push(Case {
        name: "two thousand primitives over one shared accessor",
        bytes: b.glb(&format!(
            r#""accessors":[{}],"meshes":[{{"primitives":[{}]}}]"#,
            accessors.join(","),
            primitives.join(",")
        )),
        seconds_at_most: None,
    });

    // First review, M2, and second review, N3: very wide instanced nodes.
    let instancing = |nodes: usize, instances: usize| {
        let mut b = Builder::default();
        let positions = b.floats(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0]);
        let node = r#"{"mesh":0,"extensions":{"EXT_mesh_gpu_instancing":{"attributes":{"TRANSLATION":1}}}}"#;
        b.glb(&format!(
            r#""extensionsUsed":["EXT_mesh_gpu_instancing"],
            "accessors":[
                {{"bufferView":{positions},"componentType":5126,"count":3,"type":"VEC3"}},
                {{"componentType":5126,"count":{instances},"type":"VEC3"}}],
            "meshes":[{{"primitives":[{{"attributes":{{"POSITION":0}}}}]}}],
            "nodes":[{}]"#,
            repeat(node, nodes)
        ))
    };
    out.push(Case {
        name: "one node of a hundred and fifty thousand instances",
        bytes: instancing(1, 150_000),
        seconds_at_most: None,
    });
    out.push(Case {
        name: "five nodes of a hundred thousand instances",
        bytes: instancing(5, 100_000),
        seconds_at_most: None,
    });

    // Second review, N1: one sampler of two million keys that never
    // advance, named by ten channels. Each track used to keep room for
    // every key while holding one.
    let animation = |channels: usize| {
        let channel = r#"{"sampler":0,"target":{"node":0,"path":"translation"}}"#;
        Builder::default().glb(&format!(
            r#""accessors":[
                {{"componentType":5126,"count":2000000,"type":"SCALAR"}},
                {{"componentType":5126,"count":2000000,"type":"VEC3"}}],
            "nodes":[{{}}],
            "animations":[{{"samplers":[{{"input":0,"output":1}}],"channels":[{}]}}]"#,
            repeat(channel, channels)
        ))
    };
    out.push(Case {
        name: "tracks over keys that never advance",
        bytes: animation(10),
        seconds_at_most: None,
    });
    // Second review, N2: the same sampler named by two thousand channels
    // used to be decoded two thousand times.
    out.push(Case {
        name: "two thousand channels over one sampler",
        bytes: animation(2000),
        seconds_at_most: Some(5.0),
    });

    // Second review, N2: two thousand meshes, one triangle each, over one
    // viewless million-vertex accessor.
    out.push(Case {
        name: "two thousand meshes over one accessor",
        bytes: Builder::default().glb(&format!(
            r#""accessors":[
                {{"componentType":5126,"count":1000000,"type":"VEC3"}},
                {{"componentType":5125,"count":3,"type":"SCALAR"}}],
            "meshes":[{}]"#,
            repeat(
                r#"{"primitives":[{"indices":1,"attributes":{"POSITION":0}}]}"#,
                2000
            )
        )),
        seconds_at_most: Some(5.0),
    });

    // Second review, N2: two thousand skins over one viewless table of two
    // hundred thousand inverse bind matrices.
    out.push(Case {
        name: "two thousand skins over one table of matrices",
        bytes: Builder::default().glb(&format!(
            r#""accessors":[{{"componentType":5126,"count":200000,"type":"MAT4"}}],
            "nodes":[{{}}],
            "skins":[{}]"#,
            repeat(r#"{"joints":[0],"inverseBindMatrices":0}"#, 2000)
        )),
        seconds_at_most: Some(5.0),
    });

    // First review, M3: an embedded image larger than the limit is
    // refused before it is copied out of the container.
    let mut b = Builder::default();
    let mut image = vec![0_u8; 80 * MIB];
    image[..8].copy_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let view = b.indices(&[]);
    b.bytes.extend_from_slice(&image);
    b.views[view] = format!(
        r#"{{"buffer":0,"byteOffset":0,"byteLength":{}}}"#,
        image.len()
    );
    drop(image);
    out.push(Case {
        name: "an embedded image larger than the limit",
        bytes: b.glb(&format!(
            r#""images":[{{"bufferView":{view},"mimeType":"image/png"}}]"#
        )),
        seconds_at_most: None,
    });

    // Many large tables with no bytes behind them, each used once and
    // freed: what is held stays small, the work does not, and it is the
    // total allocated (at most eight times the limit) that stops it.
    let accessors = repeat(
        r#"{"componentType":5126,"count":1000000,"type":"VEC3"}"#,
        2000,
    );
    let meshes: Vec<String> = (0..2000)
        .map(|at| {
            format!(
                r#"{{"primitives":[{{"mode":0,"indices":2000,"attributes":{{"POSITION":{at}}}}}]}}"#
            )
        })
        .collect();
    out.push(Case {
        name: "two thousand large viewless accessors used once each",
        bytes: Builder::default().glb(&format!(
            r#""accessors":[{accessors},{{"componentType":5125,"count":1,"type":"SCALAR"}}],
            "meshes":[{}]"#,
            meshes.join(",")
        )),
        seconds_at_most: Some(5.0),
    });

    out
}

/// What one import cost, as a child process reports it.
#[derive(Debug)]
struct Cost {
    /// The most the process held at once beyond what it held before the
    /// import began.
    peak: usize,
    /// What the returned scene says it holds, or zero for a refusal.
    held: usize,
    /// How long the import took.
    seconds: f32,
    /// `read`, `limit` (refused for a limit) or `other`.
    outcome: String,
}

/// In a child process: imports the one document and prints its cost.
fn measure_one(path: &str) {
    let options = ImportOptions {
        limits: ImportLimits {
            max_scene_bytes: LIMIT,
            max_image_bytes: LIMIT,
        },
        ..ImportOptions::default()
    };
    let bytes = std::fs::read(path).expect("the parent wrote the document");
    let before = snapshot().bytes_in_use;
    let started = Instant::now();
    let result = import::gltf(&bytes, &options);
    let seconds = started.elapsed().as_secs_f32();
    let peak = snapshot().peak_bytes.saturating_sub(before);
    let (held, outcome) = match &result {
        Ok(scene) => (scene.held_bytes(), "read".to_owned()),
        Err(GltfError::OverLimit { .. }) => (0, "limit".to_owned()),
        Err(other) => (0, format!("other: {other}")),
    };
    println!("MEASURED {peak} {held} {seconds} {outcome}");
}

/// Runs this binary on one document and reads what it reported.
fn measure_in_child(name: &str, bytes: &[u8], at: usize) -> Cost {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("mesh-real-memory");
    std::fs::create_dir_all(&dir).expect("the target's scratch folder is writable");
    let path = dir.join(format!("{at}.glb"));
    std::fs::write(&path, bytes).expect("the target's scratch folder is writable");
    let output = std::process::Command::new(std::env::current_exe().expect("this binary"))
        .args([
            "every_hostile_document_stays_inside_its_limit_in_real_memory",
            "--exact",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CASE, &path)
        .output()
        .expect("the test binary runs");
    let _ = std::fs::remove_file(&path);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .find_map(|line| line.split_once("MEASURED ").map(|(_, rest)| rest))
        .unwrap_or_else(|| {
            panic!(
                "{name}: the child reported nothing: {stdout}{}",
                String::from_utf8_lossy(&output.stderr)
            )
        });
    let mut fields = line.splitn(4, ' ');
    let mut number = || fields.next().unwrap_or("0").to_owned();
    let (peak, held, seconds) = (number(), number(), number());
    Cost {
        peak: peak.parse().unwrap_or(usize::MAX),
        held: held.parse().unwrap_or(usize::MAX),
        seconds: seconds.parse().unwrap_or(f32::MAX),
        outcome: fields.next().unwrap_or("").to_owned(),
    }
}

/// **No document makes an import hold past its limit**, measured by the
/// allocator, and none whose tables are named thousands of times costs
/// thousands of times their decoding.
#[test]
fn every_hostile_document_stays_inside_its_limit_in_real_memory() {
    if let Some(path) = std::env::var_os(CASE) {
        measure_one(&path.to_string_lossy());
        return;
    }
    let mut failures = Vec::new();
    for (at, case) in cases().into_iter().enumerate() {
        // The JSON chunk is parsed into a tree the limit does not count, a
        // small multiple of its own length; the binary chunk is read in
        // place.
        let json = u32::from_le_bytes([
            case.bytes[12],
            case.bytes[13],
            case.bytes[14],
            case.bytes[15],
        ]);
        let parsing = 16 * json as usize + MIB;
        let cost = measure_in_child(case.name, &case.bytes, at);
        println!(
            "{}: {} B document, real peak {} B, held {} B, {:.3} s, {}",
            case.name,
            case.bytes.len(),
            cost.peak,
            cost.held,
            cost.seconds,
            cost.outcome
        );
        if cost.outcome != "read" && cost.outcome != "limit" {
            failures.push(format!(
                "{}: refused for something else: {}",
                case.name, cost.outcome
            ));
        }
        if cost.held > LIMIT || cost.held > cost.peak {
            failures.push(format!(
                "{}: held_bytes {} against a real peak of {}",
                case.name, cost.held, cost.peak
            ));
        }
        if cost.peak > LIMIT + parsing {
            failures.push(format!(
                "{}: real peak {} past the limit {LIMIT}",
                case.name, cost.peak
            ));
        }
        if let Some(most) = case.seconds_at_most
            && cost.seconds > most
        {
            failures.push(format!(
                "{}: took {:.3} s, past {most} s",
                case.name, cost.seconds
            ));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
