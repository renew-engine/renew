//! The cooked model: a [`Scene`] as one binary file a game loads fast.
//!
//! Importing a glTF asset parses JSON, converts component types, builds
//! normals and tangents and reduces skin influences. None of that needs
//! doing twice, so a build step imports once and writes this instead;
//! reading it back is a checksum, a copy and a validation.
//!
//! # Layout
//!
//! Little-endian throughout, whatever machine wrote or reads it.
//!
//! | Offset | Size | Field |
//! |---|---|---|
//! | 0 | 8 | magic `RENEWMD\0` |
//! | 8 | 4 | format version, currently 1 |
//! | 12 | 8 | payload length in bytes |
//! | 20 | 4 | CRC-32 (IEEE) of the payload |
//! | 24 | … | payload |
//!
//! The payload is the scene's tables in a fixed order. A table is a
//! `u32` row count followed by its rows; a string is a `u32` byte length
//! followed by UTF-8; an optional index is a `u32` where `0xFFFF_FFFF`
//! means none.
//!
//! # Reading is as strict as importing
//!
//! A cooked file is still a file: it can be truncated, damaged or made
//! by hand. [`read`] checks the length and checksum before it decodes
//! anything, checks every count against the bytes that remain before it
//! allocates, refuses any float that is not finite, and finishes with
//! [`Scene::validate`], so a scene it returns can be indexed without
//! further checks. What it allocates is bounded by the file's length.
//!
//! [`Scene::report`] is about one import run and is not stored.

#![allow(
    clippy::cast_possible_truncation,
    clippy::too_many_lines,
    reason = "every count narrowed here was checked against the remaining input or written \
              through a saturating conversion, and the tables are written and read in one \
              place each so their order can be compared by eye"
)]

use renew_math::{Mat4, Vec4};

use crate::data::{MeshData, Submesh};
use crate::pbr::Alpha;
use crate::scene::{
    Camera, Clip, Filter, Image, Interpolation, Light, LightKind, LineSet, Material, MeshInfo,
    MipFilter, MorphTarget, Node, PointSet, Projection, Property, Sampler, Scene, SceneError,
    SceneRoots, Skin, Texture, TextureSlot, TextureTransform, Track, Wrap,
};

/// The eight bytes every cooked model begins with.
pub const MAGIC: [u8; 8] = *b"RENEWMD\0";

/// The format version [`write()`] produces and the only one [`read`]
/// accepts.
pub const VERSION: u32 = 1;

/// Bytes before the payload: magic, version, length and checksum.
pub const HEADER_LEN: usize = 24;

/// The value an optional index is stored as when it is absent.
const NONE: u32 = u32::MAX;

/// Why bytes are not a cooked model this crate can load.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CookedError {
    /// The bytes do not begin with [`MAGIC`].
    NotCooked,
    /// The file is a version this reader does not know.
    Version {
        /// The version the file states.
        found: u32,
    },
    /// The file is shorter or longer than its header says, or a table
    /// runs past the end of the payload.
    Length {
        /// How many bytes were needed.
        needs: u64,
        /// How many there are.
        available: u64,
    },
    /// The payload does not match its checksum.
    Checksum {
        /// The checksum the header carries.
        stored: u32,
        /// The checksum of the payload as read.
        computed: u32,
    },
    /// A field holds a value its type does not have.
    Malformed {
        /// Which field.
        what: &'static str,
    },
    /// A float is infinite or not a number.
    NotFinite,
    /// The tables decode but do not make a consistent scene.
    Scene(SceneError),
}

impl core::fmt::Display for CookedError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NotCooked => f.write_str("these bytes do not begin with the cooked model magic"),
            Self::Version { found } => write!(
                f,
                "cooked model version {found}, and this reader knows version {VERSION}"
            ),
            Self::Length { needs, available } => {
                write!(f, "{needs} bytes are needed and {available} are there")
            }
            Self::Checksum { stored, computed } => write!(
                f,
                "the payload's checksum is {computed:#010x} and the header says {stored:#010x}"
            ),
            Self::Malformed { what } => write!(f, "`{what}` holds a value it cannot have"),
            Self::NotFinite => f.write_str("a float in the model is not a finite number"),
            Self::Scene(inner) => write!(f, "the model is inconsistent: {inner}"),
        }
    }
}

impl std::error::Error for CookedError {}

