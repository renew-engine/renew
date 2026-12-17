//! An imported model as plain data: meshes, materials, a node hierarchy,
//! skins and animation clips.
//!
//! This is what an importer produces and what a cooked model file holds.
//! Nothing here borrows from the file it came from and nothing here is a
//! GPU object: every cross reference is a `u32` index into one of the
//! tables on [`Scene`], so the whole value can be cloned, compared,
//! written to disk and handed between crates that know nothing of each
//! other.
//!
//! Conventions are the engine's: right-handed, `+Y` up, metres, seconds,
//! quaternions as `[x, y, z, w]`, column-major matrices, linear colours,
//! and texture coordinates whose origin is the image's top left.

use std::collections::BTreeMap;

use renew_math::{Mat4, Quat, Vec3};

use crate::data::{MeshData, MeshDataError, Submesh};
use crate::ops::Normals;
use crate::pbr::Alpha;

/// A whole imported model.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Scene {
    /// One mesh per mesh in the file; each triangle primitive is one
    /// [`Submesh`], in file order.
    pub meshes: Vec<MeshData>,
    /// What a mesh carries beyond its triangles; parallel to `meshes`.
    pub mesh_info: Vec<MeshInfo>,
    /// Every material. [`Submesh::material`] indexes this table.
    pub materials: Vec<Material>,
    /// The material appended for primitives that name none, if any did.
    pub default_material: Option<u32>,
    /// Image and sampler pairs, which is what a material slot names.
    pub textures: Vec<Texture>,
    /// How textures are filtered and wrapped.
    pub samplers: Vec<Sampler>,
    /// Encoded image files, as the model carried them.
    pub images: Vec<Image>,
    /// Every node, in file order. A child may come before its parent.
    pub nodes: Vec<Node>,
    /// Root nodes of the scene to show by default.
    pub roots: Vec<u32>,
    /// Every scene the file defines.
    pub scenes: Vec<SceneRoots>,
    /// Skeleton bindings.
    pub skins: Vec<Skin>,
    /// Animation clips.
    pub clips: Vec<Clip>,
    /// Cameras a node may carry.
    pub cameras: Vec<Camera>,
    /// Punctual lights a node may carry.
    pub lights: Vec<Light>,
    /// What the importer met and did not turn into data.
    pub report: Report,
}

/// What a mesh carries beyond its triangle streams.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshInfo {
    /// The mesh's name in the file.
    pub name: Option<String>,
    /// The raw JSON text of the mesh's `extras`, verbatim.
    pub extras: Option<String>,
    /// Morph targets: per-vertex deltas added to the base streams.
    pub morph_targets: Vec<MorphTarget>,
    /// The default weight of each morph target.
    pub morph_weights: Vec<f32>,
    /// Morph target names, when the file gave them; else empty.
    pub morph_names: Vec<String>,
    /// Line primitives of the mesh, as line lists.
    pub lines: Vec<LineSet>,
    /// Point primitives of the mesh.
    pub points: Vec<PointSet>,
}

/// One morph target: deltas for the vertices of its mesh.
///
/// Each stream is empty, meaning the target leaves that attribute alone,
/// or exactly as long as the mesh has vertices.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MorphTarget {
    /// Position deltas, in metres.
    pub positions: Vec<[f32; 3]>,
    /// Normal deltas.
    pub normals: Vec<[f32; 3]>,
    /// Tangent deltas (the handedness does not morph).
    pub tangents: Vec<[f32; 3]>,
}

/// Line segments: two indices into `positions` per segment.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct LineSet {
    /// Vertex positions.
    pub positions: Vec<[f32; 3]>,
    /// Linear RGBA vertex colours; empty or as long as `positions`.
    pub colors: Vec<[f32; 4]>,
    /// Segment list: a pair of indices per segment.
    pub indices: Vec<u32>,
    /// Which material the lines are drawn with.
    pub material: u32,
}

/// A cloud of points.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PointSet {
    /// Point positions.
    pub positions: Vec<[f32; 3]>,
    /// Linear RGBA point colours; empty or as long as `positions`.
    pub colors: Vec<[f32; 4]>,
    /// Which material the points are drawn with.
    pub material: u32,
}

/// One node of the hierarchy.
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    /// The node's name in the file.
    pub name: Option<String>,
    /// The node this one hangs from, or `None` for a root.
    pub parent: Option<u32>,
    /// The nodes that hang from this one.
    pub children: Vec<u32>,
    /// Local translation, in metres.
    pub translation: [f32; 3],
    /// Local rotation, a unit quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    /// Local scale.
    pub scale: [f32; 3],
    /// The mesh drawn at this node.
    pub mesh: Option<u32>,
    /// The skin that deforms that mesh.
    pub skin: Option<u32>,
    /// The camera placed at this node; it looks down the node's `-Z`.
    pub camera: Option<u32>,
    /// The light placed at this node; it shines down the node's `-Z`.
    pub light: Option<u32>,
    /// Morph weights for this instance; empty means the mesh's own.
    pub weights: Vec<f32>,
    /// The raw JSON text of the node's `extras`, verbatim.
    pub extras: Option<String>,
}

impl Default for Node {
    fn default() -> Self {
        Self {
            name: None,
            parent: None,
            children: Vec::new(),
            translation: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            mesh: None,
            skin: None,
            camera: None,
            light: None,
            weights: Vec::new(),
            extras: None,
        }
    }
}

impl Node {
    /// The node's local matrix: translation, then rotation, then scale
    /// applied to a point in that reverse order.
    #[must_use]
    pub fn local_matrix(&self) -> Mat4 {
        trs(self.translation, self.rotation, self.scale)
    }
}

/// Compose a matrix from translation, rotation and scale.
pub(crate) fn trs(t: [f32; 3], r: [f32; 4], s: [f32; 3]) -> Mat4 {
    Mat4::from_translation(Vec3::new(t[0], t[1], t[2]))
        * Mat4::from_quat(Quat::new(r[0], r[1], r[2], r[3]))
        * Mat4::from_scale(Vec3::new(s[0], s[1], s[2]))
}

/// The root nodes of one scene in the file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SceneRoots {
    /// The scene's name in the file.
    pub name: Option<String>,
    /// Its root nodes.
    pub nodes: Vec<u32>,
}

/// A skeleton binding: which nodes are joints and where they were bound.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Skin {
    /// The skin's name in the file.
    pub name: Option<String>,
    /// Joint nodes. [`MeshData::joints`] values index this list.
    pub joints: Vec<u32>,
    /// One inverse bind matrix per joint, mesh space to joint space.
    pub inverse_bind: Vec<Mat4>,
    /// The node the file names as the skeleton's root, if it names one.
    pub skeleton: Option<u32>,
}

/// What a track animates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Property {
    /// A node's translation: three floats per key.
    #[default]
    Translation,
    /// A node's rotation: a quaternion `[x, y, z, w]` per key.
    Rotation,
    /// A node's scale: three floats per key.
    Scale,
    /// A node's morph weights: one float per morph target per key.
    Weights,
}

/// How a track moves between its keys.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Interpolation {
    /// Hold each key's value until the next key.
    Step,
    /// Blend linearly (rotations spherically) between neighbours.
    #[default]
    Linear,
    /// Cubic Hermite spline with stored tangents.
    CubicSpline,
}

/// One animated property of one node, as raw floats.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    /// The node the track drives.
    pub node: u32,
    /// Which of the node's properties it drives.
    pub property: Property,
    /// How values between keys are found.
    pub interpolation: Interpolation,
    /// Floats per key value: 3, 4, 3, or the morph target count.
    pub width: u32,
    /// Key times in seconds, strictly increasing.
    pub times: Vec<f32>,
    /// Key values. `times.len() * width` floats, or three times that for
    /// a cubic spline: in-tangent, value, out-tangent per key.
    pub values: Vec<f32>,
}

impl Track {
    /// How many floats one key occupies in `values`.
    #[must_use]
    pub fn key_stride(&self) -> usize {
        let width = self.width as usize;
        if self.interpolation == Interpolation::CubicSpline {
            width * 3
        } else {
            width
        }
    }

    /// The stored value of key `key`, without its tangents.
    #[must_use]
    pub fn key_value(&self, key: usize) -> Option<&[f32]> {
        let width = self.width as usize;
        let skip = if self.interpolation == Interpolation::CubicSpline {
            width
        } else {
            0
        };
        let start = key.checked_mul(self.key_stride())?.checked_add(skip)?;
        self.values.get(start..start.checked_add(width)?)
    }

