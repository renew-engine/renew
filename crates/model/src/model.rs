//! The GPU half of a model: meshes, materials, textures and samplers made
//! from a scene, next to its [`Rig`].

use std::collections::BTreeMap;

use renew_image::ops::{Edge, Filter as ResizeFilter, ResizeOptions};
use renew_image::{Image, PixelFormat};
use renew_math::{Aabb3, Vec3};
use renew_mesh::Submesh;
use renew_mesh::pbr::Alpha;
use renew_mesh::scene::{self, Scene, TextureSlot};
use renew_render::{
    Address, AlphaMode, Filter, Material, MaterialHandle, MeshHandle, MeshOptions, RenderError,
    Renderer, SamplerDesc, SamplerHandle, Shading, TextureDesc, TextureHandle, UvTransform,
};

use crate::{ModelError, Rig};

/// How [`Model::load`] prepares a scene for the renderer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LoadOptions {
    /// Derive tangents for meshes that have normals and texture
    /// coordinates but no tangents (needed by normal maps). Default `true`.
    pub generate_tangents: bool,
    /// Images wider or taller than this many texels are downscaled to fit,
    /// keeping their aspect ratio. Zero means no limit. Default 4096.
    pub max_texture_size: u32,
}

impl Default for LoadOptions {
    fn default() -> Self {
        Self {
            generate_tangents: true,
            max_texture_size: 4096,
        }
    }
}

/// One mesh node as it is drawn.
#[derive(Clone, Debug)]
pub(crate) struct MeshDraw {
    /// The scene node carrying the mesh.
    pub(crate) node: u32,
    /// The uploaded mesh.
    pub(crate) mesh: MeshHandle,
    /// The mesh's material runs, copied out of the renderer.
    pub(crate) submeshes: Vec<Submesh>,
    /// The skin deforming it, when it is drawn skinned.
    pub(crate) skin: Option<usize>,
}

/// Everything a model created in the renderer, so it can be freed.
#[derive(Clone, Debug, Default)]
struct Owned {
    meshes: Vec<MeshHandle>,
    materials: Vec<MaterialHandle>,
    textures: Vec<TextureHandle>,
    samplers: Vec<SamplerHandle>,
}

impl Owned {
    fn destroy(&self, renderer: &mut Renderer) {
        for &material in &self.materials {
            renderer.destroy_material(material);
        }
        for &texture in &self.textures {
            renderer.destroy_texture(texture);
        }
        for &sampler in &self.samplers {
            renderer.destroy_sampler(sampler);
        }
        for &mesh in &self.meshes {
            renderer.destroy_mesh(mesh);
        }
    }
}

/// An imported scene made ready to draw: its [`Rig`], the renderer meshes
/// of every mesh a node reachable from the scene's roots shows, one
/// renderer material per scene material, and the textures and samplers
/// those materials read. Immutable once loaded (apart from material
/// overrides); any number of [`Instance`](crate::Instance)s share it.
#[derive(Clone, Debug)]
pub struct Model {
    rig: Rig,
    notes: Vec<String>,
    draws: Vec<MeshDraw>,
    materials: Vec<MaterialHandle>,
    owned: Owned,
    bounds: Option<Aabb3>,
}

