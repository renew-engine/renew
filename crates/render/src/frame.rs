//! The frame description: everything a caller says about one frame, as
//! plain data in buffers that are refilled rather than rebuilt.

use renew_math::{Aabb3, Mat4, Vec3};

use crate::debug::{DebugDepth, DebugDraw};
use crate::handle::{MaterialHandle, MeshHandle, RenderTargetHandle, SamplerHandle, TextureHandle};

/// A run of joint matrices inside [`Frame::joints`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct JointRange {
    /// Index of the palette's first matrix.
    pub first: u32,
    /// How many matrices the palette holds.
    pub count: u32,
}

/// One mesh drawn once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Draw {
    /// The geometry.
    pub mesh: MeshHandle,
    /// Which of the mesh's submeshes to draw, or [`Draw::ALL_SUBMESHES`].
    pub submesh: u32,
    /// The surface.
    pub material: MaterialHandle,
    /// Model space to world space.
    pub transform: Mat4,
    /// Linear tint with straight alpha, multiplied into the material's
    /// base colour for this draw only.
    pub color: [f32; 4],
    /// The joint palette of a skinned mesh; without one the bind pose is drawn.
    pub joints: Option<JointRange>,
    /// Layer bits; a view draws it when the masks intersect.
    pub layers: u32,
    /// Whether the draw casts shadows (the material must allow it too).
    pub cast_shadows: bool,
    /// Nudges the order among transparent draws; larger draws later.
    pub sort_bias: i16,
    /// World-space bounds used for culling instead of the computed ones.
    /// Without it a static mesh uses its transformed box, and a skinned
    /// mesh the union of its bind-pose box carried by every joint of its
    /// palette, which always encloses the posed mesh but can be loose.
    pub bounds: Option<Aabb3>,
}

impl Draw {
    /// Draw every submesh with the one material.
    pub const ALL_SUBMESHES: u32 = u32::MAX;

    /// A draw of the whole mesh, untinted, on layer one, casting shadows.
    #[must_use]
    pub const fn new(mesh: MeshHandle, material: MaterialHandle, transform: Mat4) -> Self {
        Self {
            mesh,
            submesh: Self::ALL_SUBMESHES,
            material,
            transform,
            color: [1.0, 1.0, 1.0, 1.0],
            joints: None,
            layers: 1,
            cast_shadows: true,
            sort_bias: 0,
            bounds: None,
        }
    }
}

/// Where a view's picture goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ViewTarget {
    /// The target handed to the render call (the window or offscreen image).
    #[default]
    Output,
    /// A render target created by the renderer, sampled later as a texture.
    Texture(RenderTargetHandle),
}

/// What a view starts from.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum ViewClear {
    /// The environment's sky.
    #[default]
    Sky,
    /// One linear colour with straight alpha. On the output target the
    /// alpha is ignored; a render target keeps it, so a target cleared to
    /// a transparent colour can be composited over something else.
    Color([f32; 4]),
    /// Whatever earlier views left in the viewport; only depth is cleared.
    Keep,
}

/// How scene-referred colour is brought into display range when a view
/// resolves without a post-processing chain.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Tonemap {
    /// Clamp only.
    None,
    /// `x / (1 + x)` on luminance.
    Reinhard,
    /// A filmic curve with a soft shoulder.
    #[default]
    Aces,
}

/// What a view shows in place of the finished picture, for inspecting
/// materials, lighting and the renderer's own bookkeeping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum DebugView {
    /// The ordinary picture.
    #[default]
    Shaded,
    /// Base colour after textures, vertex colours and tints.
    BaseColor,
    /// World-space shading normals, as `n * 0.5 + 0.5`.
    Normals,
    /// Roughness as grey.
    Roughness,
    /// Metalness as grey.
    Metallic,
    /// Lighting alone: every surface shaded as mid grey.
    Lighting,
    /// How many local lights each fragment's cluster holds: dark blue for
    /// none, blue through green to red at sixteen or more.
    LightCount,
    /// Which sun shadow cascade covers each fragment: red, green, blue,
    /// yellow, and grey beyond the shadowed distance.
    Cascades,
}

