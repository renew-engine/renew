//! The whole of a glTF 2.0 asset, read into a [`Scene`].
//!
//! [`crate::gltf`] reads static geometry into one triangle soup. This
//! module reads everything a game asset carries: every mesh and
//! primitive with all its vertex streams, the node hierarchy, skins,
//! animations, morph targets, cameras, lights, materials, textures and
//! images.
//!
//! The same promise holds as everywhere else in this crate: every byte
//! string gets an answer. A refusal is a named [`GltfError`]; nothing
//! panics; and what one file may make this module allocate is bounded by
//! the caller's [`ImportLimits`], however the document is written: every
//! table is counted at the capacity it is allocated with, before it is
//! allocated, so what is held at once stays under
//! [`ImportLimits::max_scene_bytes`] and what is allocated in all, freed
//! or not, under eight times that. The one allocation counted only once
//! it exists is a resource the caller's resolver hands back, and the
//! parsed document itself, which is a small multiple of its length.
//!
//! This module never opens a file. A `.gltf` that keeps buffers or
//! images in other files is read through a resolver the caller passes,
//! which is handed each URI and returns that resource's bytes.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    reason = "counts here are checked against table lengths and a byte budget before they are \
              narrowed, integer components become floats exactly as the format defines, and a \
              reader of one table is one function"
)]

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use renew_json::Value;
use renew_math::{Mat4, Vec4};

use crate::accessor::{AccessorError, BufferView, Component};
use crate::data::{MeshData, Submesh};
use crate::error::MeshError;
use crate::format::{self, Format};
use crate::gltf::{self, GltfError};
use crate::ops::{Normals, SoupOptions, UNIT_SLACK, UpAxis, unit_or};
use crate::pbr::Alpha;
use crate::primitive::Mode;
use crate::scene::{
    Camera, Clip, Filter, Image, Interpolation, Light, LightKind, LineSet, Material, MeshInfo,
    MipFilter, MorphTarget, Node, PointSet, Projection, Property, Report, Sampler, Scene,
    SceneRoots, Skin, Texture, TextureSlot, TextureTransform, Track, Wrap,
};
use crate::{data_uri, glb, meshopt, mtl, obj, ply};

/// The most one file may make the importer build, in bytes.
///
/// A policy ceiling like the crate's other ones: far past any model a
/// game loads, and what stops a small document from asking for a great
/// deal of memory by pointing many accessors at the same bytes or by
/// declaring a huge accessor that has no bytes behind it at all.
pub const MAX_SCENE_BYTES: usize = 1 << 30;

/// The default for [`ImportLimits::max_image_bytes`].
pub const MAX_IMAGE_BYTES: usize = 512 << 20;

/// How many sets of joint influences are read before the strongest four
/// are kept: `JOINTS_0` to `JOINTS_3`, sixteen influences a vertex.
const MAX_INFLUENCE_SETS: usize = 4;

/// Extensions the importer implements or can pass through untouched.
const SUPPORTED_EXTENSIONS: [&str; 16] = [
    "EXT_mesh_gpu_instancing",
    "KHR_materials_transmission",
    "KHR_materials_ior",
    "KHR_materials_clearcoat",
    "KHR_materials_specular",
    "EXT_meshopt_compression",
    "KHR_materials_pbrSpecularGlossiness",
    "KHR_lights_punctual",
    "KHR_materials_emissive_strength",
    "KHR_materials_unlit",
    "KHR_texture_transform",
    "KHR_mesh_quantization",
    "KHR_texture_basisu",
    "EXT_texture_webp",
    "EXT_texture_avif",
    "MSFT_texture_dds",
];

/// Extensions that put an image behind a texture in place of `source`.
const TEXTURE_SOURCE_EXTENSIONS: [&str; 4] = [
    "KHR_texture_basisu",
    "EXT_texture_webp",
    "EXT_texture_avif",
    "MSFT_texture_dds",
];

/// How an asset is imported.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ImportOptions {
    /// Unit scale baked into the whole model; `1.0` leaves it alone.
    /// See [`Scene::apply_scale`] for what it touches.
    pub scale: f32,
    /// The up axis the asset was authored with. glTF is `+Y` up by
    /// definition, so [`UpAxis::Z`] is for assets that ignore that.
    pub up: UpAxis,
    /// What to do for a primitive that has no normals. The format says
    /// such a primitive is flat shaded, which is the default.
    pub normals: Normals,
    /// Compute tangents for primitives that have normals and a first
    /// texture coordinate set but no tangents of their own.
    pub tangents: bool,
    /// Keep the bytes of every image. When `false` the images come back
    /// with their names and media types and no bytes.
    pub keep_images: bool,
    /// How much the import may hold. Raise these for a very large
    /// asset; lower them when reading files nobody vouches for.
    pub limits: ImportLimits,
    /// Which resource names the resolver may be asked for.
    pub uris: UriPolicy,
}

impl Default for ImportOptions {
    fn default() -> Self {
        Self {
            scale: 1.0,
            up: UpAxis::Y,
            normals: Normals::Flat,
            tangents: true,
            keep_images: true,
            limits: ImportLimits::default(),
            uris: UriPolicy::Inside,
        }
    }
}

/// How much one import may hold in memory.
///
/// Every allocation of imported data is counted against
/// `max_scene_bytes` before it is made: the decoded accessors and
/// decompressed buffers an import works from while it needs them, and
/// everything the returned scene owns (meshes, lines, points, morph
/// targets, tracks, images, names, extras). An import that would pass a
/// limit is refused with [`GltfError::OverLimit`]; it never returns a
/// scene larger than the limit and never allocates past it on the
/// strength of a number in the file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImportLimits {
    /// Most bytes of imported data held at any one moment.
    pub max_scene_bytes: usize,
    /// Most bytes of encoded images the scene may hold. They count
    /// towards `max_scene_bytes` as well.
    pub max_image_bytes: usize,
}

impl Default for ImportLimits {
    /// [`MAX_SCENE_BYTES`] in all, [`MAX_IMAGE_BYTES`] of it images.
    fn default() -> Self {
        Self {
            max_scene_bytes: MAX_SCENE_BYTES,
            max_image_bytes: MAX_IMAGE_BYTES,
        }
    }
}

impl ImportLimits {
    /// No limit at all, for a file whose author is trusted and whose
    /// size is whatever it is.
    pub const UNLIMITED: Self = Self {
        max_scene_bytes: usize::MAX,
        max_image_bytes: usize::MAX,
    };
}

/// Which external resource names a resolver is asked for.
///
/// A name is always relative to the folder the document is in, which is
/// what the usual resolver joins it onto. Its `..` segments are folded
/// first (`textures/../images/a.png` is `images/a.png`), so what decides
/// is where the name really leads: a name that leads outside the root the
/// policy allows is never handed to the resolver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UriPolicy {
    /// Only names that stay inside the document's own folder: relative,
    /// with no scheme, drive or root, and not climbing out of it. The
    /// resolver receives them normalised by [`inside`]. A buffer named
    /// any other way refuses the import; an image named any other way is
    /// reported and left without bytes. This is the default, because a
    /// model is data from somewhere else and the usual resolver joins
    /// the name onto a directory and reads whatever that gives.
    #[default]
    Inside,
    /// Names that stay inside a root folder `levels` folders above the
    /// document's own: the same rules as [`UriPolicy::Inside`], except
    /// that a name may climb out of the document's folder that many
    /// times. This is for a model kept beside the folders it shares with
    /// others -- `../textures/brick.png` from `models/house.gltf` under
    /// one asset root -- and `levels` is how deep the document sits below
    /// that root (one, there). The resolver receives the name normalised
    /// by [`within`], relative to the document's folder and beginning
    /// with at most `levels` `../` segments, so joining it onto that
    /// folder stays inside the root.
    Within {
        /// How many folders the document's own folder is below the root
        /// a name may not leave.
        levels: u32,
    },
    /// Every name, exactly as the document spells it once its percent
    /// escapes are decoded. For a resolver that is itself rooted, such
    /// as one that looks names up in a virtual file system.
    Verbatim,
}

/// Turns a resource name from a file into a relative path that cannot
/// leave the folder it is joined onto, or `None` when it could.
///
/// [`within`] with no folder above the document's own to climb to: a
/// name that leads out of the folder it is joined onto is refused,
/// however it is spelled. This is the check the importer applies under
/// [`UriPolicy::Inside`]; a resolver that reads files can join the result
/// onto its base directory directly.
#[must_use]
pub fn inside(name: &str) -> Option<String> {
    within(name, 0)
}

/// Turns a resource name from a file into a relative path that leads
/// at most `levels` folders above the one it is joined onto, or `None`
/// when it could lead further.
///
/// The name is split on `/` and `\`; empty and `.` segments are dropped,
/// and a `..` segment takes back the name before it. What is left is
/// joined with `/`, after as many `../` segments as the name climbs above
/// its folder -- at most `levels` of them. Folding is lexical, the way
/// the asset system folds a path from content, so the answer does not
/// depend on what is on disk. Refused, so that no spelling of a path
/// reaches a file system as anything but plain names inside the root:
///
/// * an empty name (or one that folds to nothing), and one longer than
///   1024 bytes or with a segment longer than 255;
/// * a leading `/` or `\` (a rooted, network or device path);
/// * a `:` anywhere (a drive, a scheme such as `https:` or `file:`, an
///   alternate data stream);
/// * a name that climbs more than `levels` folders;
/// * a control character, or any of `* ? " < > |`;
/// * a segment that ends in `.` or a space;
/// * a device name some systems answer to in every folder (`CON`, `PRN`,
///   `AUX`, `NUL`, `COM0`–`COM9`, `LPT0`–`LPT9`, `CONIN$`, `CONOUT$`),
///   in any case and with or without an extension.
///
/// These are the same rules the asset system applies to every path that
/// comes from content. This is the check the importer applies under
/// [`UriPolicy::Within`].
#[must_use]
pub fn within(name: &str, levels: u32) -> Option<String> {
    const DEVICES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
    if name.len() > 1024 || name.contains(':') || name.starts_with(['/', '\\']) {
        return None;
    }
    let mut kept: Vec<&str> = Vec::new();
    let mut climbed = 0_u32;
    for segment in name.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            if kept.pop().is_none() {
                climbed += 1;
                if climbed > levels {
                    return None;
                }
            }
            continue;
        }
        let forbidden = |c: char| c.is_control() || matches!(c, '*' | '?' | '"' | '<' | '>' | '|');
        if segment.len() > 255 || segment.ends_with(['.', ' ']) || segment.chars().any(forbidden) {
            return None;
        }
        // A device answers to its name whatever extension follows it.
        let stem = segment.split('.').next().unwrap_or(segment).trim_end();
        let upper = stem.to_ascii_uppercase();
        let numbered = |prefix: &str| {
            upper
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.len() == 1 && rest.bytes().all(|b| b.is_ascii_digit()))
        };
        if DEVICES.contains(&upper.as_str()) || numbered("COM") || numbered("LPT") {
            return None;
        }
        kept.push(segment);
    }
    if kept.is_empty() {
        return None;
    }
    let mut out = String::with_capacity(name.len());
    for _ in 0..climbed {
        out.push_str("../");
    }
    for (at, segment) in kept.iter().enumerate() {
        if at > 0 {
            out.push('/');
        }
        out.push_str(segment);
    }
    Some(out)
}

/// Imports a binary glTF, or a glTF document whose resources are all
/// embedded.
///
/// # Errors
///
/// A [`GltfError`] naming what was wrong and where. A document that
/// keeps a buffer in another file is refused with
/// [`GltfError::ExternalResource`]; use [`gltf_with`] for those.
pub fn gltf(bytes: &[u8], options: &ImportOptions) -> Result<Scene, GltfError> {
    gltf_with(bytes, options, &mut |_| None)
}

/// Imports a glTF asset, fetching external resources through `resolver`.
///
/// The resolver is called with each external URI, percent-decoded and
/// still relative to the document, and returns that resource's bytes or
/// `None`. A buffer it cannot supply refuses the import; an image it
/// cannot supply is recorded in [`Report::missing_images`] and comes
/// back with no bytes.
///
/// # Errors
///
/// A [`GltfError`] naming what was wrong and where.
pub fn gltf_with(
    bytes: &[u8],
    options: &ImportOptions,
    resolver: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
) -> Result<Scene, GltfError> {
    let (document, chunk) = if glb::looks_like(bytes) {
        let container = glb::read(bytes).map_err(GltfError::Container)?;
        (container.json, container.binary)
    } else {
        (bytes, None)
    };
    // A byte order mark is not JSON, and the format says a document must
    // not begin with one -- but text editors add them, and skipping three
    // bytes that cannot mean anything else costs nothing.
    let document = document
        .strip_prefix(&[0xEF, 0xBB, 0xBF])
        .unwrap_or(document);
    let json = gltf::parse(document)?;
    let root = json.root();
    root.entries()?;

    // A unit scale has to be a size: zero flattens the model, a negative
    // one turns it inside out and a value that is not a number destroys
    // it. Each is refused by name rather than quietly ignored.
    if !(options.scale.is_finite() && options.scale > 0.0) {
        return Err(out_of_range("scale"));
    }
    let mut report = Report::default();
    check_asset(root, &mut report)?;

    let budget = Budget::new(options.limits);
    let mut buffers = read_buffers(root, chunk, resolver, &budget, options.uris)?;
    let mut views = gltf::buffer_views(root)?;
    decompress_views(root, &mut buffers, &mut views, &budget)?;
    let accessors = read_accessors(root, &budget)?;
    let mut slots = budget.vec::<Slot>(accessors.len())?;
    slots.resize_with(accessors.len(), Slot::default);
    let doc = Doc {
        buffers,
        views,
        accessors,
        budget,
        slots: RefCell::new(slots),
    };
    doc.count_uses(root);

    let mut scene = Scene {
        samplers: read_samplers(root, &doc)?,
        ..Scene::default()
    };
    scene.images = read_images(root, &doc, *options, resolver, &mut report)?;
    scene.textures = read_textures(root, &doc, &scene, &mut report)?;
    scene.materials = read_materials(root, &doc, scene.textures.len(), &mut report)?;
    scene.cameras = read_cameras(root, &doc)?;
    scene.lights = read_lights(root, &doc)?;

    let file_materials = scene.materials.len();
    let rows = doc.table(root, "meshes")?;
    let mut max_joint = doc.budget.vec(rows.len())?;
    scene.meshes = doc.budget.vec(rows.len())?;
    scene.mesh_info = doc.budget.vec(rows.len())?;
    // What finding each primitive's vertices works in, shared by every
    // mesh so that it is grown once to the largest accessor and not
    // rebuilt mesh by mesh.
    let mut scratch = Scratch::default();
    for row in rows {
        let built = read_mesh(
            row,
            &doc,
            &mut scratch,
            *options,
            file_materials,
            &mut report,
        )?;
        max_joint.push(built.max_joint);
        scene.meshes.push(built.mesh);
        scene.mesh_info.push(built.info);
        // The mesh is built; what it decoded is freed unless a later
        // reader names it too.
        mesh_accessors(row, &mut |index| doc.finished(index));
    }
    doc.budget.release(scratch.charged);
    drop(scratch);
    let default_material = u32::try_from(file_materials).unwrap_or(u32::MAX);
    let uses_default = scene.meshes.iter().zip(&scene.mesh_info).any(|(m, info)| {
        m.submeshes
            .iter()
            .any(|run| run.material == default_material)
            || info.lines.iter().any(|l| l.material == default_material)
            || info.points.iter().any(|p| p.material == default_material)
    });
    if uses_default {
        // One more row, in a table made at its new size before the old
        // one is freed.
        let mut grown = doc.budget.vec::<Material>(scene.materials.len() + 1)?;
        grown.append(&mut scene.materials);
        grown.push(Material::default());
        let old = core::mem::replace(&mut scene.materials, grown);
        doc.budget
            .release(old.capacity() * core::mem::size_of::<Material>());
        scene.default_material = Some(default_material);
    }

    let skin_rows = doc.table(root, "skins")?;
    let (nodes, instanced) = read_nodes(root, &doc, &scene, skin_rows.len(), &mut report)?;
    scene.nodes = nodes;
    scene.skins = read_skins(&skin_rows, &doc, scene.nodes.len())?;
    for node in &scene.nodes {
        let (Some(mesh), Some(skin)) = (node.mesh, node.skin) else {
            continue;
        };
        let joints = scene.skins.get(skin as usize).map_or(0, |s| s.joints.len());
        if let Some(&Some(used)) = max_joint.get(mesh as usize)
            && used as usize >= joints
        {
            return Err(GltfError::NoSuchEntry {
                table: "skin joints",
                index: used as usize,
                count: joints,
            });
        }
    }
    read_scenes(root, &doc, &mut scene, &mut report)?;
    scene.clips = read_animations(root, &doc, &scene, &instanced, &mut report)?;
    doc.budget
        .release(instanced.capacity() * core::mem::size_of::<Instanced>());
    drop(instanced);
    doc.forget_decoded();

    if options.scale.to_bits() != 1.0_f32.to_bits() {
        scene.apply_scale(options.scale);
    }
    if options.up == UpAxis::Z {
        scene.convert_z_up();
    }
    // Checking the hierarchy marks every node, in two tables of its own.
    let marks = scene.nodes.len().saturating_mul(16);
    doc.budget.take(marks)?;
    report.peak_bytes = doc.budget.peak.get();
    scene.report = report;
    // The promise that whatever comes back can be indexed without
    // checking is kept by checking here, once, rather than by trusting
    // that every reader above agrees with the scene's own rules. It also
    // catches what only the options can do, such as a unit scale that
    // takes a coordinate past what a float holds.
    if scene.validate().is_err() {
        return Err(unsupported(
            "a combination of tables this reader cannot assemble into one consistent scene",
        ));
    }
    Ok(scene)
}