impl Model {
    /// Builds the rig and uploads what the scene needs to be drawn.
    ///
    /// Data the renderer cannot use is left out with a note rather than
    /// failing the model: a mesh it refuses, an image that does not decode
    /// (its texture slot is left empty), a track that does not convert.
    /// See [`Model::notes`].
    ///
    /// # Errors
    ///
    /// As [`Rig::from_scene`], or [`ModelError::Render`] when the device
    /// refuses a resource. Whatever was created before the failure is
    /// freed.
    pub fn load(
        renderer: &mut Renderer,
        scene: &Scene,
        options: &LoadOptions,
    ) -> Result<Self, ModelError> {
        let (rig, notes) = Rig::from_scene(scene)?;
        let mut loader = Loader {
            scene,
            options: *options,
            owned: Owned::default(),
            notes,
            meshes: vec![MeshSlot::Untried; scene.meshes.len()],
            images: BTreeMap::new(),
            samplers: vec![None; scene.samplers.len()],
        };
        match loader.run(renderer, &rig) {
            Ok((draws, materials)) => {
                let bounds = scene
                    .bounds()
                    .map(|(min, max)| Aabb3::new(Vec3::from_array(min), Vec3::from_array(max)));
                Ok(Self {
                    rig,
                    notes: loader.notes,
                    draws,
                    materials,
                    owned: loader.owned,
                    bounds,
                })
            }
            Err(error) => {
                loader.owned.destroy(renderer);
                Err(error)
            }
        }
    }

    /// The skeleton, clips and skins.
    #[must_use]
    pub fn rig(&self) -> &Rig {
        &self.rig
    }

    /// What was skipped or approximated while loading, one line each.
    #[must_use]
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    /// The renderer material of each scene material, by scene material
    /// index ([`Submesh::material`] indexes this, the scene's default
    /// material included). A scene with no materials gets the renderer's
    /// default material here.
    #[must_use]
    pub fn materials(&self) -> &[MaterialHandle] {
        &self.materials
    }

    /// Draws scene material `index` with `handle` from now on (a toon or
    /// highlight look, for instance). The model's own material stays alive
    /// until [`Model::destroy`]; the one given is the caller's to free.
    /// Returns whether `index` names a material.
    pub fn set_material(&mut self, index: usize, handle: MaterialHandle) -> bool {
        match self.materials.get_mut(index) {
            Some(slot) => {
                *slot = handle;
                true
            }
            None => false,
        }
    }

    /// The box around everything the scene places, in its rest pose, in
    /// model space (skinned meshes placed by their skins). `None` when the
    /// scene draws nothing.
    #[must_use]
    pub fn bounds(&self) -> Option<Aabb3> {
        self.bounds
    }

    /// Frees every renderer resource the model created. Materials set with
    /// [`Model::set_material`] are left alone.
    pub fn destroy(self, renderer: &mut Renderer) {
        self.owned.destroy(renderer);
    }

    pub(crate) fn draws(&self) -> &[MeshDraw] {
        &self.draws
    }
}

/// Which way a texture's bytes are read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Space {
    /// sRGB-encoded colour (base colour, emissive).
    Color,
    /// Linear data (metallic-roughness, normal, occlusion).
    Data,
}

/// What became of a scene mesh during loading.
#[derive(Clone, Copy, Debug)]
enum MeshSlot {
    /// No node has asked for it yet.
    Untried,
    /// Uploaded.
    Uploaded(MeshHandle),
    /// Empty, or refused by the renderer (noted).
    Skipped,
}

/// Load-time state: what has been uploaded so far and the notes.
struct Loader<'a> {
    scene: &'a Scene,
    options: LoadOptions,
    owned: Owned,
    notes: Vec<String>,
    /// Per scene mesh: what became of it.
    meshes: Vec<MeshSlot>,
    /// Per (image, colour space): the texture, or `None` when it failed.
    images: BTreeMap<(u32, Space), Option<TextureHandle>>,
    /// Per scene sampler: the renderer sampler once made.
    samplers: Vec<Option<SamplerHandle>>,
}