/// One camera rendering into a target.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// World space to view space.
    pub view: Mat4,
    /// View space to clip space: clip Y down, depth reversed (near is one).
    pub projection: Mat4,
    /// Where the picture goes.
    pub target: ViewTarget,
    /// The part of the target drawn into: x, y, width, height as
    /// fractions of the target, origin at the top left.
    pub viewport: [f32; 4],
    /// Layer mask; draws, lights and billboards whose layers intersect it are seen.
    pub layers: u32,
    /// Views are rendered in ascending order, then by position in the list.
    pub order: i32,
    /// What the view starts from.
    pub clear: ViewClear,
    /// Render a depth and normal prepass before the colour pass.
    pub prepass: bool,
    /// Whether shadows are rendered and applied for this view.
    pub shadows: bool,
    /// Whether the frame's debug drawing and billboards appear in this view.
    pub debug: bool,
    /// Linear multiplier applied to scene colour before tone mapping.
    pub exposure: f32,
    /// The curve used when the view resolves to its target.
    pub tonemap: Tonemap,
    /// Replaces the shaded picture with a diagnostic one.
    pub debug_view: DebugView,
}

impl View {
    /// A full-target view of every layer.
    #[must_use]
    pub const fn new(view: Mat4, projection: Mat4) -> Self {
        Self {
            view,
            projection,
            target: ViewTarget::Output,
            viewport: [0.0, 0.0, 1.0, 1.0],
            layers: u32::MAX,
            order: 0,
            clear: ViewClear::Sky,
            prepass: false,
            shadows: true,
            debug: true,
            exposure: 1.0,
            tonemap: Tonemap::Aces,
            debug_view: DebugView::Shaded,
        }
    }
}

/// Shadow settings of the sun.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SunShadows {
    /// How many cascades split the shadowed distance, `1..=4`.
    pub cascades: u32,
    /// How far from the camera shadows reach, metres.
    pub distance: f32,
    /// Where the cascade splits fall: zero spaces them evenly, one logarithmically.
    pub split_lambda: f32,
    /// Depth offset away from the light, in shadow texels.
    pub constant_bias: f32,
    /// Extra depth offset on surfaces steep to the light, in texels per unit slope.
    pub slope_bias: f32,
    /// Offset of the lookup position along the surface normal, in shadow texels.
    pub normal_bias: f32,
    /// Radius of the filter disc, in shadow texels.
    pub softness: f32,
    /// How dark a shadow is: zero leaves the surface lit, one removes all direct light.
    pub strength: f32,
    /// The colour direct light takes in full shadow (black removes it).
    pub tint: [f32; 3],
    /// The fraction of `distance` over which shadows fade out at their far end.
    pub fade: f32,
    /// How far behind the visible volume (towards the sun) geometry still casts, metres.
    pub caster_extrusion: f32,
}

impl Default for SunShadows {
    fn default() -> Self {
        Self {
            cascades: 4,
            distance: 80.0,
            split_lambda: 0.75,
            constant_bias: 1.0,
            slope_bias: 2.0,
            normal_bias: 1.5,
            softness: 1.5,
            strength: 1.0,
            tint: [0.0, 0.0, 0.0],
            fade: 0.1,
            caster_extrusion: 100.0,
        }
    }
}

/// The sun: parallel light from one direction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectionalLight {
    /// The direction the light travels (from the sun towards the scene).
    pub direction: Vec3,
    /// Linear colour.
    pub color: [f32; 3],
    /// Brightness multiplier on the colour.
    pub illuminance: f32,
    /// Shadow settings; `None` casts none.
    pub shadows: Option<SunShadows>,
}