/// Imports a model in any format this crate reads: glTF and binary
/// glTF in full, and OBJ, STL, PLY and the mesh blob as a scene of one
/// mesh on one node.
///
/// An OBJ file's `usemtl` groups become submeshes and its `mtllib`
/// libraries are fetched through `resolver` and converted: diffuse
/// colour and map become the base colour, the specular exponent becomes
/// a roughness, opacity below one becomes blending. Texture maps a
/// library names are fetched through `resolver` too. A library or map
/// the resolver cannot supply is recorded in the report, and the
/// geometry is imported regardless.
///
/// # Errors
///
/// A [`MeshError`] from the reader the bytes were recognised as; a glTF
/// refusal arrives as [`MeshError::Gltf`].
pub fn model(
    bytes: &[u8],
    options: &ImportOptions,
    resolver: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
) -> Result<Scene, MeshError> {
    // The same refusal the glTF path gives, for every format.
    if !(options.scale.is_finite() && options.scale > 0.0) {
        return Err(MeshError::Gltf(Box::new(out_of_range("scale"))));
    }
    let soup_options = SoupOptions {
        normals: options.normals,
        flip_v: false,
        scale: options.scale,
        up: options.up,
        tangents: options.tangents,
    };
    let mut scene = Scene::default();
    let (mesh, names) = match format::detect(bytes) {
        Format::Gltf | Format::Glb => {
            return gltf_with(bytes, options, resolver).map_err(|e| MeshError::Gltf(Box::new(e)));
        }
        Format::Mtl => return Err(MeshError::NoGeometry),
        Format::Obj => obj::read_mesh_data_with(
            bytes,
            &SoupOptions {
                flip_v: true,
                ..soup_options
            },
        )?,
        Format::Ply => (
            ply::read_mesh_data_with(
                bytes,
                &SoupOptions {
                    flip_v: true,
                    ..soup_options
                },
            )?,
            Vec::new(),
        ),
        found @ (Format::Stl | Format::Blob) => {
            let soup = found.read(bytes).ok_or(MeshError::NoGeometry)??;
            (soup.to_mesh_data_with(&soup_options), Vec::new())
        }
    };

    if names.is_empty() {
        scene.materials.push(Material {
            metallic: 0.0,
            ..Material::default()
        });
    } else {
        let mut library: Vec<mtl::Material> = Vec::new();
        for name in obj::materials(bytes)?.libraries {
            let fetched = allowed(&name, options.uris).and_then(|inside| resolver(&inside));
            match fetched.map(|found| mtl::read(&found)) {
                Some(Ok(found)) => library.extend(found),
                Some(Err(refusal)) => note(
                    &mut scene.report,
                    &format!("material library `{name}` was not read: {refusal}"),
                ),
                None => note(
                    &mut scene.report,
                    &format!("material library `{name}` was not supplied"),
                ),
            }
        }
        for name in &names {
            let converted = match library.iter().find(|found| &found.name == name) {
                Some(found) => material_from_mtl(found, &mut scene, *options, resolver),
                None => Material {
                    name: Some(name.clone()),
                    metallic: 0.0,
                    ..Material::default()
                },
            };
            scene.materials.push(converted);
        }
    }
    scene.meshes.push(mesh);
    scene.mesh_info.push(MeshInfo::default());
    scene.nodes.push(Node {
        mesh: Some(0),
        ..Node::default()
    });
    scene.roots.push(0);
    scene.scenes.push(SceneRoots {
        name: None,
        nodes: vec![0],
    });
    if scene.validate().is_err() {
        return Err(MeshError::Unsupported {
            wanted: "a file whose contents make a consistent scene",
        });
    }
    Ok(scene)
}

/// The metallic-roughness base colour and metalness that reflect and
/// scatter light the way a specular-glossiness diffuse and specular
/// colour do.
///
/// In the metallic-roughness model a surface of base colour `c` and
/// metalness `m` scatters `c (1 - k)(1 - m)` and reflects, head on,
/// `k (1 - m) + c m`, where `k` is the four per cent every non-metal
/// reflects. In the other model the surface scatters `d (1 - s_max)` and
/// reflects `s`. Setting the two equal, for brightness rather than each
/// channel, and eliminating `c` leaves a quadratic in `m`:
///
/// ```text
/// k m^2 + (D + s - 2k) m + (k - s) = 0,   D = d (1 - s_max) / (1 - k)
/// ```
///
/// whose root between zero and one is the metalness. The base colour is
/// then what each equation gives for `c`: from the scattered light for a
/// non-metal, from the reflected light for a metal, and a blend of the
/// two by `m` in between.
fn metal_from_specular(diffuse: [f32; 4], specular: [f32; 3]) -> ([f32; 4], f32) {
    const K: f32 = 0.04;
    let brightness = |c: [f32; 3]| 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
    let d = [diffuse[0], diffuse[1], diffuse[2]];
    let strongest = specular[0].max(specular[1]).max(specular[2]);
    let kept = 1.0 - strongest;
    let s = brightness(specular);
    let metallic = if s <= K {
        // No more reflective than any non-metal: not a metal at all.
        0.0
    } else {
        let scattered = brightness(d) * kept / (1.0 - K);
        let b = scattered + s - 2.0 * K;
        let discriminant = (b * b - 4.0 * K * (K - s)).max(0.0);
        ((-b + discriminant.sqrt()) / (2.0 * K)).clamp(0.0, 1.0)
    };
    let mut base = [0.0, 0.0, 0.0, diffuse[3]];
    for channel in 0..3 {
        let from_scattered = d[channel] * kept / ((1.0 - K) * (1.0 - metallic).max(1e-4));
        let from_reflected = (specular[channel] - K * (1.0 - metallic)) / metallic.max(1e-4);
        let blended = from_scattered + (from_reflected - from_scattered) * metallic;
        base[channel] = blended.clamp(0.0, 1.0);
    }
    (base, metallic)
}

/// One colour channel from the sRGB encoding to linear light.
pub(crate) fn srgb_to_linear(value: f32) -> f32 {
    let value = value.clamp(0.0, 1.0);
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// Converts a material of the older Phong vocabulary to the scene's.
fn material_from_mtl(
    found: &mtl::Material,
    scene: &mut Scene,
    options: ImportOptions,
    resolver: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
) -> Material {
    let mut out = Material {
        name: Some(found.name.clone()),
        metallic: 0.0,
        ..Material::default()
    };
    // Material library colours are authored for display, so they are
    // decoded like any other sRGB colour on the way in.
    if let Some(diffuse) = found.diffuse {
        let linear = diffuse.map(srgb_to_linear);
        out.base_color = [linear[0], linear[1], linear[2], 1.0];
    }
    if let Some(emissive) = found.emissive {
        out.emissive = emissive.map(srgb_to_linear);
    }
    if let Some(opacity) = found.opacity {
        out.base_color[3] = opacity.clamp(0.0, 1.0);
        if opacity < 1.0 {
            out.alpha = Alpha::Blend;
        }
    }
    if let Some(shininess) = found.shininess {
        // The usual bridge from a Blinn-Phong exponent to a roughness.
        out.roughness = (2.0 / (shininess.max(0.0) + 2.0)).sqrt().clamp(0.0, 1.0);
    }
    for map in &found.maps {
        let slot = match map.slot {
            mtl::MapSlot::Diffuse => &mut out.base_color_texture,
            mtl::MapSlot::Normal => &mut out.normal_texture,
            mtl::MapSlot::Bump => {
                // A bump map in this format is a height map. Read as a
                // normal map it would light the surface wrongly, so it
                // is left out and said to be.
                note(
                    &mut scene.report,
                    "a bump (height) map was not imported: it is not a normal map",
                );
                continue;
            }
            _ => continue,
        };
        let image = scene
            .images
            .iter()
            .position(|image| image.uri.as_deref() == Some(map.name.as_str()))
            .unwrap_or_else(|| {
                let held: usize = scene.images.iter().map(|image| image.bytes.len()).sum();
                let bytes = if options.keep_images {
                    allowed(&map.name, options.uris)
                        .and_then(|inside| resolver(&inside))
                        // An image that would pass the caller's limit is
                        // treated as one that could not be had.
                        .filter(|bytes| {
                            held.saturating_add(bytes.len()) <= options.limits.max_image_bytes
                        })
                        .unwrap_or_else(|| {
                            if scene.report.missing_images.len() < 4096 {
                                scene.report.missing_images.push(map.name.clone());
                            }
                            Vec::new()
                        })
                } else {
                    Vec::new()
                };
                scene.images.push(Image {
                    name: None,
                    media_type: sniff(&bytes)
                        .or_else(|| media_type_of_name(&map.name))
                        .map(str::to_owned),
                    uri: Some(map.name.clone()),
                    bytes,
                });
                scene.textures.push(Texture {
                    name: None,
                    image: Some((scene.images.len() - 1) as u32),
                    fallback_image: None,
                    sampler: None,
                });
                scene.images.len() - 1
            });
        *slot = Some(TextureSlot {
            texture: image as u32,
            uv_set: 0,
            transform: None,
        });
    }
    out
}

/// How many times [`ImportLimits::max_scene_bytes`] one import may
/// allocate in all, counting what it frees again.
///
/// The limit on what is held at once bounds memory; this bounds work. A
/// document can name one decoded table from any number of places, or
/// declare any number of large tables with no bytes behind them, and
/// each use costs time even when its memory is given back. Every byte the
/// importer allocates is also counted here and never given back, so the
/// time an import takes is bounded by its limit whatever the document
/// does. A real asset allocates a small multiple of what it ends up
/// holding, far inside this.
const WORK_FACTOR: usize = 8;

/// The one account every allocation of imported data is drawn on.
///
/// `take` is called *before* memory is allocated and refuses when the
/// total held would pass the caller's limit; `release` gives back what
/// was only needed for a while (a decoded accessor once its last user is
/// done, a primitive's own streams once they are joined into its mesh).
/// What is counted is the capacity allocated, not the length used: every
/// table is allocated at its exact final size through [`Budget::vec`], so
/// the two agree. What is still held when the import returns is what the
/// scene owns, plus the buffers the import worked from.
struct Budget {
    held: Cell<usize>,
    peak: Cell<usize>,
    /// Everything ever taken, freed or not; see [`WORK_FACTOR`].
    spent: Cell<usize>,
    images: Cell<usize>,
    limits: ImportLimits,
}

impl Budget {
    fn new(limits: ImportLimits) -> Self {
        Self {
            held: Cell::new(0),
            peak: Cell::new(0),
            spent: Cell::new(0),
            images: Cell::new(0),
            limits,
        }
    }

    /// Accounts for `bytes` about to be allocated.
    fn take(&self, bytes: usize) -> Result<(), GltfError> {
        let total = self.held.get().saturating_add(bytes);
        if total > self.limits.max_scene_bytes {
            return Err(GltfError::OverLimit {
                what: "imported data",
                needed: total as u64,
                limit: self.limits.max_scene_bytes as u64,
            });
        }
        let spent = self.spent.get().saturating_add(bytes);
        let most = self.limits.max_scene_bytes.saturating_mul(WORK_FACTOR);
        if spent > most {
            return Err(GltfError::OverLimit {
                what: "data built over the whole import, freed or not (eight times the scene limit)",
                needed: spent as u64,
                limit: most as u64,
            });
        }
        self.held.set(total);
        self.spent.set(spent);
        self.peak.set(self.peak.get().max(total));
        Ok(())
    }

    /// Accounts for `count` values of type `T`.
    fn rows<T>(&self, count: usize) -> Result<(), GltfError> {
        self.take(count.saturating_mul(core::mem::size_of::<T>()))
    }

    /// An empty vector with room for exactly `count` values, accounted
    /// for before it is allocated. An allocation the system refuses is
    /// refused here by name rather than ending the process.
    fn vec<T>(&self, count: usize) -> Result<Vec<T>, GltfError> {
        self.rows::<T>(count)?;
        let mut out = Vec::new();
        if out.try_reserve_exact(count).is_err() {
            return Err(GltfError::OverLimit {
                what: "imported data the system would allocate",
                needed: count.saturating_mul(core::mem::size_of::<T>()) as u64,
                limit: self.limits.max_scene_bytes as u64,
            });
        }
        Ok(out)
    }

    /// Pushes onto a vector whose final length was not known when it was
    /// made. Growing allocates the larger table, accounted for first, and
    /// frees the smaller one, so what is counted is what is allocated.
    fn push<T>(&self, into: &mut Vec<T>, value: T) -> Result<(), GltfError> {
        if into.len() == into.capacity() {
            let room = into.capacity().saturating_mul(2).max(4);
            let mut grown = self.vec::<T>(room)?;
            grown.append(into);
            let old = core::mem::replace(into, grown);
            self.release(old.capacity().saturating_mul(core::mem::size_of::<T>()));
        }
        into.push(value);
        Ok(())
    }

    /// Gives back bytes that were taken and have since been freed.
    fn release(&self, bytes: usize) {
        self.held.set(self.held.get().saturating_sub(bytes));
    }

    /// Accounts for the bytes of one image the scene will keep.
    fn image(&self, bytes: usize) -> Result<(), GltfError> {
        let total = self.images.get().saturating_add(bytes);
        if total > self.limits.max_image_bytes {
            return Err(GltfError::OverLimit {
                what: "embedded images",
                needed: total as u64,
                limit: self.limits.max_image_bytes as u64,
            });
        }
        self.take(bytes)?;
        self.images.set(total);
        Ok(())
    }

    /// Settles a reservation against what was really built: `reserved`
    /// was taken beforehand, `exact` is what is held now.
    fn settle(&self, reserved: usize, exact: usize) -> Result<(), GltfError> {
        if exact > reserved {
            self.take(exact - reserved)
        } else {
            self.release(reserved - exact);
            Ok(())
        }
    }
}

/// The shape of an accessor's elements, matrices included.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Scalar,
    Vec2,
    Vec3,
    Vec4,
    Mat2,
    Mat3,
    Mat4,
}

impl Kind {
    fn from_name(name: &str) -> Result<Self, GltfError> {
        Ok(match name {
            "SCALAR" => Self::Scalar,
            "VEC2" => Self::Vec2,
            "VEC3" => Self::Vec3,
            "VEC4" => Self::Vec4,
            "MAT2" => Self::Mat2,
            "MAT3" => Self::Mat3,
            "MAT4" => Self::Mat4,
            _ => return Err(GltfError::Accessor(AccessorError::UnknownShape)),
        })
    }

    const fn components(self) -> usize {
        match self {
            Self::Scalar => 1,
            Self::Vec2 => 2,
            Self::Vec3 => 3,
            Self::Vec4 | Self::Mat2 => 4,
            Self::Mat3 => 9,
            Self::Mat4 => 16,
        }
    }

    /// Rows per column for a matrix; zero for everything else.
    const fn matrix_rows(self) -> usize {
        match self {
            Self::Mat2 => 2,
            Self::Mat3 => 3,
            Self::Mat4 => 4,
            _ => 0,
        }
    }

    /// Bytes one column of a matrix occupies: the format pads each
    /// column to a four-byte boundary.
    const fn column_bytes(self, component: usize) -> usize {
        (self.matrix_rows() * component).div_ceil(4) * 4
    }

    /// Bytes one element occupies in its buffer.
    const fn element_bytes(self, component: usize) -> usize {
        match self.matrix_rows() {
            0 => self.components() * component,
            rows => rows * self.column_bytes(component),
        }
    }

    /// Where component `index` of an element sits inside the element.
    const fn component_offset(self, index: usize, component: usize) -> usize {
        match self.matrix_rows() {
            0 => index * component,
            rows => (index / rows) * self.column_bytes(component) + (index % rows) * component,
        }
    }
}

/// The overlay of a sparse accessor.
#[derive(Clone, Copy, Debug)]
struct Sparse {
    count: usize,
    indices_view: usize,
    indices_offset: usize,
    indices_component: Component,
    values_view: usize,
    values_offset: usize,
}

/// One accessor row, as the document states it.
#[derive(Clone, Copy, Debug)]
struct Acc {
    view: Option<usize>,
    offset: usize,
    component: Component,
    normalized: bool,
    count: usize,
    kind: Kind,
    sparse: Option<Sparse>,
    /// The `min` and `max` the document states, for three-component
    /// float accessors that state both.
    bounds: Option<[[f32; 3]; 2]>,
}

/// The document's binary tables, the accessors decoded so far, and the
/// budget everything draws on.
struct Doc<'a> {
    buffers: Vec<Cow<'a, [u8]>>,
    views: Vec<(usize, BufferView)>,
    accessors: Vec<Acc>,
    budget: Budget,
    /// One slot for each accessor: what has been decoded from it and how
    /// many readers have yet to use it.
    slots: RefCell<Vec<Slot>>,
}

/// What has been decoded from one accessor, shared by every reader that
/// names it.
///
/// An accessor is decoded once for the whole import -- however many
/// meshes, primitives, skins, instanced nodes and animation channels name
/// it -- and each way of reading it is kept until the last of those
/// readers is done. Before anything is read the document is walked once
/// to count the readers of every accessor ([`Doc::count_uses`]); each
/// reader says when it is done ([`Doc::finished`]), and the last one frees
/// the slot and gives its bytes back. So the work and the memory of
/// decoding follow the accessors the file holds, not how often it names
/// them.
#[derive(Default)]
struct Slot {
    /// The accessor as floats: index 0 with integers as stated, 1 with
    /// unsigned integers taken as fractions whatever the accessor says;
    /// 2 and 3 the same with every value that is not finite made zero.
    floats: [Option<Rc<Vec<f32>>>; 4],
    /// For floats 0 and 1, the first element with a value that is not
    /// finite, once decoded.
    bad: [Option<usize>; 2],
    /// The accessor as unsigned integers.
    unsigned: Option<Rc<Vec<u32>>>,
    /// For an animation input, the keys that move forward in time.
    advancing: Option<Rc<Vec<u32>>>,
    /// For positions, whether any lies outside the stated bounds.
    outside: Option<bool>,
    /// Bytes taken from the budget for everything above.
    bytes: usize,
    /// Readers that have yet to say they are done.
    uses: u32,
}

fn no_entry(table: &'static str, index: usize, count: usize) -> GltfError {
    GltfError::NoSuchEntry {
        table,
        index,
        count,
    }
}

fn unsupported(found: &'static str) -> GltfError {
    GltfError::Unsupported { found }
}

fn out_of_range(field: &'static str) -> GltfError {
    GltfError::FactorOutOfRange { field }
}

/// One component as a float, normalised when the accessor says so.
fn float_of(component: Component, normalized: bool, bytes: &[u8]) -> f32 {
    let raw = match (component, bytes) {
        (Component::F32, &[a, b, c, d]) => return f32::from_le_bytes([a, b, c, d]),
        (Component::I8, &[a]) => f32::from(i8::from_le_bytes([a])),
        (Component::U8, &[a]) => f32::from(a),
        (Component::I16, &[a, b]) => f32::from(i16::from_le_bytes([a, b])),
        (Component::U16, &[a, b]) => f32::from(u16::from_le_bytes([a, b])),
        (Component::U32, &[a, b, c, d]) => u32::from_le_bytes([a, b, c, d]) as f32,
        _ => 0.0,
    };
    if normalized {
        component.normalize(raw)
    } else {
        raw
    }
}