impl Loader<'_> {
    fn run(
        &mut self,
        renderer: &mut Renderer,
        rig: &Rig,
    ) -> Result<(Vec<MeshDraw>, Vec<MaterialHandle>), ModelError> {
        let mut draws = Vec::with_capacity(rig.mesh_nodes().len());
        for node in rig.mesh_nodes() {
            let Some(mesh) = self.mesh(renderer, node.mesh)? else {
                continue;
            };
            draws.push(MeshDraw {
                node: node.node,
                mesh,
                submeshes: renderer.mesh_submeshes(mesh).to_vec(),
                skin: node.skin,
            });
        }

        let scene = self.scene;
        let mut materials = Vec::with_capacity(scene.materials.len().max(1));
        for (index, source) in scene.materials.iter().enumerate() {
            let material = self.material(renderer, index, source)?;
            let handle = renderer.create_material(&material)?;
            self.owned.materials.push(handle);
            materials.push(handle);
        }
        if materials.is_empty() {
            materials.push(renderer.default_material());
        }

        let lines = scene
            .mesh_info
            .iter()
            .filter(|info| !info.lines.is_empty() || !info.points.is_empty())
            .count();
        if lines > 0 {
            self.notes.push(format!(
                "{lines} mesh(es) carry line or point primitives, which are not drawn"
            ));
        }
        let morphs = scene
            .mesh_info
            .iter()
            .filter(|info| !info.morph_targets.is_empty())
            .count();
        if morphs > 0 {
            self.notes.push(format!(
                "{morphs} mesh(es) carry morph targets, which are not applied"
            ));
        }
        Ok((draws, materials))
    }

    /// Uploads a scene mesh once; `None` when the renderer refuses its data.
    fn mesh(
        &mut self,
        renderer: &mut Renderer,
        index: u32,
    ) -> Result<Option<MeshHandle>, ModelError> {
        let at = index as usize;
        match self.meshes.get(at) {
            Some(MeshSlot::Uploaded(handle)) => return Ok(Some(*handle)),
            Some(MeshSlot::Skipped) => return Ok(None),
            Some(MeshSlot::Untried) | None => {}
        }
        let Some(data) = self.scene.meshes.get(at) else {
            return Ok(None);
        };
        let name = self
            .scene
            .mesh_info
            .get(at)
            .and_then(|info| info.name.as_deref())
            .unwrap_or("");
        let handle = if data.indices.is_empty() {
            None
        } else {
            let options = MeshOptions {
                generate_tangents: self.options.generate_tangents,
                ..MeshOptions::default()
            };
            match renderer.create_mesh_with(data, &options) {
                Ok(handle) => {
                    self.owned.meshes.push(handle);
                    Some(handle)
                }
                Err(
                    error @ (RenderError::Mesh(_)
                    | RenderError::InvalidMesh(_)
                    | RenderError::TooManyJoints { .. }),
                ) => {
                    self.notes
                        .push(format!("mesh {index} \"{name}\" is not drawn: {error}"));
                    None
                }
                Err(error) => return Err(error.into()),
            }
        };
        if let Some(slot) = self.meshes.get_mut(at) {
            *slot = handle.map_or(MeshSlot::Skipped, MeshSlot::Uploaded);
        }
        Ok(handle)
    }

    /// The renderer material for scene material `index`, its textures and
    /// sampler uploaded.
    fn material(
        &mut self,
        renderer: &mut Renderer,
        index: usize,
        source: &scene::Material,
    ) -> Result<Material, ModelError> {
        let label = match &source.name {
            Some(name) => format!("material {index} \"{name}\""),
            None => format!("material {index}"),
        };
        let mut alpha = match source.alpha {
            Alpha::Opaque => AlphaMode::Opaque,
            Alpha::Mask { cutoff } => AlphaMode::Mask { cutoff },
            Alpha::Blend => AlphaMode::Blend,
        };
        let mut base_color = source.base_color;
        if source.transmission > 0.0 {
            // Until the renderer refracts, glass is a blended surface that
            // lets most of what is behind it through.
            alpha = AlphaMode::Blend;
            base_color[3] *= 1.0 - 0.8 * source.transmission.clamp(0.0, 1.0);
            self.notes.push(format!(
                "{label}: transmission {} drawn as alpha blending",
                source.transmission
            ));
        }
        if source.clearcoat > 0.0 {
            self.notes.push(format!(
                "{label}: clearcoat {} is not drawn",
                source.clearcoat
            ));
        }

        let base_color_texture =
            self.texture(renderer, source.base_color_texture, Space::Color, &label)?;
        let metallic_roughness_texture = self.texture(
            renderer,
            source.metallic_roughness_texture,
            Space::Data,
            &label,
        )?;
        let normal_texture = self.texture(renderer, source.normal_texture, Space::Data, &label)?;
        let occlusion_texture =
            self.texture(renderer, source.occlusion_texture, Space::Data, &label)?;
        let emissive_texture =
            self.texture(renderer, source.emissive_texture, Space::Color, &label)?;
        let (uv_transform, sampler) = self.uv_and_sampler(renderer, source, &label)?;

        Ok(Material {
            shading: if source.unlit {
                Shading::Unlit
            } else {
                Shading::Pbr
            },
            base_color,
            base_color_texture,
            metallic: source.metallic,
            roughness: source.roughness,
            metallic_roughness_texture,
            normal_texture,
            normal_scale: source.normal_scale,
            occlusion_texture,
            occlusion_strength: source.occlusion_strength,
            emissive: source.emissive,
            emissive_strength: source.emissive_strength,
            emissive_texture,
            alpha,
            double_sided: source.double_sided,
            uv_transform,
            sampler,
            ..Material::default()
        })
    }

    /// The one UV transform and sampler the renderer applies to every
    /// texture of a material: the base colour slot's, else the first
    /// textured slot's. Slots that ask for something else are noted.
    fn uv_and_sampler(
        &mut self,
        renderer: &mut Renderer,
        source: &scene::Material,
        label: &str,
    ) -> Result<(UvTransform, Option<SamplerHandle>), ModelError> {
        let slots = source.slots();
        let Some(chosen) = source
            .base_color_texture
            .or_else(|| slots.iter().flatten().next().copied())
        else {
            return Ok((UvTransform::default(), None));
        };
        if slots.iter().flatten().any(|slot| slot.uv_set != 0) {
            self.notes.push(format!(
                "{label}: a texture reads the second UV set; the first is used"
            ));
        }
        if slots
            .iter()
            .flatten()
            .any(|slot| slot.transform != chosen.transform)
        {
            self.notes.push(format!(
                "{label}: textures carry different UV transforms; one applies to all"
            ));
        }
        let uv_transform = chosen
            .transform
            .map_or_else(UvTransform::default, |transform| UvTransform {
                offset: transform.offset,
                scale: transform.scale,
                // The renderer turns +u towards +v; glTF turns the other way.
                rotation: -transform.rotation,
            });

        let scene = self.scene;
        let sampler_of = |slot: &TextureSlot| {
            scene
                .textures
                .get(slot.texture as usize)
                .and_then(|texture| texture.sampler)
        };
        let description = |slot: &TextureSlot| {
            sampler_of(slot)
                .and_then(|sampler| scene.samplers.get(sampler as usize))
                .copied()
                .unwrap_or_default()
        };
        if slots
            .iter()
            .flatten()
            .any(|slot| description(slot) != description(&chosen))
        {
            self.notes.push(format!(
                "{label}: textures name different samplers; one sampler reads them all"
            ));
        }
        let sampler = self.sampler(renderer, sampler_of(&chosen))?;
        Ok((uv_transform, sampler))
    }

    /// The texture a material slot shows: its image, or the fallback image
    /// when the first does not decode. `None` (with a note) when neither
    /// does.
    fn texture(
        &mut self,
        renderer: &mut Renderer,
        slot: Option<TextureSlot>,
        space: Space,
        label: &str,
    ) -> Result<Option<TextureHandle>, ModelError> {
        let Some(slot) = slot else {
            return Ok(None);
        };
        let Some(texture) = self.scene.textures.get(slot.texture as usize) else {
            return Ok(None);
        };
        for image in [texture.image, texture.fallback_image]
            .into_iter()
            .flatten()
        {
            if let Some(handle) = self.image(renderer, image, space)? {
                return Ok(Some(handle));
            }
        }
        self.notes.push(format!(
            "{label}: texture {} has no image that decodes; the slot is left empty",
            slot.texture
        ));
        Ok(None)
    }

    /// Decodes and uploads a scene image once per colour space.
    fn image(
        &mut self,
        renderer: &mut Renderer,
        index: u32,
        space: Space,
    ) -> Result<Option<TextureHandle>, ModelError> {
        if let Some(&done) = self.images.get(&(index, space)) {
            return Ok(done);
        }
        let image = self.scene.images.get(index as usize);
        let describe = || {
            let image = self.scene.images.get(index as usize);
            let kind = image
                .and_then(|image| image.media_type.as_deref())
                .unwrap_or("unknown type");
            match image.and_then(|image| image.name.as_deref().or(image.uri.as_deref())) {
                Some(name) => format!("image {index} \"{name}\" ({kind})"),
                None => format!("image {index} ({kind})"),
            }
        };
        let decoded = match image {
            Some(image) if !image.bytes.is_empty() => {
                decode(&image.bytes, space, self.options.max_texture_size)
            }
            _ => Err(Problem::Missing),
        };
        let handle = match decoded {
            Ok(texels) => {
                if let Some((width, height)) = texels.downscaled_from {
                    self.notes.push(format!(
                        "{}: {width}x{height} downscaled to {}x{}",
                        describe(),
                        texels.width,
                        texels.height
                    ));
                }
                let desc = match space {
                    Space::Color => TextureDesc::srgb(texels.width, texels.height, &texels.rgba8),
                    Space::Data => TextureDesc::linear(texels.width, texels.height, &texels.rgba8),
                };
                match renderer.create_texture(&desc) {
                    Ok(handle) => {
                        self.owned.textures.push(handle);
                        Some(handle)
                    }
                    Err(error @ RenderError::InvalidTexture(_)) => {
                        self.notes
                            .push(format!("{} cannot be uploaded: {error}", describe()));
                        None
                    }
                    Err(error) => return Err(error.into()),
                }
            }
            Err(problem) => {
                self.notes.push(format!("{}: {problem}", describe()));
                None
            }
        };
        self.images.insert((index, space), handle);
        Ok(handle)
    }

    /// The renderer sampler for a scene sampler, made once. `None` means
    /// the renderer's default sampler (repeat, trilinear), which is also
    /// glTF's default.
    fn sampler(
        &mut self,
        renderer: &mut Renderer,
        index: Option<u32>,
    ) -> Result<Option<SamplerHandle>, ModelError> {
        let Some(index) = index else {
            return Ok(None);
        };
        let at = index as usize;
        if let Some(Some(done)) = self.samplers.get(at) {
            return Ok(Some(*done));
        }
        let Some(source) = self.scene.samplers.get(at) else {
            return Ok(None);
        };
        let filter = |filter: scene::Filter| match filter {
            scene::Filter::Nearest => Filter::Nearest,
            scene::Filter::Linear => Filter::Linear,
        };
        let address = |wrap: scene::Wrap| match wrap {
            scene::Wrap::Repeat => Address::Repeat,
            scene::Wrap::MirroredRepeat => Address::MirroredRepeat,
            scene::Wrap::ClampToEdge => Address::ClampToEdge,
        };
        // Textures always carry mips: a sampler that asks for none still
        // reads them, trilinearly, which keeps minified textures from
        // shimmering.
        let mip = match source.mip {
            scene::MipFilter::Nearest => Filter::Nearest,
            scene::MipFilter::None | scene::MipFilter::Linear => Filter::Linear,
        };
        let smooth = source.mag == scene::Filter::Linear
            && source.min == scene::Filter::Linear
            && mip == Filter::Linear;
        let desc = SamplerDesc {
            mag: filter(source.mag),
            min: filter(source.min),
            mip,
            address_u: address(source.wrap_u),
            address_v: address(source.wrap_v),
            anisotropy: if smooth {
                renderer.desc().anisotropy
            } else {
                1.0
            },
        };
        let handle = renderer.create_sampler(&desc)?;
        self.owned.samplers.push(handle);
        if let Some(slot) = self.samplers.get_mut(at) {
            *slot = Some(handle);
        }
        Ok(Some(handle))
    }
}