impl Default for DirectionalLight {
    fn default() -> Self {
        Self {
            direction: Vec3::new(-0.4, -0.8, -0.45),
            color: [1.0, 0.96, 0.9],
            illuminance: 3.0,
            shadows: None,
        }
    }
}

/// Shadow settings of a point or spot light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocalShadows {
    /// Depth offset away from the light, in shadow texels.
    pub constant_bias: f32,
    /// Offset of the lookup position along the surface normal, in shadow texels.
    pub normal_bias: f32,
    /// Radius of the filter disc, in shadow texels.
    pub softness: f32,
    /// How dark the shadow is, `0..=1`.
    pub strength: f32,
}

impl Default for LocalShadows {
    fn default() -> Self {
        Self {
            constant_bias: 1.5,
            normal_bias: 1.5,
            softness: 1.0,
            strength: 1.0,
        }
    }
}

/// Light from a point in every direction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointLight {
    /// World position.
    pub position: Vec3,
    /// Linear colour.
    pub color: [f32; 3],
    /// Brightness multiplier on the colour (radiance at one metre).
    pub intensity: f32,
    /// Distance at which the light has faded to nothing, metres. A finite
    /// range of zero or less lights nothing: the light is left out quietly
    /// (a light faded out through its range is not an error).
    pub range: f32,
    /// Shadow settings; `None` casts none.
    pub shadows: Option<LocalShadows>,
    /// Layer bits; a view applies the light when the masks intersect.
    pub layers: u32,
}

impl Default for PointLight {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
            color: [1.0, 1.0, 1.0],
            intensity: 10.0,
            range: 8.0,
            shadows: None,
            layers: u32::MAX,
        }
    }
}

/// Light from a point inside a cone.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpotLight {
    /// World position.
    pub position: Vec3,
    /// The direction the cone points.
    pub direction: Vec3,
    /// Linear colour.
    pub color: [f32; 3],
    /// Brightness multiplier on the colour (radiance at one metre on the axis).
    pub intensity: f32,
    /// Distance at which the light has faded to nothing, metres. A finite
    /// range of zero or less lights nothing: the light is left out quietly
    /// (a light faded out through its range is not an error).
    pub range: f32,
    /// Half angle inside which the light is at full strength, radians.
    pub inner_angle: f32,
    /// Half angle at which the light has faded to nothing, radians.
    pub outer_angle: f32,
    /// Shadow settings; `None` casts none.
    pub shadows: Option<LocalShadows>,
    /// Layer bits; a view applies the light when the masks intersect.
    pub layers: u32,
}

impl Default for SpotLight {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
            direction: Vec3::new(0.0, -1.0, 0.0),
            color: [1.0, 1.0, 1.0],
            intensity: 20.0,
            range: 12.0,
            inner_angle: 0.35,
            outer_angle: 0.6,
            shadows: None,
            layers: u32::MAX,
        }
    }
}

/// A light with a position.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Light {
    /// Shines in every direction.
    Point(PointLight),
    /// Shines inside a cone.
    Spot(SpotLight),
}

/// Light that arrives from everywhere.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Ambient {
    /// The same from every direction.
    Constant([f32; 3]),
    /// Blended between the ground colour (from below) and the sky colour (from above).
    Hemisphere {
        /// Light arriving from straight up.
        sky: [f32; 3],
        /// Light arriving from straight down.
        ground: [f32; 3],
    },
    /// Three colours: from above, from the horizon and from below.
    Trilight {
        /// Light arriving from straight up.
        sky: [f32; 3],
        /// Light arriving from the horizon.
        equator: [f32; 3],
        /// Light arriving from straight down.
        ground: [f32; 3],
    },
    /// Nine second-order spherical harmonic coefficients of the incoming
    /// radiance, in the usual order (`L00`, `L1-1`, `L10`, `L11`, `L2-2`,
    /// `L2-1`, `L20`, `L21`, `L22`); the shader evaluates irradiance.
    SphericalHarmonics([[f32; 3]; 9]),
}