/// CRC-32 lookup tables for the reflected IEEE polynomial.
///
/// The first is the usual one-byte table. Table `k` is what that table
/// gives for a byte followed by `k` zero bytes, which lets the checksum
/// take eight bytes a step instead of one: a model is checksummed on
/// every load, and one byte a step was most of the cost of loading it.
const CRC_TABLES: [[u32; 256]; 8] = {
    let mut tables = [[0_u32; 256]; 8];
    let mut index = 0;
    while index < 256 {
        let mut value = index as u32;
        let mut bit = 0;
        while bit < 8 {
            value = if value & 1 == 1 {
                (value >> 1) ^ 0xEDB8_8320
            } else {
                value >> 1
            };
            bit += 1;
        }
        tables[0][index] = value;
        index += 1;
    }
    let mut table = 1;
    while table < 8 {
        let mut index = 0;
        while index < 256 {
            let before = tables[table - 1][index];
            tables[table][index] = (before >> 8) ^ tables[0][(before & 0xFF) as usize];
            index += 1;
        }
        table += 1;
    }
    tables
};

/// The CRC-32 (IEEE 802.3) of `bytes`.
#[must_use]
pub fn crc32(bytes: &[u8]) -> u32 {
    let byte_of = |word: u32, shift: u32| ((word >> shift) & 0xFF) as usize;
    let mut crc = u32::MAX;
    let (blocks, rest) = bytes.as_chunks::<8>();
    for block in blocks {
        let low = u32::from_le_bytes([block[0], block[1], block[2], block[3]]) ^ crc;
        let high = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
        crc = CRC_TABLES[7][byte_of(low, 0)]
            ^ CRC_TABLES[6][byte_of(low, 8)]
            ^ CRC_TABLES[5][byte_of(low, 16)]
            ^ CRC_TABLES[4][byte_of(low, 24)]
            ^ CRC_TABLES[3][byte_of(high, 0)]
            ^ CRC_TABLES[2][byte_of(high, 8)]
            ^ CRC_TABLES[1][byte_of(high, 16)]
            ^ CRC_TABLES[0][byte_of(high, 24)];
    }
    for &byte in rest {
        crc = CRC_TABLES[0][byte_of(crc ^ u32::from(byte), 0)] ^ (crc >> 8);
    }
    !crc
}

/// Appends fields to a growing payload.
struct Writer(Vec<u8>);

impl Writer {
    fn u8(&mut self, value: u8) {
        self.0.push(value);
    }

    fn flag(&mut self, value: bool) {
        self.0.push(u8::from(value));
    }