    /// Evaluates the track at `time` seconds into `out[..width]`.
    ///
    /// Times outside the keyed range clamp to the first or last key.
    /// Rotations are blended on the shortest arc and come back unit
    /// length. `out` is left alone when the track is empty or `out` is
    /// shorter than `width`.
    pub fn sample(&self, time: f32, out: &mut [f32]) {
        let width = self.width as usize;
        let keys = self.times.len();
        let Some(out) = out.get_mut(..width) else {
            return;
        };
        let (Some(&first_time), Some(&last_time)) = (self.times.first(), self.times.last()) else {
            return;
        };
        if width == 0 {
            return;
        }
        let held = if keys == 1 || time <= first_time || time.is_nan() {
            Some(0)
        } else if time >= last_time {
            Some(keys - 1)
        } else {
            None
        };
        let before = held.unwrap_or_else(|| {
            self.times
                .partition_point(|&key| key <= time)
                .saturating_sub(1)
        });
        let Some(from) = self.key_value(before) else {
            return;
        };
        if held.is_some() || self.interpolation == Interpolation::Step {
            out.copy_from_slice(from);
            return;
        }
        let (Some(to), Some(&t0), Some(&t1)) = (
            self.key_value(before + 1),
            self.times.get(before),
            self.times.get(before + 1),
        ) else {
            out.copy_from_slice(from);
            return;
        };
        let span = t1 - t0;
        let u = if span > 0.0 { (time - t0) / span } else { 0.0 };
        let rotation = self.property == Property::Rotation && width == 4;

        if self.interpolation == Interpolation::CubicSpline {
            let stride = self.key_stride();
            let out_tangent = self
                .values
                .get(before * stride + 2 * width..before * stride + 3 * width);
            let in_tangent = self
                .values
                .get((before + 1) * stride..(before + 1) * stride + width);
            let (Some(out_tangent), Some(in_tangent)) = (out_tangent, in_tangent) else {
                out.copy_from_slice(from);
                return;
            };
            let u2 = u * u;
            let u3 = u2 * u;
            let h00 = 2.0 * u3 - 3.0 * u2 + 1.0;
            let h10 = (u3 - 2.0 * u2 + u) * span;
            let h01 = -2.0 * u3 + 3.0 * u2;
            let h11 = (u3 - u2) * span;
            for (index, slot) in out.iter_mut().enumerate() {
                *slot = h00 * from[index]
                    + h10 * out_tangent[index]
                    + h01 * to[index]
                    + h11 * in_tangent[index];
            }
            if rotation {
                normalize4(out);
            }
        } else if rotation {
            let a = [from[0], from[1], from[2], from[3]];
            let b = [to[0], to[1], to[2], to[3]];
            out.copy_from_slice(&slerp(a, b, u));
        } else {
            for (index, slot) in out.iter_mut().enumerate() {
                *slot = from[index] + (to[index] - from[index]) * u;
            }
        }
    }
}

/// Scales a four-float slice to unit length; identity if it has none.
fn normalize4(q: &mut [f32]) {
    let length = q.iter().map(|v| v * v).sum::<f32>().sqrt();
    if length > 0.0 && length.is_finite() {
        for value in q.iter_mut() {
            *value /= length;
        }
    } else if let [x, y, z, w] = q {
        (*x, *y, *z, *w) = (0.0, 0.0, 0.0, 1.0);
    }
}

/// Spherical interpolation between two unit quaternions, shortest arc.
pub(crate) fn slerp(a: [f32; 4], mut b: [f32; 4], t: f32) -> [f32; 4] {
    let mut cosine = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    if cosine < 0.0 {
        cosine = -cosine;
        b = [-b[0], -b[1], -b[2], -b[3]];
    }
    let (wa, wb) = if cosine > 0.9995 {
        (1.0 - t, t)
    } else {
        let angle = cosine.clamp(-1.0, 1.0).acos();
        let sine = angle.sin();
        (((1.0 - t) * angle).sin() / sine, (t * angle).sin() / sine)
    };
    let mut out = [
        a[0] * wa + b[0] * wb,
        a[1] * wa + b[1] * wb,
        a[2] * wa + b[2] * wb,
        a[3] * wa + b[3] * wb,
    ];
    normalize4(&mut out);
    out
}

/// A named set of tracks that play together.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Clip {
    /// The clip's name in the file.
    pub name: Option<String>,
    /// Length in seconds: the latest key of any track.
    pub duration: f32,
    /// The clip's tracks.
    pub tracks: Vec<Track>,
}

impl Clip {
    /// Poses a node table at `time` seconds: every track writes the
    /// value it holds then into the node it drives. Nodes no track
    /// drives are left as they are.
    ///
    /// `nodes` is usually a copy of [`Scene::nodes`]; pass the posed
    /// table to [`world_matrices`] and then [`Scene::skin_matrices`] to
    /// get a frame's joint palette. A track naming a node the table does
    /// not have is skipped.
    pub fn apply(&self, time: f32, nodes: &mut [Node]) {
        for track in &self.tracks {
            let Some(node) = nodes.get_mut(track.node as usize) else {
                continue;
            };
            match track.property {
                Property::Translation => track.sample(time, &mut node.translation),
                Property::Rotation => track.sample(time, &mut node.rotation),
                Property::Scale => track.sample(time, &mut node.scale),
                Property::Weights => {
                    let width = track.width as usize;
                    // A width the track's own values cannot fill is not
                    // one to allocate for.
                    if width <= track.values.len() {
                        node.weights.resize(width, 0.0);
                        track.sample(time, &mut node.weights);
                    }
                }
            }
        }
    }
}

/// [`world_matrices`] into a buffer the caller keeps, walking the nodes
/// in an order worked out once: the per-frame form, which allocates
/// nothing once `out` has grown to the table's size.
///
/// `order` must list parents before their children, which is what
/// [`Scene::parents_first`] returns. `out` is cleared first and ends
/// indexed like `nodes`.
pub fn world_matrices_into(nodes: &[Node], order: &[u32], out: &mut Vec<Mat4>) {
    out.clear();
    out.extend(nodes.iter().map(Node::local_matrix));
    for &index in order {
        let at = index as usize;
        let parent = nodes
            .get(at)
            .and_then(|node| node.parent)
            .and_then(|parent| out.get(parent as usize).copied());
        if let (Some(parent), Some(world)) = (parent, out.get_mut(at)) {
            *world = parent * *world;
        }
    }
}

/// The world matrix of every node of a table: its ancestors' local
/// matrices applied above its own. Indexed like the table.
///
/// A node whose links are broken (which [`Scene::validate`] refuses)
/// keeps its local matrix rather than stopping the walk.
#[must_use]
pub fn world_matrices(nodes: &[Node]) -> Vec<Mat4> {
    let mut world: Vec<Mat4> = nodes.iter().map(Node::local_matrix).collect();
    let mut done = vec![false; nodes.len()];
    let mut stack: Vec<u32> = Vec::new();
    for (index, node) in nodes.iter().enumerate() {
        if node.parent.is_none() {
            done[index] = true;
            stack.extend(node.children.iter().rev());
            while let Some(next) = stack.pop() {
                let at = next as usize;
                let Some(child) = nodes.get(at) else {
                    continue;
                };
                if done[at] {
                    continue;
                }
                done[at] = true;
                if let Some(parent) = child.parent.and_then(|p| world.get(p as usize).copied()) {
                    world[at] = parent * world[at];
                }
                stack.extend(child.children.iter().rev());
            }
        }
    }
    world
}

/// A texture reference in a material slot.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct TextureSlot {
    /// Index into [`Scene::textures`].
    pub texture: u32,
    /// Which texture coordinate set samples it: 0 for `uv0`, 1 for `uv1`.
    pub uv_set: u32,
    /// A transform applied to the coordinates before sampling.
    pub transform: Option<TextureTransform>,
}

/// An offset, rotation and scale applied to texture coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextureTransform {
    /// Added after rotation and scale.
    pub offset: [f32; 2],
    /// Counter-clockwise rotation about the origin, in radians.
    pub rotation: f32,
    /// Applied first.
    pub scale: [f32; 2],
}

impl Default for TextureTransform {
    fn default() -> Self {
        Self {
            offset: [0.0; 2],
            rotation: 0.0,
            scale: [1.0; 2],
        }
    }
}

impl TextureTransform {
    /// Transforms one coordinate: scale, then rotate, then offset.
    #[must_use]
    pub fn apply(&self, uv: [f32; 2]) -> [f32; 2] {
        let (sine, cosine) = self.rotation.sin_cos();
        let x = uv[0] * self.scale[0];
        let y = uv[1] * self.scale[1];
        [
            cosine * x + sine * y + self.offset[0],
            -sine * x + cosine * y + self.offset[1],
        ]
    }

    /// The transform as the rows of a 2×3 matrix `[[a, b, tx], [c, d, ty]]`.
    #[must_use]
    pub fn rows(&self) -> [[f32; 3]; 2] {
        let (sine, cosine) = self.rotation.sin_cos();
        [
            [cosine * self.scale[0], sine * self.scale[1], self.offset[0]],
            [
                -sine * self.scale[0],
                cosine * self.scale[1],
                self.offset[1],
            ],
        ]
    }
}