impl Default for Ambient {
    fn default() -> Self {
        Self::Hemisphere {
            sky: [0.25, 0.32, 0.45],
            ground: [0.12, 0.11, 0.1],
        }
    }
}

/// The sun's visible disc in a gradient sky; it follows [`Frame::sun`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SunDisc {
    /// Angular radius of the disc, radians.
    pub angular_radius: f32,
    /// Brightness of the disc relative to the sun's colour.
    pub intensity: f32,
    /// Strength of the soft glow around the disc.
    pub glow: f32,
}

impl Default for SunDisc {
    fn default() -> Self {
        Self {
            angular_radius: 0.02,
            intensity: 20.0,
            glow: 0.25,
        }
    }
}

/// What is seen where no geometry is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sky {
    /// One linear colour.
    Color([f32; 3]),
    /// A vertical gradient with an optional sun.
    Gradient {
        /// Colour straight up.
        zenith: [f32; 3],
        /// Colour at the horizon.
        horizon: [f32; 3],
        /// Colour below the horizon.
        ground: [f32; 3],
        /// How quickly the horizon colour gives way to the zenith; one is
        /// linear in elevation, larger keeps the horizon band thinner.
        horizon_sharpness: f32,
        /// The sun's disc, drawn when the frame has a sun.
        sun_disc: Option<SunDisc>,
    },
    /// A cube texture.
    Cube {
        /// The cube texture.
        texture: TextureHandle,
        /// Brightness multiplier.
        intensity: f32,
        /// Rotation about the world up axis, radians.
        rotation_y: f32,
    },
    /// A latitude-longitude panorama.
    Equirect {
        /// The panorama texture.
        texture: TextureHandle,
        /// Brightness multiplier.
        intensity: f32,
        /// Rotation about the world up axis, radians.
        rotation_y: f32,
    },
}

impl Default for Sky {
    fn default() -> Self {
        Self::Gradient {
            zenith: [0.12, 0.28, 0.62],
            horizon: [0.62, 0.74, 0.88],
            ground: [0.22, 0.2, 0.18],
            horizon_sharpness: 2.5,
            sun_disc: Some(SunDisc::default()),
        }
    }
}

/// How fog thickens with distance.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FogMode {
    /// No fog.
    #[default]
    Off,
    /// Rises linearly from `start` to `end`.
    Linear,
    /// `1 - exp(-density * distance)` beyond `start`.
    Exponential,
    /// `1 - exp(-(density * distance)^2)` beyond `start`.
    ExponentialSquared,
}

/// Fog that pools below a height.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeightFog {
    /// World height at and below which the fog is at full density.
    pub base: f32,
    /// How quickly density falls with height above `base`, per metre.
    pub falloff: f32,
    /// Density at and below `base`, per metre.
    pub density: f32,
}

/// Distance and height fog applied while shading.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fog {
    /// How fog thickens with distance.
    pub mode: FogMode,
    /// Linear fog colour.
    pub color: [f32; 3],
    /// Distance at which fog begins, metres.
    pub start: f32,
    /// Distance at which linear fog is complete, metres.
    pub end: f32,
    /// Density of the exponential modes, per metre.
    pub density: f32,
    /// The most fog may cover, `0..=1`.
    pub max_opacity: f32,
    /// Additional fog that pools below a height.
    pub height: Option<HeightFog>,
    /// Whether the sky is fogged too (towards the horizon).
    pub affect_sky: bool,
    /// How strongly the sun's colour tints fog seen towards the sun, `0..=1`.
    pub sun_scatter: f32,
}

impl Default for Fog {
    fn default() -> Self {
        Self {
            mode: FogMode::Off,
            color: [0.6, 0.7, 0.82],
            start: 10.0,
            end: 200.0,
            density: 0.01,
            max_opacity: 1.0,
            height: None,
            affect_sky: false,
            sun_scatter: 0.0,
        }
    }
}

