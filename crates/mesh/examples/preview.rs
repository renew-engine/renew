//! Imports a model and writes a shaded three-quarter preview of it as a
//! PNG, with nothing but this crate: the quickest way to see whether an
//! asset came through the importer the right way up, the right way out
//! and with its parts where they belong.
//!
//! ```text
//! cargo run -p renew-mesh --example preview -- model.glb preview.png [size] [clip] [seconds] [yaw]
//! ```
//!
//! With a clip number and a time, the nodes are posed by that animation
//! clip at that time before the picture is taken. `yaw` turns the model
//! about the vertical, in radians, to look at another side of it.
//!
//! The model is flattened to world space, viewed orthographically from
//! the front right and above, and lit by one directional light. Back
//! faces are culled unless the material is double sided, so a model
//! whose winding is wrong shows its inside. Textures are not sampled:
//! surfaces take their material's base colour times the vertex colour.

// An example is a tool: it reads the file it is pointed at and writes
// the picture it was asked for, which the library itself never does.
#![allow(
    clippy::disallowed_methods,
    clippy::disallowed_types,
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::many_single_char_names
)]

use std::process::ExitCode;

use renew_mesh::cooked::crc32;
use renew_mesh::import::{self, ImportOptions};
use renew_mesh::scene::Scene;

/// Encodes RGB rows as a PNG whose image data is stored, not squeezed:
/// the format allows it, and it keeps this example free of a compressor.
fn png(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    fn chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(&kind);
        out.extend_from_slice(data);
        let sum = crc32(&out[start..]);
        out.extend_from_slice(&sum.to_be_bytes());
    }
    // Each row is a filter byte (none) and its pixels.
    let mut raw = Vec::with_capacity(rgb.len() + height as usize);
    for row in rgb.chunks(width as usize * 3) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut stream = vec![0x78, 0x01];
    let mut blocks = raw.chunks(0xFFFF).peekable();
    while let Some(block) = blocks.next() {
        stream.push(u8::from(blocks.peek().is_none()));
        stream.extend_from_slice(&(block.len() as u16).to_le_bytes());
        stream.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
        stream.extend_from_slice(block);
    }
    let (mut a, mut b) = (1_u32, 0_u32);
    for &byte in &raw {
        a = (a + u32::from(byte)) % 65521;
        b = (b + a) % 65521;
    }
    stream.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut header = Vec::new();
    header.extend_from_slice(&width.to_be_bytes());
    header.extend_from_slice(&height.to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(&mut out, *b"IHDR", &header);
    chunk(&mut out, *b"IDAT", &stream);
    chunk(&mut out, *b"IEND", &[]);
    out
}

/// Turns a world-space vector into view space: a turn about the
/// vertical, then a tilt towards the viewer.
fn view(v: [f32; 3], yaw: f32) -> [f32; 3] {
    let (yaw_sin, yaw_cos) = yaw.sin_cos();
    let (tilt_sin, tilt_cos) = 0.45_f32.sin_cos();
    let x = v[0] * yaw_cos - v[2] * yaw_sin;
    let z = v[0] * yaw_sin + v[2] * yaw_cos;
    [
        x,
        v[1] * tilt_cos - z * tilt_sin,
        v[1] * tilt_sin + z * tilt_cos,
    ]
}