    fn u32(&mut self, value: u32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    fn f32(&mut self, value: f32) {
        self.0.extend_from_slice(&value.to_le_bytes());
    }

    /// Writes a row count and returns how many rows to write.
    fn count(&mut self, len: usize) -> usize {
        let count = u32::try_from(len).unwrap_or(u32::MAX);
        self.u32(count);
        count as usize
    }

    fn floats(&mut self, values: &[f32]) {
        for &value in values {
            self.f32(value);
        }
    }

    fn rows<const N: usize>(&mut self, rows: &[[f32; N]]) {
        let count = self.count(rows.len());
        for row in rows.iter().take(count) {
            self.floats(row);
        }
    }

    fn f32s(&mut self, values: &[f32]) {
        let count = self.count(values.len());
        self.floats(values.get(..count).unwrap_or(values));
    }

    fn u32s(&mut self, values: &[u32]) {
        let count = self.count(values.len());
        for &value in values.iter().take(count) {
            self.u32(value);
        }
    }

    fn bytes(&mut self, bytes: &[u8]) {
        let count = self.count(bytes.len());
        self.0
            .extend_from_slice(bytes.get(..count).unwrap_or(bytes));
    }

    fn text(&mut self, text: Option<&String>) {
        self.flag(text.is_some());
        if let Some(text) = text {
            self.bytes(text.as_bytes());
        }
    }

    fn index(&mut self, index: Option<u32>) {
        self.u32(index.unwrap_or(NONE));
    }

    fn maybe(&mut self, value: Option<f32>) {
        self.flag(value.is_some());
        self.f32(value.unwrap_or(0.0));
    }

    fn slot(&mut self, slot: Option<TextureSlot>) {
        self.flag(slot.is_some());
        let Some(slot) = slot else {
            return;
        };
        self.u32(slot.texture);
        self.u32(slot.uv_set);
        self.flag(slot.transform.is_some());
        if let Some(transform) = slot.transform {
            self.floats(&transform.offset);
            self.f32(transform.rotation);
            self.floats(&transform.scale);
        }
    }

    fn mesh(&mut self, mesh: &MeshData, info: &MeshInfo) {
        self.rows(&mesh.positions);
        self.rows(&mesh.normals);
        self.rows(&mesh.tangents);
        self.rows(&mesh.uv0);
        self.rows(&mesh.uv1);
        self.rows(&mesh.colors);
        let joints = self.count(mesh.joints.len());
        for row in mesh.joints.iter().take(joints) {
            for joint in row {
                self.0.extend_from_slice(&joint.to_le_bytes());
            }
        }
        self.rows(&mesh.weights);
        self.u32s(&mesh.indices);
        let runs = self.count(mesh.submeshes.len());
        for run in mesh.submeshes.iter().take(runs) {
            self.u32(run.first_index);
            self.u32(run.index_count);
            self.u32(run.material);
        }

        self.text(info.name.as_ref());
        self.text(info.extras.as_ref());
        let targets = self.count(info.morph_targets.len());
        for target in info.morph_targets.iter().take(targets) {
            self.rows(&target.positions);
            self.rows(&target.normals);
            self.rows(&target.tangents);
        }
        self.f32s(&info.morph_weights);
        let names = self.count(info.morph_names.len());
        for name in info.morph_names.iter().take(names) {
            self.bytes(name.as_bytes());
        }
        let lines = self.count(info.lines.len());
        for set in info.lines.iter().take(lines) {
            self.rows(&set.positions);
            self.rows(&set.colors);
            self.u32s(&set.indices);
            self.u32(set.material);
        }
        let points = self.count(info.points.len());
        for set in info.points.iter().take(points) {
            self.rows(&set.positions);
            self.rows(&set.colors);
            self.u32(set.material);
        }
    }

    fn material(&mut self, material: &Material) {
        self.text(material.name.as_ref());
        self.floats(&material.base_color);
        self.f32(material.metallic);
        self.f32(material.roughness);
        self.floats(&material.emissive);
        self.f32(material.emissive_strength);
        self.f32(material.transmission);
        self.f32(material.ior);
        self.f32(material.clearcoat);
        self.f32(material.clearcoat_roughness);
        self.f32(material.specular);
        self.floats(&material.specular_color);
        match material.alpha {
            Alpha::Opaque => {
                self.u8(0);
                self.f32(0.0);
            }
            Alpha::Mask { cutoff } => {
                self.u8(1);
                self.f32(cutoff);
            }
            Alpha::Blend => {
                self.u8(2);
                self.f32(0.0);
            }
        }
        self.flag(material.double_sided);
        self.flag(material.unlit);
        for slot in material.slots() {
            self.slot(slot);
        }
        self.f32(material.normal_scale);
        self.f32(material.occlusion_strength);
        self.text(material.extras.as_ref());
    }

    fn node(&mut self, node: &Node) {
        self.text(node.name.as_ref());
        self.index(node.parent);
        self.u32s(&node.children);
        self.floats(&node.translation);
        self.floats(&node.rotation);
        self.floats(&node.scale);
        self.index(node.mesh);
        self.index(node.skin);
        self.index(node.camera);
        self.index(node.light);
        self.f32s(&node.weights);
        self.text(node.extras.as_ref());
    }
}

/// Writes a scene as a cooked model.
///
/// The bytes are a function of the scene alone: the same scene always
/// cooks to the same file. [`Scene::report`] is not stored.
#[must_use]
pub fn write(scene: &Scene) -> Vec<u8> {
    let mut w = Writer(Vec::new());

    let meshes = w.count(scene.meshes.len().min(scene.mesh_info.len()));
    for (mesh, info) in scene.meshes.iter().zip(&scene.mesh_info).take(meshes) {
        w.mesh(mesh, info);
    }
    let materials = w.count(scene.materials.len());
    for material in scene.materials.iter().take(materials) {
        w.material(material);
    }
    w.index(scene.default_material);
    let textures = w.count(scene.textures.len());
    for texture in scene.textures.iter().take(textures) {
        w.text(texture.name.as_ref());
        w.index(texture.image);
        w.index(texture.fallback_image);
        w.index(texture.sampler);
    }
    let samplers = w.count(scene.samplers.len());
    for sampler in scene.samplers.iter().take(samplers) {
        w.u8(match sampler.mag {
            Filter::Nearest => 0,
            Filter::Linear => 1,
        });
        w.u8(match sampler.min {
            Filter::Nearest => 0,
            Filter::Linear => 1,
        });
        w.u8(match sampler.mip {
            MipFilter::None => 0,
            MipFilter::Nearest => 1,
            MipFilter::Linear => 2,
        });
        for wrap in [sampler.wrap_u, sampler.wrap_v] {
            w.u8(match wrap {
                Wrap::Repeat => 0,
                Wrap::MirroredRepeat => 1,
                Wrap::ClampToEdge => 2,
            });
        }
    }
    let images = w.count(scene.images.len());
    for image in scene.images.iter().take(images) {
        w.text(image.name.as_ref());
        w.text(image.media_type.as_ref());
        w.text(image.uri.as_ref());
        w.bytes(&image.bytes);
    }
    let nodes = w.count(scene.nodes.len());
    for node in scene.nodes.iter().take(nodes) {
        w.node(node);
    }
    w.u32s(&scene.roots);
    let scenes = w.count(scene.scenes.len());
    for roots in scene.scenes.iter().take(scenes) {
        w.text(roots.name.as_ref());
        w.u32s(&roots.nodes);
    }
    let skins = w.count(scene.skins.len());
    for skin in scene.skins.iter().take(skins) {
        w.text(skin.name.as_ref());
        w.u32s(&skin.joints);
        let binds = w.count(skin.inverse_bind.len());
        for matrix in skin.inverse_bind.iter().take(binds) {
            for column in matrix.cols {
                w.floats(&column.to_array());
            }
        }
        w.index(skin.skeleton);
    }
    let clips = w.count(scene.clips.len());
    for clip in scene.clips.iter().take(clips) {
        w.text(clip.name.as_ref());
        w.f32(clip.duration);
        let tracks = w.count(clip.tracks.len());
        for track in clip.tracks.iter().take(tracks) {
            w.u32(track.node);
            w.u8(match track.property {
                Property::Translation => 0,
                Property::Rotation => 1,
                Property::Scale => 2,
                Property::Weights => 3,
            });
            w.u8(match track.interpolation {
                Interpolation::Step => 0,
                Interpolation::Linear => 1,
                Interpolation::CubicSpline => 2,
            });
            w.u32(track.width);
            w.f32s(&track.times);
            w.f32s(&track.values);
        }
    }
    let cameras = w.count(scene.cameras.len());
    for camera in scene.cameras.iter().take(cameras) {
        w.text(camera.name.as_ref());
        match camera.projection {
            Projection::Perspective {
                yfov,
                aspect,
                znear,
                zfar,
            } => {
                w.u8(0);
                w.f32(yfov);
                w.maybe(aspect);
                w.f32(znear);
                w.maybe(zfar);
            }
            Projection::Orthographic {
                xmag,
                ymag,
                znear,
                zfar,
            } => {
                w.u8(1);
                w.floats(&[xmag, ymag, znear, zfar]);
            }
        }
    }
    let lights = w.count(scene.lights.len());
    for light in scene.lights.iter().take(lights) {
        w.text(light.name.as_ref());
        w.floats(&light.color);
        w.f32(light.intensity);
        w.maybe(light.range);
        match light.kind {
            LightKind::Directional => {
                w.u8(0);
                w.floats(&[0.0, 0.0]);
            }
            LightKind::Point => {
                w.u8(1);
                w.floats(&[0.0, 0.0]);
            }
            LightKind::Spot {
                inner_cone,
                outer_cone,
            } => {
                w.u8(2);
                w.floats(&[inner_cone, outer_cone]);
            }
        }
    }

    let payload = w.0;
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(&MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    out.extend_from_slice(&crc32(&payload).to_le_bytes());
    out.extend_from_slice(&payload);
    out
}

/// Walks a payload, refusing to step past its end.
struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn remaining(&self) -> usize {
        self.bytes.len() - self.at
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], CookedError> {
        let short = CookedError::Length {
            needs: len as u64,
            available: self.remaining() as u64,
        };
        let end = self.at.checked_add(len).ok_or(short.clone())?;
        let found = self.bytes.get(self.at..end).ok_or(short)?;
        self.at = end;
        Ok(found)
    }

    fn u8(&mut self) -> Result<u8, CookedError> {
        Ok(self.take(1)?.first().copied().unwrap_or(0))
    }

    fn flag(&mut self, what: &'static str) -> Result<bool, CookedError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(CookedError::Malformed { what }),
        }
    }