/// Everything around the scene: ambient light, sky and fog.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Environment {
    /// Light arriving from everywhere.
    pub ambient: Ambient,
    /// Multiplier on the ambient light.
    pub ambient_intensity: f32,
    /// What is seen where no geometry is.
    pub sky: Sky,
    /// Distance and height fog.
    pub fog: Fog,
}

impl Default for Environment {
    fn default() -> Self {
        Self {
            ambient: Ambient::default(),
            ambient_intensity: 1.0,
            sky: Sky::default(),
            fog: Fog::default(),
        }
    }
}

/// How a billboard is composited.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum BillboardBlend {
    /// Straight alpha over what is behind.
    #[default]
    Alpha,
    /// Added to what is behind.
    Additive,
}

/// A camera-facing textured quad in the world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Billboard {
    /// World position of the quad's centre.
    pub position: Vec3,
    /// Width and height, metres.
    pub size: [f32; 2],
    /// Linear colour with straight alpha, multiplied into the texture.
    pub color: [f32; 4],
    /// The texture; `None` is plain white.
    pub texture: Option<TextureHandle>,
    /// How the texture is read; `None` is the renderer's default sampler.
    pub sampler: Option<SamplerHandle>,
    /// The part of the texture shown: `u0, v0, u1, v1`.
    pub uv_rect: [f32; 4],
    /// Rotation about the viewing axis, radians.
    pub rotation: f32,
    /// A world axis the quad's vertical edge stays aligned to (trees,
    /// beams); `None` faces the camera fully.
    pub axis: Option<Vec3>,
    /// How it is composited.
    pub blend: BillboardBlend,
    /// Whether the scene can hide it.
    pub depth: DebugDepth,
    /// Layer bits; a view draws it when the masks intersect.
    pub layers: u32,
}

impl Default for Billboard {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
            size: [1.0, 1.0],
            color: [1.0, 1.0, 1.0, 1.0],
            texture: None,
            sampler: None,
            uv_rect: [0.0, 0.0, 1.0, 1.0],
            rotation: 0.0,
            axis: None,
            blend: BillboardBlend::Alpha,
            depth: DebugDepth::Tested,
            layers: u32::MAX,
        }
    }
}

/// One frame's worth of scene, refilled by the caller every frame.
///
/// Nothing here can stop a frame. A light, draw, view, billboard or debug
/// line whose placement is not finite is left out and counted; any other
/// number that is not finite or lies outside its range is replaced by the
/// nearest sensible value and counted
/// ([`FrameStats`](crate::FrameStats): `views_invalid`, `draws_invalid`,
/// `lights_invalid`, `overlays_invalid`, `values_sanitized`).
///
/// Keep one and call [`Frame::clear`] at the start of each frame: the
/// lists keep their capacity, so a steady scene allocates nothing.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    /// The cameras.
    pub views: Vec<View>,
    /// The meshes to draw.
    pub draws: Vec<Draw>,
    /// Joint palettes back to back: each matrix takes a bind-pose vertex
    /// in model space to its posed place in model space.
    pub joints: Vec<Mat4>,
    /// The sun.
    pub sun: Option<DirectionalLight>,
    /// Point and spot lights.
    pub lights: Vec<Light>,
    /// Ambient light, sky and fog.
    pub environment: Environment,
    /// Immediate lines and wire shapes.
    pub debug: DebugDraw,
    /// Camera-facing quads.
    pub billboards: Vec<Billboard>,
    /// Seconds since some fixed moment, supplied by the caller.
    pub time: f32,
    /// Seconds since the previous frame, supplied by the caller; drives
    /// the post chain's exposure adaptation and animated noise.
    pub dt: f32,
    /// Post-processing for the views that render to the output target.
    /// `None` resolves them with each view's own exposure and tone curve
    /// and nothing else.
    pub post: Option<renew_post::PostSettings>,
}

