//! Writing a [`Scene`] out as a binary glTF 2.0 asset.
//!
//! The other half of [`crate::import`]: whatever tool built or changed a
//! scene can hand it to anything that reads the standard format — an
//! authoring tool, a viewer, another engine. Everything a scene holds is
//! written: meshes with every vertex stream, morph targets, lines and
//! points, materials with the extensions the importer reads, textures,
//! samplers, embedded images, the node hierarchy, skins, animation
//! clips, cameras and lights.
//!
//! # What comes back
//!
//! A scene that came from this crate's importer reads back equal after
//! being written here, apart from [`Scene::report`] and one thing: an
//! image whose bytes the scene holds is embedded in the file, so it
//! comes back without the URI it was once fetched by. A scene built by
//! hand reads back equivalent rather than identical where the format has
//! no way to say what it said: a mesh with no stated submeshes comes
//! back with its one run stated, and vertices two submeshes share come
//! back once for each.
//!
//! Vertex data is written as 32-bit floats and indices as 32-bit
//! integers. Nothing is compressed.

#![allow(
    clippy::too_many_lines,
    reason = "the document is written table by table, in the order the format lists them, so \
              the whole of what is written can be read in one place"
)]

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::data::MeshData;
use crate::pbr::Alpha;
use crate::scene::{
    Filter, Interpolation, LightKind, Material, MipFilter, Projection, Property, Scene,
    TextureSlot, Wrap,
};

/// A number as JSON text. JSON has no spelling for a value that is not
/// finite, so one is written as zero.
fn number(value: f32) -> String {
    if value.is_finite() {
        format!("{value}")
    } else {
        "0".to_owned()
    }
}

/// A list of numbers as a JSON array.
fn numbers(values: &[f32]) -> String {
    let parts: Vec<String> = values.iter().map(|&value| number(value)).collect();
    format!("[{}]", parts.join(","))
}

/// A list of indices as a JSON array.
fn indices(values: &[u32]) -> String {
    let parts: Vec<String> = values.iter().map(u32::to_string).collect();
    format!("[{}]", parts.join(","))
}

/// Text as a JSON string, quotes included.
fn string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", control as u32);
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// The members of a JSON object, gathered one at a time.
#[derive(Default)]
struct Object(Vec<String>);

impl Object {
    /// Adds a member whose value is already JSON text.
    fn raw(&mut self, key: &str, value: &str) {
        self.0.push(format!("\"{key}\":{value}"));
    }

    fn text(&mut self, key: &str, value: Option<&String>) {
        if let Some(value) = value {
            self.raw(key, &string(value));
        }
    }

    fn index(&mut self, key: &str, value: Option<u32>) {
        if let Some(value) = value {
            self.raw(key, &value.to_string());
        }
    }