/// One unsigned component as an integer. Signed and float components
/// are refused before this is reached, and read as zero if not.
fn unsigned_of(component: Component, _normalized: bool, bytes: &[u8]) -> u32 {
    match (component, bytes) {
        (Component::U8, &[a]) => u32::from(a),
        (Component::U16, &[a, b]) => u32::from(u16::from_le_bytes([a, b])),
        (Component::U32, &[a, b, c, d]) => u32::from_le_bytes([a, b, c, d]),
        _ => 0,
    }
}

impl Doc<'_> {
    /// The rows of one of the document's tables, each checked to be an
    /// object.
    fn table<'v>(&self, root: Value<'v>, key: &str) -> Result<Vec<Value<'v>>, GltfError> {
        let Some(table) = root.get(key) else {
            return Ok(Vec::new());
        };
        let mut rows = self.budget.vec(table.len())?;
        for row in table.elements()? {
            row.entries()?;
            rows.push(row);
        }
        Ok(rows)
    }

    /// The bytes a buffer view addresses, and the stride it states.
    fn region(&self, view: usize) -> Result<(&[u8], Option<usize>), GltfError> {
        let &(buffer, row) = self
            .views
            .get(view)
            .ok_or_else(|| no_entry("bufferViews", view, self.views.len()))?;
        let bytes = self
            .buffers
            .get(buffer)
            .ok_or_else(|| no_entry("buffers", buffer, self.buffers.len()))?;
        Ok((row.resolve(bytes)?, row.byte_stride))
    }

    fn accessor(&self, index: usize) -> Result<Acc, GltfError> {
        self.accessors
            .get(index)
            .copied()
            .ok_or_else(|| no_entry("accessors", index, self.accessors.len()))
    }

    /// Every component of every element of an accessor, converted by
    /// `convert`, with the sparse overlay applied.
    fn decode<T: Copy + Default>(
        &self,
        acc: &Acc,
        convert: fn(Component, bool, &[u8]) -> T,
    ) -> Result<Vec<T>, GltfError> {
        let components = acc.kind.components();
        let size = acc.component.size();
        let element = acc.kind.element_bytes(size);
        let too_large = || {
            GltfError::Accessor(AccessorError::TooLarge {
                field: "accessor count",
                value: acc.count as u64,
            })
        };
        let total = acc.count.checked_mul(components).ok_or_else(too_large)?;

        // Bounds first: when there are bytes behind the accessor, they
        // bound its count, so nothing is allocated for a count that lies.
        let dense = match acc.view {
            None => None,
            Some(view) => {
                let (bytes, stride) = self.region(view)?;
                let stride = stride.unwrap_or(element);
                if stride < element {
                    return Err(GltfError::Accessor(
                        AccessorError::StrideSmallerThanElement { stride, element },
                    ));
                }
                if acc.count > 0 {
                    let needs = (acc.count as u64 - 1)
                        .checked_mul(stride as u64)
                        .and_then(|span| span.checked_add(acc.offset as u64))
                        .and_then(|span| span.checked_add(element as u64))
                        .ok_or_else(too_large)?;
                    if needs > bytes.len() as u64 {
                        return Err(GltfError::Accessor(AccessorError::OutOfRange {
                            needs,
                            available: bytes.len(),
                        }));
                    }
                }
                Some((bytes, stride))
            }
        };
        let mut out = self.budget.vec::<T>(total)?;
        out.resize(total, T::default());

        let read_element = |bytes: &[u8], at: usize, into: &mut [T]| {
            let Some(chunk) = bytes.get(at..at + element) else {
                return;
            };
            for (index, slot) in into.iter_mut().enumerate() {
                let start = acc.kind.component_offset(index, size);
                if let Some(raw) = chunk.get(start..start + size) {
                    *slot = convert(acc.component, acc.normalized, raw);
                }
            }
        };
        if let Some((bytes, stride)) = dense {
            for (index, into) in out.chunks_exact_mut(components).enumerate() {
                read_element(bytes, acc.offset + index * stride, into);
            }
        }

        if let Some(sparse) = acc.sparse {
            if sparse.count > acc.count {
                return Err(GltfError::Accessor(AccessorError::OutOfRange {
                    needs: sparse.count as u64,
                    available: acc.count,
                }));
            }
            let (index_bytes, _) = self.region(sparse.indices_view)?;
            let (value_bytes, _) = self.region(sparse.values_view)?;
            let index_size = sparse.indices_component.size();
            let fits = |offset: usize, each: usize, bytes: &[u8]| {
                let needs = (sparse.count as u64)
                    .saturating_mul(each as u64)
                    .saturating_add(offset as u64);
                if needs > bytes.len() as u64 {
                    Err(GltfError::Accessor(AccessorError::OutOfRange {
                        needs,
                        available: bytes.len(),
                    }))
                } else {
                    Ok(())
                }
            };
            fits(sparse.indices_offset, index_size, index_bytes)?;
            fits(sparse.values_offset, element, value_bytes)?;
            for entry in 0..sparse.count {
                let at = sparse.indices_offset + entry * index_size;
                let target = index_bytes
                    .get(at..at + index_size)
                    .map_or(0, |raw| unsigned_of(sparse.indices_component, false, raw))
                    as usize;
                let Some(into) = target
                    .checked_mul(components)
                    .and_then(|start| out.get_mut(start..start + components))
                else {
                    return Err(GltfError::Geometry(MeshError::IndexOutOfRange {
                        index: i64::try_from(target).unwrap_or(i64::MAX),
                        count: acc.count,
                        face: entry as u32,
                    }));
                };
                read_element(value_bytes, sparse.values_offset + entry * element, into);
            }
        }
        Ok(out)
    }

    /// An accessor as floats, every one of them finite.
    fn floats(&self, index: usize, field: &'static str) -> Result<(Rc<Vec<f32>>, Acc), GltfError> {
        let acc = self.accessor(index)?;
        let (values, bad) = self.shared_floats(index, acc.normalized)?;
        if let Some(bad) = bad {
            return Err(GltfError::Geometry(MeshError::NotFinite {
                field,
                index: bad as u32,
            }));
        }
        Ok((values, acc))
    }

    /// An accessor of unsigned integers.
    fn unsigned(&self, index: usize) -> Result<(Rc<Vec<u32>>, Acc), GltfError> {
        let acc = self.accessor(index)?;
        if !acc.component.addresses() {
            return Err(GltfError::Accessor(AccessorError::NotAnIndexType {
                found: acc.component.code(),
            }));
        }
        let cached = self
            .slots
            .borrow()
            .get(index)
            .and_then(|slot| slot.unsigned.clone());
        if let Some(found) = cached {
            return Ok((found, acc));
        }
        let values = Rc::new(self.decode(&acc, unsigned_of)?);
        let bytes = values.len() * 4;
        self.keep(index, bytes, |slot| {
            slot.unsigned = Some(Rc::clone(&values));
        });
        Ok((values, acc))
    }

    /// An accessor as floats, decoded once for the whole import, with the
    /// first element holding a value that is not finite. `normalized`
    /// overrides what the accessor states.
    fn shared_floats(
        &self,
        index: usize,
        normalized: bool,
    ) -> Result<(Rc<Vec<f32>>, Option<usize>), GltfError> {
        let flavour = usize::from(normalized);
        let cached = self.slots.borrow().get(index).and_then(|slot| {
            slot.floats[flavour]
                .clone()
                .map(|found| (found, slot.bad[flavour]))
        });
        if let Some(found) = cached {
            return Ok(found);
        }
        let mut acc = self.accessor(index)?;
        acc.normalized = normalized;
        let values = self.decode(&acc, float_of)?;
        let bad = values
            .iter()
            .position(|value| !value.is_finite())
            .map(|at| at / acc.kind.components());
        let values = Rc::new(values);
        let bytes = values.len() * 4;
        self.keep(index, bytes, |slot| {
            slot.floats[flavour] = Some(Rc::clone(&values));
            slot.bad[flavour] = bad;
        });
        Ok((values, bad))
    }

    /// The same floats with every value that is not finite made zero,
    /// and whether any had to be. The repaired copy is made once.
    fn repaired_floats(
        &self,
        index: usize,
        normalized: bool,
    ) -> Result<(Rc<Vec<f32>>, bool), GltfError> {
        let (raw, bad) = self.shared_floats(index, normalized)?;
        if bad.is_none() {
            return Ok((raw, false));
        }
        let flavour = usize::from(normalized) | 2;
        let cached = self
            .slots
            .borrow()
            .get(index)
            .and_then(|slot| slot.floats[flavour].clone());
        if let Some(found) = cached {
            return Ok((found, true));
        }
        let mut fixed = self.budget.vec::<f32>(raw.len())?;
        fixed.extend(
            raw.iter()
                .map(|&value| if value.is_finite() { value } else { 0.0 }),
        );
        let fixed = Rc::new(fixed);
        self.keep(index, raw.len() * 4, |slot| {
            slot.floats[flavour] = Some(Rc::clone(&fixed));
        });
        Ok((fixed, true))
    }

    /// Of an animation input's keys, the ones that move forward in time:
    /// a key no later than the last one kept is dropped. Worked out once
    /// for the whole import, and allocated at its exact size.
    fn advancing(&self, index: usize, times: &[f32]) -> Result<Rc<Vec<u32>>, GltfError> {
        let cached = self
            .slots
            .borrow()
            .get(index)
            .and_then(|slot| slot.advancing.clone());
        if let Some(found) = cached {
            return Ok(found);
        }
        // Counted first, so the list is allocated once at its size.
        let forward = || {
            let mut last: Option<f32> = None;
            times.iter().enumerate().filter_map(move |(key, &time)| {
                if last.is_none_or(|last| time > last) {
                    last = Some(time);
                    Some(key as u32)
                } else {
                    None
                }
            })
        };
        let count = forward().count();
        let mut kept = self.budget.vec::<u32>(count)?;
        kept.extend(forward());
        let kept = Rc::new(kept);
        self.keep(index, count * 4, |slot| {
            slot.advancing = Some(Rc::clone(&kept));
        });
        Ok(kept)
    }

    /// Records something decoded from accessor `index` and the bytes it
    /// took from the budget.
    fn keep(&self, index: usize, bytes: usize, store: impl FnOnce(&mut Slot)) {
        match self.slots.borrow_mut().get_mut(index) {
            Some(slot) => {
                store(slot);
                slot.bytes = slot.bytes.saturating_add(bytes);
            }
            // Every index was checked against the table before decoding,
            // so this is not reached; were it, nothing would keep the
            // bytes and they are given back.
            None => self.budget.release(bytes),
        }
    }

    /// One reader of accessor `index` is done with it. When it was the
    /// last, everything decoded from the accessor is freed.
    fn finished(&self, index: usize) {
        let freed = {
            let mut slots = self.slots.borrow_mut();
            let Some(slot) = slots.get_mut(index) else {
                return;
            };
            slot.uses = slot.uses.saturating_sub(1);
            if slot.uses > 0 {
                return;
            }
            core::mem::take(slot)
        };
        self.budget.release(freed.bytes);
    }

    /// Frees everything still decoded, whoever was to read it.
    fn forget_decoded(&self) {
        let freed: usize = self
            .slots
            .borrow_mut()
            .iter_mut()
            .map(|slot| core::mem::take(slot).bytes)
            .sum();
        self.budget.release(freed);
    }

    /// Counts the readers of every accessor, walking the document the
    /// way the readers below will: each mesh, skin, instanced node and
    /// animation channel is one use of every accessor it names.
    fn count_uses(&self, root: Value<'_>) {
        let mut slots = self.slots.borrow_mut();
        let mut count = |index: usize| {
            if let Some(slot) = slots.get_mut(index) {
                slot.uses = slot.uses.saturating_add(1);
            }
        };
        let rows = |key: &str| {
            root.get(key)
                .and_then(|table| table.elements().ok())
                .into_iter()
                .flatten()
        };
        for row in rows("meshes") {
            mesh_accessors(row, &mut count);
        }
        for row in rows("skins") {
            skin_accessors(row, &mut count);
        }
        for row in rows("nodes") {
            instancing_accessors(row, &mut count);
        }
        for row in rows("animations") {
            for channel in row
                .get("channels")
                .and_then(|all| all.elements().ok())
                .into_iter()
                .flatten()
            {
                channel_accessors(row, channel, &mut count);
            }
        }
    }
}

/// Calls `each` with every accessor a mesh's primitives name.
fn mesh_accessors(row: Value<'_>, each: &mut dyn FnMut(usize)) {
    let mut named = |value: Value<'_>| {
        if let Ok(index) = value.as_u32() {
            each(index as usize);
        }
    };
    let Some(Ok(primitives)) = row.get("primitives").map(Value::elements) else {
        return;
    };
    for primitive in primitives {
        if let Some(Ok(attributes)) = primitive.get("attributes").map(Value::entries) {
            for (_, value) in attributes {
                named(value);
            }
        }
        if let Some(value) = primitive.get("indices") {
            named(value);
        }
        if let Some(Ok(targets)) = primitive.get("targets").map(Value::elements) {
            for target in targets {
                if let Ok(streams) = target.entries() {
                    for (_, value) in streams {
                        named(value);
                    }
                }
            }
        }
    }
}

/// Calls `each` with the accessor a skin names.
fn skin_accessors(row: Value<'_>, each: &mut dyn FnMut(usize)) {
    if let Some(Ok(index)) = row.get("inverseBindMatrices").map(Value::as_u32) {
        each(index as usize);
    }
}

/// Calls `each` with every accessor a node's instancing names.
fn instancing_accessors(row: Value<'_>, each: &mut dyn FnMut(usize)) {
    if let Some(attributes) = instancing_of(row) {
        attribute_accessors(attributes, each);
    }
}

/// Calls `each` with every accessor an object of attributes names.
fn attribute_accessors(attributes: Value<'_>, each: &mut dyn FnMut(usize)) {
    let Ok(entries) = attributes.entries() else {
        return;
    };
    for (_, value) in entries {
        if let Ok(index) = value.as_u32() {
            each(index as usize);
        }
    }
}

/// Calls `each` with the input and output accessors of the sampler an
/// animation channel uses, when the channel targets a node.
fn channel_accessors(animation: Value<'_>, channel: Value<'_>, each: &mut dyn FnMut(usize)) {
    if channel
        .get("target")
        .and_then(|target| target.get("node"))
        .is_none()
    {
        return;
    }
    let Some(Ok(sampler)) = channel.get("sampler").map(Value::as_u32) else {
        return;
    };
    let Some(sampler) = animation
        .get("samplers")
        .and_then(|all| all.index(sampler as usize))
    else {
        return;
    };
    for key in ["input", "output"] {
        if let Some(Ok(index)) = sampler.get(key).map(Value::as_u32) {
            each(index as usize);
        }
    }
}

fn name_of(doc: &Doc<'_>, row: Value<'_>) -> Result<Option<String>, GltfError> {
    match row.get("name") {
        None => Ok(None),
        Some(value) => {
            let spelled = value.as_str()?;
            // Decoding never lengthens a string, so its spelling bounds it.
            doc.budget.take(spelled.as_written().len())?;
            Ok(Some(spelled.decode()))
        }
    }
}

/// The raw text of a row's `extras`, exactly as the document wrote it.
fn extras_of(doc: &Doc<'_>, row: Value<'_>) -> Result<Option<String>, GltfError> {
    match row.get("extras") {
        None => Ok(None),
        Some(value) => {
            let text = value.text();
            doc.budget.take(text.len())?;
            Ok(Some(text.to_owned()))
        }
    }
}

/// Adds a note to the report once, however often its cause recurs, and
/// stops adding when the report already holds a great many.
fn note(report: &mut Report, text: &str) {
    if report.notes.len() < 256 && !report.notes.iter().any(|seen| seen == text) {
        report.notes.push(text.to_owned());
    }
}

fn extension<'v>(row: Value<'v>, name: &str) -> Option<Value<'v>> {
    row.get("extensions").and_then(|all| all.get(name))
}

/// Records every extension a row uses that the importer does not know.
fn note_extensions(row: Value<'_>, report: &mut Report) {
    let Some(Ok(entries)) = row.get("extensions").map(Value::entries) else {
        return;
    };
    for (key, _) in entries {
        note_extension(&key.decode(), report);
    }
}

fn note_extension(name: &str, report: &mut Report) {
    if !SUPPORTED_EXTENSIONS.contains(&name)
        && !report
            .unsupported_extensions
            .iter()
            .any(|seen| seen == name)
        && report.unsupported_extensions.len() < 256
    {
        report.unsupported_extensions.push(name.to_owned());
    }
}

fn opt_u32(row: Value<'_>, key: &str) -> Result<Option<u32>, GltfError> {
    match row.get(key) {
        None => Ok(None),
        Some(value) => Ok(Some(value.as_u32()?)),
    }
}

fn opt_f32(row: Value<'_>, key: &str) -> Result<Option<f32>, GltfError> {
    match row.get(key) {
        None => Ok(None),
        Some(value) => Ok(Some(value.as_f32()?)),
    }
}

/// A fixed-length array of numbers, when the member is there.
fn opt_floats<const N: usize>(
    row: Value<'_>,
    key: &'static str,
) -> Result<Option<[f32; N]>, GltfError> {
    let Some(array) = row.get(key) else {
        return Ok(None);
    };
    let mut out = [0.0_f32; N];
    let mut seen = 0;
    for value in array.elements()? {
        *out.get_mut(seen).ok_or_else(|| out_of_range(key))? = value.as_f32()?;
        seen += 1;
    }
    if seen != N {
        return Err(out_of_range(key));
    }
    Ok(Some(out))
}

/// A reference into another table, checked against that table's length.
fn reference(
    row: Value<'_>,
    key: &str,
    table: &'static str,
    count: usize,
) -> Result<Option<u32>, GltfError> {
    let Some(index) = opt_u32(row, key)? else {
        return Ok(None);
    };
    if index as usize >= count {
        return Err(no_entry(table, index as usize, count));
    }
    Ok(Some(index))
}