/// A surface description in the metallic-roughness model.
#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    /// The material's name in the file.
    pub name: Option<String>,
    /// Linear RGBA base colour; multiplies the base colour texture.
    pub base_color: [f32; 4],
    /// Metalness, 0 to 1; multiplies the texture's blue channel.
    pub metallic: f32,
    /// Roughness, 0 to 1; multiplies the texture's green channel.
    pub roughness: f32,
    /// Linear RGB emitted colour; multiplies the emissive texture.
    pub emissive: [f32; 3],
    /// A multiplier on the emitted colour, for values past one.
    pub emissive_strength: f32,
    /// How much light passes through the surface, 0 to 1; glass is near
    /// one (`KHR_materials_transmission`).
    pub transmission: f32,
    /// Index of refraction; 1.5 unless the file says (`KHR_materials_ior`).
    pub ior: f32,
    /// Strength of a clear coating over the surface, 0 to 1
    /// (`KHR_materials_clearcoat`).
    pub clearcoat: f32,
    /// Roughness of that coating, 0 to 1.
    pub clearcoat_roughness: f32,
    /// Strength of a non-metal's specular reflection, 0 to 1
    /// (`KHR_materials_specular`).
    pub specular: f32,
    /// Linear RGB tint of that reflection.
    pub specular_color: [f32; 3],
    /// How the alpha channel is used.
    pub alpha: Alpha,
    /// Whether back faces are drawn too.
    pub double_sided: bool,
    /// Whether the surface ignores lighting and shows its base colour.
    pub unlit: bool,
    /// Base colour texture (sRGB, alpha is coverage).
    pub base_color_texture: Option<TextureSlot>,
    /// Roughness in green, metalness in blue (linear).
    pub metallic_roughness_texture: Option<TextureSlot>,
    /// Tangent-space normal map (linear).
    pub normal_texture: Option<TextureSlot>,
    /// Scales the normal map's X and Y.
    pub normal_scale: f32,
    /// Ambient occlusion in red (linear).
    pub occlusion_texture: Option<TextureSlot>,
    /// How strongly occlusion is applied, 0 to 1.
    pub occlusion_strength: f32,
    /// Emitted colour texture (sRGB).
    pub emissive_texture: Option<TextureSlot>,
    /// The raw JSON text of the material's `extras`, verbatim.
    pub extras: Option<String>,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            name: None,
            base_color: [1.0; 4],
            metallic: 1.0,
            roughness: 1.0,
            emissive: [0.0; 3],
            emissive_strength: 1.0,
            transmission: 0.0,
            ior: 1.5,
            clearcoat: 0.0,
            clearcoat_roughness: 0.0,
            specular: 1.0,
            specular_color: [1.0; 3],
            alpha: Alpha::Opaque,
            double_sided: false,
            unlit: false,
            base_color_texture: None,
            metallic_roughness_texture: None,
            normal_texture: None,
            normal_scale: 1.0,
            occlusion_texture: None,
            occlusion_strength: 1.0,
            emissive_texture: None,
            extras: None,
        }
    }
}

impl Material {
    /// Every texture slot the material fills, in a fixed order.
    #[must_use]
    pub fn slots(&self) -> [Option<TextureSlot>; 5] {
        [
            self.base_color_texture,
            self.metallic_roughness_texture,
            self.normal_texture,
            self.occlusion_texture,
            self.emissive_texture,
        ]
    }
}

/// An image paired with the sampler that reads it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Texture {
    /// The texture's name in the file.
    pub name: Option<String>,
    /// Index into [`Scene::images`]; `None` when the file names none.
    pub image: Option<u32>,
    /// A second image showing the same picture in a plainer encoding
    /// (PNG or JPEG), for when `image` is in one that cannot be decoded.
    /// `None` when the file gives only one.
    pub fallback_image: Option<u32>,
    /// Index into [`Scene::samplers`]; `None` means repeat and linear.
    pub sampler: Option<u32>,
}

/// Magnification and minification filter.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Filter {
    /// Take the nearest texel.
    Nearest,
    /// Blend the four nearest texels.
    #[default]
    Linear,
}

/// How mip levels are chosen when a texture is minified.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MipFilter {
    /// Do not use mip levels.
    None,
    /// Use the nearest level.
    Nearest,
    /// Blend the two nearest levels.
    #[default]
    Linear,
}

/// What happens to coordinates outside zero to one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Wrap {
    /// Tile the image.
    #[default]
    Repeat,
    /// Tile the image, mirroring every other tile.
    MirroredRepeat,
    /// Stretch the edge texel.
    ClampToEdge,
}

/// How a texture is filtered and wrapped.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Sampler {
    /// Filter when a texel covers more than a pixel.
    pub mag: Filter,
    /// Filter when a texel covers less than a pixel.
    pub min: Filter,
    /// Mip level selection.
    pub mip: MipFilter,
    /// Wrapping along U.
    pub wrap_u: Wrap,
    /// Wrapping along V.
    pub wrap_v: Wrap,
}

/// An encoded image file carried by the model.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Image {
    /// The image's name in the file.
    pub name: Option<String>,
    /// Its media type, such as `image/png`: stated by the file, or
    /// recognised from the bytes when the file does not say.
    pub media_type: Option<String>,
    /// The URI of an image kept outside the model file.
    pub uri: Option<String>,
    /// The encoded bytes; empty when they were not kept or not found.
    pub bytes: Vec<u8>,
}

/// A camera's projection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Projection {
    /// A perspective projection.
    Perspective {
        /// Vertical field of view, in radians.
        yfov: f32,
        /// Width over height; `None` means the viewport's.
        aspect: Option<f32>,
        /// Distance to the near plane, in metres.
        znear: f32,
        /// Distance to the far plane; `None` means infinite.
        zfar: Option<f32>,
    },
    /// An orthographic projection.
    Orthographic {
        /// Half the view's width, in metres.
        xmag: f32,
        /// Half the view's height, in metres.
        ymag: f32,
        /// Distance to the near plane, in metres.
        znear: f32,
        /// Distance to the far plane, in metres.
        zfar: f32,
    },
}

/// A camera a node may carry.
#[derive(Clone, Debug, PartialEq)]
pub struct Camera {
    /// The camera's name in the file.
    pub name: Option<String>,
    /// How it projects.
    pub projection: Projection,
}

/// The shape of a punctual light.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum LightKind {
    /// Parallel rays along the node's `-Z`; intensity in lux.
    Directional,
    /// Light in every direction from a point; intensity in candela.
    #[default]
    Point,
    /// A cone along the node's `-Z`; intensity in candela.
    Spot {
        /// Angle from the axis where falloff begins, in radians.
        inner_cone: f32,
        /// Angle from the axis where light ends, in radians.
        outer_cone: f32,
    },
}

/// A punctual light a node may carry.
#[derive(Clone, Debug, PartialEq)]
pub struct Light {
    /// The light's name in the file.
    pub name: Option<String>,
    /// Linear RGB colour.
    pub color: [f32; 3],
    /// Brightness, in the unit its kind states.
    pub intensity: f32,
    /// Distance past which the light contributes nothing, in metres.
    pub range: Option<f32>,
    /// What shape of light it is.
    pub kind: LightKind,
}

impl Default for Light {
    fn default() -> Self {
        Self {
            name: None,
            color: [1.0; 3],
            intensity: 1.0,
            range: None,
            kind: LightKind::Point,
        }
    }
}

/// What an importer met and did not turn into data.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Extensions the file uses that the importer does not implement.
    pub unsupported_extensions: Vec<String>,
    /// URIs of external images the resolver could not supply.
    pub missing_images: Vec<String>,
    /// Anything else worth telling whoever ran the import. Each distinct
    /// note appears once.
    pub notes: Vec<String>,
    /// The most bytes of imported data the import held at one moment,
    /// as counted against its limit: what to set the limit above.
    pub peak_bytes: usize,
}

/// Why a [`Scene`] is not usable as it stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SceneError {
    /// A mesh breaks one of [`MeshData`]'s own rules.
    Mesh {
        /// Which mesh.
        mesh: usize,
        /// The rule it breaks.
        error: MeshDataError,
    },
    /// A reference names a row its table does not have.
    Index {
        /// The table the reference points into.
        table: &'static str,
        /// The offending value.
        index: u32,
        /// How many rows the table has.
        count: usize,
    },
    /// Two things that must agree in length do not.
    Shape {
        /// What disagrees.
        what: &'static str,
        /// Which row of its table.
        index: usize,
    },
    /// A node's parent and child links disagree, or form a loop.
    Hierarchy {
        /// The node at fault.
        node: usize,
    },
    /// A number that must be finite is not.
    NotFinite {
        /// Where it was found.
        what: &'static str,
    },
    /// An `extras` text is not a JSON value.
    NotJson {
        /// The kind of row that carries it.
        what: &'static str,
        /// Which row of its table.
        index: usize,
    },
    /// An operation would build more than the limit it was given.
    TooLarge {
        /// How many bytes it would hold.
        needed: u64,
        /// The limit it was given.
        limit: u64,
    },
}