    fn finish(self) -> String {
        format!("{{{}}}", self.0.join(","))
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// The binary chunk and the two tables that describe it.
#[derive(Default)]
struct Binary {
    bytes: Vec<u8>,
    views: Vec<String>,
    accessors: Vec<String>,
    /// What the views being written hold, as the format's code for it:
    /// vertex attributes, indices, or neither.
    target: Option<u32>,
    /// Key time lists already written, by a hash of their bits, so that
    /// tracks keyed at the same times share one list.
    times: HashMap<u64, Vec<(Vec<u32>, usize)>>,
}

/// The format's code for a view of vertex attributes.
const VERTEX_DATA: u32 = 34962;
/// The format's code for a view of indices.
const INDEX_DATA: u32 = 34963;

impl Binary {
    /// Appends bytes on a four-byte boundary and describes them as a
    /// buffer view. Returns the view's index.
    fn view(&mut self, bytes: &[u8]) -> usize {
        while !self.bytes.len().is_multiple_of(4) {
            self.bytes.push(0);
        }
        let target = self
            .target
            .map_or_else(String::new, |code| format!(",\"target\":{code}"));
        self.views.push(format!(
            "{{\"buffer\":0,\"byteOffset\":{},\"byteLength\":{}{target}}}",
            self.bytes.len(),
            bytes.len()
        ));
        self.bytes.extend_from_slice(bytes);
        self.views.len() - 1
    }

    /// Writes a list of key times, or finds the accessor of one written
    /// before that holds the same times.
    fn key_times(&mut self, times: &[f32]) -> usize {
        let bits: Vec<u32> = times.iter().map(|time| time.to_bits()).collect();
        let mut hash = 0xcbf2_9ce4_8422_2325_u64;
        for word in &bits {
            hash = (hash ^ u64::from(*word)).wrapping_mul(0x0000_0100_0000_01b3);
        }
        if let Some(found) = self
            .times
            .get(&hash)
            .and_then(|same| same.iter().find(|(seen, _)| *seen == bits))
        {
            return found.1;
        }
        let accessor = self.floats(times, 1, true);
        self.times.entry(hash).or_default().push((bits, accessor));
        accessor
    }

    /// Writes rows of floats and an accessor over them.
    fn rows<const N: usize>(&mut self, rows: &[[f32; N]], kind: &str, bounds: bool) -> usize {
        let mut bytes = Vec::with_capacity(rows.len() * N * 4);
        for row in rows {
            for value in row {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        let view = self.view(&bytes);
        let mut accessor = Object::default();
        accessor.raw("bufferView", &view.to_string());
        accessor.raw("componentType", "5126");
        accessor.raw("count", &rows.len().to_string());
        accessor.raw("type", &format!("\"{kind}\""));
        if bounds && !rows.is_empty() {
            // Positions and key times must state their extent.
            let mut low = [f32::INFINITY; N];
            let mut high = [f32::NEG_INFINITY; N];
            for row in rows {
                for axis in 0..N {
                    low[axis] = low[axis].min(row[axis]);
                    high[axis] = high[axis].max(row[axis]);
                }
            }
            accessor.raw("min", &numbers(&low));
            accessor.raw("max", &numbers(&high));
        }
        self.accessors.push(accessor.finish());
        self.accessors.len() - 1
    }

    /// Writes a flat list of floats as one accessor of `width`-float
    /// elements.
    fn floats(&mut self, values: &[f32], width: usize, bounds: bool) -> usize {
        match width {
            3 => self.rows(values.as_chunks::<3>().0, "VEC3", bounds),
            4 => self.rows(values.as_chunks::<4>().0, "VEC4", bounds),
            _ => self.rows(values.as_chunks::<1>().0, "SCALAR", bounds),
        }
    }

    /// Writes unsigned integers and an accessor over them.
    fn unsigned(&mut self, values: &[u32]) -> usize {
        let bytes: Vec<u8> = values
            .iter()
            .flat_map(|value| value.to_le_bytes())
            .collect();
        let before = self.target.replace(INDEX_DATA);
        let view = self.view(&bytes);
        self.target = before;
        self.accessors.push(format!(
            "{{\"bufferView\":{view},\"componentType\":5125,\"count\":{},\"type\":\"SCALAR\"}}",
            values.len()
        ));
        self.accessors.len() - 1
    }
}

/// Adds a row's `extras` to its object when the text is a JSON value.
///
/// The importer only ever stores valid JSON there, but the field is
/// public and is written into the document as it stands, so text that is
/// not one value would break the document or add members to it. Such
/// text is left out.
fn extras(out: &mut Object, text: Option<&String>) {
    if let Some(text) = text
        && renew_json::Json::parse(text.as_bytes()).is_ok()
    {
        out.raw("extras", text);
    }
}

/// Escapes the two characters a URI reference written here could have
/// that the importer would read as something else.
fn uri(text: &str) -> String {
    string(&text.replace('%', "%25").replace(' ', "%20"))
}

/// One texture reference of a material.
fn slot(slot: TextureSlot, extra: &[(&str, f32)], used: &mut Vec<&'static str>) -> String {
    let mut out = Object::default();
    out.raw("index", &slot.texture.to_string());
    if slot.uv_set != 0 {
        out.raw("texCoord", &slot.uv_set.to_string());
    }
    for (key, value) in extra {
        out.raw(key, &number(*value));
    }
    if let Some(transform) = slot.transform {
        use_extension(used, "KHR_texture_transform");
        out.raw(
            "extensions",
            &format!(
                "{{\"KHR_texture_transform\":{{\"offset\":{},\"rotation\":{},\"scale\":{}}}}}",
                numbers(&transform.offset),
                number(transform.rotation),
                numbers(&transform.scale)
            ),
        );
    }
    out.finish()
}

fn use_extension(used: &mut Vec<&'static str>, name: &'static str) {
    if !used.contains(&name) {
        used.push(name);
    }
}

fn material(material: &Material, used: &mut Vec<&'static str>) -> String {
    let mut out = Object::default();
    out.text("name", material.name.as_ref());
    let mut pbr = Object::default();
    pbr.raw("baseColorFactor", &numbers(&material.base_color));
    pbr.raw("metallicFactor", &number(material.metallic));
    pbr.raw("roughnessFactor", &number(material.roughness));
    if let Some(found) = material.base_color_texture {
        pbr.raw("baseColorTexture", &slot(found, &[], used));
    }
    if let Some(found) = material.metallic_roughness_texture {
        pbr.raw("metallicRoughnessTexture", &slot(found, &[], used));
    }
    out.raw("pbrMetallicRoughness", &pbr.finish());
    if let Some(found) = material.normal_texture {
        let scale = [("scale", material.normal_scale)];
        out.raw("normalTexture", &slot(found, &scale, used));
    }
    if let Some(found) = material.occlusion_texture {
        let strength = [("strength", material.occlusion_strength)];
        out.raw("occlusionTexture", &slot(found, &strength, used));
    }
    if let Some(found) = material.emissive_texture {
        out.raw("emissiveTexture", &slot(found, &[], used));
    }
    out.raw("emissiveFactor", &numbers(&material.emissive));
    match material.alpha {
        Alpha::Opaque => {}
        Alpha::Blend => out.raw("alphaMode", "\"BLEND\""),
        Alpha::Mask { cutoff } => {
            out.raw("alphaMode", "\"MASK\"");
            out.raw("alphaCutoff", &number(cutoff));
        }
    }
    if material.double_sided {
        out.raw("doubleSided", "true");
    }

    let mut extensions = Object::default();
    let mut extend = |name: &'static str, body: String| {
        use_extension(used, name);
        extensions.raw(name, &body);
    };
    if material.emissive_strength.to_bits() != 1.0_f32.to_bits() {
        extend(
            "KHR_materials_emissive_strength",
            format!(
                "{{\"emissiveStrength\":{}}}",
                number(material.emissive_strength)
            ),
        );
    }
    if material.unlit {
        extend("KHR_materials_unlit", "{}".to_owned());
    }
    if material.transmission > 0.0 {
        extend(
            "KHR_materials_transmission",
            format!(
                "{{\"transmissionFactor\":{}}}",
                number(material.transmission)
            ),
        );
    }
    if material.ior.to_bits() != 1.5_f32.to_bits() {
        extend(
            "KHR_materials_ior",
            format!("{{\"ior\":{}}}", number(material.ior)),
        );
    }
    if material.clearcoat > 0.0 || material.clearcoat_roughness > 0.0 {
        extend(
            "KHR_materials_clearcoat",
            format!(
                "{{\"clearcoatFactor\":{},\"clearcoatRoughnessFactor\":{}}}",
                number(material.clearcoat),
                number(material.clearcoat_roughness)
            ),
        );
    }
    if material.specular.to_bits() != 1.0_f32.to_bits()
        || material.specular_color.map(f32::to_bits) != [1.0_f32.to_bits(); 3]
    {
        extend(
            "KHR_materials_specular",
            format!(
                "{{\"specularFactor\":{},\"specularColorFactor\":{}}}",
                number(material.specular),
                numbers(&material.specular_color)
            ),
        );
    }
    if !extensions.is_empty() {
        out.raw("extensions", &extensions.finish());
    }
    extras(&mut out, material.extras.as_ref());
    out.finish()
}

/// The primitives of one mesh, written over accessors the whole mesh
/// shares: each submesh is its own index list into the same vertices.
fn primitives(
    mesh: &MeshData,
    info: &crate::scene::MeshInfo,
    default_material: Option<u32>,
    binary: &mut Binary,
) -> Vec<String> {
    let mut out = Vec::new();
    let material_of = |object: &mut Object, material: u32| {
        if Some(material) != default_material {
            object.raw("material", &material.to_string());
        }
    };
    binary.target = Some(VERTEX_DATA);
    let vertices = mesh.positions.len();
    if vertices != 0 && !mesh.indices.is_empty() {
        let mut attributes = Object::default();
        let mut add = |name: &str, accessor: usize| attributes.raw(name, &accessor.to_string());
        add("POSITION", binary.rows(&mesh.positions, "VEC3", true));
        if mesh.normals.len() == vertices {
            add("NORMAL", binary.rows(&mesh.normals, "VEC3", false));
        }
        if mesh.tangents.len() == vertices {
            add("TANGENT", binary.rows(&mesh.tangents, "VEC4", false));
        }
        if mesh.uv0.len() == vertices {
            add("TEXCOORD_0", binary.rows(&mesh.uv0, "VEC2", false));
        }
        if mesh.uv1.len() == vertices {
            add("TEXCOORD_1", binary.rows(&mesh.uv1, "VEC2", false));
        }
        if mesh.colors.len() == vertices {
            add("COLOR_0", binary.rows(&mesh.colors, "VEC4", false));
        }
        if mesh.joints.len() == vertices && mesh.weights.len() == vertices {
            let bytes: Vec<u8> = mesh
                .joints
                .iter()
                .flatten()
                .flat_map(|joint| joint.to_le_bytes())
                .collect();
            let view = binary.view(&bytes);
            binary.accessors.push(format!(
                "{{\"bufferView\":{view},\"componentType\":5123,\"count\":{vertices},\"type\":\"VEC4\"}}"
            ));
            add("JOINTS_0", binary.accessors.len() - 1);
            add("WEIGHTS_0", binary.rows(&mesh.weights, "VEC4", false));
        }
        let attributes = attributes.finish();

        let mut targets = Vec::new();
        for target in &info.morph_targets {
            let mut streams = Object::default();
            for (name, deltas) in [
                ("POSITION", &target.positions),
                ("NORMAL", &target.normals),
                ("TANGENT", &target.tangents),
            ] {
                if deltas.len() == vertices {
                    let bounds = name == "POSITION";
                    streams.raw(name, &binary.rows(deltas, "VEC3", bounds).to_string());
                }
            }
            targets.push(streams.finish());
        }

        for run in mesh.runs_iter() {
            let start = run.first_index as usize;
            let Some(order) = start
                .checked_add(run.index_count as usize)
                .and_then(|end| mesh.indices.get(start..end))
            else {
                continue;
            };
            // A run with nothing in it would be an accessor of no
            // elements over a view of no bytes, which the format does
            // not allow; there is nothing to draw, so nothing is written.
            if order.is_empty() {
                continue;
            }
            let mut primitive = Object::default();
            primitive.raw("attributes", &attributes);
            primitive.raw("indices", &binary.unsigned(order).to_string());
            material_of(&mut primitive, run.material);
            if !targets.is_empty() {
                primitive.raw("targets", &format!("[{}]", targets.join(",")));
            }
            out.push(primitive.finish());
        }
    }
    for lines in &info.lines {
        // A set with no segment would be accessors of no elements over
        // views of no bytes, which the format does not allow; there is
        // nothing to draw, so nothing is written.
        if lines.indices.is_empty() || lines.positions.is_empty() {
            continue;
        }
        let mut attributes = Object::default();
        attributes.raw(
            "POSITION",
            &binary.rows(&lines.positions, "VEC3", true).to_string(),
        );
        if lines.colors.len() == lines.positions.len() && !lines.colors.is_empty() {
            attributes.raw(
                "COLOR_0",
                &binary.rows(&lines.colors, "VEC4", false).to_string(),
            );
        }
        let mut primitive = Object::default();
        primitive.raw("attributes", &attributes.finish());
        primitive.raw("indices", &binary.unsigned(&lines.indices).to_string());
        primitive.raw("mode", "1");
        material_of(&mut primitive, lines.material);
        out.push(primitive.finish());
    }
    for points in &info.points {
        if points.positions.is_empty() {
            continue;
        }
        let mut attributes = Object::default();
        attributes.raw(
            "POSITION",
            &binary.rows(&points.positions, "VEC3", true).to_string(),
        );
        if points.colors.len() == points.positions.len() && !points.colors.is_empty() {
            attributes.raw(
                "COLOR_0",
                &binary.rows(&points.colors, "VEC4", false).to_string(),
            );
        }
        let mut primitive = Object::default();
        primitive.raw("attributes", &attributes.finish());
        primitive.raw("mode", "0");
        material_of(&mut primitive, points.material);
        out.push(primitive.finish());
    }
    binary.target = None;
    out
}

/// Why a scene could not be written as a binary glTF.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportError {
    /// The file, or one of its two chunks, would be longer than the
    /// format's 32-bit lengths can say.
    TooLarge {
        /// How many bytes it would be.
        bytes: u64,
    },
}

impl core::fmt::Display for ExportError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Self::TooLarge { bytes } => write!(
                f,
                "the file would be {bytes} bytes, and a binary glTF cannot be longer than {}",
                u32::MAX
            ),
        }
    }
}