fn check_asset(root: Value<'_>, report: &mut Report) -> Result<(), GltfError> {
    match root.get("asset").and_then(|asset| asset.get("version")) {
        None => note(
            report,
            "the document states no asset version; read as glTF 2.0",
        ),
        Some(version) => {
            let version = version.as_str()?.decode();
            if version != "2" && !version.starts_with("2.") {
                return Err(unsupported("an asset version other than 2"));
            }
        }
    }
    if let Some(used) = root.get("extensionsUsed") {
        for name in used.elements()? {
            note_extension(&name.as_str()?.decode(), report);
        }
    }
    if let Some(required) = root.get("extensionsRequired") {
        for name in required.elements()? {
            let name = name.as_str()?.decode();
            // Geometry compressed in a way this crate does not decode
            // cannot be read as anything else, so a file that requires it
            // is refused by name. Any other required extension changes
            // how a surface looks, not whether the model can be
            // assembled, and is reported.
            match name.as_str() {
                "KHR_draco_mesh_compression" => {
                    return Err(unsupported("KHR_draco_mesh_compression"));
                }
                "KHR_meshopt_compression" => {
                    return Err(unsupported("KHR_meshopt_compression"));
                }
                _ => {}
            }
            if !SUPPORTED_EXTENSIONS.contains(&name.as_str()) {
                note_extension(&name, report);
                note(
                    report,
                    &format!("the document requires `{name}`, which is not implemented"),
                );
            }
        }
    }
    note_extensions(root, report);
    Ok(())
}

/// Decodes the `%XX` escapes of a URI reference.
fn percent_decode(uri: &str) -> String {
    let bytes = uri.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(&byte) = bytes.get(at) {
        let escaped = (byte == b'%')
            .then(|| bytes.get(at + 1..at + 3))
            .flatten()
            .and_then(|pair| core::str::from_utf8(pair).ok())
            .and_then(|pair| u8::from_str_radix(pair, 16).ok());
        if let Some(value) = escaped {
            out.push(value);
            at += 3;
        } else {
            out.push(byte);
            at += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The name a resolver is asked for under the caller's policy, or
/// `None` when the policy does not allow asking for it.
fn allowed(name: &str, policy: UriPolicy) -> Option<String> {
    match policy {
        UriPolicy::Inside => inside(name),
        UriPolicy::Within { levels } => within(name, levels),
        UriPolicy::Verbatim => Some(name.to_owned()),
    }
}

/// The same for a URI reference, whose percent escapes are decoded
/// first so an escaped `..` or `:` is seen for what it is.
fn resolvable(uri: &str, policy: UriPolicy) -> Option<String> {
    allowed(&percent_decode(uri), policy)
}

fn read_buffers<'a>(
    root: Value<'_>,
    chunk: Option<&'a [u8]>,
    resolver: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    budget: &Budget,
    policy: UriPolicy,
) -> Result<Vec<Cow<'a, [u8]>>, GltfError> {
    let Some(table) = root.get("buffers") else {
        return Ok(Vec::new());
    };
    // Room for the decompressed views that may follow is made when they
    // are found.
    let mut out: Vec<Cow<'a, [u8]>> = budget.vec(table.len())?;
    for (index, buffer) in table.elements()?.enumerate() {
        let declared = buffer
            .get("byteLength")
            .ok_or(GltfError::MissingField { path: "byteLength" })?
            .as_u32()? as usize;
        // A compressed asset declares the buffer its views would occupy
        // uncompressed and marks it as a fallback. Nothing here reads
        // it -- every view into it is decoded from its compressed stream
        // -- so it is not fetched, whether or not it names a file: not
        // shipping that file is the point of compressing.
        let placeholder = extension(buffer, "EXT_meshopt_compression")
            .and_then(|found| found.get("fallback"))
            .is_some_and(|flag| flag.as_bool().unwrap_or(false));
        if placeholder {
            out.push(Cow::Borrowed(&[]));
            continue;
        }
        let resource: Cow<'a, [u8]> = match buffer.get("uri") {
            None => {
                if index != 0 {
                    return Err(GltfError::BufferWithoutSource { buffer: index });
                }
                Cow::Borrowed(chunk.ok_or(GltfError::NoBinaryChunk)?)
            }
            Some(uri) => {
                let spelled = uri.as_str()?;
                // The decoded spelling is a copy of its written length,
                // held until the resource is had.
                let written = spelled.as_written().len();
                budget.take(written)?;
                let text = spelled.decode();
                let resource = if data_uri::looks_like(&text) {
                    // A payload is three quarters the length of its
                    // spelling at most, and is allocated at that.
                    budget.take(text.len() / 4 * 3)?;
                    Cow::Owned(data_uri::read(&text).map_err(GltfError::Payload)?.bytes)
                } else {
                    // A buffer the policy does not let the resolver be
                    // asked for is a buffer that cannot be had. What the
                    // resolver hands back is counted as it arrives.
                    let name = resolvable(&text, policy).ok_or(GltfError::ExternalResource)?;
                    let bytes = resolver(&name).ok_or(GltfError::ExternalResource)?;
                    budget.take(bytes.capacity())?;
                    Cow::Owned(bytes)
                };
                drop(text);
                budget.release(written);
                resource
            }
        };
        if resource.len() < declared {
            return Err(GltfError::BufferTooShort {
                buffer: index,
                declared,
                available: resource.len(),
            });
        }
        out.push(match resource {
            Cow::Borrowed(bytes) => Cow::Borrowed(bytes.get(..declared).unwrap_or(bytes)),
            Cow::Owned(mut bytes) => {
                bytes.truncate(declared);
                Cow::Owned(bytes)
            }
        });
    }
    Ok(out)
}

/// Decodes every buffer view compressed with `EXT_meshopt_compression`
/// into a buffer of its own and points the view at it, so everything
/// after this reads plain bytes.
fn decompress_views(
    root: Value<'_>,
    buffers: &mut Vec<Cow<'_, [u8]>>,
    views: &mut [(usize, BufferView)],
    budget: &Budget,
) -> Result<(), GltfError> {
    let Some(table) = root.get("bufferViews") else {
        return Ok(());
    };
    for (index, row) in table.elements()?.enumerate() {
        let Some(found) = extension(row, "EXT_meshopt_compression") else {
            continue;
        };
        found.entries()?;
        let Some(&(_, view)) = views.get(index) else {
            continue;
        };
        let source = required(found, "buffer")?.as_u32()? as usize;
        let offset = opt_u32(found, "byteOffset")?.unwrap_or(0) as usize;
        let length = required(found, "byteLength")?.as_u32()? as usize;
        let stride = required(found, "byteStride")?.as_u32()? as usize;
        let count = required(found, "count")?.as_u32()? as usize;
        let mode = required(found, "mode")?.as_str()?;
        let mode = if mode.eq_str("ATTRIBUTES") {
            meshopt::Mode::Attributes
        } else if mode.eq_str("TRIANGLES") {
            meshopt::Mode::Triangles
        } else if mode.eq_str("INDICES") {
            meshopt::Mode::Indices
        } else {
            return Err(out_of_range("mode"));
        };
        let filter = match found.get("filter") {
            None => meshopt::Filter::None,
            Some(filter) => {
                let filter = filter.as_str()?;
                if filter.eq_str("NONE") {
                    meshopt::Filter::None
                } else if filter.eq_str("OCTAHEDRAL") {
                    meshopt::Filter::Octahedral
                } else if filter.eq_str("QUATERNION") {
                    meshopt::Filter::Quaternion
                } else if filter.eq_str("EXPONENTIAL") {
                    meshopt::Filter::Exponential
                } else {
                    return Err(out_of_range("filter"));
                }
            }
        };
        // The view states how long the decoded data is, and the stream
        // states it again as a count of elements; they must agree before
        // anything is allocated on the strength of either.
        let decoded = count.saturating_mul(stride);
        if decoded != view.byte_length {
            return Err(GltfError::Geometry(MeshError::CountMismatch {
                declared: decoded as u64,
                actual: view.byte_length,
                count: count as u32,
            }));
        }
        budget.take(decoded)?;
        let bytes = buffers
            .get(source)
            .ok_or_else(|| no_entry("buffers", source, buffers.len()))?;
        let stream = offset
            .checked_add(length)
            .and_then(|end| bytes.get(offset..end))
            .ok_or(GltfError::Accessor(AccessorError::ViewOutOfRange {
                needs: offset as u64 + length as u64,
                available: bytes.len(),
            }))?;
        let plain =
            meshopt::decode(mode, filter, count, stride, stream).map_err(
                |refusal| match refusal {
                    meshopt::MeshoptError::Header { .. } => {
                        unsupported("a compressed stream with this header")
                    }
                    meshopt::MeshoptError::Stride { .. } => out_of_range("byteStride"),
                    meshopt::MeshoptError::Count { .. } => out_of_range("count"),
                    meshopt::MeshoptError::Truncated | meshopt::MeshoptError::Trailing => {
                        GltfError::Geometry(MeshError::CountMismatch {
                            declared: decoded as u64,
                            actual: length,
                            count: count as u32,
                        })
                    }
                },
            )?;
        budget.push(buffers, Cow::Owned(plain))?;
        views[index] = (
            buffers.len() - 1,
            BufferView {
                byte_offset: 0,
                byte_length: decoded,
                byte_stride: view.byte_stride,
            },
        );
    }
    Ok(())
}

/// A member that must be there, by name.
fn required<'v>(row: Value<'v>, key: &'static str) -> Result<Value<'v>, GltfError> {
    row.get(key).ok_or(GltfError::MissingField { path: key })
}

fn read_accessors(root: Value<'_>, budget: &Budget) -> Result<Vec<Acc>, GltfError> {
    let Some(table) = root.get("accessors") else {
        return Ok(Vec::new());
    };
    let mut out = budget.vec(table.len())?;
    for row in table.elements()? {
        row.entries()?;
        let component = Component::from_code(required(row, "componentType")?.as_u32()?)?;
        let kind = Kind::from_name(&required(row, "type")?.as_str()?.decode())?;
        let normalized = match row.get("normalized") {
            None => false,
            Some(value) => value.as_bool()?,
        };
        if normalized && matches!(component, Component::F32 | Component::U32) {
            return Err(GltfError::Accessor(
                AccessorError::NormalizedIsMeaningless {
                    found: component.code(),
                },
            ));
        }
        let sparse = match row.get("sparse") {
            None => None,
            Some(sparse) => {
                let indices = required(sparse, "indices")?;
                let values = required(sparse, "values")?;
                let indices_component =
                    Component::from_code(required(indices, "componentType")?.as_u32()?)?;
                if !indices_component.addresses() {
                    return Err(GltfError::Accessor(AccessorError::NotAnIndexType {
                        found: indices_component.code(),
                    }));
                }
                Some(Sparse {
                    count: required(sparse, "count")?.as_u32()? as usize,
                    indices_view: required(indices, "bufferView")?.as_u32()? as usize,
                    indices_offset: opt_u32(indices, "byteOffset")?.unwrap_or(0) as usize,
                    indices_component,
                    values_view: required(values, "bufferView")?.as_u32()? as usize,
                    values_offset: opt_u32(values, "byteOffset")?.unwrap_or(0) as usize,
                })
            }
        };
        out.push(Acc {
            view: opt_u32(row, "bufferView")?.map(|view| view as usize),
            offset: opt_u32(row, "byteOffset")?.unwrap_or(0) as usize,
            component,
            normalized,
            count: required(row, "count")?.as_u32()? as usize,
            kind,
            sparse,
            bounds: match (kind, component) {
                (Kind::Vec3, Component::F32) => {
                    match (opt_floats::<3>(row, "min"), opt_floats::<3>(row, "max")) {
                        (Ok(Some(low)), Ok(Some(high))) => Some([low, high]),
                        _ => None,
                    }
                }
                _ => None,
            },
        });
    }
    Ok(out)
}

fn read_samplers(root: Value<'_>, doc: &Doc<'_>) -> Result<Vec<Sampler>, GltfError> {
    let rows = doc.table(root, "samplers")?;
    let mut out = doc.budget.vec(rows.len())?;
    for row in rows {
        let mag = match opt_u32(row, "magFilter")? {
            Some(9728) => Filter::Nearest,
            None | Some(9729) => Filter::Linear,
            Some(_) => return Err(out_of_range("magFilter")),
        };
        let (min, mip) = match opt_u32(row, "minFilter")? {
            Some(9728) => (Filter::Nearest, MipFilter::None),
            Some(9729) => (Filter::Linear, MipFilter::None),
            Some(9984) => (Filter::Nearest, MipFilter::Nearest),
            Some(9985) => (Filter::Linear, MipFilter::Nearest),
            Some(9986) => (Filter::Nearest, MipFilter::Linear),
            None | Some(9987) => (Filter::Linear, MipFilter::Linear),
            Some(_) => return Err(out_of_range("minFilter")),
        };
        let wrap = |key: &'static str| match opt_u32(row, key)? {
            None | Some(10497) => Ok(Wrap::Repeat),
            Some(33648) => Ok(Wrap::MirroredRepeat),
            Some(33071) => Ok(Wrap::ClampToEdge),
            Some(_) => Err(out_of_range(key)),
        };
        out.push(Sampler {
            mag,
            min,
            mip,
            wrap_u: wrap("wrapS")?,
            wrap_v: wrap("wrapT")?,
        });
    }
    Ok(out)
}

/// The media type a file's first bytes give away, if they do.
fn sniff(bytes: &[u8]) -> Option<&'static str> {
    const KTX2: [u8; 12] = [
        0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
    ];
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if bytes.starts_with(&KTX2) {
        Some("image/ktx2")
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        Some("image/webp")
    } else if bytes.starts_with(b"DDS ") {
        Some("image/vnd-ms.dds")
    } else if bytes.starts_with(b"GIF8") {
        Some("image/gif")
    } else if bytes.starts_with(b"BM") {
        Some("image/bmp")
    } else {
        None
    }
}

/// The media type a file name's extension suggests, if it does.
fn media_type_of_name(uri: &str) -> Option<&'static str> {
    let extension = uri.rsplit('.').next()?.to_ascii_lowercase();
    Some(match extension.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "ktx2" => "image/ktx2",
        "webp" => "image/webp",
        "dds" => "image/vnd-ms.dds",
        "bmp" => "image/bmp",
        "tga" => "image/x-tga",
        "gif" => "image/gif",
        _ => return None,
    })
}

fn read_images(
    root: Value<'_>,
    doc: &Doc<'_>,
    options: ImportOptions,
    resolver: &mut dyn FnMut(&str) -> Option<Vec<u8>>,
    report: &mut Report,
) -> Result<Vec<Image>, GltfError> {
    let rows = doc.table(root, "images")?;
    let mut out = doc.budget.vec(rows.len())?;
    for row in rows {
        let stated = match row.get("mimeType") {
            None => None,
            Some(value) => {
                let spelled = value.as_str()?;
                doc.budget.take(spelled.as_written().len())?;
                Some(spelled.decode()).filter(|text| !text.is_empty())
            }
        };
        let mut image = Image {
            name: name_of(doc, row)?,
            ..Image::default()
        };
        let mut payload_type: Option<String> = None;
        // Bytes taken from the budget for a decoded payload, which either
        // becomes the image's bytes or is given back.
        let mut working = 0_usize;
        let bytes: Cow<'_, [u8]> = match (row.get("uri"), row.get("bufferView")) {
            (Some(_), Some(_)) => return Err(GltfError::ImageSource { both: true }),
            (None, None) => return Err(GltfError::ImageSource { both: false }),
            (None, Some(view)) => Cow::Borrowed(doc.region(view.as_u32()? as usize)?.0),
            (Some(uri), None) => {
                let spelled = uri.as_str()?;
                let text = if let Some(plain) = spelled.as_plain() {
                    Cow::Borrowed(plain)
                } else {
                    doc.budget.take(spelled.as_written().len())?;
                    working = spelled.as_written().len();
                    Cow::Owned(spelled.decode())
                };
                if text.is_empty() {
                    // An image that names nothing: what is left of one
                    // whose bytes were not kept. There is nothing to
                    // fetch and no name to report.
                    Cow::Borrowed(&[][..])
                } else if data_uri::looks_like(&text) {
                    working += text.len();
                    doc.budget.take(text.len())?;
                    let payload = data_uri::read(&text).map_err(GltfError::Payload)?;
                    if payload.media_type.starts_with("image/") {
                        payload_type = Some(payload.media_type.to_owned());
                    }
                    Cow::Owned(payload.bytes)
                } else {
                    // Decoding escapes never lengthens a name, and the
                    // name is kept on the image.
                    doc.budget.take(text.len())?;
                    let stated_name = percent_decode(&text);
                    payload_type = media_type_of_name(&stated_name).map(str::to_owned);
                    let fetched = match resolvable(&text, options.uris) {
                        // The bytes are not wanted, so nothing is asked.
                        Some(_) if !options.keep_images => Some(Vec::new()),
                        Some(name) => resolver(&name),
                        None => {
                            note(
                                report,
                                "an image names a resource outside the resolver's folder and was not fetched",
                            );
                            None
                        }
                    };
                    if fetched.is_none() && report.missing_images.len() < 4096 {
                        doc.budget.take(stated_name.len())?;
                        report.missing_images.push(stated_name.clone());
                    }
                    image.uri = Some(stated_name);
                    Cow::Owned(fetched.unwrap_or_default())
                }
            }
        };
        image.media_type = stated
            .or_else(|| sniff(&bytes).map(str::to_owned))
            .or(payload_type);
        if options.keep_images {
            // What is counted is what the bytes occupy: a payload or a
            // resource the resolver read may have room past its end.
            let size = match &bytes {
                Cow::Borrowed(view) => view.len(),
                Cow::Owned(owned) => owned.capacity(),
            };
            doc.budget.image(size)?;
            image.bytes = bytes.into_owned();
        }
        doc.budget.release(working);
        out.push(image);
    }
    Ok(out)
}

fn read_textures(
    root: Value<'_>,
    doc: &Doc<'_>,
    scene: &Scene,
    report: &mut Report,
) -> Result<Vec<Texture>, GltfError> {
    let rows = doc.table(root, "textures")?;
    let mut out = doc.budget.vec(rows.len())?;
    for row in rows {
        note_extensions(row, report);
        let images = scene.images.len();
        let core = reference(row, "source", "images", images)?;
        // A texture whose image is in an encoding the core format does
        // not name keeps it behind an extension, and may keep a PNG or
        // JPEG beside it for readers without that extension. Both are
        // kept: the extension's image first, the core one to fall back
        // on.
        let mut extended = None;
        for name in TEXTURE_SOURCE_EXTENSIONS {
            if let Some(found) = extension(row, name) {
                extended = reference(found, "source", "images", images)?.or(extended);
            }
        }
        out.push(Texture {
            name: name_of(doc, row)?,
            image: extended.or(core),
            fallback_image: extended.and(core),
            sampler: reference(row, "sampler", "samplers", scene.samplers.len())?,
        });
    }
    Ok(out)
}