impl core::fmt::Display for SceneError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Mesh { mesh, error } => write!(f, "mesh {mesh}: {error}"),
            Self::Index {
                table,
                index,
                count,
            } => write!(f, "`{table}[{index}]` of a table holding {count}"),
            Self::Shape { what, index } => {
                write!(f, "{what} {index} has streams whose lengths disagree")
            }
            Self::Hierarchy { node } => write!(
                f,
                "node {node} has parent and child links that disagree or loop"
            ),
            Self::NotFinite { what } => write!(f, "{what} holds a number that is not finite"),
            Self::NotJson { what, index } => {
                write!(f, "the extras of {what} {index} are not a JSON value")
            }
            Self::TooLarge { needed, limit } => write!(
                f,
                "the result would hold {needed} bytes, past the limit of {limit} it was given"
            ),
        }
    }
}

impl std::error::Error for SceneError {}

/// Checks one reference against the table it points into.
fn check(table: &'static str, index: u32, count: usize) -> Result<(), SceneError> {
    if (index as usize) < count {
        Ok(())
    } else {
        Err(SceneError::Index {
            table,
            index,
            count,
        })
    }
}

/// Checks an optional reference.
fn check_some(table: &'static str, index: Option<u32>, count: usize) -> Result<(), SceneError> {
    index.map_or(Ok(()), |index| check(table, index, count))
}

/// An `extras` text, when there is one, must be a JSON value: it is
/// written into documents verbatim.
fn check_extras(
    what: &'static str,
    index: usize,
    extras: Option<&String>,
) -> Result<(), SceneError> {
    match extras {
        Some(text) if renew_json::Json::parse(text.as_bytes()).is_err() => {
            Err(SceneError::NotJson { what, index })
        }
        _ => Ok(()),
    }
}

/// Whether every float of every row is finite.
fn rows_finite<const N: usize>(rows: &[[f32; N]]) -> bool {
    rows.iter().all(|row| all_finite(row))
}

/// A box as its lowest and highest corner.
type Box3 = ([f32; 3], [f32; 3]);

fn all_finite(values: &[f32]) -> bool {
    values.iter().all(|value| value.is_finite())
}

impl Scene {
    /// A scene holding one mesh on one root node, with a default
    /// material for each material slot the mesh's submeshes name (at
    /// most 65,536 of them).
    ///
    /// The shortest way from a mesh built in code to anything that takes
    /// a scene: the exporter, the cooked writer, a preview.
    #[must_use]
    pub fn from_mesh(mesh: MeshData) -> Self {
        let slots = mesh
            .runs_iter()
            .map(|run| run.material as usize + 1)
            .max()
            .unwrap_or(1)
            .min(usize::from(u16::MAX) + 1);
        Self {
            meshes: vec![mesh],
            mesh_info: vec![MeshInfo::default()],
            materials: vec![Material::default(); slots],
            nodes: vec![Node {
                mesh: Some(0),
                ..Node::default()
            }],
            roots: vec![0],
            scenes: vec![SceneRoots {
                name: None,
                nodes: vec![0],
            }],
            ..Self::default()
        }
    }

    /// How many bytes of heap the scene owns: every vertex stream, index
    /// list, morph target, line and point set, track, image, name and
    /// `extras` text, and every table, each at the capacity it was
    /// allocated with rather than the length it uses. The report is not
    /// counted, nor what the allocator adds to each block.
    ///
    /// This is the quantity an import's limit is set against, so it is
    /// the number to look at when deciding what limit an asset needs.
    #[must_use]
    pub fn held_bytes(&self) -> usize {
        use core::mem::size_of;
        fn table<T>(rows: &Vec<T>) -> usize {
            rows.capacity() * size_of::<T>()
        }
        let text = |value: &Option<String>| value.as_ref().map_or(0, String::capacity);
        let mesh = |mesh: &MeshData| {
            table(&mesh.positions)
                + table(&mesh.normals)
                + table(&mesh.tangents)
                + table(&mesh.uv0)
                + table(&mesh.uv1)
                + table(&mesh.colors)
                + table(&mesh.joints)
                + table(&mesh.weights)
                + table(&mesh.indices)
                + table(&mesh.submeshes)
        };
        let info = |info: &MeshInfo| {
            text(&info.name)
                + text(&info.extras)
                + table(&info.morph_targets)
                + info
                    .morph_targets
                    .iter()
                    .map(|t| table(&t.positions) + table(&t.normals) + table(&t.tangents))
                    .sum::<usize>()
                + table(&info.morph_weights)
                + table(&info.morph_names)
                + info.morph_names.iter().map(String::capacity).sum::<usize>()
                + table(&info.lines)
                + info
                    .lines
                    .iter()
                    .map(|l| table(&l.positions) + table(&l.colors) + table(&l.indices))
                    .sum::<usize>()
                + table(&info.points)
                + info
                    .points
                    .iter()
                    .map(|p| table(&p.positions) + table(&p.colors))
                    .sum::<usize>()
        };
        table(&self.meshes)
            + self.meshes.iter().map(mesh).sum::<usize>()
            + table(&self.mesh_info)
            + self.mesh_info.iter().map(info).sum::<usize>()
            + table(&self.materials)
            + self
                .materials
                .iter()
                .map(|m| text(&m.name) + text(&m.extras))
                .sum::<usize>()
            + table(&self.textures)
            + self.textures.iter().map(|t| text(&t.name)).sum::<usize>()
            + table(&self.samplers)
            + table(&self.images)
            + self
                .images
                .iter()
                .map(|i| i.bytes.capacity() + text(&i.name) + text(&i.media_type) + text(&i.uri))
                .sum::<usize>()
            + table(&self.nodes)
            + self
                .nodes
                .iter()
                .map(|n| table(&n.children) + table(&n.weights) + text(&n.name) + text(&n.extras))
                .sum::<usize>()
            + table(&self.roots)
            + table(&self.scenes)
            + self
                .scenes
                .iter()
                .map(|s| table(&s.nodes) + text(&s.name))
                .sum::<usize>()
            + table(&self.skins)
            + self
                .skins
                .iter()
                .map(|s| table(&s.joints) + table(&s.inverse_bind) + text(&s.name))
                .sum::<usize>()
            + table(&self.clips)
            + self
                .clips
                .iter()
                .map(|c| {
                    text(&c.name)
                        + table(&c.tracks)
                        + c.tracks
                            .iter()
                            .map(|t| table(&t.times) + table(&t.values))
                            .sum::<usize>()
                })
                .sum::<usize>()
            + table(&self.cameras)
            + self.cameras.iter().map(|c| text(&c.name)).sum::<usize>()
            + table(&self.lights)
            + self.lights.iter().map(|l| text(&l.name)).sum::<usize>()
    }

    /// Checks every rule the tables state: every index in range, every
    /// parallel array the right length, the hierarchy a forest whose
    /// roots are roots, every mesh valid, every `extras` text JSON and
    /// every number finite.
    ///
    /// The cost is proportional to the size of the scene, however its
    /// nodes are arranged. A scene that passes can be indexed, walked and
    /// written out without further checks.
    ///
    /// # Errors
    ///
    /// The first rule the scene breaks.
    pub fn validate(&self) -> Result<(), SceneError> {
        self.check(true)
    }