    fn u32(&mut self) -> Result<u32, CookedError> {
        let mut raw = [0_u8; 4];
        raw.copy_from_slice(self.take(4)?);
        Ok(u32::from_le_bytes(raw))
    }

    fn f32(&mut self) -> Result<f32, CookedError> {
        let value = f32::from_bits(self.u32()?);
        if value.is_finite() {
            Ok(value)
        } else {
            Err(CookedError::NotFinite)
        }
    }

    /// A row count, refused unless the bytes that remain could hold that
    /// many rows of at least `least` bytes each.
    fn count(&mut self, least: usize) -> Result<usize, CookedError> {
        let count = self.u32()? as usize;
        let needs = (count as u64).saturating_mul(least.max(1) as u64);
        if needs > self.remaining() as u64 {
            return Err(CookedError::Length {
                needs,
                available: self.remaining() as u64,
            });
        }
        Ok(count)
    }

    fn array<const N: usize>(&mut self) -> Result<[f32; N], CookedError> {
        let raw = self.take(N * 4)?;
        let mut out = [0.0_f32; N];
        for (slot, chunk) in out.iter_mut().zip(raw.as_chunks::<4>().0) {
            let value = f32::from_le_bytes(*chunk);
            if !value.is_finite() {
                return Err(CookedError::NotFinite);
            }
            *slot = value;
        }
        Ok(out)
    }