/// One texture reference of a material, with its coordinate transform.
fn texture_slot(
    info: Option<Value<'_>>,
    textures: usize,
    report: &mut Report,
) -> Result<Option<TextureSlot>, GltfError> {
    let Some(info) = info else {
        return Ok(None);
    };
    info.entries()?;
    let texture = reference(info, "index", "textures", textures)?
        .ok_or(GltfError::MissingField { path: "index" })?;
    let mut uv_set = opt_u32(info, "texCoord")?.unwrap_or(0);
    let mut transform = None;
    if let Some(found) = extension(info, "KHR_texture_transform") {
        found.entries()?;
        transform = Some(TextureTransform {
            offset: opt_floats::<2>(found, "offset")?.unwrap_or([0.0; 2]),
            rotation: opt_f32(found, "rotation")?.unwrap_or(0.0),
            scale: opt_floats::<2>(found, "scale")?.unwrap_or([1.0; 2]),
        });
        uv_set = opt_u32(found, "texCoord")?.unwrap_or(uv_set);
    }
    note_extensions(info, report);
    if uv_set > 1 {
        note(
            report,
            &format!(
                "a material samples TEXCOORD_{uv_set}; only sets 0 and 1 are imported, so set 0 is used"
            ),
        );
        uv_set = 0;
    }
    Ok(Some(TextureSlot {
        texture,
        uv_set,
        transform,
    }))
}

fn read_materials(
    root: Value<'_>,
    doc: &Doc<'_>,
    textures: usize,
    report: &mut Report,
) -> Result<Vec<Material>, GltfError> {
    let rows = doc.table(root, "materials")?;
    let mut out = doc.budget.vec(rows.len())?;
    for row in rows {
        note_extensions(row, report);
        // A factor outside the range the format states is brought back
        // into it rather than refusing the whole model over a rounding
        // error in an exporter.
        let clamped = Cell::new(false);
        let unit = |value: Option<f32>, default: f32| {
            let stated = value.unwrap_or(default);
            clamped.set(clamped.get() || !(0.0..=1.0).contains(&stated));
            stated.clamp(0.0, 1.0)
        };
        let mut material = Material {
            name: name_of(doc, row)?,
            extras: extras_of(doc, row)?,
            ..Material::default()
        };
        if let Some(emissive) = opt_floats::<3>(row, "emissiveFactor")? {
            material.emissive = emissive.map(|value| value.max(0.0));
        }
        let cutoff = opt_f32(row, "alphaCutoff")?.unwrap_or(0.5).max(0.0);
        material.alpha = match row.get("alphaMode") {
            None => Alpha::Opaque,
            Some(mode) => {
                let mode = mode.as_str()?;
                if mode.eq_str("OPAQUE") {
                    Alpha::Opaque
                } else if mode.eq_str("BLEND") {
                    Alpha::Blend
                } else if mode.eq_str("MASK") {
                    Alpha::Mask { cutoff }
                } else {
                    return Err(GltfError::UnknownAlphaMode {
                        found: mode.decode().into(),
                    });
                }
            }
        };
        material.double_sided = match row.get("doubleSided") {
            None => false,
            Some(value) => value.as_bool()?,
        };
        if let Some(pbr) = row.get("pbrMetallicRoughness") {
            pbr.entries()?;
            if let Some(color) = opt_floats::<4>(pbr, "baseColorFactor")? {
                material.base_color = color.map(|value| unit(Some(value), 1.0));
            }
            material.metallic = unit(opt_f32(pbr, "metallicFactor")?, 1.0);
            material.roughness = unit(opt_f32(pbr, "roughnessFactor")?, 1.0);
            material.base_color_texture =
                texture_slot(pbr.get("baseColorTexture"), textures, report)?;
            material.metallic_roughness_texture =
                texture_slot(pbr.get("metallicRoughnessTexture"), textures, report)?;
        }
        if let Some(normal) = row.get("normalTexture") {
            material.normal_texture = texture_slot(Some(normal), textures, report)?;
            material.normal_scale = opt_f32(normal, "scale")?.unwrap_or(1.0);
        }
        if let Some(occlusion) = row.get("occlusionTexture") {
            material.occlusion_texture = texture_slot(Some(occlusion), textures, report)?;
            material.occlusion_strength = unit(opt_f32(occlusion, "strength")?, 1.0);
        }
        material.emissive_texture = texture_slot(row.get("emissiveTexture"), textures, report)?;
        if let Some(found) = extension(row, "KHR_materials_emissive_strength") {
            material.emissive_strength =
                opt_f32(found, "emissiveStrength")?.unwrap_or(1.0).max(0.0);
        }
        material.unlit = extension(row, "KHR_materials_unlit").is_some();
        // The layered-surface extensions are read as their factors. The
        // textures they may also carry are not imported, and say so.
        let mut layer = |name: &'static str| {
            let found = extension(row, name)?;
            let has_texture = found
                .entries()
                .is_ok_and(|mut members| members.any(|(key, _)| key.decode().ends_with("Texture")));
            if has_texture {
                note(report, &format!("textures of `{name}` are not imported"));
            }
            Some(found)
        };
        if let Some(found) = layer("KHR_materials_transmission") {
            material.transmission = unit(opt_f32(found, "transmissionFactor")?, 0.0);
        }
        if let Some(found) = layer("KHR_materials_ior") {
            material.ior = opt_f32(found, "ior")?.unwrap_or(1.5).max(0.0);
        }
        if let Some(found) = layer("KHR_materials_clearcoat") {
            material.clearcoat = unit(opt_f32(found, "clearcoatFactor")?, 0.0);
            material.clearcoat_roughness = unit(opt_f32(found, "clearcoatRoughnessFactor")?, 0.0);
        }
        if let Some(found) = layer("KHR_materials_specular") {
            material.specular = unit(opt_f32(found, "specularFactor")?, 1.0);
            if let Some(color) = opt_floats::<3>(found, "specularColorFactor")? {
                material.specular_color = color.map(|value| value.max(0.0));
            }
        }
        if let Some(found) = extension(row, "KHR_materials_pbrSpecularGlossiness") {
            // The older specular-glossiness model has no exact
            // metallic-roughness equivalent. Its diffuse colour and
            // texture are what a surface mostly looks like, so they
            // become the base colour of a dielectric whose roughness is
            // the complement of the glossiness.
            found.entries()?;
            let diffuse = opt_floats::<4>(found, "diffuseFactor")?
                .unwrap_or([1.0; 4])
                .map(|value| unit(Some(value), 1.0));
            let specular = opt_floats::<3>(found, "specularFactor")?
                .unwrap_or([1.0; 3])
                .map(|value| unit(Some(value), 1.0));
            let (base, metallic) = metal_from_specular(diffuse, specular);
            material.base_color = base;
            material.metallic = metallic;
            material.roughness = 1.0 - unit(opt_f32(found, "glossinessFactor")?, 1.0);
            if found.get("diffuseTexture").is_some() {
                material.base_color_texture =
                    texture_slot(found.get("diffuseTexture"), textures, report)?;
            }
            note(
                report,
                "specular-glossiness materials were converted to metallic-roughness",
            );
            if found.get("specularGlossinessTexture").is_some() {
                note(
                    report,
                    "a specular-glossiness texture has no metallic-roughness equivalent and was not imported",
                );
            }
        }
        if clamped.get() {
            note(
                report,
                "a material factor outside its range was brought back into it",
            );
        }
        out.push(material);
    }
    Ok(out)
}

fn read_cameras(root: Value<'_>, doc: &Doc<'_>) -> Result<Vec<Camera>, GltfError> {
    let rows = doc.table(root, "cameras")?;
    let mut out = doc.budget.vec(rows.len())?;
    let need = |row: Value<'_>, key: &'static str| -> Result<f32, GltfError> {
        let value = opt_f32(row, key)?.ok_or(GltfError::MissingField { path: key })?;
        if value.is_nan() {
            return Err(out_of_range(key));
        }
        Ok(value)
    };
    for row in rows {
        let kind = row
            .get("type")
            .ok_or(GltfError::MissingField { path: "type" })?
            .as_str()?;
        let projection = if kind.eq_str("perspective") {
            let details = row.get("perspective").ok_or(GltfError::MissingField {
                path: "perspective",
            })?;
            let yfov = need(details, "yfov")?;
            let znear = need(details, "znear")?;
            if yfov <= 0.0 || znear <= 0.0 {
                return Err(out_of_range("perspective"));
            }
            Projection::Perspective {
                yfov,
                aspect: opt_f32(details, "aspectRatio")?.filter(|aspect| *aspect > 0.0),
                znear,
                zfar: opt_f32(details, "zfar")?.filter(|zfar| *zfar > znear),
            }
        } else if kind.eq_str("orthographic") {
            let details = row.get("orthographic").ok_or(GltfError::MissingField {
                path: "orthographic",
            })?;
            Projection::Orthographic {
                xmag: need(details, "xmag")?,
                ymag: need(details, "ymag")?,
                znear: need(details, "znear")?,
                zfar: need(details, "zfar")?,
            }
        } else {
            return Err(out_of_range("camera type"));
        };
        out.push(Camera {
            name: name_of(doc, row)?,
            projection,
        });
    }
    Ok(out)
}

fn read_lights(root: Value<'_>, doc: &Doc<'_>) -> Result<Vec<Light>, GltfError> {
    let Some(found) = extension(root, "KHR_lights_punctual") else {
        return Ok(Vec::new());
    };
    let rows = doc.table(found, "lights")?;
    let mut out = doc.budget.vec(rows.len())?;
    for row in rows {
        let kind = row
            .get("type")
            .ok_or(GltfError::MissingField { path: "type" })?
            .as_str()?;
        let kind = if kind.eq_str("directional") {
            LightKind::Directional
        } else if kind.eq_str("point") {
            LightKind::Point
        } else if kind.eq_str("spot") {
            let spot = row.get("spot");
            let angle = |key: &str, default: f32| -> Result<f32, GltfError> {
                Ok(match spot {
                    None => default,
                    Some(spot) => opt_f32(spot, key)?.unwrap_or(default),
                }
                .clamp(0.0, core::f32::consts::FRAC_PI_2))
            };
            let outer_cone = angle("outerConeAngle", core::f32::consts::FRAC_PI_4)?;
            LightKind::Spot {
                inner_cone: angle("innerConeAngle", 0.0)?.min(outer_cone),
                outer_cone,
            }
        } else {
            return Err(out_of_range("light type"));
        };
        out.push(Light {
            name: name_of(doc, row)?,
            color: opt_floats::<3>(row, "color")?
                .unwrap_or([1.0; 3])
                .map(|value| value.max(0.0)),
            intensity: opt_f32(row, "intensity")?.unwrap_or(1.0).max(0.0),
            range: opt_f32(row, "range")?.filter(|range| *range > 0.0),
            kind,
        });
    }
    Ok(out)
}

/// The rows of a decoded stream that a primitive uses: all of them in
/// order when `used` is `None`, or the listed ones.
///
/// The indices in `used` were checked against the accessor's count, and
/// every stream of a primitive was checked to have that count, so every
/// one of them names a row; one that somehow did not would read as zeros
/// rather than shortening the stream. The result is allocated once, at
/// its length.
fn gather<const N: usize>(flat: &[f32], used: Option<&[u32]>) -> Vec<[f32; N]> {
    let rows = flat.as_chunks::<N>().0;
    match used {
        None => rows.to_vec(),
        Some(used) => used
            .iter()
            .map(|&at| rows.get(at as usize).copied().unwrap_or([0.0; N]))
            .collect(),
    }
}

/// Vertex colours a primitive uses, as RGBA whatever the accessor held.
fn gather_colors(flat: &[f32], kind: Kind, used: Option<&[u32]>) -> Vec<[f32; 4]> {
    if kind == Kind::Vec4 {
        return gather::<4>(flat, used);
    }
    let rows = flat.as_chunks::<3>().0;
    let opaque = |c: [f32; 3]| [c[0], c[1], c[2], 1.0];
    match used {
        None => rows.iter().copied().map(opaque).collect(),
        Some(used) => used
            .iter()
            .map(|&at| opaque(rows.get(at as usize).copied().unwrap_or([0.0; 3])))
            .collect(),
    }
}

/// Joint indices and weights, one row of four per vertex.
type Influences = (Vec<[u16; 4]>, Vec<[f32; 4]>);

/// One set of decoded joint indices and the weights beside them.
type InfluenceSet = (Rc<Vec<u32>>, Rc<Vec<f32>>);

/// One triangle primitive before it is joined to its mesh.
struct Part {
    mesh: MeshData,
    targets: Vec<MorphTarget>,
    material: u32,
    /// Bytes taken from the budget for this part's streams and targets.
    held: usize,
    /// Bytes taken from the budget for this part's index list.
    index_bytes: usize,
}

/// What reading one mesh produced.
struct BuiltMesh {
    mesh: MeshData,
    info: MeshInfo,
    /// The highest joint index any vertex is really bound to.
    max_joint: Option<u16>,
}

/// Whether every position lies inside the box its accessor states,
/// give or take what a float printed as decimal text loses.
fn within_bounds(flat: &[f32], [low, high]: [[f32; 3]; 2]) -> bool {
    flat.as_chunks::<3>().0.iter().all(|position| {
        (0..3).all(|axis| {
            let slack = 1e-4 * (1.0 + low[axis].abs().max(high[axis].abs()));
            position[axis] >= low[axis] - slack && position[axis] <= high[axis] + slack
        })
    })
}

/// A decoded shading attribute and the shape its accessor stated.
type Shading = (Rc<Vec<f32>>, Kind);

/// A vertex attribute of a primitive as floats, checked for its count.
///
/// Positions are read elsewhere and refused when they are not finite,
/// because nothing can bound a mesh that has one. Every other attribute
/// is repaired instead: exporters do write a `NaN` normal for a triangle
/// with no area, and one bad shading value is no reason to lose a model.
/// The value becomes zero, which each caller then replaces with
/// something usable, and the report says it happened.
fn attribute(
    doc: &Doc<'_>,
    attributes: Value<'_>,
    name: &'static str,
    vertices: usize,
    kinds: &[Kind],
    force_normalized: bool,
    report: &mut Report,
) -> Result<Option<Shading>, GltfError> {
    let Some(index) = opt_u32(attributes, name)? else {
        return Ok(None);
    };
    let acc = doc.accessor(index as usize)?;
    if !kinds.contains(&acc.kind) {
        return Err(GltfError::Geometry(MeshError::Unsupported { wanted: name }));
    }
    if acc.count != vertices {
        return Err(GltfError::Geometry(MeshError::StreamLengthMismatch {
            stream: name,
            expected: vertices,
            found: acc.count,
        }));
    }
    // Colours and weights stored as integers are fractions of the
    // integer's range whether or not the accessor remembered to say so.
    let normalized = acc.normalized
        || (force_normalized && matches!(acc.component, Component::U8 | Component::U16));
    let (values, repaired) = doc.repaired_floats(index as usize, normalized)?;
    if repaired {
        note(
            report,
            &format!("values of {name} that were not finite were repaired"),
        );
    }
    Ok(Some((values, acc.kind)))
}

/// The positions of an accessor, every one of them finite.
fn positions_of(
    doc: &Doc<'_>,
    index: usize,
    acc: &Acc,
    report: &mut Report,
) -> Result<Rc<Vec<f32>>, GltfError> {
    let (values, bad) = doc.shared_floats(index, acc.normalized)?;
    if let Some(bad) = bad {
        return Err(GltfError::Geometry(MeshError::NotFinite {
            field: "POSITION",
            index: bad as u32,
        }));
    }
    // Compared with the stated box once for the whole import.
    let known = doc.slots.borrow().get(index).and_then(|slot| slot.outside);
    let outside = known.unwrap_or_else(|| {
        let outside = acc
            .bounds
            .is_some_and(|stated| !within_bounds(&values, stated));
        if let Some(slot) = doc.slots.borrow_mut().get_mut(index) {
            slot.outside = Some(outside);
        }
        outside
    });
    if outside {
        note(
            report,
            "POSITION values lie outside the min and max their accessor states",
        );
    }
    Ok(values)
}

/// What finding a primitive's vertices works in, shared by every
/// primitive of the import.
///
/// The primitives of a mesh -- and the meshes of a model -- very often
/// name the same vertex accessors and differ only in their indices. Each
/// primitive takes only the vertices its own indices use, found with
/// these tables, so the work of a primitive is its index count however
/// large the accessor it shares.
#[derive(Default)]
struct Scratch {
    /// For each vertex of the largest accessor seen, the pass that last
    /// met it.
    seen: Vec<u32>,
    /// For each vertex met in the current pass, its place in the
    /// primitive's own vertex list.
    place: Vec<u32>,
    /// The current pass.
    pass: u32,
    /// Bytes taken from the budget for the two tables.
    charged: usize,
}

impl Scratch {
    /// Finds the vertices an index list names.
    ///
    /// Returns `None` when the list names every vertex of the accessor:
    /// the primitive then keeps the accessor's own order. Otherwise
    /// returns the vertices it names in ascending order and rewrites the
    /// list to index that shorter list. The cost is the length of the
    /// list (plus sorting the vertices it names), whatever the size of
    /// the accessor. The list returned was taken from the budget at its
    /// capacity, which the caller gives back.
    fn compact(
        &mut self,
        doc: &Doc<'_>,
        order: &mut [u32],
        vertices: usize,
    ) -> Result<Option<Vec<u32>>, GltfError> {
        if self.seen.len() < vertices {
            // Grown to the largest accessor any primitive names, which
            // has been decoded and so is paid for already. The larger
            // tables are made before the smaller ones are freed.
            let mut seen = doc.budget.vec::<u32>(vertices)?;
            let mut place = doc.budget.vec::<u32>(vertices)?;
            seen.resize(vertices, 0);
            place.resize(vertices, 0);
            self.seen = seen;
            self.place = place;
            doc.budget.release(self.charged);
            self.charged = vertices.saturating_mul(8);
            self.pass = 0;
        }
        self.pass = self.pass.wrapping_add(1);
        if self.pass == 0 {
            self.seen.fill(0);
            self.pass = 1;
        }
        let mut named = doc.budget.vec::<u32>(order.len().min(vertices))?;
        for &vertex in order.iter() {
            if let Some(mark) = self.seen.get_mut(vertex as usize)
                && *mark != self.pass
            {
                *mark = self.pass;
                named.push(vertex);
            }
        }
        if named.len() == vertices && vertices != 0 {
            doc.budget.release(named.capacity() * 4);
            return Ok(None);
        }
        named.sort_unstable();
        for (place, &vertex) in named.iter().enumerate() {
            if let Some(slot) = self.place.get_mut(vertex as usize) {
                *slot = place as u32;
            }
        }
        for index in order.iter_mut() {
            *index = self.place.get(*index as usize).copied().unwrap_or(0);
        }
        Ok(Some(named))
    }
}