    /// The same check for a scene whose every float was tested as it was
    /// decoded, which skips testing them a second time.
    pub(crate) fn validate_decoded(&self) -> Result<(), SceneError> {
        self.check(false)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one block for each table of the scene, in the order the scene lists them"
    )]
    fn check(&self, floats: bool) -> Result<(), SceneError> {
        if self.mesh_info.len() != self.meshes.len() {
            return Err(SceneError::Shape {
                what: "mesh info table",
                index: self.mesh_info.len(),
            });
        }
        check_some("materials", self.default_material, self.materials.len())?;
        for (index, (mesh, info)) in self.meshes.iter().zip(&self.mesh_info).enumerate() {
            self.validate_mesh(index, mesh, info, floats)?;
        }
        for (index, material) in self.materials.iter().enumerate() {
            for slot in material.slots().into_iter().flatten() {
                check("textures", slot.texture, self.textures.len())?;
                if slot.uv_set > 1 {
                    return Err(SceneError::Index {
                        table: "texture coordinate sets",
                        index: slot.uv_set,
                        count: 2,
                    });
                }
                let transform = slot.transform.unwrap_or_default();
                if floats
                    && !(all_finite(&transform.offset)
                        && all_finite(&transform.scale)
                        && transform.rotation.is_finite())
                {
                    return Err(SceneError::NotFinite {
                        what: "a texture transform",
                    });
                }
            }
            let cutoff = match material.alpha {
                Alpha::Mask { cutoff } => cutoff,
                Alpha::Opaque | Alpha::Blend => 0.0,
            };
            let numbers = [
                material.metallic,
                material.roughness,
                material.emissive_strength,
                material.transmission,
                material.ior,
                material.clearcoat,
                material.clearcoat_roughness,
                material.specular,
                material.normal_scale,
                material.occlusion_strength,
                cutoff,
            ];
            if floats
                && !(all_finite(&numbers)
                    && all_finite(&material.base_color)
                    && all_finite(&material.emissive)
                    && all_finite(&material.specular_color))
            {
                return Err(SceneError::NotFinite { what: "a material" });
            }
            check_extras("material", index, material.extras.as_ref())?;
        }
        for texture in &self.textures {
            check_some("images", texture.image, self.images.len())?;
            check_some("images", texture.fallback_image, self.images.len())?;
            check_some("samplers", texture.sampler, self.samplers.len())?;
        }
        self.validate_nodes(floats)?;
        self.validate_bindings()?;
        // One table of marks serves every list of roots, so checking
        // many scenes over many nodes costs their sum, not their product.
        let mut listed = vec![0_usize; self.nodes.len()];
        self.validate_roots(&self.roots, 1, &mut listed)?;
        for (index, scene) in self.scenes.iter().enumerate() {
            self.validate_roots(&scene.nodes, index + 2, &mut listed)?;
        }
        for (index, skin) in self.skins.iter().enumerate() {
            if skin.inverse_bind.len() != skin.joints.len() {
                return Err(SceneError::Shape {
                    what: "skin",
                    index,
                });
            }
            check_some("nodes", skin.skeleton, self.nodes.len())?;
            for &joint in &skin.joints {
                check("nodes", joint, self.nodes.len())?;
            }
            let finite = skin.inverse_bind.iter().all(|matrix| {
                matrix
                    .cols
                    .iter()
                    .all(|column| all_finite(&column.to_array()))
            });
            if floats && !finite {
                return Err(SceneError::NotFinite {
                    what: "an inverse bind matrix",
                });
            }
        }
        for (index, clip) in self.clips.iter().enumerate() {
            for track in &clip.tracks {
                check("nodes", track.node, self.nodes.len())?;
                let expected = track.times.len().checked_mul(track.key_stride());
                let ordered = track.times.windows(2).all(|pair| pair[0] < pair[1]);
                let width_fits = match track.property {
                    Property::Translation | Property::Scale => track.width == 3,
                    Property::Rotation => track.width == 4,
                    // One weight for each morph target of the mesh the
                    // node draws.
                    Property::Weights => {
                        track.width != 0
                            && track.width as usize == self.morph_target_count(track.node)
                    }
                };
                if !width_fits || expected != Some(track.values.len()) || !ordered {
                    return Err(SceneError::Shape {
                        what: "animation clip",
                        index,
                    });
                }
                if !all_finite(&track.times) || (floats && !all_finite(&track.values)) {
                    return Err(SceneError::NotFinite {
                        what: "an animation track",
                    });
                }
            }
            if !clip.duration.is_finite() {
                return Err(SceneError::NotFinite {
                    what: "a clip duration",
                });
            }
        }
        for (index, camera) in self.cameras.iter().enumerate() {
            // The importer's rules for a perspective camera, so that
            // nothing this check passes is written out as a file the
            // importer refuses.
            if let Projection::Perspective {
                yfov,
                aspect,
                znear,
                zfar,
            } = camera.projection
            {
                let sized = yfov > 0.0 && znear > 0.0;
                let aspect_fits = aspect.is_none_or(|aspect| aspect > 0.0);
                let far_fits = zfar.is_none_or(|zfar| zfar > znear);
                if !(sized && aspect_fits && far_fits) {
                    return Err(SceneError::Shape {
                        what: "perspective camera",
                        index,
                    });
                }
            }
        }
        if floats {
            for camera in &self.cameras {
                let numbers = match camera.projection {
                    Projection::Perspective {
                        yfov,
                        aspect,
                        znear,
                        zfar,
                    } => [yfov, aspect.unwrap_or(1.0), znear, zfar.unwrap_or(1.0)],
                    Projection::Orthographic {
                        xmag,
                        ymag,
                        znear,
                        zfar,
                    } => [xmag, ymag, znear, zfar],
                };
                if !all_finite(&numbers) {
                    return Err(SceneError::NotFinite { what: "a camera" });
                }
            }
            for light in &self.lights {
                let (inner, outer) = match light.kind {
                    LightKind::Spot {
                        inner_cone,
                        outer_cone,
                    } => (inner_cone, outer_cone),
                    LightKind::Directional | LightKind::Point => (0.0, 0.0),
                };
                let numbers = [light.intensity, light.range.unwrap_or(0.0), inner, outer];
                if !(all_finite(&numbers) && all_finite(&light.color)) {
                    return Err(SceneError::NotFinite { what: "a light" });
                }
            }
        }
        Ok(())
    }

    /// How many morph targets the mesh a node draws has; zero for a node
    /// that draws none.
    fn morph_target_count(&self, node: u32) -> usize {
        self.nodes
            .get(node as usize)
            .and_then(|node| node.mesh)
            .and_then(|mesh| self.mesh_info.get(mesh as usize))
            .map_or(0, |info| info.morph_targets.len())
    }

    /// A list of roots names nodes that exist, have no parent, and are
    /// each listed once. `pass` marks this list in `listed`.
    fn validate_roots(
        &self,
        roots: &[u32],
        pass: usize,
        listed: &mut [usize],
    ) -> Result<(), SceneError> {
        for &root in roots {
            check("nodes", root, self.nodes.len())?;
            let at = root as usize;
            if self.nodes[at].parent.is_some() || core::mem::replace(&mut listed[at], pass) == pass
            {
                return Err(SceneError::Hierarchy { node: at });
            }
        }
        Ok(())
    }

    fn validate_mesh(
        &self,
        index: usize,
        mesh: &MeshData,
        info: &MeshInfo,
        floats: bool,
    ) -> Result<(), SceneError> {
        mesh.validate()
            .map_err(|error| SceneError::Mesh { mesh: index, error })?;
        for run in &mesh.submeshes {
            check("materials", run.material, self.materials.len())?;
        }
        check_extras("mesh", index, info.extras.as_ref())?;
        let vertices = mesh.positions.len();
        let fits = |len: usize| len == 0 || len == vertices;
        let shape = SceneError::Shape {
            what: "mesh",
            index,
        };
        for target in &info.morph_targets {
            if !fits(target.positions.len())
                || !fits(target.normals.len())
                || !fits(target.tangents.len())
            {
                return Err(shape);
            }
        }
        if info.morph_weights.len() != info.morph_targets.len()
            || !(info.morph_names.is_empty() || info.morph_names.len() == info.morph_targets.len())
        {
            return Err(shape);
        }
        for lines in &info.lines {
            check("materials", lines.material, self.materials.len())?;
            let count = lines.positions.len();
            if !(lines.colors.is_empty() || lines.colors.len() == count)
                || lines.indices.len() % 2 != 0
                || lines.indices.iter().any(|&at| at as usize >= count)
            {
                return Err(shape);
            }
        }
        for points in &info.points {
            check("materials", points.material, self.materials.len())?;
            if !(points.colors.is_empty() || points.colors.len() == points.positions.len()) {
                return Err(shape);
            }
        }
        if !floats {
            return Ok(());
        }
        let streams = rows_finite(&mesh.positions)
            && rows_finite(&mesh.normals)
            && rows_finite(&mesh.tangents)
            && rows_finite(&mesh.uv0)
            && rows_finite(&mesh.uv1)
            && rows_finite(&mesh.colors)
            && rows_finite(&mesh.weights)
            && all_finite(&info.morph_weights);
        let targets = info.morph_targets.iter().all(|target| {
            rows_finite(&target.positions)
                && rows_finite(&target.normals)
                && rows_finite(&target.tangents)
        });
        let sets = info
            .lines
            .iter()
            .all(|set| rows_finite(&set.positions) && rows_finite(&set.colors))
            && info
                .points
                .iter()
                .all(|set| rows_finite(&set.positions) && rows_finite(&set.colors));
        if streams && targets && sets {
            Ok(())
        } else {
            Err(SceneError::NotFinite {
                what: "a vertex stream",
            })
        }
    }

    /// Every joint a skinned mesh is bound to exists in the skin of
    /// every node that draws it.
    fn validate_bindings(&self) -> Result<(), SceneError> {
        // The highest joint each mesh really uses, found once per mesh
        // however many nodes draw it.
        let mut highest: Vec<Option<Option<u16>>> = vec![None; self.meshes.len()];
        for node in &self.nodes {
            let (Some(mesh), Some(skin)) = (node.mesh, node.skin) else {
                continue;
            };
            let (Some(found), Some(skin)) = (
                self.meshes.get(mesh as usize),
                self.skins.get(skin as usize),
            ) else {
                continue;
            };
            let used = *highest[mesh as usize].get_or_insert_with(|| {
                found
                    .joints
                    .iter()
                    .zip(&found.weights)
                    .flat_map(|(joints, weights)| joints.iter().zip(weights))
                    .filter(|(_, weight)| **weight > 0.0)
                    .map(|(joint, _)| *joint)
                    .max()
            });
            if let Some(used) = used
                && usize::from(used) >= skin.joints.len()
            {
                return Err(SceneError::Index {
                    table: "skin joints",
                    index: u32::from(used),
                    count: skin.joints.len(),
                });
            }
        }
        Ok(())
    }

    fn validate_nodes(&self, floats: bool) -> Result<(), SceneError> {
        let count = self.nodes.len();
        // Every child entry is looked at once: the child it names must
        // exist, must not have been named before (by this parent or any
        // other) and must name this parent back. If, after that, there
        // are as many entries as nodes that have a parent, every such
        // node is in its parent's list too. Nothing is searched.
        let mut claimed = vec![false; count];
        let mut entries = 0_usize;
        let mut parented = 0_usize;
        for (index, node) in self.nodes.iter().enumerate() {
            check_some("nodes", node.parent, count)?;
            check_some("meshes", node.mesh, self.meshes.len())?;
            check_some("skins", node.skin, self.skins.len())?;
            check_some("cameras", node.camera, self.cameras.len())?;
            check_some("lights", node.light, self.lights.len())?;
            if floats
                && !(all_finite(&node.translation)
                    && all_finite(&node.rotation)
                    && all_finite(&node.scale)
                    && all_finite(&node.weights))
            {
                return Err(SceneError::NotFinite {
                    what: "a node transform",
                });
            }
            let targets = node
                .mesh
                .and_then(|mesh| self.mesh_info.get(mesh as usize))
                .map_or(0, |info| info.morph_targets.len());
            if !node.weights.is_empty() && node.weights.len() != targets {
                return Err(SceneError::Shape {
                    what: "node morph weights",
                    index,
                });
            }
            check_extras("node", index, node.extras.as_ref())?;
            parented += usize::from(node.parent.is_some());
            for &child in &node.children {
                check("nodes", child, count)?;
                let at = child as usize;
                let names_this_parent =
                    self.nodes[at].parent.map(|parent| parent as usize) == Some(index);
                if core::mem::replace(&mut claimed[at], true) || !names_this_parent {
                    return Err(SceneError::Hierarchy { node: at });
                }
                entries += 1;
            }
        }
        if entries != parented {
            let orphan = self
                .nodes
                .iter()
                .zip(&claimed)
                .position(|(node, &claimed)| node.parent.is_some() && !claimed)
                .unwrap_or(0);
            return Err(SceneError::Hierarchy { node: orphan });
        }
        // With consistent links a loop is a chain of parents that never
        // reaches a root. Walk up from every node, stamping the chain;
        // meeting this walk's own stamp again is a loop.
        let mut mark = vec![0_usize; count];
        for start in 0..count {
            let stamp = start + 1;
            let mut at = start;
            while mark[at] == 0 {
                mark[at] = stamp;
                match self.nodes[at].parent {
                    Some(parent) => at = parent as usize,
                    None => break,
                }
                if mark[at] == stamp {
                    return Err(SceneError::Hierarchy { node: at });
                }
            }
        }
        Ok(())
    }

    /// The world matrix of every node: its ancestors' local matrices
    /// applied above its own. Indexed like [`Scene::nodes`].
    ///
    /// A node whose links are broken (which [`Scene::validate`] refuses)
    /// keeps its local matrix rather than stopping the walk.
    #[must_use]
    pub fn world_matrices(&self) -> Vec<Mat4> {
        world_matrices(&self.nodes)
    }

    /// Every node index, ordered so a parent always comes before its
    /// children: the order to walk when computing world transforms in
    /// one pass. Nodes whose links are broken are left out.
    #[must_use]
    pub fn parents_first(&self) -> Vec<u32> {
        let mut order = Vec::with_capacity(self.nodes.len());
        let mut seen = vec![false; self.nodes.len()];
        let mut stack: Vec<u32> = Vec::new();
        for (index, node) in self.nodes.iter().enumerate().rev() {
            if node.parent.is_none() {
                stack.push(u32::try_from(index).unwrap_or(u32::MAX));
            }
        }
        while let Some(index) = stack.pop() {
            let Some(node) = self.nodes.get(index as usize) else {
                continue;
            };
            if std::mem::replace(&mut seen[index as usize], true) {
                continue;
            }
            order.push(index);
            stack.extend(node.children.iter().rev());
        }
        order
    }

    /// For each joint of a skin, the position in [`Skin::joints`] of its
    /// nearest ancestor that is also a joint of that skin, or `None` for
    /// a joint with no such ancestor. This is the skeleton's own
    /// hierarchy, with the nodes between joints skipped.
    ///
    /// An unknown skin gives an empty list.
    #[must_use]
    pub fn skin_parents(&self, skin: u32) -> Vec<Option<u32>> {
        let Some(skin) = self.skins.get(skin as usize) else {
            return Vec::new();
        };
        let mut slot_of = vec![u32::MAX; self.nodes.len()];
        for (slot, &joint) in skin.joints.iter().enumerate() {
            if let Some(entry) = slot_of.get_mut(joint as usize) {
                *entry = u32::try_from(slot).unwrap_or(u32::MAX);
            }
        }
        skin.joints
            .iter()
            .map(|&joint| {
                let mut at = self.nodes.get(joint as usize)?.parent;
                // Bounded by the node count, so a looped hierarchy ends.
                for _ in 0..self.nodes.len() {
                    let node = at?;
                    match slot_of.get(node as usize) {
                        Some(&slot) if slot != u32::MAX => return Some(slot),
                        _ => at = self.nodes.get(node as usize)?.parent,
                    }
                }
                None
            })
            .collect()
    }

    /// The first node with this name, if any.
    #[must_use]
    pub fn find_node(&self, name: &str) -> Option<u32> {
        let found = self
            .nodes
            .iter()
            .position(|node| node.name.as_deref() == Some(name))?;
        u32::try_from(found).ok()
    }

    /// The first clip with this name, if any.
    #[must_use]
    pub fn find_clip(&self, name: &str) -> Option<u32> {
        let found = self
            .clips
            .iter()
            .position(|clip| clip.name.as_deref() == Some(name))?;
        u32::try_from(found).ok()
    }

    /// The joint palette a renderer skins with: each joint's world matrix
    /// times its inverse bind matrix, in [`Skin::joints`] order.
    ///
    /// `world` is what [`Scene::world_matrices`] returned, or the same
    /// table after an animation moved the nodes. An unknown skin or a
    /// short table gives identity matrices rather than a panic.
    #[must_use]
    pub fn skin_matrices(&self, skin: u32, world: &[Mat4]) -> Vec<Mat4> {
        let Some(skin) = self.skins.get(skin as usize) else {
            return Vec::new();
        };
        skin.joints
            .iter()
            .enumerate()
            .map(|(slot, &joint)| {
                let joint_world = world.get(joint as usize).copied().unwrap_or(Mat4::IDENTITY);
                let inverse_bind = skin
                    .inverse_bind
                    .get(slot)
                    .copied()
                    .unwrap_or(Mat4::IDENTITY);
                joint_world * inverse_bind
            })
            .collect()
    }

    /// [`Scene::skin_matrices`] into a buffer the caller keeps, so a
    /// palette computed every frame allocates nothing once the buffer
    /// has grown to the skin's size. `out` is cleared first.
    pub fn skin_matrices_into(&self, skin: u32, world: &[Mat4], out: &mut Vec<Mat4>) {
        out.clear();
        let Some(skin) = self.skins.get(skin as usize) else {
            return;
        };
        out.extend(skin.joints.iter().enumerate().map(|(slot, &joint)| {
            let joint_world = world.get(joint as usize).copied().unwrap_or(Mat4::IDENTITY);
            let inverse_bind = skin
                .inverse_bind
                .get(slot)
                .copied()
                .unwrap_or(Mat4::IDENTITY);
            joint_world * inverse_bind
        }));
    }

    /// Every node reachable from the default scene's roots, each once.
    fn placed_nodes(&self) -> Vec<u32> {
        let mut seen = vec![false; self.nodes.len()];
        let mut order = Vec::new();
        let mut stack: Vec<u32> = self.roots.iter().rev().copied().collect();
        while let Some(index) = stack.pop() {
            let Some(node) = self.nodes.get(index as usize) else {
                continue;
            };
            if std::mem::replace(&mut seen[index as usize], true) {
                continue;
            }
            order.push(index);
            stack.extend(node.children.iter().rev());
        }
        order
    }

    /// How many bytes [`Scene::flatten`] would build: every placed mesh
    /// once for each node that places it. Worth asking before flattening
    /// a scene that draws one large mesh from many nodes.
    #[must_use]
    pub fn flatten_bytes(&self) -> u64 {
        let mut total = 0_u64;
        for index in self.placed_nodes() {
            let mesh = self
                .nodes
                .get(index as usize)
                .and_then(|node| node.mesh)
                .and_then(|mesh| self.meshes.get(mesh as usize));
            if let Some(mesh) = mesh {
                // Positions, normals (always present in the result) and
                // whatever else the mesh carries, joint streams aside.
                let each = 24
                    + if mesh.tangents.is_empty() { 0 } else { 16 }
                    + if mesh.uv0.is_empty() { 0 } else { 8 }
                    + if mesh.uv1.is_empty() { 0 } else { 8 }
                    + if mesh.colors.is_empty() { 0 } else { 16 };
                total = total
                    .saturating_add(mesh.positions.len() as u64 * each)
                    .saturating_add(mesh.indices.len() as u64 * 4);
            }
        }
        total
    }

    /// Bakes the default scene's hierarchy into world space and groups
    /// the triangles by material: one mesh per material that is used,
    /// in ascending material order, each with a single [`Submesh`] that
    /// names its material.
    ///
    /// A mesh drawn through a skin is placed where the skin puts it in
    /// the scene's current pose: each vertex by its weighted joint
    /// matrices, and not by its own node's transform, which a skinned
    /// mesh ignores. The joint streams are then dropped, so the result is
    /// static geometry. Normals are computed for parts that have none so
    /// the result always carries them.
    ///
    /// The result holds every placed mesh once for each node that places
    /// it; see [`Scene::flatten_bytes`] and [`Scene::try_flatten`].
    #[must_use]
    pub fn flatten_by_material(&self) -> Vec<MeshData> {
        let world = self.world_matrices();
        let mut groups: BTreeMap<u32, MeshData> = BTreeMap::new();
        let mut scratch = RunScratch::default();
        let mut palette: Vec<Mat4> = Vec::new();
        for index in self.placed_nodes() {
            let Some(node) = self.nodes.get(index as usize) else {
                continue;
            };
            let Some(mesh) = node.mesh.and_then(|mesh| self.meshes.get(mesh as usize)) else {
                continue;
            };
            let Some(matrix) = world.get(index as usize) else {
                continue;
            };
            let skin = node.skin.filter(|_| mesh.is_skinned());
            if let Some(skin) = skin {
                self.skin_matrices_into(skin, &world, &mut palette);
            }
            for run in mesh.runs_iter() {
                let mut part = scratch.extract(mesh, run, skin.is_some());
                if part.indices.is_empty() {
                    continue;
                }
                if part.normals.is_empty() {
                    part.compute_normals(Normals::Smooth);
                }
                if skin.is_some() {
                    skin_in_place(&mut part, &palette);
                } else {
                    part.transform(matrix);
                }
                groups.entry(run.material).or_default().append(&part);
            }
        }
        groups
            .into_iter()
            .map(|(material, mut mesh)| {
                mesh.submeshes = vec![Submesh {
                    first_index: 0,
                    index_count: u32::try_from(mesh.indices.len()).unwrap_or(u32::MAX),
                    material,
                }];
                mesh
            })
            .collect()
    }

    /// Bakes the default scene's hierarchy into one mesh in world space,
    /// with one [`Submesh`] per material in ascending material order.
    ///
    /// See [`Scene::flatten_by_material`] for what is kept and dropped.
    #[must_use]
    pub fn flatten(&self) -> MeshData {
        let mut out = MeshData::default();
        for part in self.flatten_by_material() {
            out.append(&part);
        }
        out
    }

    /// [`Scene::flatten`], refused when the result would hold more than
    /// `max_bytes`: the form to use on a scene nobody vouches for, where
    /// a few nodes placing one large mesh many times is a small file and
    /// a very large result.
    ///
    /// # Errors
    ///
    /// [`SceneError::TooLarge`], before anything is built.
    pub fn try_flatten(&self, max_bytes: u64) -> Result<MeshData, SceneError> {
        let needed = self.flatten_bytes();
        if needed > max_bytes {
            return Err(SceneError::TooLarge {
                needed,
                limit: max_bytes,
            });
        }
        Ok(self.flatten())
    }

    /// A world-space box that contains every mesh the default scene
    /// places, in its current pose, as `(min, max)`; `None` when it
    /// places none.
    ///
    /// A mesh drawn through a skin is bounded where the skin puts it:
    /// each vertex by its weighted joint matrices. Any other mesh is
    /// bounded by the eight corners of its own box under its node's
    /// transform, which is exact for a node that is not rotated and
    /// slightly generous for one that is; the cost for those is eight
    /// points a node, however large the mesh.
    #[must_use]
    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let world = self.world_matrices();
        let mut found: Option<([f32; 3], [f32; 3])> = None;
        let mut include = |point: [f32; 3]| {
            let (low, high) = found.get_or_insert((point, point));
            for axis in 0..3 {
                low[axis] = low[axis].min(point[axis]);
                high[axis] = high[axis].max(point[axis]);
            }
        };
        // Each mesh's own box, worked out the first time a node places it.
        let mut boxes: Vec<Option<Option<Box3>>> = vec![None; self.meshes.len()];
        let mut palette: Vec<Mat4> = Vec::new();
        for index in self.placed_nodes() {
            let Some(node) = self.nodes.get(index as usize) else {
                continue;
            };
            let Some((at, mesh)) = node
                .mesh
                .and_then(|mesh| Some((mesh as usize, self.meshes.get(mesh as usize)?)))
            else {
                continue;
            };
            let Some(matrix) = world.get(index as usize) else {
                continue;
            };
            if let Some(skin) = node.skin.filter(|_| mesh.is_skinned()) {
                self.skin_matrices_into(skin, &world, &mut palette);
                for (vertex, position) in mesh.positions.iter().enumerate() {
                    include(skinned_point(mesh, vertex, *position, &palette));
                }
                continue;
            }
            let Some((low, high)) = *boxes[at].get_or_insert_with(|| mesh.bounds()) else {
                continue;
            };
            for corner in 0..8 {
                let pick = |axis: usize| {
                    if corner >> axis & 1 == 0 {
                        low[axis]
                    } else {
                        high[axis]
                    }
                };
                include(
                    matrix
                        .transform_point(Vec3::new(pick(0), pick(1), pick(2)))
                        .to_array(),
                );
            }
        }
        found
    }

    /// Rescales the whole model by one factor: vertices, morph deltas,
    /// node translations, inverse bind matrices, translation tracks,
    /// camera planes and light ranges. Rotations and scales are unchanged.
    ///
    /// A point or spot light's intensity is multiplied by the square of
    /// the factor, so that it lights its rescaled surroundings as it lit
    /// them before; a directional light, which has no distance, is left
    /// alone.
    ///
    /// Use it to bring a model authored in other units to metres. A
    /// factor that is zero, negative or not a finite number is not a
    /// size, and the scene is left exactly as it is.
    pub fn apply_scale(&mut self, scale: f32) {
        if !(scale.is_finite() && scale > 0.0) {
            return;
        }
        let scale3 = |values: &mut Vec<[f32; 3]>| {
            for value in values.iter_mut() {
                *value = [value[0] * scale, value[1] * scale, value[2] * scale];
            }
        };
        for mesh in &mut self.meshes {
            scale3(&mut mesh.positions);
        }
        for info in &mut self.mesh_info {
            for target in &mut info.morph_targets {
                scale3(&mut target.positions);
            }
            for lines in &mut info.lines {
                scale3(&mut lines.positions);
            }
            for points in &mut info.points {
                scale3(&mut points.positions);
            }
        }
        for node in &mut self.nodes {
            for value in &mut node.translation {
                *value *= scale;
            }
        }
        for skin in &mut self.skins {
            for matrix in &mut skin.inverse_bind {
                matrix.cols[3].x *= scale;
                matrix.cols[3].y *= scale;
                matrix.cols[3].z *= scale;
            }
        }
        for clip in &mut self.clips {
            for track in &mut clip.tracks {
                if track.property == Property::Translation {
                    for value in &mut track.values {
                        *value *= scale;
                    }
                }
            }
        }
        for camera in &mut self.cameras {
            match &mut camera.projection {
                Projection::Perspective { znear, zfar, .. } => {
                    *znear *= scale;
                    if let Some(zfar) = zfar {
                        *zfar *= scale;
                    }
                }
                Projection::Orthographic {
                    xmag,
                    ymag,
                    znear,
                    zfar,
                } => {
                    *xmag *= scale;
                    *ymag *= scale;
                    *znear *= scale;
                    *zfar *= scale;
                }
            }
        }
        for light in &mut self.lights {
            if let Some(range) = &mut light.range {
                *range *= scale;
            }
            if !matches!(light.kind, LightKind::Directional) {
                light.intensity *= scale * scale;
            }
        }
    }

    /// Turns a model authored with `+Z` up into the engine's `+Y` up by
    /// rotating every scene root a quarter turn about `X`. Root tracks
    /// are rotated to match; meshes keep their authored local space.
    pub fn convert_z_up(&mut self) {
        // -90 degrees about X takes +Z to +Y.
        let half = core::f32::consts::FRAC_1_SQRT_2;
        let turn = [-half, 0.0, 0.0, half];
        let rotate = |v: [f32; 3]| [v[0], v[2], -v[1]];
        let is_root: Vec<bool> = self.nodes.iter().map(|n| n.parent.is_none()).collect();
        for node in self.nodes.iter_mut().filter(|n| n.parent.is_none()) {
            node.translation = rotate(node.translation);
            node.rotation = quat_mul(turn, node.rotation);
        }
        for clip in &mut self.clips {
            for track in &mut clip.tracks {
                if !is_root.get(track.node as usize).copied().unwrap_or(false) {
                    continue;
                }
                match track.property {
                    // Tangents of a translation spline are vectors too.
                    Property::Translation => {
                        for value in track.values.as_chunks_mut::<3>().0 {
                            *value = rotate(*value);
                        }
                    }
                    // Left multiplication is linear, so it carries the
                    // spline's tangents along with its values.
                    Property::Rotation => {
                        for value in track.values.as_chunks_mut::<4>().0 {
                            *value = quat_mul(turn, *value);
                        }
                    }
                    Property::Scale | Property::Weights => {}
                }
            }
        }
    }
}