    fn rows<const N: usize>(&mut self) -> Result<Vec<[f32; N]>, CookedError> {
        let count = self.count(N * 4)?;
        // One bounds check for the whole stream, and the test for a
        // float that is not finite folded into one flag, so the loop
        // has nothing in it to stop the compiler widening it.
        let words = self.take(count * N * 4)?.as_chunks::<4>().0;
        let mut out = Vec::with_capacity(count);
        let mut finite = true;
        for row in words.chunks_exact(N.max(1)) {
            let mut values = [0.0_f32; N];
            for (value, word) in values.iter_mut().zip(row) {
                *value = f32::from_le_bytes(*word);
                finite &= value.is_finite();
            }
            out.push(values);
        }
        if finite {
            Ok(out)
        } else {
            Err(CookedError::NotFinite)
        }
    }

    fn f32s(&mut self) -> Result<Vec<f32>, CookedError> {
        let count = self.count(4)?;
        let raw = self.take(count * 4)?;
        let out: Vec<f32> = raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| f32::from_le_bytes(*chunk))
            .collect();
        if out.iter().all(|value| value.is_finite()) {
            Ok(out)
        } else {
            Err(CookedError::NotFinite)
        }
    }

    fn u32s(&mut self) -> Result<Vec<u32>, CookedError> {
        let count = self.count(4)?;
        let raw = self.take(count * 4)?;
        Ok(raw
            .as_chunks::<4>()
            .0
            .iter()
            .map(|chunk| u32::from_le_bytes(*chunk))
            .collect())
    }

    fn bytes(&mut self) -> Result<&'a [u8], CookedError> {
        let count = self.count(1)?;
        self.take(count)
    }

    fn string(&mut self) -> Result<String, CookedError> {
        core::str::from_utf8(self.bytes()?)
            .map(str::to_owned)
            .map_err(|_| CookedError::Malformed { what: "a string" })
    }

    fn text(&mut self) -> Result<Option<String>, CookedError> {
        if self.flag("a string's presence")? {
            Ok(Some(self.string()?))
        } else {
            Ok(None)
        }
    }

    fn index(&mut self) -> Result<Option<u32>, CookedError> {
        let raw = self.u32()?;
        Ok((raw != NONE).then_some(raw))
    }

    fn maybe(&mut self) -> Result<Option<f32>, CookedError> {
        let present = self.flag("an optional number's presence")?;
        let value = self.f32()?;
        Ok(present.then_some(value))
    }

    fn slot(&mut self) -> Result<Option<TextureSlot>, CookedError> {
        if !self.flag("a texture slot's presence")? {
            return Ok(None);
        }
        let texture = self.u32()?;
        let uv_set = self.u32()?;
        let transform = if self.flag("a texture transform's presence")? {
            Some(TextureTransform {
                offset: self.array()?,
                rotation: self.f32()?,
                scale: self.array()?,
            })
        } else {
            None
        };
        Ok(Some(TextureSlot {
            texture,
            uv_set,
            transform,
        }))
    }

    fn mesh(&mut self) -> Result<(MeshData, MeshInfo), CookedError> {
        let mut mesh = MeshData {
            positions: self.rows()?,
            normals: self.rows()?,
            tangents: self.rows()?,
            uv0: self.rows()?,
            uv1: self.rows()?,
            colors: self.rows()?,
            ..MeshData::default()
        };
        let joints = self.count(8)?;
        mesh.joints = self
            .take(joints * 8)?
            .as_chunks::<8>()
            .0
            .iter()
            .map(|row| {
                [
                    u16::from_le_bytes([row[0], row[1]]),
                    u16::from_le_bytes([row[2], row[3]]),
                    u16::from_le_bytes([row[4], row[5]]),
                    u16::from_le_bytes([row[6], row[7]]),
                ]
            })
            .collect();
        mesh.weights = self.rows()?;
        mesh.indices = self.u32s()?;
        let runs = self.count(12)?;
        for _ in 0..runs {
            mesh.submeshes.push(Submesh {
                first_index: self.u32()?,
                index_count: self.u32()?,
                material: self.u32()?,
            });
        }

        let mut info = MeshInfo {
            name: self.text()?,
            extras: self.text()?,
            ..MeshInfo::default()
        };
        let targets = self.count(12)?;
        for _ in 0..targets {
            info.morph_targets.push(MorphTarget {
                positions: self.rows()?,
                normals: self.rows()?,
                tangents: self.rows()?,
            });
        }
        info.morph_weights = self.f32s()?;
        let names = self.count(4)?;
        for _ in 0..names {
            info.morph_names.push(self.string()?);
        }
        let lines = self.count(16)?;
        for _ in 0..lines {
            info.lines.push(LineSet {
                positions: self.rows()?,
                colors: self.rows()?,
                indices: self.u32s()?,
                material: self.u32()?,
            });
        }
        let points = self.count(12)?;
        for _ in 0..points {
            info.points.push(PointSet {
                positions: self.rows()?,
                colors: self.rows()?,
                material: self.u32()?,
            });
        }
        Ok((mesh, info))
    }

    fn material(&mut self) -> Result<Material, CookedError> {
        let name = self.text()?;
        let base_color = self.array()?;
        let metallic = self.f32()?;
        let roughness = self.f32()?;
        let emissive = self.array()?;
        let emissive_strength = self.f32()?;
        let transmission = self.f32()?;
        let ior = self.f32()?;
        let clearcoat = self.f32()?;
        let clearcoat_roughness = self.f32()?;
        let specular = self.f32()?;
        let specular_color = self.array()?;
        let mode = self.u8()?;
        let cutoff = self.f32()?;
        let alpha = match mode {
            0 => Alpha::Opaque,
            1 => Alpha::Mask { cutoff },
            2 => Alpha::Blend,
            _ => {
                return Err(CookedError::Malformed {
                    what: "an alpha mode",
                });
            }
        };
        Ok(Material {
            name,
            base_color,
            metallic,
            roughness,
            emissive,
            emissive_strength,
            transmission,
            ior,
            clearcoat,
            clearcoat_roughness,
            specular,
            specular_color,
            alpha,
            double_sided: self.flag("double sidedness")?,
            unlit: self.flag("unlit")?,
            base_color_texture: self.slot()?,
            metallic_roughness_texture: self.slot()?,
            normal_texture: self.slot()?,
            occlusion_texture: self.slot()?,
            emissive_texture: self.slot()?,
            normal_scale: self.f32()?,
            occlusion_strength: self.f32()?,
            extras: self.text()?,
        })
    }

    fn node(&mut self) -> Result<Node, CookedError> {
        Ok(Node {
            name: self.text()?,
            parent: self.index()?,
            children: self.u32s()?,
            translation: self.array()?,
            rotation: self.array()?,
            scale: self.array()?,
            mesh: self.index()?,
            skin: self.index()?,
            camera: self.index()?,
            light: self.index()?,
            weights: self.f32s()?,
            extras: self.text()?,
        })
    }

    fn code<T: Copy>(&mut self, what: &'static str, values: &[T]) -> Result<T, CookedError> {
        let code = self.u8()?;
        values
            .get(usize::from(code))
            .copied()
            .ok_or(CookedError::Malformed { what })
    }

    fn scene(&mut self) -> Result<Scene, CookedError> {
        let mut scene = Scene::default();
        // The least a mesh can be: ten empty tables for the streams,
        // indices and submeshes, two absent strings and five more empty
        // tables.
        let meshes = self.count(62)?;
        for _ in 0..meshes {
            let (mesh, info) = self.mesh()?;
            scene.meshes.push(mesh);
            scene.mesh_info.push(info);
        }
        let materials = self.count(60)?;
        for _ in 0..materials {
            scene.materials.push(self.material()?);
        }
        scene.default_material = self.index()?;
        let textures = self.count(13)?;
        for _ in 0..textures {
            scene.textures.push(Texture {
                name: self.text()?,
                image: self.index()?,
                fallback_image: self.index()?,
                sampler: self.index()?,
            });
        }
        let samplers = self.count(5)?;
        let filters = [Filter::Nearest, Filter::Linear];
        let wraps = [Wrap::Repeat, Wrap::MirroredRepeat, Wrap::ClampToEdge];
        for _ in 0..samplers {
            scene.samplers.push(Sampler {
                mag: self.code("a filter", &filters)?,
                min: self.code("a filter", &filters)?,
                mip: self.code(
                    "a mip filter",
                    &[MipFilter::None, MipFilter::Nearest, MipFilter::Linear],
                )?,
                wrap_u: self.code("a wrap mode", &wraps)?,
                wrap_v: self.code("a wrap mode", &wraps)?,
            });
        }
        let images = self.count(7)?;
        for _ in 0..images {
            scene.images.push(Image {
                name: self.text()?,
                media_type: self.text()?,
                uri: self.text()?,
                bytes: self.bytes()?.to_vec(),
            });
        }
        let nodes = self.count(70)?;
        for _ in 0..nodes {
            scene.nodes.push(self.node()?);
        }
        scene.roots = self.u32s()?;
        let scenes = self.count(5)?;
        for _ in 0..scenes {
            scene.scenes.push(SceneRoots {
                name: self.text()?,
                nodes: self.u32s()?,
            });
        }
        let skins = self.count(13)?;
        for _ in 0..skins {
            let name = self.text()?;
            let joints = self.u32s()?;
            let binds = self.count(64)?;
            let mut inverse_bind = Vec::with_capacity(binds);
            for _ in 0..binds {
                let m: [f32; 16] = self.array()?;
                inverse_bind.push(Mat4::from_cols(
                    Vec4::new(m[0], m[1], m[2], m[3]),
                    Vec4::new(m[4], m[5], m[6], m[7]),
                    Vec4::new(m[8], m[9], m[10], m[11]),
                    Vec4::new(m[12], m[13], m[14], m[15]),
                ));
            }
            scene.skins.push(Skin {
                name,
                joints,
                inverse_bind,
                skeleton: self.index()?,
            });
        }
        let clips = self.count(9)?;
        for _ in 0..clips {
            let mut clip = Clip {
                name: self.text()?,
                duration: self.f32()?,
                tracks: Vec::new(),
            };
            let tracks = self.count(18)?;
            for _ in 0..tracks {
                clip.tracks.push(Track {
                    node: self.u32()?,
                    property: self.code(
                        "a track property",
                        &[
                            Property::Translation,
                            Property::Rotation,
                            Property::Scale,
                            Property::Weights,
                        ],
                    )?,
                    interpolation: self.code(
                        "an interpolation",
                        &[
                            Interpolation::Step,
                            Interpolation::Linear,
                            Interpolation::CubicSpline,
                        ],
                    )?,
                    width: self.u32()?,
                    times: self.f32s()?,
                    values: self.f32s()?,
                });
            }
            scene.clips.push(clip);
        }
        let cameras = self.count(18)?;
        for _ in 0..cameras {
            let name = self.text()?;
            let projection = match self.u8()? {
                0 => Projection::Perspective {
                    yfov: self.f32()?,
                    aspect: self.maybe()?,
                    znear: self.f32()?,
                    zfar: self.maybe()?,
                },
                1 => {
                    let [xmag, ymag, znear, zfar] = self.array()?;
                    Projection::Orthographic {
                        xmag,
                        ymag,
                        znear,
                        zfar,
                    }
                }
                _ => {
                    return Err(CookedError::Malformed {
                        what: "a projection",
                    });
                }
            };
            scene.cameras.push(Camera { name, projection });
        }
        let lights = self.count(31)?;
        for _ in 0..lights {
            let name = self.text()?;
            let color = self.array()?;
            let intensity = self.f32()?;
            let range = self.maybe()?;
            let code = self.u8()?;
            let [inner_cone, outer_cone] = self.array()?;
            let kind = match code {
                0 => LightKind::Directional,
                1 => LightKind::Point,
                2 => LightKind::Spot {
                    inner_cone,
                    outer_cone,
                },
                _ => {
                    return Err(CookedError::Malformed {
                        what: "a light kind",
                    });
                }
            };
            scene.lights.push(Light {
                name,
                color,
                intensity,
                range,
                kind,
            });
        }
        Ok(scene)
    }
}