/// Makes every normal of a primitive unit length. One with no direction
/// -- zero, or repaired from a value that was not finite -- is replaced
/// by the smooth normal its triangles imply.
fn repair_normals(doc: &Doc<'_>, mesh: &mut MeshData) -> Result<(), GltfError> {
    let broken = |n: &[f32; 3]| n[0] * n[0] + n[1] * n[1] + n[2] * n[2] < 1e-12;
    if mesh.normals.iter().any(broken) {
        // The stated normals are kept while the smooth ones are summed
        // and made: two more streams the size of the normals, for a
        // while.
        let working = mesh.positions.len().saturating_mul(24);
        doc.budget.take(working)?;
        let stated = core::mem::take(&mut mesh.normals);
        mesh.compute_normals(Normals::Smooth);
        for (computed, stated) in mesh.normals.iter_mut().zip(&stated) {
            if !broken(stated) {
                *computed = *stated;
            }
        }
        drop(stated);
        doc.budget.release(working);
    }
    for normal in &mut mesh.normals {
        *normal = unit_or(*normal, [0.0, 1.0, 0.0]);
    }
    Ok(())
}

/// Joint indices and weights from every influence set, reduced to the
/// four strongest per vertex and renormalised to sum to one, for the
/// vertices a primitive uses.
fn influences(
    doc: &Doc<'_>,
    attributes: Value<'_>,
    vertices: usize,
    used: Option<&[u32]>,
    report: &mut Report,
) -> Result<Option<Influences>, GltfError> {
    const JOINTS: [&str; MAX_INFLUENCE_SETS] = ["JOINTS_0", "JOINTS_1", "JOINTS_2", "JOINTS_3"];
    const WEIGHTS: [&str; MAX_INFLUENCE_SETS] =
        ["WEIGHTS_0", "WEIGHTS_1", "WEIGHTS_2", "WEIGHTS_3"];
    let mut sets: Vec<InfluenceSet> = Vec::with_capacity(MAX_INFLUENCE_SETS);
    for (joints_name, weights_name) in JOINTS.into_iter().zip(WEIGHTS) {
        let Some(joints) = opt_u32(attributes, joints_name)? else {
            break;
        };
        let Some((weights, _)) = attribute(
            doc,
            attributes,
            weights_name,
            vertices,
            &[Kind::Vec4],
            true,
            report,
        )?
        else {
            return Err(GltfError::MissingField { path: weights_name });
        };
        let (joints, acc) = doc.unsigned(joints as usize)?;
        if acc.kind != Kind::Vec4 {
            return Err(GltfError::Geometry(MeshError::Unsupported {
                wanted: joints_name,
            }));
        }
        if acc.count != vertices {
            return Err(GltfError::Geometry(MeshError::StreamLengthMismatch {
                stream: joints_name,
                expected: vertices,
                found: acc.count,
            }));
        }
        sets.push((joints, weights));
    }
    if sets.is_empty() {
        return Ok(None);
    }
    let count = used.map_or(vertices, <[u32]>::len);
    let mut out_joints = Vec::with_capacity(count);
    let mut out_weights = Vec::with_capacity(count);
    let mut pairs: Vec<(u32, f32)> = Vec::with_capacity(sets.len() * 4);
    for slot_in_part in 0..count {
        let vertex = used.map_or(slot_in_part, |used| used[slot_in_part] as usize);
        pairs.clear();
        for (joints, weights) in &sets {
            for slot in vertex * 4..vertex * 4 + 4 {
                let weight = weights.get(slot).copied().unwrap_or(0.0);
                if weight > 0.0 {
                    pairs.push((joints.get(slot).copied().unwrap_or(0), weight));
                }
            }
        }
        // Strongest first; a tie keeps the file's order.
        pairs.sort_by(|a, b| b.1.total_cmp(&a.1));
        pairs.truncate(4);
        let sum: f32 = pairs.iter().map(|pair| pair.1).sum();
        let mut joint = [0_u16; 4];
        let mut weight = [0.0_f32; 4];
        if sum > 0.0 && sum.is_finite() {
            for (slot, &(index, share)) in pairs.iter().enumerate() {
                joint[slot] = u16::try_from(index).map_err(|_| {
                    GltfError::Geometry(MeshError::IndexOutOfRange {
                        index: i64::from(index),
                        count: usize::from(u16::MAX) + 1,
                        face: vertex as u32,
                    })
                })?;
                // Weights that already sum to one are left exactly as
                // the file has them.
                weight[slot] = if (sum - 1.0).abs() <= UNIT_SLACK {
                    share
                } else {
                    share / sum
                };
            }
        } else {
            // A vertex with no influence at all follows the first joint.
            weight[0] = 1.0;
        }
        out_joints.push(joint);
        out_weights.push(weight);
    }
    Ok(Some((out_joints, out_weights)))
}

/// The vertex order of a primitive: its index accessor, or one index
/// per vertex in order when it has none. The list is the primitive's own
/// (it is rewritten as the primitive is built), taken from the budget at
/// its length.
fn vertex_order(
    doc: &Doc<'_>,
    primitive: Value<'_>,
    vertices: usize,
) -> Result<Vec<u32>, GltfError> {
    let Some(index) = opt_u32(primitive, "indices")? else {
        let mut order = doc.budget.vec::<u32>(vertices)?;
        order.extend(0..vertices as u32);
        return Ok(order);
    };
    let (shared, acc) = doc.unsigned(index as usize)?;
    if acc.kind != Kind::Scalar {
        return Err(GltfError::Geometry(MeshError::Unsupported {
            wanted: "scalar indices",
        }));
    }
    if let Some(bad) = shared.iter().position(|&index| index as usize >= vertices) {
        return Err(GltfError::Geometry(MeshError::IndexOutOfRange {
            index: i64::from(shared[bad]),
            count: vertices,
            face: (bad / 3) as u32,
        }));
    }
    let mut order = doc.budget.vec::<u32>(shared.len())?;
    order.extend_from_slice(&shared);
    Ok(order)
}

/// Turns a primitive's vertex order into a triangle list. A strip or a
/// fan is written to a new list, which is accounted for here at the
/// size it may reach.
fn triangulate(doc: &Doc<'_>, mode: Mode, order: Vec<u32>) -> Result<Vec<u32>, GltfError> {
    let count = order.len();
    match mode {
        Mode::Triangles => {
            if !count.is_multiple_of(3) {
                return Err(GltfError::Geometry(MeshError::NotAFace {
                    face: (count / 3) as u32,
                    corners: count % 3,
                }));
            }
            Ok(order)
        }
        Mode::TriangleStrip | Mode::TriangleFan => {
            let triangles = count.saturating_sub(2);
            let mut out = doc.budget.vec::<u32>(triangles.saturating_mul(3))?;
            for at in 0..triangles {
                let corners = if mode == Mode::TriangleFan {
                    [order[at + 1], order[at + 2], order[0]]
                } else if at % 2 == 0 {
                    [order[at], order[at + 1], order[at + 2]]
                } else {
                    // Every other triangle of a strip is listed backwards.
                    [order[at], order[at + 2], order[at + 1]]
                };
                // Strips stitch islands together with triangles that
                // have no area; those are not geometry.
                if corners[0] != corners[1] && corners[1] != corners[2] && corners[0] != corners[2]
                {
                    out.extend(corners);
                }
            }
            Ok(out)
        }
        Mode::Points | Mode::Lines | Mode::LineLoop | Mode::LineStrip => Ok(Vec::new()),
    }
}

/// Turns a primitive's vertex order into a line list, allocated at its
/// exact length. An odd last index of a list of lines is no segment and
/// is left out.
fn segments(doc: &Doc<'_>, mode: Mode, order: &[u32]) -> Result<Vec<u32>, GltfError> {
    let count = order.len();
    let pairs = match mode {
        Mode::Lines => count / 2,
        Mode::LineLoop if count > 2 => count,
        Mode::LineLoop | Mode::LineStrip => count.saturating_sub(1),
        Mode::Points | Mode::Triangles | Mode::TriangleStrip | Mode::TriangleFan => 0,
    };
    let mut out = doc.budget.vec::<u32>(pairs * 2)?;
    if mode == Mode::Lines {
        out.extend_from_slice(order.get(..pairs * 2).unwrap_or(&[]));
        return Ok(out);
    }
    for pair in order.windows(2) {
        out.extend([pair[0], pair[1]]);
    }
    if let (Mode::LineLoop, true, Some(&first), Some(&last)) =
        (mode, count > 2, order.first(), order.last())
    {
        out.extend([last, first]);
    }
    Ok(out)
}

/// Bytes one vertex occupies across the streams a mesh carries.
fn vertex_bytes(mesh: &MeshData) -> usize {
    let has = |len: usize, size: usize| if len == 0 { 0 } else { size };
    12 + has(mesh.normals.len(), 12)
        + has(mesh.tangents.len(), 16)
        + has(mesh.uv0.len(), 8)
        + has(mesh.uv1.len(), 8)
        + has(mesh.colors.len(), 16)
        + has(mesh.joints.len(), 8)
        + has(mesh.weights.len(), 16)
}

/// How long one of a mesh's vertex streams is.
type StreamLen = fn(&MeshData) -> usize;

/// Bytes the vertex streams of a mesh hold, indices aside.
fn stream_bytes(mesh: &MeshData) -> usize {
    mesh.positions.len().saturating_mul(vertex_bytes(mesh))
}

/// Bytes a set of morph targets holds, its own table included.
fn target_bytes(targets: &Vec<MorphTarget>) -> usize {
    targets
        .iter()
        .map(|target| (target.positions.len() + target.normals.len() + target.tangents.len()) * 12)
        .sum::<usize>()
        + targets.capacity() * core::mem::size_of::<MorphTarget>()
}

/// Working memory finishing one part may allocate beyond what it keeps:
/// splitting its vertices holds an old and a new copy of one stream at a
/// time, and tangents are summed in two tables before they are made.
const FINISH_BYTES_PER_VERTEX: usize = 32;

/// Working memory dropping a strip's unused vertices may allocate: a
/// table of where each vertex goes, the list of those kept, and a new
/// copy of one stream at a time.
const PRUNE_BYTES_PER_VERTEX: usize = 32;

fn read_mesh(
    row: Value<'_>,
    doc: &Doc<'_>,
    scratch: &mut Scratch,
    options: ImportOptions,
    file_materials: usize,
    report: &mut Report,
) -> Result<BuiltMesh, GltfError> {
    let mut info = MeshInfo {
        name: name_of(doc, row)?,
        extras: extras_of(doc, row)?,
        ..MeshInfo::default()
    };
    note_extensions(row, report);
    let default_material = u32::try_from(file_materials).unwrap_or(u32::MAX);

    let primitives = row
        .get("primitives")
        .ok_or(GltfError::MissingField { path: "primitives" })?;
    // Every table of the mesh is allocated once, at the size the
    // document gives it.
    let (mut triangle_rows, mut line_rows, mut point_rows) = (0_usize, 0_usize, 0_usize);
    for primitive in primitives.elements()? {
        match opt_u32(primitive, "mode").ok().flatten().unwrap_or(4) {
            0 => point_rows += 1,
            1..=3 => line_rows += 1,
            _ => triangle_rows += 1,
        }
    }
    let mut parts: Vec<Part> = doc.budget.vec(triangle_rows)?;
    info.points = doc.budget.vec(point_rows)?;
    info.lines = doc.budget.vec(line_rows)?;

    for primitive in primitives.elements()? {
        primitive.entries()?;
        note_extensions(primitive, report);
        let attributes = primitive
            .get("attributes")
            .ok_or(GltfError::MissingField { path: "attributes" })?;
        let material = reference(primitive, "material", "materials", file_materials)?
            .unwrap_or(default_material);
        let mode = Mode::from_code(opt_u32(primitive, "mode")?.unwrap_or(4))?;
        let triangles = matches!(
            mode,
            Mode::Triangles | Mode::TriangleStrip | Mode::TriangleFan
        );

        let Some(position) = opt_u32(attributes, "POSITION")? else {
            note(report, "a primitive without POSITION was skipped");
            if triangles {
                parts.push(Part {
                    mesh: MeshData::default(),
                    targets: Vec::new(),
                    material,
                    held: 0,
                    index_bytes: 0,
                });
            }
            continue;
        };
        let position_acc = doc.accessor(position as usize)?;
        if extension(primitive, "KHR_draco_mesh_compression").is_some()
            && position_acc.view.is_none()
        {
            return Err(unsupported("KHR_draco_mesh_compression"));
        }
        if position_acc.kind != Kind::Vec3 {
            return Err(GltfError::Geometry(MeshError::Unsupported {
                wanted: "POSITION",
            }));
        }
        let vertices = position_acc.count;
        let positions = positions_of(doc, position as usize, &position_acc, report)?;
        let mut order = vertex_order(doc, primitive, vertices)?;
        let order_bytes = order.capacity().saturating_mul(4);
        let colors = attribute(
            doc,
            attributes,
            "COLOR_0",
            vertices,
            &[Kind::Vec3, Kind::Vec4],
            true,
            report,
        )?;
        let color_bytes = if colors.is_some() { 16 } else { 0 };
        let colors_of = |used: Option<&[u32]>| {
            colors
                .as_ref()
                .map(|(flat, kind)| gather_colors(flat, *kind, used))
                .unwrap_or_default()
        };

        if mode == Mode::Points {
            // Points drawn through an index list are the vertices that
            // list names, in its order.
            doc.budget
                .take(order.len().saturating_mul(12 + color_bytes))?;
            let picked = Some(order.as_slice());
            info.points.push(PointSet {
                positions: gather::<3>(&positions, picked),
                colors: colors_of(picked),
                material,
            });
            drop(order);
            doc.budget.release(order_bytes);
            continue;
        }

        if !triangles {
            // A line set keeps the vertices its segments name, and only
            // those: an odd last index of a list of lines names none.
            let mut lines = segments(doc, mode, &order)?;
            drop(order);
            doc.budget.release(order_bytes);
            if lines.is_empty() {
                doc.budget.release(lines.capacity() * 4);
                note(report, "a line primitive with no whole segment was skipped");
                continue;
            }
            let used = scratch.compact(doc, &mut lines, vertices)?;
            let used_bytes = used.as_ref().map_or(0, |used| used.capacity() * 4);
            let count = used.as_deref().map_or(vertices, <[u32]>::len);
            doc.budget.take(count.saturating_mul(12 + color_bytes))?;
            info.lines.push(LineSet {
                indices: lines,
                positions: gather::<3>(&positions, used.as_deref()),
                colors: colors_of(used.as_deref()),
                material,
            });
            drop(used);
            doc.budget.release(used_bytes);
            continue;
        }

        // Only the vertices this primitive's own indices name are taken
        // from the accessors it shares with its neighbours.
        let used = scratch.compact(doc, &mut order, vertices)?;
        let used_bytes = used.as_ref().map_or(0, |used| used.capacity() * 4);
        let used_ref = used.as_deref();
        let count = used_ref.map_or(vertices, <[u32]>::len);

        let listed = order.len();
        let indices = triangulate(doc, mode, order)?;
        let index_bytes = if mode == Mode::Triangles {
            order_bytes
        } else {
            // The strip or fan itself is gone; its triangle list stays.
            doc.budget.release(order_bytes);
            listed.saturating_sub(2).saturating_mul(12)
        };

        // Everything this primitive will hold is accounted for before
        // any of it is built: the streams the file states, the normals
        // and tangents that may be computed for it, and its morph
        // targets, for as many vertices as it can end up with.
        let has = |name: &str| attributes.get(name).is_some();
        let splits = !has("NORMAL") && options.normals == Normals::Flat;
        let out_vertices = if splits {
            count.max(indices.len())
        } else {
            count
        };
        let makes_tangents = options.tangents && has("TEXCOORD_0");
        let size_of = |present: bool, size: usize| if present { size } else { 0 };
        let per_vertex = 12
            + 12
            + 4
            + color_bytes
            + size_of(has("TANGENT") || makes_tangents, 16)
            + size_of(has("TEXCOORD_0"), 8)
            + size_of(has("TEXCOORD_1"), 8)
            + size_of(has("JOINTS_0"), 24);
        let mut target_rows = 0_usize;
        let mut target_streams = 0_usize;
        if let Some(listed) = primitive.get("targets") {
            for target in listed.elements()? {
                target.entries()?;
                target_rows += 1;
                target_streams += ["POSITION", "NORMAL", "TANGENT"]
                    .iter()
                    .filter(|name| target.get(name).is_some())
                    .count();
            }
        }
        let reserved = out_vertices
            .saturating_mul(per_vertex.saturating_add(target_streams.saturating_mul(12)))
            .saturating_add(target_rows.saturating_mul(core::mem::size_of::<MorphTarget>()));
        doc.budget.take(reserved)?;

        let two = [Kind::Vec2];
        let three = [Kind::Vec3];
        let mut mesh = MeshData {
            positions: gather::<3>(&positions, used_ref),
            colors: colors_of(used_ref),
            indices,
            ..MeshData::default()
        };
        let mut read = |name: &'static str, kinds: &[Kind]| {
            attribute(doc, attributes, name, vertices, kinds, false, report)
        };
        if let Some((flat, _)) = read("NORMAL", &three)? {
            mesh.normals = gather::<3>(&flat, used_ref);
            repair_normals(doc, &mut mesh)?;
        }
        if let Some((flat, _)) = read("TANGENT", &[Kind::Vec4])? {
            let mut tangents = gather::<4>(&flat, used_ref);
            for t in &mut tangents {
                let axis = unit_or([t[0], t[1], t[2]], [1.0, 0.0, 0.0]);
                *t = [
                    axis[0],
                    axis[1],
                    axis[2],
                    if t[3] < 0.0 { -1.0 } else { 1.0 },
                ];
            }
            mesh.tangents = tangents;
        }
        if let Some((flat, _)) = read("TEXCOORD_0", &two)? {
            mesh.uv0 = gather::<2>(&flat, used_ref);
        }
        if let Some((flat, _)) = read("TEXCOORD_1", &two)? {
            mesh.uv1 = gather::<2>(&flat, used_ref);
        }
        if let Some((joints, weights)) = influences(doc, attributes, vertices, used_ref, report)? {
            mesh.joints = joints;
            mesh.weights = weights;
        }

        let mut targets = Vec::with_capacity(target_rows);
        if let Some(listed) = primitive.get("targets") {
            for target in listed.elements()? {
                let mut stream = |name: &'static str| -> Result<Vec<[f32; 3]>, GltfError> {
                    Ok(
                        attribute(doc, target, name, vertices, &three, false, report)?
                            .map(|(flat, _)| gather::<3>(&flat, used_ref))
                            .unwrap_or_default(),
                    )
                };
                targets.push(MorphTarget {
                    positions: stream("POSITION")?,
                    normals: stream("NORMAL")?,
                    tangents: stream("TANGENT")?,
                });
            }
        }
        drop(used);
        doc.budget.release(used_bytes);
        if mode != Mode::Triangles {
            // A strip's stitching triangles were dropped, and a vertex
            // only they named goes with them.
            let before = mesh.positions.len();
            let working = before.saturating_mul(PRUNE_BYTES_PER_VERTEX);
            doc.budget.take(working)?;
            if let Some(kept) = mesh.remove_unused_vertices() {
                for target in &mut targets {
                    for stream in [
                        &mut target.positions,
                        &mut target.normals,
                        &mut target.tangents,
                    ] {
                        if stream.len() == before {
                            *stream = kept.iter().map(|&at| stream[at as usize]).collect();
                        }
                    }
                }
            }
            doc.budget.release(working);
        }
        parts.push(Part {
            mesh,
            targets,
            material,
            held: reserved,
            index_bytes,
        });
    }

    finish_parts(doc, &mut parts, options)?;
    // Each reservation is settled against what its part really holds now
    // that its normals and tangents exist.
    for part in &mut parts {
        let exact = stream_bytes(&part.mesh).saturating_add(target_bytes(&part.targets));
        doc.budget.settle(part.held, exact)?;
        part.held = exact;
        // Flat normals give every triangle its own vertices and so a new
        // index list, one index a corner.
        part.index_bytes = part.index_bytes.max(part.mesh.indices.len() * 4);
    }
    let target_count = parts
        .iter()
        .map(|part| part.targets.len())
        .max()
        .unwrap_or(0);
    if parts
        .iter()
        .any(|part| !part.mesh.positions.is_empty() && part.targets.len() != target_count)
    {
        return Err(unsupported(
            "primitives of one mesh with different morph target counts",
        ));
    }

    // Join the parts: one vertex range and one submesh per primitive.
    //
    // Everything the joined mesh and its morph targets will hold is
    // accounted for and reserved here, in one piece and at its exact
    // size, so that joining neither allocates anything that was not
    // counted nor leaves the streams with room they do not use.
    let total_vertices: usize = parts.iter().map(|part| part.mesh.positions.len()).sum();
    let total_indices: usize = parts.iter().map(|part| part.mesh.indices.len()).sum();
    let mut mesh = MeshData::default();
    let mut joined_bytes = total_vertices
        .saturating_mul(12)
        .saturating_add(total_indices.saturating_mul(4));
    let present = |stream: StreamLen| parts.iter().any(|part| stream(&part.mesh) != 0);
    let streams: [(StreamLen, usize); 7] = [
        (|m| m.normals.len(), 12),
        (|m| m.tangents.len(), 16),
        (|m| m.uv0.len(), 8),
        (|m| m.uv1.len(), 8),
        (|m| m.colors.len(), 16),
        (|m| m.joints.len(), 8),
        (|m| m.weights.len(), 16),
    ];
    let carried = streams.map(|(stream, size)| if present(stream) { size } else { 0 });
    joined_bytes =
        joined_bytes.saturating_add(total_vertices.saturating_mul(carried.iter().sum::<usize>()));
    doc.budget.take(joined_bytes)?;
    mesh.positions.reserve_exact(total_vertices);
    mesh.indices.reserve_exact(total_indices);
    let room = |size: usize| if size == 0 { 0 } else { total_vertices };
    mesh.normals.reserve_exact(room(carried[0]));
    mesh.tangents.reserve_exact(room(carried[1]));
    mesh.uv0.reserve_exact(room(carried[2]));
    mesh.uv1.reserve_exact(room(carried[3]));
    mesh.colors.reserve_exact(room(carried[4]));
    mesh.joints.reserve_exact(room(carried[5]));
    mesh.weights.reserve_exact(room(carried[6]));

    let mut runs = doc.budget.vec::<Submesh>(parts.len())?;
    let mut joined = doc.budget.vec::<MorphTarget>(target_count)?;
    joined.resize_with(target_count, MorphTarget::default);
    for (slot, into) in joined.iter_mut().enumerate() {
        let moved = |stream: fn(&MorphTarget) -> usize| {
            parts.iter().any(|part| {
                part.targets
                    .get(slot)
                    .is_some_and(|target| stream(target) != 0)
            })
        };
        for (stream, has) in [
            (&mut into.positions, moved(|t| t.positions.len())),
            (&mut into.normals, moved(|t| t.normals.len())),
            (&mut into.tangents, moved(|t| t.tangents.len())),
        ] {
            if has {
                doc.budget.rows::<[f32; 3]>(total_vertices)?;
                stream.reserve_exact(total_vertices);
            }
        }
    }
    for part in &parts {
        let before = mesh.positions.len();
        let added = part.mesh.positions.len();
        let first_index = u32::try_from(mesh.indices.len()).unwrap_or(u32::MAX);
        mesh.append(&part.mesh);
        runs.push(Submesh {
            first_index,
            index_count: u32::try_from(part.mesh.indices.len()).unwrap_or(u32::MAX),
            material: part.material,
        });
        for (slot, into) in joined.iter_mut().enumerate() {
            let from = part.targets.get(slot);
            join_deltas(
                &mut into.positions,
                from.map(|t| &t.positions),
                before,
                added,
            );
            join_deltas(&mut into.normals, from.map(|t| &t.normals), before, added);
            join_deltas(&mut into.tangents, from.map(|t| &t.tangents), before, added);
        }
    }
    mesh.submeshes = runs;
    // The parts are done with; only the joined mesh is still held.
    let working: usize = parts
        .iter()
        .map(|part| part.held.saturating_add(part.index_bytes))
        .sum::<usize>()
        .saturating_add(parts.capacity() * core::mem::size_of::<Part>());
    drop(parts);
    doc.budget.release(working);

    let max_joint = mesh
        .joints
        .iter()
        .zip(&mesh.weights)
        .flat_map(|(joints, weights)| joints.iter().zip(weights))
        .filter(|(_, weight)| **weight > 0.0)
        .map(|(joint, _)| *joint)
        .max();

    if target_count > 0 {
        info.morph_weights = doc.budget.vec(target_count)?;
        info.morph_weights.resize(target_count, 0.0);
        if let Some(weights) = row.get("weights") {
            for (slot, value) in weights.elements()?.enumerate() {
                if let Some(into) = info.morph_weights.get_mut(slot) {
                    *into = value.as_f32()?;
                }
            }
        }
        if let Some(names) = row
            .get("extras")
            .and_then(|extras| extras.get("targetNames"))
            && names.len() == target_count
        {
            info.morph_names = doc.budget.vec(target_count)?;
            for name in names.elements()? {
                let spelled = name.as_str()?;
                doc.budget.take(spelled.as_written().len())?;
                info.morph_names.push(spelled.decode());
            }
        }
        info.morph_targets = joined;
    } else {
        doc.budget
            .release(joined.capacity() * core::mem::size_of::<MorphTarget>());
    }
    Ok(BuiltMesh {
        mesh,
        info,
        max_joint,
    })
}