fn render(scene: &Scene, size: usize, yaw: f32) -> Vec<u8> {
    let view = |v: [f32; 3]| view(v, yaw);
    let parts = scene.flatten_by_material();
    let mut low = [f32::MAX; 3];
    let mut high = [f32::MIN; 3];
    for part in &parts {
        for &position in &part.positions {
            let p = view(position);
            for axis in 0..3 {
                low[axis] = low[axis].min(p[axis]);
                high[axis] = high[axis].max(p[axis]);
            }
        }
    }
    let extent = (high[0] - low[0]).max(high[1] - low[1]).max(1e-6);
    let scale = size as f32 * 0.9 / extent;
    let centre = [low[0].midpoint(high[0]), low[1].midpoint(high[1])];
    let half = size as f32 * 0.5;

    let mut color = vec![[0.02_f32, 0.025, 0.035]; size * size];
    let mut depth = vec![f32::MIN; size * size];
    let light = {
        let l = [0.35_f32, 0.6, 0.72];
        let length = (l[0] * l[0] + l[1] * l[1] + l[2] * l[2]).sqrt();
        [l[0] / length, l[1] / length, l[2] / length]
    };
    for part in &parts {
        let material = part
            .submeshes
            .first()
            .and_then(|run| scene.materials.get(run.material as usize));
        let base = material.map_or([0.8, 0.8, 0.8, 1.0], |m| m.base_color);
        let double_sided = material.is_some_and(|m| m.double_sided);
        let corner = |index: u32| {
            let at = index as usize;
            let p = view(part.positions[at]);
            let n = part.normals.get(at).map_or([0.0, 0.0, 1.0], |n| view(*n));
            let c = part.colors.get(at).copied().unwrap_or([1.0; 4]);
            (
                [
                    (p[0] - centre[0]) * scale + half,
                    half - (p[1] - centre[1]) * scale,
                    p[2],
                ],
                n,
                c,
            )
        };
        for triangle in part.indices.as_chunks::<3>().0 {
            let (p0, n0, c0) = corner(triangle[0]);
            let (p1, n1, c1) = corner(triangle[1]);
            let (p2, n2, c2) = corner(triangle[2]);
            // Twice the signed area on screen. The image's Y runs down,
            // so a triangle that winds counter-clockwise towards the
            // viewer has a negative one here.
            let area = (p1[0] - p0[0]) * (p2[1] - p0[1]) - (p1[1] - p0[1]) * (p2[0] - p0[0]);
            if area == 0.0 || (area > 0.0 && !double_sided) {
                continue;
            }
            let facing = if area > 0.0 { -1.0 } else { 1.0 };
            let min_x = p0[0].min(p1[0]).min(p2[0]).floor().max(0.0) as usize;
            let max_x = (p0[0].max(p1[0]).max(p2[0]).ceil() as usize).min(size - 1);
            let min_y = p0[1].min(p1[1]).min(p2[1]).floor().max(0.0) as usize;
            let max_y = (p0[1].max(p1[1]).max(p2[1]).ceil() as usize).min(size - 1);
            for y in min_y..=max_y {
                for x in min_x..=max_x {
                    let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
                    let w0 = ((p1[0] - px) * (p2[1] - py) - (p1[1] - py) * (p2[0] - px)) / area;
                    let w1 = ((p2[0] - px) * (p0[1] - py) - (p2[1] - py) * (p0[0] - px)) / area;
                    let w2 = 1.0 - w0 - w1;
                    if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                        continue;
                    }
                    let z = w0 * p0[2] + w1 * p1[2] + w2 * p2[2];
                    let pixel = y * size + x;
                    if z <= depth[pixel] {
                        continue;
                    }
                    depth[pixel] = z;
                    let mix = |a: f32, b: f32, c: f32| w0 * a + w1 * b + w2 * c;
                    let n = [
                        mix(n0[0], n1[0], n2[0]),
                        mix(n0[1], n1[1], n2[1]),
                        mix(n0[2], n1[2], n2[2]),
                    ];
                    let length = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt().max(1e-6);
                    let lit =
                        facing * (n[0] * light[0] + n[1] * light[1] + n[2] * light[2]) / length;
                    let shade = 0.22 + 0.78 * lit.max(0.0);
                    color[pixel] = [
                        base[0] * mix(c0[0], c1[0], c2[0]) * shade,
                        base[1] * mix(c0[1], c1[1], c2[1]) * shade,
                        base[2] * mix(c0[2], c1[2], c2[2]) * shade,
                    ];
                }
            }
        }
    }
    color
        .iter()
        .flat_map(|pixel| {
            pixel.map(|linear| (linear.clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0) as u8)
        })
        .collect()
}

fn main() -> ExitCode {
    let arguments: Vec<String> = std::env::args().collect();
    let (Some(input), Some(output)) = (arguments.get(1), arguments.get(2)) else {
        eprintln!("usage: preview <model> <output.png> [size] [clip] [seconds] [yaw]");
        return ExitCode::FAILURE;
    };
    let size = arguments
        .get(3)
        .and_then(|text| text.parse::<usize>().ok())
        .unwrap_or(512)
        .clamp(16, 4096);
    let bytes = match std::fs::read(input) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("{input}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let folder = std::path::Path::new(input)
        .parent()
        .map(std::path::Path::to_path_buf);
    // Under the default options the importer only ever asks for a name
    // that stays inside the model's own folder -- relative, with no
    // drive or root, its `..` folded and never leading out -- so joining
    // it onto that folder cannot read anything outside it, whatever the
    // model says. (`UriPolicy::Within` lets a model reach a sibling
    // folder under a root the caller names.)
    let scene = match import::model(&bytes, &ImportOptions::default(), &mut |name| {
        std::fs::read(folder.as_ref()?.join(name)).ok()
    }) {
        Ok(mut scene) => {
            let clip = arguments.get(4).and_then(|text| text.parse::<usize>().ok());
            let time = arguments.get(5).and_then(|text| text.parse::<f32>().ok());
            if let Some(clip) = clip.and_then(|clip| scene.clips.get(clip)).cloned() {
                clip.apply(time.unwrap_or(0.0), &mut scene.nodes);
                println!(
                    "posed by clip {:?} ({} tracks, {:.3} s) at {:.3} s",
                    clip.name.as_deref().unwrap_or(""),
                    clip.tracks.len(),
                    clip.duration,
                    time.unwrap_or(0.0)
                );
            }
            scene
        }
        Err(refusal) => {
            eprintln!("{input}: {refusal}");
            return ExitCode::FAILURE;
        }
    };
    println!(
        "{} meshes, {} triangles, {} nodes, {} materials, {} skins, {} clips, {} images",
        scene.meshes.len(),
        scene
            .meshes
            .iter()
            .map(renew_mesh::MeshData::triangle_count)
            .sum::<usize>(),
        scene.nodes.len(),
        scene.materials.len(),
        scene.skins.len(),
        scene.clips.len(),
        scene.images.len()
    );
    for extension in &scene.report.unsupported_extensions {
        println!("not imported: {extension}");
    }
    for note in &scene.report.notes {
        println!("note: {note}");
    }
    let yaw = arguments
        .get(6)
        .and_then(|text| text.parse::<f32>().ok())
        .unwrap_or(0.6);
    let picture = png(size as u32, size as u32, &render(&scene, size, yaw));
    if let Err(error) = std::fs::write(output, picture) {
        eprintln!("{output}: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