impl Frame {
    /// An empty frame with the default environment.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Empties the per-frame lists, keeping their capacity. The sun and
    /// the environment are left as they are.
    pub fn clear(&mut self) {
        self.views.clear();
        self.draws.clear();
        self.joints.clear();
        self.lights.clear();
        self.debug.clear();
        self.billboards.clear();
    }

    /// Adds a draw and returns it for further changes.
    pub fn draw(
        &mut self,
        mesh: MeshHandle,
        material: MaterialHandle,
        transform: Mat4,
    ) -> &mut Draw {
        let index = self.draws.len();
        self.draws.push(Draw::new(mesh, material, transform));
        &mut self.draws[index]
    }

    /// Adds a skinned draw with its joint palette.
    pub fn draw_skinned(
        &mut self,
        mesh: MeshHandle,
        material: MaterialHandle,
        transform: Mat4,
        palette: &[Mat4],
    ) -> &mut Draw {
        let joints = self.push_joints(palette);
        let draw = self.draw(mesh, material, transform);
        draw.joints = Some(joints);
        draw
    }

    /// Adds one draw per material run of a mesh: run `i` of `submeshes`
    /// (from [`Renderer::mesh_submeshes`](crate::Renderer::mesh_submeshes))
    /// is drawn with `materials[submeshes[i].material]`, or with the last
    /// material when the run names a slot beyond the list. Nothing is
    /// drawn when `materials` is empty.
    pub fn draw_model(
        &mut self,
        mesh: MeshHandle,
        submeshes: &[renew_mesh::Submesh],
        materials: &[MaterialHandle],
        transform: Mat4,
        joints: Option<JointRange>,
    ) {
        let Some(&fallback) = materials.last() else {
            return;
        };
        for (index, run) in submeshes.iter().enumerate() {
            let material = materials
                .get(run.material as usize)
                .copied()
                .unwrap_or(fallback);
            let draw = self.draw(mesh, material, transform);
            draw.submesh = u32::try_from(index).unwrap_or(u32::MAX);
            draw.joints = joints;
        }
    }

    /// Appends a joint palette and returns where it landed.
    pub fn push_joints(&mut self, palette: &[Mat4]) -> JointRange {
        let first = u32::try_from(self.joints.len()).unwrap_or(u32::MAX);
        self.joints.extend_from_slice(palette);
        JointRange {
            first,
            count: u32::try_from(palette.len()).unwrap_or(u32::MAX),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(first_index: u32, material: u32) -> renew_mesh::Submesh {
        renew_mesh::Submesh {
            first_index,
            index_count: 3,
            material,
        }
    }

    #[test]
    fn a_model_draws_each_run_with_its_slot_or_the_last_material() {
        let mesh = MeshHandle::from_parts(3, 1);
        let (stone, wood) = (
            MaterialHandle::from_parts(0, 1),
            MaterialHandle::from_parts(1, 1),
        );
        let joints = JointRange { first: 2, count: 4 };
        let mut frame = Frame::new();
        let at = Mat4::from_translation(Vec3::new(1.0, 2.0, 3.0));
        frame.draw_model(
            mesh,
            &[run(0, 1), run(3, 0), run(6, 7)],
            &[stone, wood],
            at,
            Some(joints),
        );
        let drawn: Vec<(u32, MaterialHandle)> = frame
            .draws
            .iter()
            .map(|draw| (draw.submesh, draw.material))
            .collect();
        // The third run names a slot the list does not have: the last one.
        assert_eq!(drawn, [(0, wood), (1, stone), (2, wood)]);
        assert!(
            frame.draws.iter().all(|draw| draw.mesh == mesh
                && draw.transform == at
                && draw.joints == Some(joints))
        );
        // No materials at all: nothing to draw the runs with.
        frame.clear();
        frame.draw_model(mesh, &[run(0, 0)], &[], at, None);
        assert_eq!(frame.draws, []);
    }
}