/// Appends one part's deltas to a mesh-wide morph stream, filling with
/// zeros wherever a part does not move that attribute.
fn join_deltas(
    into: &mut Vec<[f32; 3]>,
    from: Option<&Vec<[f32; 3]>>,
    before: usize,
    added: usize,
) {
    let from = from.filter(|stream| stream.len() == added && added != 0);
    if into.is_empty() && from.is_none() {
        return;
    }
    into.resize(before, [0.0; 3]);
    match from {
        Some(stream) => into.extend_from_slice(stream),
        None => into.resize(before + added, [0.0; 3]),
    }
}

/// Computes the streams the parts of one mesh lack, so that they agree
/// about which streams the mesh has. The working memory each part needs
/// is taken from the budget while that part is finished.
fn finish_parts(
    doc: &Doc<'_>,
    parts: &mut [Part],
    options: ImportOptions,
) -> Result<(), GltfError> {
    let any_normals = parts.iter().any(|part| !part.mesh.normals.is_empty());
    for part in parts.iter_mut() {
        if part.mesh.positions.is_empty() {
            continue;
        }
        let working = part
            .mesh
            .positions
            .len()
            .max(part.mesh.indices.len())
            .saturating_mul(FINISH_BYTES_PER_VERTEX);
        doc.budget.take(working)?;
        if part.mesh.normals.is_empty() {
            // A mesh that has normals on one primitive needs them on all
            // of them, whatever the caller asked for the rest.
            let mode = match options.normals {
                Normals::Keep if any_normals => Normals::Smooth,
                other => other,
            };
            if mode == Normals::Flat {
                // Splitting vertices reorders them; the morph deltas
                // follow the same order.
                for target in &mut part.targets {
                    for stream in [
                        &mut target.positions,
                        &mut target.normals,
                        &mut target.tangents,
                    ] {
                        if stream.len() == part.mesh.positions.len() {
                            *stream = part
                                .mesh
                                .indices
                                .iter()
                                .map(|&index| stream[index as usize])
                                .collect();
                        }
                    }
                }
            }
            part.mesh.compute_normals(mode);
        }
        if options.tangents
            && part.mesh.tangents.is_empty()
            && !part.mesh.normals.is_empty()
            && !part.mesh.uv0.is_empty()
        {
            part.mesh.compute_tangents();
        }
        doc.budget.release(working);
    }
    Ok(())
}

/// A translation, a rotation as a quaternion and a scale.
type Trs = ([f32; 3], [f32; 4], [f32; 3]);

/// Splits a column-major matrix into translation, rotation and scale,
/// and says whether its axes were skewed.
///
/// Exact for a matrix that is such a product, which the format requires
/// a node's matrix to be. Two things a file can still say are handled
/// rather than passed on as a rotation that is not one:
///
/// * **An axis scaled to nothing** has no direction of its own, so it is
///   rebuilt at right angles to the other two; the rotation then comes
///   from a proper frame and the zero stays in the scale.
/// * **Shear**, which the format forbids, cannot be said in translation,
///   rotation and scale. The axes are made perpendicular again, keeping
///   the first as it is, and the second value returned is `true` so the
///   caller can report that the node was not read exactly.
#[expect(
    clippy::many_single_char_names,
    reason = "the axes, the scale and the quaternion carry the names the mathematics gives them"
)]
fn decompose(m: &[f32; 16]) -> (Trs, bool) {
    let column = |at: usize| [m[at * 4], m[at * 4 + 1], m[at * 4 + 2]];
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let cross = |a: [f32; 3], b: [f32; 3]| {
        [
            a[1] * b[2] - a[2] * b[1],
            a[2] * b[0] - a[0] * b[2],
            a[0] * b[1] - a[1] * b[0],
        ]
    };
    let length = |v: [f32; 3]| dot(v, v).sqrt();
    let over = |v: [f32; 3], by: f32| [v[0] / by, v[1] / by, v[2] / by];

    let (x, y, z) = (column(0), column(1), column(2));
    let mut scale = [length(x), length(y), length(z)];
    // A mirrored matrix turns space inside out; the turn is put in the
    // first axis's scale so that what is left is a rotation.
    if dot(x, cross(y, z)) < 0.0 {
        scale[0] = -scale[0];
    }
    let usable = |by: f32| by.abs() > 0.0 && by.is_finite();
    let mut axes = [
        usable(scale[0]).then(|| over(x, scale[0])),
        usable(scale[1]).then(|| over(y, scale[1])),
        usable(scale[2]).then(|| over(z, scale[2])),
    ];
    // Axes that were really there are compared for skew before any is
    // invented or straightened.
    let mut sheared = false;
    for (a, b) in [(0, 1), (0, 2), (1, 2)] {
        if let (Some(a), Some(b)) = (axes[a], axes[b]) {
            sheared |= dot(a, b).abs() > 1e-3;
        }
    }
    // An axis with no length is rebuilt from the two after it, in the
    // order that keeps the frame right-handed.
    for missing in 0..3 {
        if axes[missing].is_none()
            && let (Some(next), Some(after)) = (axes[(missing + 1) % 3], axes[(missing + 2) % 3])
        {
            axes[missing] =
                Some(unit_or(cross(next, after), [0.0; 3])).filter(|v| length(*v) > 0.0);
        }
    }
    // Whatever is there now is made into one perpendicular, right-handed
    // frame around the first axis that exists.
    let first = axes.iter().position(Option::is_some);
    let frame = match first {
        None => [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        Some(at) => {
            let lead = unit_or(axes[at].unwrap_or([1.0, 0.0, 0.0]), [1.0, 0.0, 0.0]);
            // The next axis round, straightened against the lead; if it
            // is missing or lies along the lead, any perpendicular does.
            let helper = if lead[0].abs() < 0.9 {
                [1.0, 0.0, 0.0]
            } else {
                [0.0, 1.0, 0.0]
            };
            let wanted = axes[(at + 1) % 3].unwrap_or(helper);
            let along = dot(wanted, lead);
            let straightened = [
                wanted[0] - lead[0] * along,
                wanted[1] - lead[1] * along,
                wanted[2] - lead[2] * along,
            ];
            let second = unit_or(straightened, unit_or(cross(helper, lead), [0.0, 1.0, 0.0]));
            let third = cross(lead, second);
            let mut frame = [[0.0; 3]; 3];
            frame[at] = lead;
            frame[(at + 1) % 3] = second;
            frame[(at + 2) % 3] = third;
            frame
        }
    };
    // Element `m_rc` of the rotation is row `r` of column `c`.
    let [c0, c1, c2] = frame;
    let (m00, m10, m20) = (c0[0], c0[1], c0[2]);
    let (m01, m11, m21) = (c1[0], c1[1], c1[2]);
    let (m02, m12, m22) = (c2[0], c2[1], c2[2]);
    let trace = m00 + m11 + m22;
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [(m21 - m12) / s, (m02 - m20) / s, (m10 - m01) / s, s / 4.0]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).max(0.0).sqrt() * 2.0;
        [s / 4.0, (m01 + m10) / s, (m02 + m20) / s, (m21 - m12) / s]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).max(0.0).sqrt() * 2.0;
        [(m01 + m10) / s, s / 4.0, (m12 + m21) / s, (m02 - m20) / s]
    } else {
        let s = (1.0 + m22 - m00 - m11).max(0.0).sqrt() * 2.0;
        [(m02 + m20) / s, (m12 + m21) / s, s / 4.0, (m10 - m01) / s]
    };
    // A value that is not finite anywhere in the matrix reaches here as
    // a quaternion that is not finite, which `unit_quat` turns into no
    // rotation; the scale and translation are made finite the same way.
    let finite = |v: [f32; 3], or: f32| v.map(|value| if value.is_finite() { value } else { or });
    (
        (
            finite([m[12], m[13], m[14]], 0.0),
            unit_quat(q),
            finite(scale, 1.0),
        ),
        sheared,
    )
}