/// The Hamilton product `a * b`: `b`'s rotation first.
pub(crate) fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// Where a skin puts one vertex: the weighted sum of what each of its
/// joints' matrices does to it. A joint the palette does not have is the
/// identity, and a vertex with no weight stays where it is.
fn skinned_point(mesh: &MeshData, vertex: usize, position: [f32; 3], palette: &[Mat4]) -> [f32; 3] {
    let (Some(joints), Some(weights)) = (mesh.joints.get(vertex), mesh.weights.get(vertex)) else {
        return position;
    };
    let point = Vec3::from_array(position);
    let mut out = [0.0_f32; 3];
    let mut total = 0.0_f32;
    for (joint, &weight) in joints.iter().zip(weights) {
        if weight > 0.0 {
            let matrix = palette
                .get(usize::from(*joint))
                .copied()
                .unwrap_or(Mat4::IDENTITY);
            let moved = matrix.transform_point(point).to_array();
            for axis in 0..3 {
                out[axis] += moved[axis] * weight;
            }
            total += weight;
        }
    }
    if total > 0.0 { out } else { position }
}

/// Moves a part's vertices to where a skin puts them and drops its
/// joint streams: positions as weighted points, normals and tangents as
/// weighted directions, renormalised.
fn skin_in_place(part: &mut MeshData, palette: &[Mat4]) {
    let directions: Vec<Mat4> = palette
        .iter()
        .map(|matrix| matrix.normal_matrix().unwrap_or(*matrix))
        .collect();
    let blend = |part: &MeshData, vertex: usize, vector: [f32; 3], matrices: &[Mat4]| {
        let (Some(joints), Some(weights)) = (part.joints.get(vertex), part.weights.get(vertex))
        else {
            return vector;
        };
        let mut out = [0.0_f32; 3];
        for (joint, &weight) in joints.iter().zip(weights) {
            if weight > 0.0 {
                let matrix = matrices
                    .get(usize::from(*joint))
                    .copied()
                    .unwrap_or(Mat4::IDENTITY);
                let moved = matrix.transform_vector(Vec3::from_array(vector)).to_array();
                for axis in 0..3 {
                    out[axis] += moved[axis] * weight;
                }
            }
        }
        crate::ops::unit_or(out, vector)
    };
    // Whether the blend of a vertex's joints turns space inside out: the
    // determinant of the weighted sum of their matrices.
    let handedness = |part: &MeshData, vertex: usize| -> f32 {
        let (Some(joints), Some(weights)) = (part.joints.get(vertex), part.weights.get(vertex))
        else {
            return 1.0;
        };
        let mut axes = [[0.0_f32; 3]; 3];
        for (joint, &weight) in joints.iter().zip(weights) {
            if weight > 0.0 {
                let matrix = palette
                    .get(usize::from(*joint))
                    .copied()
                    .unwrap_or(Mat4::IDENTITY);
                for (axis, column) in axes.iter_mut().zip(&matrix.cols) {
                    let column = column.to_array();
                    for row in 0..3 {
                        axis[row] += column[row] * weight;
                    }
                }
            }
        }
        let [x, y, z] = axes;
        x[0] * (y[1] * z[2] - y[2] * z[1]) - x[1] * (y[0] * z[2] - y[2] * z[0])
            + x[2] * (y[0] * z[1] - y[1] * z[0])
    };
    for vertex in 0..part.positions.len() {
        part.positions[vertex] = skinned_point(part, vertex, part.positions[vertex], palette);
        if let Some(normal) = part.normals.get(vertex).copied() {
            part.normals[vertex] = blend(part, vertex, normal, &directions);
        }
        if let Some(tangent) = part.tangents.get(vertex).copied() {
            let moved = blend(part, vertex, [tangent[0], tangent[1], tangent[2]], palette);
            // A mirror reverses which way the bitangent points.
            let sign = if handedness(part, vertex) < 0.0 {
                -tangent[3]
            } else {
                tangent[3]
            };
            part.tangents[vertex] = [moved[0], moved[1], moved[2], sign];
        }
    }
    // A triangle whose joints mirror it is turned back to face out, as a
    // mirrored node's triangles are.
    for triangle in 0..part.indices.len() / 3 {
        let at = triangle * 3;
        let turned: f32 = part.indices[at..at + 3]
            .iter()
            .map(|&corner| handedness(part, corner as usize))
            .sum();
        if turned < 0.0 {
            part.indices.swap(at + 1, at + 2);
        }
    }
    part.joints.clear();
    part.weights.clear();
}