impl std::error::Error for ExportError {}

/// Writes a scene as a binary glTF 2.0 asset (`.glb`).
///
/// The bytes are a function of the scene alone. An image whose bytes
/// the scene holds is embedded; one it only names is written as its URI.
/// [`Scene::report`] is not written. A submesh with no triangles, and a
/// mesh with nothing to draw at all, are left out, since the format has
/// no way to say either; a node that drew such a mesh draws none.
///
/// # Errors
///
/// [`ExportError::TooLarge`] when the result would not fit the format's
/// 32-bit lengths. Nothing else can fail: whatever the scene holds is
/// written or, where the format cannot say it, left out as described.
pub fn glb(scene: &Scene) -> Result<Vec<u8>, ExportError> {
    let mut binary = Binary::default();
    let mut used: Vec<&'static str> = Vec::new();
    let mut required: Vec<&'static str> = Vec::new();
    let mut root = Object::default();
    root.raw(
        "asset",
        "{\"version\":\"2.0\",\"generator\":\"renew-mesh\"}",
    );

    // The material the importer appended for primitives that named none
    // is the format's own default, so it is left out again and those
    // primitives name none.
    let default_material = scene.default_material.filter(|&index| {
        index as usize + 1 == scene.materials.len()
            && scene.materials.last() == Some(&Material::default())
    });
    let written = scene.materials.len() - usize::from(default_material.is_some());

    let table = |rows: Vec<String>| format!("[{}]", rows.join(","));
    let add_table = |root: &mut Object, key: &str, rows: Vec<String>| {
        if !rows.is_empty() {
            root.raw(key, &table(rows));
        }
    };

    // An image with neither bytes nor a name has no source the format
    // can state -- an empty `uri` would name the document itself -- so it
    // is left out, and a texture that showed it names no image.
    let has_source = |image: &crate::scene::Image| {
        !image.bytes.is_empty() || image.uri.as_deref().is_some_and(|name| !name.is_empty())
    };
    let mut renumbered: Vec<Option<u32>> = Vec::with_capacity(scene.images.len());
    let mut next = 0_u32;
    for image in &scene.images {
        renumbered.push(has_source(image).then(|| {
            next += 1;
            next - 1
        }));
    }
    let image_of = |index: Option<u32>| {
        index.and_then(|index| renumbered.get(index as usize).copied().flatten())
    };
    let images: Vec<String> = scene
        .images
        .iter()
        .filter(|image| has_source(image))
        .map(|image| {
            let mut out = Object::default();
            out.text("name", image.name.as_ref());
            if image.bytes.is_empty() {
                out.raw("uri", &uri(image.uri.as_deref().unwrap_or("")));
                out.text("mimeType", image.media_type.as_ref());
            } else {
                out.raw("bufferView", &binary.view(&image.bytes).to_string());
                out.text("mimeType", image.media_type.as_ref());
            }
            out.finish()
        })
        .collect();
    let samplers: Vec<String> = scene
        .samplers
        .iter()
        .map(|sampler| {
            let mag = match sampler.mag {
                Filter::Nearest => 9728,
                Filter::Linear => 9729,
            };
            let min = match (sampler.min, sampler.mip) {
                (Filter::Nearest, MipFilter::None) => 9728,
                (Filter::Linear, MipFilter::None) => 9729,
                (Filter::Nearest, MipFilter::Nearest) => 9984,
                (Filter::Linear, MipFilter::Nearest) => 9985,
                (Filter::Nearest, MipFilter::Linear) => 9986,
                (Filter::Linear, MipFilter::Linear) => 9987,
            };
            let wrap = |wrap: Wrap| match wrap {
                Wrap::Repeat => 10497,
                Wrap::MirroredRepeat => 33648,
                Wrap::ClampToEdge => 33071,
            };
            format!(
                "{{\"magFilter\":{mag},\"minFilter\":{min},\"wrapS\":{},\"wrapT\":{}}}",
                wrap(sampler.wrap_u),
                wrap(sampler.wrap_v)
            )
        })
        .collect();
    let textures: Vec<String> = scene
        .textures
        .iter()
        .map(|texture| {
            let mut out = Object::default();
            out.text("name", texture.name.as_ref());
            // The core format only lets a texture name a PNG or a JPEG.
            // An image in another encoding is named through the
            // extension that defines it, which a reader must then have.
            let shown = image_of(texture.image);
            let fallback_image = image_of(texture.fallback_image);
            let media_type = shown
                .and(texture.image)
                .and_then(|image| scene.images.get(image as usize))
                .and_then(|image| image.media_type.as_deref());
            let through = match media_type {
                Some("image/webp") => Some("EXT_texture_webp"),
                Some("image/ktx2") => Some("KHR_texture_basisu"),
                Some("image/avif") => Some("EXT_texture_avif"),
                Some("image/vnd-ms.dds") => Some("MSFT_texture_dds"),
                _ => None,
            };
            match (through, shown) {
                (Some(name), Some(image)) => {
                    use_extension(&mut used, name);
                    // With a plainer image to fall back on, a reader
                    // without the extension can still show the texture,
                    // so the extension is used but not required.
                    match fallback_image {
                        Some(fallback) => out.raw("source", &fallback.to_string()),
                        None => use_extension(&mut required, name),
                    }
                    out.raw(
                        "extensions",
                        &format!("{{\"{name}\":{{\"source\":{image}}}}}"),
                    );
                }
                _ => out.index("source", shown),
            }
            out.index("sampler", texture.sampler);
            out.finish()
        })
        .collect();
    let materials: Vec<String> = scene
        .materials
        .iter()
        .take(written)
        .map(|found| material(found, &mut used))
        .collect();

    // A mesh with nothing to draw is not written, so the meshes that are
    // written are renumbered and the nodes follow.
    let mut meshes: Vec<String> = Vec::new();
    let mut written_as: Vec<Option<u32>> = Vec::with_capacity(scene.meshes.len());
    for (mesh, info) in scene.meshes.iter().zip(&scene.mesh_info) {
        let rows = primitives(mesh, info, default_material, &mut binary);
        if rows.is_empty() {
            written_as.push(None);
            continue;
        }
        written_as.push(u32::try_from(meshes.len()).ok());
        let mut out = Object::default();
        out.text("name", info.name.as_ref());
        out.raw("primitives", &table(rows));
        if !info.morph_weights.is_empty() {
            out.raw("weights", &numbers(&info.morph_weights));
        }
        if info.extras.is_some() {
            extras(&mut out, info.extras.as_ref());
        } else if !info.morph_names.is_empty() {
            let names: Vec<String> = info.morph_names.iter().map(|n| string(n)).collect();
            out.raw("extras", &format!("{{\"targetNames\":{}}}", table(names)));
        }
        meshes.push(out.finish());
    }

    let cameras: Vec<String> = scene
        .cameras
        .iter()
        .map(|camera| {
            let mut out = Object::default();
            out.text("name", camera.name.as_ref());
            match camera.projection {
                Projection::Perspective {
                    yfov,
                    aspect,
                    znear,
                    zfar,
                } => {
                    let mut details = Object::default();
                    details.raw("yfov", &number(yfov));
                    details.raw("znear", &number(znear));
                    if let Some(aspect) = aspect {
                        details.raw("aspectRatio", &number(aspect));
                    }
                    if let Some(zfar) = zfar {
                        details.raw("zfar", &number(zfar));
                    }
                    out.raw("type", "\"perspective\"");
                    out.raw("perspective", &details.finish());
                }
                Projection::Orthographic {
                    xmag,
                    ymag,
                    znear,
                    zfar,
                } => {
                    out.raw("type", "\"orthographic\"");
                    out.raw(
                        "orthographic",
                        &format!(
                            "{{\"xmag\":{},\"ymag\":{},\"znear\":{},\"zfar\":{}}}",
                            number(xmag),
                            number(ymag),
                            number(znear),
                            number(zfar)
                        ),
                    );
                }
            }
            out.finish()
        })
        .collect();
    let lights: Vec<String> = scene
        .lights
        .iter()
        .map(|light| {
            let mut out = Object::default();
            out.text("name", light.name.as_ref());
            out.raw("color", &numbers(&light.color));
            out.raw("intensity", &number(light.intensity));
            if let Some(range) = light.range {
                out.raw("range", &number(range));
            }
            match light.kind {
                LightKind::Directional => out.raw("type", "\"directional\""),
                LightKind::Point => out.raw("type", "\"point\""),
                LightKind::Spot {
                    inner_cone,
                    outer_cone,
                } => {
                    out.raw("type", "\"spot\"");
                    out.raw(
                        "spot",
                        &format!(
                            "{{\"innerConeAngle\":{},\"outerConeAngle\":{}}}",
                            number(inner_cone),
                            number(outer_cone)
                        ),
                    );
                }
            }
            out.finish()
        })
        .collect();
    if !lights.is_empty() {
        use_extension(&mut used, "KHR_lights_punctual");
    }

    let nodes: Vec<String> = scene
        .nodes
        .iter()
        .map(|node| {
            let mut out = Object::default();
            out.text("name", node.name.as_ref());
            if !node.children.is_empty() {
                out.raw("children", &indices(&node.children));
            }
            out.raw("translation", &numbers(&node.translation));
            out.raw("rotation", &numbers(&node.rotation));
            out.raw("scale", &numbers(&node.scale));
            let mesh = node
                .mesh
                .and_then(|mesh| written_as.get(mesh as usize).copied().flatten());
            out.index("mesh", mesh);
            // A skin is only meaningful beside the mesh it deforms.
            out.index("skin", node.skin.filter(|_| mesh.is_some()));
            out.index("camera", node.camera);
            if let Some(light) = node.light {
                out.raw(
                    "extensions",
                    &format!("{{\"KHR_lights_punctual\":{{\"light\":{light}}}}}"),
                );
            }
            if !node.weights.is_empty() {
                out.raw("weights", &numbers(&node.weights));
            }
            extras(&mut out, node.extras.as_ref());
            out.finish()
        })
        .collect();

    let skins: Vec<String> = scene
        .skins
        .iter()
        .map(|skin| {
            let mut out = Object::default();
            out.text("name", skin.name.as_ref());
            out.raw("joints", &indices(&skin.joints));
            let matrices: Vec<[f32; 16]> = skin
                .inverse_bind
                .iter()
                .map(|matrix| {
                    let mut flat = [0.0; 16];
                    for (column, values) in matrix.cols.iter().enumerate() {
                        flat[column * 4..column * 4 + 4].copy_from_slice(&values.to_array());
                    }
                    flat
                })
                .collect();
            if !matrices.is_empty() {
                let accessor = binary.rows(&matrices, "MAT4", false);
                out.raw("inverseBindMatrices", &accessor.to_string());
            }
            out.index("skeleton", skin.skeleton);
            out.finish()
        })
        .collect();

    let animations: Vec<String> = scene
        .clips
        .iter()
        .map(|clip| {
            let mut samplers = Vec::new();
            let mut channels = Vec::new();
            for track in &clip.tracks {
                let input = binary.key_times(&track.times);
                let (path, width) = match track.property {
                    Property::Translation => ("translation", 3),
                    Property::Rotation => ("rotation", 4),
                    Property::Scale => ("scale", 3),
                    Property::Weights => ("weights", 1),
                };
                let output = binary.floats(&track.values, width, false);
                let interpolation = match track.interpolation {
                    Interpolation::Step => "STEP",
                    Interpolation::Linear => "LINEAR",
                    Interpolation::CubicSpline => "CUBICSPLINE",
                };
                channels.push(format!(
                    "{{\"sampler\":{},\"target\":{{\"node\":{},\"path\":\"{path}\"}}}}",
                    samplers.len(),
                    track.node
                ));
                samplers.push(format!(
                    "{{\"input\":{input},\"output\":{output},\"interpolation\":\"{interpolation}\"}}"
                ));
            }
            let mut out = Object::default();
            out.text("name", clip.name.as_ref());
            out.raw("samplers", &table(samplers));
            out.raw("channels", &table(channels));
            out.finish()
        })
        .collect();

    let scenes: Vec<String> = scene
        .scenes
        .iter()
        .map(|roots| {
            let mut out = Object::default();
            out.text("name", roots.name.as_ref());
            out.raw("nodes", &indices(&roots.nodes));
            out.finish()
        })
        .collect();
    // A scene with roots and no scene table is given one, so the roots
    // survive; one whose roots match a listed scene names it.
    let shown = scene
        .scenes
        .iter()
        .position(|roots| roots.nodes == scene.roots);
    let parentless: Vec<u32> = (0..u32::try_from(scene.nodes.len()).unwrap_or(u32::MAX))
        .filter(|&index| scene.nodes[index as usize].parent.is_none())
        .collect();

    if !used.is_empty() || !lights.is_empty() {
        let names: Vec<String> = used.iter().map(|name| format!("\"{name}\"")).collect();
        root.raw("extensionsUsed", &table(names));
    }
    if !required.is_empty() {
        let names: Vec<String> = required.iter().map(|name| format!("\"{name}\"")).collect();
        root.raw("extensionsRequired", &table(names));
    }
    if !lights.is_empty() {
        root.raw(
            "extensions",
            &format!(
                "{{\"KHR_lights_punctual\":{{\"lights\":{}}}}}",
                table(lights)
            ),
        );
    }
    add_table(&mut root, "images", images);
    add_table(&mut root, "samplers", samplers);
    add_table(&mut root, "textures", textures);
    add_table(&mut root, "materials", materials);
    add_table(&mut root, "meshes", meshes);
    add_table(&mut root, "cameras", cameras);
    add_table(&mut root, "nodes", nodes);
    add_table(&mut root, "skins", skins);
    add_table(&mut root, "animations", animations);
    if let Some(shown) = shown {
        root.raw("scenes", &table(scenes));
        root.raw("scene", &shown.to_string());
    } else if scene.scenes.is_empty() && scene.roots == parentless {
        // No scene table says exactly this: every parentless node.
    } else {
        let mut all = scenes;
        all.push(format!("{{\"nodes\":{}}}", indices(&scene.roots)));
        root.raw("scene", &(all.len() - 1).to_string());
        root.raw("scenes", &table(all));
    }
    if !binary.bytes.is_empty() {
        while !binary.bytes.len().is_multiple_of(4) {
            binary.bytes.push(0);
        }
        root.raw(
            "buffers",
            &format!("[{{\"byteLength\":{}}}]", binary.bytes.len()),
        );
        root.raw("bufferViews", &table(binary.views));
        root.raw("accessors", &table(binary.accessors));
    }

    let mut json = root.finish().into_bytes();
    while !json.len().is_multiple_of(4) {
        json.push(b' ');
    }
    let has_binary = !binary.bytes.is_empty();
    let total = 12
        + 8
        + json.len()
        + if has_binary {
            8 + binary.bytes.len()
        } else {
            0
        };
    // Every length in the container is thirty-two bits. A scene that
    // needs more cannot be written in this format, and saying so is the
    // only honest answer: a clipped length would describe another file.
    if u32::try_from(total).is_err() {
        return Err(ExportError::TooLarge {
            bytes: total as u64,
        });
    }
    let chunk = |length: usize| u32::try_from(length).unwrap_or(u32::MAX).to_le_bytes();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2_u32.to_le_bytes());
    out.extend_from_slice(&chunk(total));
    out.extend_from_slice(&chunk(json.len()));
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&json);
    if has_binary {
        out.extend_from_slice(&chunk(binary.bytes.len()));
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&binary.bytes);
    }
    Ok(out)
}