/// Why an image could not become a texture.
#[derive(Debug)]
enum Problem {
    /// The scene holds no bytes for it (not kept, or not found).
    Missing,
    /// The bytes do not decode.
    Decode(renew_image::Error),
    /// Downscaling it failed.
    Resize(renew_image::Error),
}

impl core::fmt::Display for Problem {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Missing => f.write_str("no bytes were imported"),
            Self::Decode(error) => write!(f, "does not decode: {error}"),
            Self::Resize(error) => write!(f, "cannot be downscaled: {error}"),
        }
    }
}

/// Decoded RGBA8 texels ready for upload.
struct Texels {
    width: u32,
    height: u32,
    rgba8: Vec<u8>,
    /// The size before downscaling, when it was downscaled.
    downscaled_from: Option<(u32, u32)>,
}

/// Decodes an encoded image into RGBA8 for its colour space, downscaled to
/// fit `max_size` (zero: no limit).
fn decode(bytes: &[u8], space: Space, max_size: u32) -> Result<Texels, Problem> {
    let decoded = renew_image::decode(bytes).map_err(Problem::Decode)?;
    let mut image = match space {
        Space::Color => decoded.to_rgba8(),
        Space::Data => {
            // Data keeps its stored values: widened to RGBA8 with no curve,
            // then labelled linear so resampling does not apply one.
            let mut data =
                renew_image::ops::convert(&decoded, PixelFormat::Rgba8, decoded.is_srgb());
            data.set_srgb(false);
            data
        }
    };
    let (width, height) = (image.width(), image.height());
    let mut downscaled_from = None;
    if let Some((fit_width, fit_height)) = fit(width, height, max_size) {
        let options = ResizeOptions {
            filter: ResizeFilter::Bicubic,
            edge: Edge::Clamp,
            linear_light: space == Space::Color,
            alpha_weighted: space == Space::Color,
        };
        image = renew_image::ops::resize_with(&image, fit_width, fit_height, &options)
            .map_err(Problem::Resize)?;
        downscaled_from = Some((width, height));
    }
    Ok(Texels {
        width: image.width(),
        height: image.height(),
        rgba8: into_rgba8(image),
        downscaled_from,
    })
}

/// The size an image is downscaled to so neither side exceeds `max_size`,
/// keeping the aspect ratio; `None` when it already fits.
pub(crate) fn fit(width: u32, height: u32, max_size: u32) -> Option<(u32, u32)> {
    let longest = width.max(height);
    if max_size == 0 || longest <= max_size {
        return None;
    }
    let scale = |side: u32| {
        let scaled =
            (u64::from(side) * u64::from(max_size) + u64::from(longest) / 2) / u64::from(longest);
        u32::try_from(scaled.clamp(1, u64::from(max_size))).unwrap_or(max_size)
    };
    Some((scale(width), scale(height)))
}

/// The image's bytes; it is RGBA8 already.
fn into_rgba8(image: Image) -> Vec<u8> {
    debug_assert_eq!(image.format(), PixelFormat::Rgba8);
    image.into_raw()
}

#[cfg(test)]
mod tests {
    use super::Problem;

    #[test]
    fn a_failed_downscale_says_so() {
        let problem = Problem::Resize(renew_image::Error::ZeroExtent {
            width: 0,
            height: 4,
        });
        assert!(problem.to_string().starts_with("cannot be downscaled: "));
        assert_eq!(Problem::Missing.to_string(), "no bytes were imported");
    }
}