/// Scratch tables for taking submeshes out of meshes, kept between runs
/// so that taking one costs its own index count rather than the size of
/// the mesh it comes from.
#[derive(Default)]
struct RunScratch {
    /// For each vertex of the largest mesh seen, the run that last met it.
    seen: Vec<u32>,
    /// For each vertex the current run has met, its place in the part.
    place: Vec<u32>,
    /// The current run.
    pass: u32,
}

impl RunScratch {
    /// Copies one submesh's triangles and the vertices they use into a
    /// mesh of its own, with its joint streams only when asked.
    fn extract(&mut self, mesh: &MeshData, run: Submesh, with_joints: bool) -> MeshData {
        let mut out = MeshData::default();
        let start = run.first_index as usize;
        let Some(indices) = start
            .checked_add(run.index_count as usize)
            .and_then(|end| mesh.indices.get(start..end))
        else {
            return out;
        };
        let vertices = mesh.positions.len();
        if self.seen.len() < vertices {
            self.seen.resize(vertices, 0);
            self.place.resize(vertices, 0);
        }
        self.pass = self.pass.wrapping_add(1);
        if self.pass == 0 {
            self.seen.fill(0);
            self.pass = 1;
        }
        let keep = |len: usize| len == vertices;
        for &index in indices {
            let at = index as usize;
            if at >= vertices {
                return MeshData::default();
            }
            if self.seen[at] != self.pass {
                self.seen[at] = self.pass;
                self.place[at] = u32::try_from(out.positions.len()).unwrap_or(u32::MAX);
                out.positions.push(mesh.positions[at]);
                if keep(mesh.normals.len()) {
                    out.normals.push(mesh.normals[at]);
                }
                if keep(mesh.tangents.len()) {
                    out.tangents.push(mesh.tangents[at]);
                }
                if keep(mesh.uv0.len()) {
                    out.uv0.push(mesh.uv0[at]);
                }
                if keep(mesh.uv1.len()) {
                    out.uv1.push(mesh.uv1[at]);
                }
                if keep(mesh.colors.len()) {
                    out.colors.push(mesh.colors[at]);
                }
                if with_joints && keep(mesh.joints.len()) && keep(mesh.weights.len()) {
                    out.joints.push(mesh.joints[at]);
                    out.weights.push(mesh.weights[at]);
                }
            }
            out.indices.push(self.place[at]);
        }
        let whole = out.indices.len() / 3 * 3;
        out.indices.truncate(whole);
        out
    }
}