/// A quaternion scaled to unit length; identity when it has none.
///
/// One that is already unit length to within what a float can say is
/// returned as it is, so reading a file never moves a value that was
/// right, and reading what was written reads the same thing back.
fn unit_quat(q: [f32; 4]) -> [f32; 4] {
    let squared = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if (squared - 1.0).abs() <= UNIT_SLACK {
        return q;
    }
    let length = squared.sqrt();
    if length > 0.0 && length.is_finite() {
        q.map(|value| value / length)
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// A node that draws its mesh many times, and the children it became.
#[derive(Clone, Copy, Debug)]
struct Instanced {
    /// The node that carried the instancing.
    node: u32,
    /// Its first instance child; the others follow it in the node table.
    first: u32,
    /// How many instances.
    count: u32,
}

/// The instancing attributes of a node, when it has any.
fn instancing_of(row: Value<'_>) -> Option<Value<'_>> {
    extension(row, "EXT_mesh_gpu_instancing").and_then(|found| found.get("attributes"))
}

/// How many instances a node's instancing attributes give, from the
/// counts their accessors state, checked to agree in count and shape;
/// `None` when the node states none of them.
fn instance_count(doc: &Doc<'_>, attributes: Value<'_>) -> Result<Option<usize>, GltfError> {
    let mut found: Option<usize> = None;
    for (name, kind) in [
        ("TRANSLATION", Kind::Vec3),
        ("ROTATION", Kind::Vec4),
        ("SCALE", Kind::Vec3),
    ] {
        let Some(index) = opt_u32(attributes, name)? else {
            continue;
        };
        let acc = doc.accessor(index as usize)?;
        if acc.kind != kind {
            return Err(GltfError::Geometry(MeshError::Unsupported { wanted: name }));
        }
        match found {
            Some(instances) if instances != acc.count => {
                return Err(GltfError::Geometry(MeshError::StreamLengthMismatch {
                    stream: "instance attributes",
                    expected: instances,
                    found: acc.count,
                }));
            }
            _ => found = Some(acc.count),
        }
    }
    Ok(found)
}

fn read_nodes(
    root: Value<'_>,
    doc: &Doc<'_>,
    scene: &Scene,
    skins: usize,
    report: &mut Report,
) -> Result<(Vec<Node>, Vec<Instanced>), GltfError> {
    let rows = doc.table(root, "nodes")?;
    let count = rows.len();
    // A node that draws its mesh many times becomes a node with a child
    // for each instance. The counts its accessors state are read first, so
    // the node table is allocated once, at its final size.
    let mut repeated_rows = 0_usize;
    let mut extra = 0_usize;
    for &row in &rows {
        if let Some(attributes) = instancing_of(row)
            && let Some(instances) = instance_count(doc, attributes)?
        {
            repeated_rows += 1;
            extra = extra.saturating_add(instances);
        }
    }
    let mut nodes = doc.budget.vec::<Node>(count.saturating_add(extra))?;
    let mut repeated = doc.budget.vec::<(usize, Value<'_>, usize)>(repeated_rows)?;
    for &row in &rows {
        note_extensions(row, report);
        let mut node = Node {
            name: name_of(doc, row)?,
            extras: extras_of(doc, row)?,
            mesh: reference(row, "mesh", "meshes", scene.meshes.len())?,
            skin: reference(row, "skin", "skins", skins)?,
            camera: reference(row, "camera", "cameras", scene.cameras.len())?,
            ..Node::default()
        };
        if let Some(found) = extension(row, "KHR_lights_punctual") {
            node.light = reference(found, "light", "lights", scene.lights.len())?;
        }
        if let Some(matrix) = opt_floats::<16>(row, "matrix")? {
            let (parts, sheared) = decompose(&matrix);
            (node.translation, node.rotation, node.scale) = parts;
            if sheared {
                note(
                    report,
                    "a node's matrix was skewed and was read as the nearest rotation and scale",
                );
            }
        } else {
            node.translation = opt_floats::<3>(row, "translation")?.unwrap_or([0.0; 3]);
            node.rotation =
                unit_quat(opt_floats::<4>(row, "rotation")?.unwrap_or([0.0, 0.0, 0.0, 1.0]));
            node.scale = opt_floats::<3>(row, "scale")?.unwrap_or([1.0; 3]);
        }
        if let Some(weights) = row.get("weights") {
            for value in weights.elements()? {
                value.as_f32()?;
            }
            // Weights are one for each morph target of the mesh the node
            // draws. A list of any other length means nothing.
            let targets = node
                .mesh
                .and_then(|mesh| scene.mesh_info.get(mesh as usize))
                .map_or(0, |info| info.morph_targets.len());
            if weights.len() == targets {
                node.weights = doc.budget.vec(targets)?;
                for value in weights.elements()? {
                    node.weights.push(value.as_f32()?);
                }
            } else if !weights.is_empty() {
                note(
                    report,
                    "a node's morph weights did not match its mesh's morph targets and were dropped",
                );
            }
        }
        let instances = match instancing_of(row) {
            Some(attributes) => instance_count(doc, attributes)?,
            None => None,
        };
        let listed = row.get("children");
        let children = listed
            .map_or(0, Value::len)
            .saturating_add(instances.unwrap_or(0));
        if children > 0 {
            node.children = doc.budget.vec(children)?;
        }
        if let Some(listed) = listed {
            for child in listed.elements()? {
                let child = child.as_u32()?;
                if child as usize >= count {
                    return Err(no_entry("nodes", child as usize, count));
                }
                node.children.push(child);
            }
        }
        if let (Some(attributes), Some(instances)) = (instancing_of(row), instances) {
            repeated.push((nodes.len(), attributes, instances));
        }
        nodes.push(node);
    }

    // A node that draws its mesh many times, each at its own transform,
    // becomes a node with that many children, each drawing the mesh
    // once: the same picture, in the vocabulary every consumer already
    // has. Each child carries the morph weights the node gave its mesh.
    let mut instanced = doc.budget.vec::<Instanced>(repeated.len())?;
    for &(index, attributes, instances) in &repeated {
        let stream = |name: &'static str| -> Result<Option<Rc<Vec<f32>>>, GltfError> {
            let Some(accessor) = opt_u32(attributes, name)? else {
                return Ok(None);
            };
            Ok(Some(doc.floats(accessor as usize, name)?.0))
        };
        let translations = stream("TRANSLATION")?;
        let rotations = stream("ROTATION")?;
        let scales = stream("SCALE")?;
        let mesh = nodes[index].mesh.take();
        let weights = core::mem::take(&mut nodes[index].weights);
        let triple = |values: &Option<Rc<Vec<f32>>>, at: usize, default: [f32; 3]| {
            values
                .as_ref()
                .and_then(|values| values.as_chunks::<3>().0.get(at).copied())
                .unwrap_or(default)
        };
        let first = nodes.len() as u32;
        for instance in 0..instances {
            let rotation = rotations
                .as_ref()
                .and_then(|values| values.as_chunks::<4>().0.get(instance).copied())
                .map_or([0.0, 0.0, 0.0, 1.0], unit_quat);
            let mut carried = doc.budget.vec::<f32>(weights.len())?;
            carried.extend_from_slice(&weights);
            let child = nodes.len() as u32;
            nodes.push(Node {
                translation: triple(&translations, instance, [0.0; 3]),
                rotation,
                scale: triple(&scales, instance, [1.0; 3]),
                mesh,
                weights: carried,
                ..Node::default()
            });
            nodes[index].children.push(child);
        }
        doc.budget.release(weights.capacity() * 4);
        drop((weights, translations, rotations, scales));
        instanced.push(Instanced {
            node: index as u32,
            first,
            count: instances as u32,
        });
        // The instance streams are done with, unless named again.
        attribute_accessors(attributes, &mut |accessor| doc.finished(accessor));
    }
    doc.budget
        .release(repeated.capacity() * core::mem::size_of::<(usize, Value<'_>, usize)>());
    drop(repeated);

    // One parent each, and no node its own ancestor: a forest.
    for index in 0..nodes.len() {
        for slot in 0..nodes[index].children.len() {
            let child = nodes[index].children[slot] as usize;
            if child == index || nodes[child].parent.is_some() {
                return Err(GltfError::NodeCycle { node: child });
            }
            nodes[child].parent = Some(index as u32);
        }
    }
    // With one parent each, a loop is a chain of parents that never
    // reaches a root. Walk up from every node, marking the chain; meeting
    // this walk's own mark again is a loop.
    let mut mark = doc.budget.vec::<u32>(nodes.len())?;
    mark.resize(nodes.len(), 0);
    for start in 0..nodes.len() {
        let stamp = start as u32 + 1;
        let mut at = start;
        while mark[at] == 0 {
            mark[at] = stamp;
            match nodes[at].parent {
                Some(parent) => at = parent as usize,
                None => break,
            }
            if mark[at] == stamp {
                return Err(GltfError::NodeCycle { node: at });
            }
        }
    }
    doc.budget.release(mark.capacity() * 4);
    Ok((nodes, instanced))
}

fn read_skins(rows: &[Value<'_>], doc: &Doc<'_>, nodes: usize) -> Result<Vec<Skin>, GltfError> {
    let mut out = doc.budget.vec(rows.len())?;
    for &row in rows {
        let mut skin = Skin {
            name: name_of(doc, row)?,
            skeleton: reference(row, "skeleton", "nodes", nodes)?,
            ..Skin::default()
        };
        let joints = row
            .get("joints")
            .ok_or(GltfError::MissingField { path: "joints" })?;
        skin.joints = doc.budget.vec(joints.len())?;
        for joint in joints.elements()? {
            let joint = joint.as_u32()?;
            if joint as usize >= nodes {
                return Err(no_entry("nodes", joint as usize, nodes));
            }
            skin.joints.push(joint);
        }
        if skin.joints.is_empty() {
            return Err(GltfError::MissingField { path: "joints" });
        }
        let count = skin.joints.len();
        skin.inverse_bind = doc.budget.vec(count)?;
        match opt_u32(row, "inverseBindMatrices")? {
            None => skin.inverse_bind.resize(count, Mat4::IDENTITY),
            Some(index) => {
                let (flat, acc) = doc.floats(index as usize, "inverseBindMatrices")?;
                if acc.kind != Kind::Mat4 {
                    return Err(GltfError::Geometry(MeshError::Unsupported {
                        wanted: "inverseBindMatrices",
                    }));
                }
                if acc.count < count {
                    return Err(GltfError::Geometry(MeshError::StreamLengthMismatch {
                        stream: "inverseBindMatrices",
                        expected: count,
                        found: acc.count,
                    }));
                }
                skin.inverse_bind
                    .extend(flat.as_chunks::<16>().0.iter().take(count).map(|m| {
                        Mat4::from_cols(
                            Vec4::new(m[0], m[1], m[2], m[3]),
                            Vec4::new(m[4], m[5], m[6], m[7]),
                            Vec4::new(m[8], m[9], m[10], m[11]),
                            Vec4::new(m[12], m[13], m[14], m[15]),
                        )
                    }));
            }
        }
        // The decoded matrices are freed unless another skin names them.
        skin_accessors(row, &mut |index| doc.finished(index));
        out.push(skin);
    }
    Ok(out)
}

fn read_scenes(
    root: Value<'_>,
    doc: &Doc<'_>,
    scene: &mut Scene,
    report: &mut Report,
) -> Result<(), GltfError> {
    let nodes = scene.nodes.len();
    // Which scene last listed each node, so a node listed twice by one
    // scene is found without searching that scene's list.
    let mut listed_by = doc.budget.vec::<usize>(nodes)?;
    listed_by.resize(nodes, 0);
    let rows = doc.table(root, "scenes")?;
    scene.scenes = doc.budget.vec(rows.len())?;
    for (index, row) in rows.into_iter().enumerate() {
        let mut roots = SceneRoots {
            name: name_of(doc, row)?,
            nodes: Vec::new(),
        };
        if let Some(listed) = row.get("nodes") {
            roots.nodes = doc.budget.vec(listed.len())?;
            for node in listed.elements()? {
                let node = node.as_u32()?;
                if node as usize >= nodes {
                    return Err(no_entry("nodes", node as usize, nodes));
                }
                // A scene's roots are nodes nothing else is the parent
                // of, each listed once. An entry that is neither is not
                // a root, and keeping it would place its subtree twice.
                let repeated =
                    core::mem::replace(&mut listed_by[node as usize], index + 1) == index + 1;
                if repeated || scene.nodes[node as usize].parent.is_some() {
                    note(
                        report,
                        "a scene listed a node that is not a root, or listed one twice; the entry was dropped",
                    );
                    continue;
                }
                roots.nodes.push(node);
            }
        }
        scene.scenes.push(roots);
    }
    doc.budget
        .release(listed_by.capacity() * core::mem::size_of::<usize>());
    drop(listed_by);
    let shown = match reference(root, "scene", "scenes", scene.scenes.len())? {
        Some(shown) => Some(shown as usize),
        None => (!scene.scenes.is_empty()).then_some(0),
    };
    scene.roots = if let Some(listed) = shown.and_then(|shown| scene.scenes.get(shown)) {
        doc.budget.rows::<u32>(listed.nodes.len())?;
        listed.nodes.clone()
    } else {
        // A document with no scene is a library; every node without a
        // parent is a root of it.
        let parentless = |index: &u32| scene.nodes[*index as usize].parent.is_none();
        let count = (0..nodes as u32).filter(parentless).count();
        let mut roots = doc.budget.vec::<u32>(count)?;
        roots.extend((0..nodes as u32).filter(parentless));
        roots
    };
    Ok(())
}

/// What one animation sampler holds once read: the decoded accessors it
/// names, shared with every other reader of them.
struct Keys {
    interpolation: Interpolation,
    /// The input accessor, by index.
    input: usize,
    times: Rc<Vec<f32>>,
    values: Rc<Vec<f32>>,
    /// Components per output element as the accessor stores them.
    components: usize,
}

fn read_animations(
    root: Value<'_>,
    doc: &Doc<'_>,
    scene: &Scene,
    instanced: &[Instanced],
    report: &mut Report,
) -> Result<Vec<Clip>, GltfError> {
    let rows = doc.table(root, "animations")?;
    let mut clips = doc.budget.vec(rows.len())?;
    for row in rows {
        note_extensions(row, report);
        let mut samplers: Vec<Value<'_>> = Vec::new();
        if let Some(listed) = row.get("samplers") {
            samplers = doc.budget.vec(listed.len())?;
            for sampler in listed.elements()? {
                sampler.entries()?;
                samplers.push(sampler);
            }
        }
        let mut clip = Clip {
            name: name_of(doc, row)?,
            ..Clip::default()
        };
        if let Some(channels) = row.get("channels") {
            clip.tracks = doc.budget.vec(channels.len())?;
            for channel in channels.elements()? {
                let built = read_channel(channel, &samplers, doc, scene, instanced, report)?;
                // The channel is done with its sampler's accessors, which
                // are freed unless another reader names them.
                channel_accessors(row, channel, &mut |index| doc.finished(index));
                let Some((track, repeated)) = built else {
                    continue;
                };
                clip.duration = clip
                    .duration
                    .max(track.times.last().copied().unwrap_or(0.0));
                match repeated {
                    None => doc.budget.push(&mut clip.tracks, track)?,
                    // The weights of an instanced node belong to each of
                    // its instances, which are what draw the mesh.
                    Some(repeated) => {
                        for child in repeated.first..repeated.first.saturating_add(repeated.count) {
                            doc.budget
                                .rows::<f32>(track.times.len() + track.values.len())?;
                            let copy = Track {
                                node: child,
                                ..track.clone()
                            };
                            doc.budget.push(&mut clip.tracks, copy)?;
                        }
                        doc.budget
                            .release((track.times.capacity() + track.values.capacity()) * 4);
                    }
                }
            }
        }
        doc.budget
            .release(samplers.capacity() * core::mem::size_of::<Value<'_>>());
        clips.push(clip);
    }
    Ok(clips)
}

/// One animation channel as a track, and the instanced node whose
/// instances it is for when it animates such a node's morph weights.
fn read_channel(
    channel: Value<'_>,
    samplers: &[Value<'_>],
    doc: &Doc<'_>,
    scene: &Scene,
    instanced: &[Instanced],
    report: &mut Report,
) -> Result<Option<(Track, Option<Instanced>)>, GltfError> {
    channel.entries()?;
    let target = channel
        .get("target")
        .ok_or(GltfError::MissingField { path: "target" })?;
    let path = target
        .get("path")
        .ok_or(GltfError::MissingField { path: "path" })?
        .as_str()?;
    let property = if path.eq_str("translation") {
        Property::Translation
    } else if path.eq_str("rotation") {
        Property::Rotation
    } else if path.eq_str("scale") {
        Property::Scale
    } else if path.eq_str("weights") {
        Property::Weights
    } else {
        note(
            report,
            &format!(
                "an animation channel targets `{}`, which is not imported",
                path.decode()
            ),
        );
        return Ok(None);
    };
    // A channel with no node is driven by an extension.
    let Some(node) = reference(target, "node", "nodes", scene.nodes.len())? else {
        return Ok(None);
    };
    let sampler = channel
        .get("sampler")
        .ok_or(GltfError::MissingField { path: "sampler" })?
        .as_u32()? as usize;
    let sampler = *samplers
        .get(sampler)
        .ok_or_else(|| no_entry("samplers", sampler, samplers.len()))?;
    // Only morph weights move from an instanced node to its instances;
    // its transform stays its own.
    let repeated = (property == Property::Weights)
        .then(|| {
            instanced
                .binary_search_by_key(&node, |found| found.node)
                .ok()
                .and_then(|at| instanced.get(at).copied())
        })
        .flatten();
    let width = match property {
        Property::Translation | Property::Scale => 3,
        Property::Rotation => 4,
        Property::Weights => {
            let drawer = repeated.map_or(node, |repeated| repeated.first);
            scene
                .nodes
                .get(drawer as usize)
                .and_then(|drawer| drawer.mesh)
                .and_then(|mesh| scene.mesh_info.get(mesh as usize))
                .map_or(0, |info| info.morph_targets.len())
        }
    };
    if width == 0 {
        note(
            report,
            "a morph weight animation targets a node without morph targets",
        );
        return Ok(None);
    }
    let keys = read_sampler(sampler, doc, property)?;
    let Some(track) = build_track(doc, node, property, width, &keys)? else {
        return Ok(None);
    };
    if track.times.len() != keys.times.len() {
        note(
            report,
            "animation keys that did not advance in time were dropped",
        );
    }
    Ok(Some((track, repeated)))
}

fn read_sampler(sampler: Value<'_>, doc: &Doc<'_>, property: Property) -> Result<Keys, GltfError> {
    let interpolation = match sampler.get("interpolation") {
        None => Interpolation::Linear,
        Some(value) => {
            let value = value.as_str()?;
            if value.eq_str("LINEAR") {
                Interpolation::Linear
            } else if value.eq_str("STEP") {
                Interpolation::Step
            } else if value.eq_str("CUBICSPLINE") {
                Interpolation::CubicSpline
            } else {
                return Err(out_of_range("interpolation"));
            }
        }
    };
    let input = opt_u32(sampler, "input")?.ok_or(GltfError::MissingField { path: "input" })?;
    let output = opt_u32(sampler, "output")?.ok_or(GltfError::MissingField { path: "output" })?;
    let (times, time_acc) = doc.floats(input as usize, "animation input")?;
    if time_acc.kind != Kind::Scalar {
        return Err(GltfError::Geometry(MeshError::Unsupported {
            wanted: "scalar animation input",
        }));
    }
    let (values, value_acc) = doc.floats(output as usize, "animation output")?;
    let wanted = match property {
        Property::Translation | Property::Scale => Kind::Vec3,
        Property::Rotation => Kind::Vec4,
        Property::Weights => Kind::Scalar,
    };
    if value_acc.kind != wanted {
        return Err(GltfError::Geometry(MeshError::Unsupported {
            wanted: "animation output of the shape its path states",
        }));
    }
    Ok(Keys {
        interpolation,
        input: input as usize,
        times,
        values,
        components: wanted.components(),
    })
}

/// Checks a sampler's key counts and turns it into a track.
///
/// Keys must move forward in time; one that does not is dropped rather
/// than left to make every later lookup ambiguous. Which keys those are
/// is worked out once for each input accessor, and the track is
/// allocated at the size of what it keeps -- never at the size of what
/// the file states -- with that size taken from the budget first.
fn build_track(
    doc: &Doc<'_>,
    node: u32,
    property: Property,
    width: usize,
    keys: &Keys,
) -> Result<Option<Track>, GltfError> {
    let per_key = if keys.interpolation == Interpolation::CubicSpline {
        3
    } else {
        1
    };
    let stride = width * per_key;
    // Morph weights are stored as scalars, `width` of them per key.
    let expected = keys.times.len() * stride / keys.components;
    if keys.values.len() != keys.times.len() * stride {
        return Err(GltfError::Geometry(MeshError::StreamLengthMismatch {
            stream: "animation output",
            expected,
            found: keys.values.len() / keys.components,
        }));
    }
    if keys.times.is_empty() {
        return Ok(None);
    }
    let kept = doc.advancing(keys.input, &keys.times)?;
    let mut track = Track {
        node,
        property,
        interpolation: keys.interpolation,
        width: width as u32,
        times: doc.budget.vec(kept.len())?,
        values: doc.budget.vec(kept.len().saturating_mul(stride))?,
    };
    for &key in kept.iter() {
        let key = key as usize;
        if let (Some(&time), Some(value)) = (
            keys.times.get(key),
            keys.values.get(key * stride..(key + 1) * stride),
        ) {
            track.times.push(time);
            track.values.extend_from_slice(value);
        }
    }
    if property == Property::Rotation {
        // The value of each key is a rotation and must be unit length;
        // a spline's tangents are not rotations and are left alone.
        let skip = if per_key == 3 { 4 } else { 0 };
        for key in track.values.chunks_exact_mut(stride) {
            if let Some(q) = key.get_mut(skip..skip + 4) {
                let unit = unit_quat([q[0], q[1], q[2], q[3]]);
                q.copy_from_slice(&unit);
            }
        }
    }
    Ok(Some(track))
}