/// Whether these bytes begin as a cooked model.
#[must_use]
pub fn looks_like(bytes: &[u8]) -> bool {
    bytes.starts_with(&MAGIC)
}

/// Reads a cooked model back into a scene.
///
/// The scene equals the one that was written, apart from
/// [`Scene::report`], which is not stored.
///
/// # Errors
///
/// A [`CookedError`] naming why the bytes are not a model this version
/// of the crate wrote: wrong magic or version, a length that disagrees
/// with the header, a checksum mismatch, a field holding a value its
/// type does not have, a float that is not finite, or tables that do not
/// make a consistent scene.
pub fn read(bytes: &[u8]) -> Result<Scene, CookedError> {
    if !looks_like(bytes) {
        return Err(CookedError::NotCooked);
    }
    let header = bytes.get(..HEADER_LEN).ok_or(CookedError::Length {
        needs: HEADER_LEN as u64,
        available: bytes.len() as u64,
    })?;
    let word = |at: usize| {
        let mut raw = [0_u8; 4];
        raw.copy_from_slice(&header[at..at + 4]);
        u32::from_le_bytes(raw)
    };
    let version = word(8);
    if version != VERSION {
        return Err(CookedError::Version { found: version });
    }
    let length = u64::from(word(12)) | (u64::from(word(16)) << 32);
    let payload = &bytes[HEADER_LEN..];
    if length != payload.len() as u64 {
        return Err(CookedError::Length {
            needs: length.saturating_add(HEADER_LEN as u64),
            available: bytes.len() as u64,
        });
    }
    let stored = word(20);
    let computed = crc32(payload);
    if stored != computed {
        return Err(CookedError::Checksum { stored, computed });
    }

    let mut reader = Reader {
        bytes: payload,
        at: 0,
    };
    let scene = reader.scene()?;
    if reader.remaining() != 0 {
        return Err(CookedError::Malformed {
            what: "bytes after the last table",
        });
    }
    // Every float was tested as it was decoded, so this checks the rest.
    scene.validate_decoded().map_err(CookedError::Scene)?;
    Ok(scene)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checksum_is_the_standard_one() {
        assert_eq!(crc32(b""), 0);
        assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
        // Long enough to go through the eight-byte path and the tail,
        // against the one-byte definition.
        let bytes: Vec<u8> = (0..1000_u32).map(|i| (i * 31 % 251) as u8).collect();
        for length in [7, 8, 9, 64, 999, 1000] {
            let mut slow = u32::MAX;
            for &byte in &bytes[..length] {
                slow = CRC_TABLES[0][((slow ^ u32::from(byte)) & 0xFF) as usize] ^ (slow >> 8);
            }
            assert_eq!(crc32(&bytes[..length]), !slow, "length {length}");
        }
    }

    #[test]
    fn an_empty_scene_round_trips_and_a_wrong_version_is_named() {
        let cooked = write(&Scene::default());
        assert_eq!(read(&cooked), Ok(Scene::default()));
        let mut newer = cooked.clone();
        newer[8] = 9;
        assert_eq!(read(&newer), Err(CookedError::Version { found: 9 }));
        assert_eq!(read(b"not a model"), Err(CookedError::NotCooked));
    }
}
