//! 2D lighting: point and spot lights with falloff, ambient light,
//! normal-mapped sprites and tiles, and soft shadows cast by occluder
//! polygons.
//!
//! Three passes before the colour pass, all owned here:
//!
//! 1. **Normals.** Lit sprites and tiles draw their world-space normals
//!    (from their normal maps) into a normal buffer.
//! 2. **Shadows.** Every shadow-casting light gets one row of a shadow
//!    map: four 90 degree, one-texel-tall perspective views around the
//!    light, into which the occluder edges are rasterised as depth. A
//!    straight edge stays straight under that projection, so the map is
//!    exact up to its resolution, and one draw per quadrant covers every
//!    edge near the light.
//! 3. **Light.** Each light is a quad drawn additively into a light
//!    buffer cleared to the ambient colour: distance falloff, the cone,
//!    N.L against the normal buffer where a normal map supplied the
//!    normal, and a filtered shadow-map lookup.
//!
//! The colour pass then multiplies every lit sprite by the light buffer
//! at its pixel. The buffers cover the view and may be smaller than it
//! (half-resolution lighting is a quarter of the cost and usually
//! invisible); they are sampled by the pixel's place in the view.

use renew_math::{Color, Rect, Vec2};
use renew_rhi::{
    BindEntry, BindGroup, BindGroupLayout, BlendState, BufferWrite, ColorTarget, ColorTargetState,
    DepthStencilState, DepthTarget, Device, Draw, DrawList, Extent, Format, FramePass,
    GraphicsPipeline, GraphicsPipelineDesc, Image, ImageDesc, LayoutEntry, Sampler, SamplerInfo,
    Stages, StepMode, Stream, Target, VertexAttr, VertexFormat, VertexLayout, Viewport, Wrap,
};

use crate::Render2dError;
use crate::camera::Camera2d;
use crate::world::{NORMAL_FORMAT, Renderer2d, f32_bytes};

static LIGHT_VS: &[u8] = include_bytes!("../shaders/light.vert.spv");
static LIGHT_FS: &[u8] = include_bytes!("../shaders/light.frag.spv");
static SHADOW_VS: &[u8] = include_bytes!("../shaders/shadow.vert.spv");

/// The light buffer's format: linear, signed and past one, so lights
/// add up beyond white and a negative light can take light away.
pub const LIGHT_FORMAT: Format = Format::Rgba16Float;

/// The near distance of the shadow projection as a fraction of the
/// light's radius: occluders closer than this to the light cast nothing.
const NEAR_FRACTION: f32 = 1.0 / 1024.0;

const LIGHT_STRIDE_BYTES: u32 = 64;
const EDGE_STRIDE_BYTES: u32 = 32;
const LIGHT_STRIDE: usize = LIGHT_STRIDE_BYTES as usize;
const EDGE_STRIDE: usize = EDGE_STRIDE_BYTES as usize;

const LIGHT_ATTRIBUTES: [VertexAttr; 4] = [
    VertexAttr {
        location: 0,
        format: VertexFormat::Float32x4,
        offset: 0,
    },
    VertexAttr {
        location: 1,
        format: VertexFormat::Float32x4,
        offset: 16,
    },
    VertexAttr {
        location: 2,
        format: VertexFormat::Float32x4,
        offset: 32,
    },
    VertexAttr {
        location: 3,
        format: VertexFormat::Float32x4,
        offset: 48,
    },
];

const EDGE_ATTRIBUTES: [VertexAttr; 2] = [
    VertexAttr {
        location: 0,
        format: VertexFormat::Float32x4,
        offset: 0,
    },
    VertexAttr {
        location: 1,
        format: VertexFormat::Float32x4,
        offset: 16,
    },
];

/// What shape of light a [`Light2d`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LightKind {
    /// Light in every direction from a point, out to a radius.
    #[default]
    Point,
    /// Light from a point inside a cone around `direction`.
    Spot,
    /// Light over the whole view from far away (a sun, a moon): no
    /// position, no falloff, no shadows. `direction` is the way the light
    /// travels across the plane and `height` how steeply it falls, which
    /// is all a normal map sees of it.
    Directional,
}

/// A light in the world plane.
///
/// Brightness falls from full at `inner_radius` to zero at `radius` as
/// `(1 - t)^falloff`, `t` running 0..1 between the two. A spot light
/// also fades from its inner cone to its outer one. `height` lifts the
/// light off the plane for normal-mapped surfaces: low lights rake
/// across bumps, high ones flatten them. A surface without a normal map
/// takes the falloff alone.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct Light2d {
    /// Point, spot or directional.
    pub kind: LightKind,
    /// World position.
    pub position: Vec2,
    /// Where the light reaches zero, world units.
    pub radius: f32,
    /// Where the light starts to fall, world units (0..radius).
    pub inner_radius: f32,
    /// The falloff exponent: 1 linear, 2 (the default) soft, higher
    /// tighter around the centre.
    pub falloff: f32,
    /// Linear colour.
    pub color: Color,
    /// Multiplies the colour; negative values remove light.
    pub intensity: f32,
    /// Height above the plane for normal mapping, world units: a quarter
    /// of the radius by default. At 0 a normal-mapped surface facing the
    /// viewer gets no light at all, as in any N.L model.
    pub height: f32,
    /// The cone's centre direction (y down) for a spot light; the way the
    /// light travels for a directional one.
    pub direction: Vec2,
    /// A spot light's full outer and inner cone angles in radians.
    pub cone: [f32; 2],
    /// Shadow softness in shadow-map texels (0 = hard), or `None` for a
    /// light that casts no shadows.
    pub shadows: Option<f32>,
    /// How dark shadows are: 1 blocks all of this light, 0 none.
    pub shadow_strength: f32,
}

impl Light2d {
    /// A point light at `position` reaching `radius` world units, a
    /// quarter of its radius above the plane (so a normal-mapped surface
    /// facing the viewer is lit; at height 0 it would be black).
    #[must_use]
    pub const fn point(position: Vec2, radius: f32, color: Color) -> Self {
        Self {
            kind: LightKind::Point,
            position,
            radius,
            inner_radius: 0.0,
            falloff: 2.0,
            color,
            intensity: 1.0,
            height: radius * 0.25,
            direction: Vec2::X,
            cone: [core::f32::consts::TAU, core::f32::consts::TAU],
            shadows: None,
            shadow_strength: 1.0,
        }
    }

    /// A spot light pointing along `direction` with a cone `angle`
    /// radians wide, fading in from half that angle, a quarter of its
    /// radius above the plane.
    #[must_use]
    pub const fn spot(
        position: Vec2,
        radius: f32,
        color: Color,
        direction: Vec2,
        angle: f32,
    ) -> Self {
        let mut light = Self::point(position, radius, color);
        light.kind = LightKind::Spot;
        light.direction = direction;
        light.cone = [angle, angle * 0.5];
        light
    }

    /// A light over the whole view travelling along `direction`, falling
    /// from `height` (larger is steeper; see [`LightKind::Directional`]).
    #[must_use]
    pub const fn directional(direction: Vec2, height: f32, color: Color) -> Self {
        let mut light = Self::point(Vec2::ZERO, f32::INFINITY, color);
        light.kind = LightKind::Directional;
        light.direction = direction;
        light.height = height;
        light
    }

    /// The same light at `intensity` times its colour.
    #[must_use]
    pub const fn intensity(mut self, intensity: f32) -> Self {
        self.intensity = intensity;
        self
    }

    /// Full brightness out to `inner` world units.
    #[must_use]
    pub const fn inner_radius(mut self, inner: f32) -> Self {
        self.inner_radius = inner;
        self
    }

    /// The falloff exponent.
    #[must_use]
    pub const fn falloff(mut self, exponent: f32) -> Self {
        self.falloff = exponent;
        self
    }

    /// Lift the light `height` world units off the plane.
    #[must_use]
    pub const fn height(mut self, height: f32) -> Self {
        self.height = height;
        self
    }

    /// The cone's full outer and inner angles in radians.
    #[must_use]
    pub const fn cone(mut self, outer: f32, inner: f32) -> Self {
        self.cone = [outer, inner];
        self
    }

    /// Cast shadows from occluders, `softness` shadow-map texels wide.
    #[must_use]
    pub const fn shadows(mut self, softness: f32) -> Self {
        self.shadows = Some(softness);
        self
    }

    /// How much of this light a shadow blocks, 0..1.
    #[must_use]
    pub const fn shadow_strength(mut self, strength: f32) -> Self {
        self.shadow_strength = strength;
        self
    }

    /// The 64-byte record `light.vert` reads, with its shadow-map row.
    fn record(&self, row: Option<u32>) -> [f32; 16] {
        // The cone lanes double as the kind: -2 a point, -3 the sun.
        let (cos_outer, cos_inner) = match self.kind {
            LightKind::Spot => (
                (self.cone[0] * 0.5).cos(),
                (self.cone[1].min(self.cone[0]) * 0.5).cos(),
            ),
            LightKind::Point => (-2.0, -2.0),
            LightKind::Directional => (-3.0, -3.0),
        };
        let row = if self.kind == LightKind::Directional {
            None
        } else {
            row
        };
        let direction = self.direction.normalize_or(Vec2::X);
        let scale = self.intensity;
        #[allow(
            clippy::cast_precision_loss,
            reason = "shadow rows are bounded by the map height"
        )]
        let row = row.map_or(-1.0, |row| row as f32);
        [
            self.position.x,
            self.position.y,
            self.radius,
            self.inner_radius.clamp(0.0, self.radius),
            self.color.r * scale,
            self.color.g * scale,
            self.color.b * scale,
            self.falloff.max(0.0),
            direction.x,
            direction.y,
            cos_outer,
            cos_inner,
            row,
            self.shadows.unwrap_or(0.0).max(0.0),
            self.height,
            self.shadow_strength.clamp(0.0, 1.0),
        ]
    }
}

/// Which edges of an occluder cast shadows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OccluderCasting {
    /// Every edge: the occluder and everything behind it is dark.
    #[default]
    AllEdges,
    /// Only edges facing away from the light: the occluder's own body
    /// stays lit and the shadow starts at its far side (a wall lit on
    /// its face, a crate lit on top). Needs a closed polygon, or an open
    /// one whose outside is to the left of its direction of travel on
    /// screen.
    BackEdges,
}

/// The sizes the lighting is built at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct LightingDesc {
    /// The normal and light buffers' size in texels; the view's size for
    /// full resolution, half of it for a quarter of the cost.
    pub extent: Extent,
    /// Shadow-map texels per quadrant per light: angular resolution.
    pub shadow_resolution: u32,
    /// How many lights can cast shadows in one frame (rows of the map);
    /// lights past this draw unshadowed and are counted.
    pub max_shadow_lights: u32,
}

impl LightingDesc {
    /// Buffers of `extent`, 512 texels per quadrant, 32 shadowed lights.
    #[must_use]
    pub const fn new(extent: Extent) -> Self {
        Self {
            extent,
            shadow_resolution: 512,
            max_shadow_lights: 32,
        }
    }

    /// Shadow-map texels per quadrant per light.
    #[must_use]
    pub const fn shadow_resolution(mut self, texels: u32) -> Self {
        self.shadow_resolution = texels;
        self
    }

    /// How many lights can cast shadows in one frame.
    #[must_use]
    pub const fn max_shadow_lights(mut self, lights: u32) -> Self {
        self.max_shadow_lights = lights;
        self
    }
}

/// What the last `prepare` drew.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LightStats {
    /// Lights drawn.
    pub lights: u32,
    /// Lights skipped because nothing of them was in view.
    pub culled: u32,
    /// Lights that cast shadows.
    pub shadowed: u32,
    /// Lights that asked for shadows past `max_shadow_lights`.
    pub shadow_overflow: u32,
    /// Occluder edges pushed.
    pub edges: u32,
    /// Edge instances drawn into the shadow map (an edge near several
    /// lights counts once per light).
    pub shadow_edges: u32,
}

#[derive(Clone, Copy)]
struct ShadowJob {
    position: Vec2,
    near: f32,
    row: u32,
    first: u32,
    count: u32,
}

#[derive(Clone, Copy)]
struct Edge {
    a: Vec2,
    b: Vec2,
    rule: f32,
    outward: Vec2,
}

/// The lighting for one view: its buffers, lights and occluders, and
/// the three passes that fill the light buffer.
///
/// Per frame: [`Self::begin`] with the ambient colour, push lights and
/// occluders, [`Self::prepare`] with the view's camera, then put
/// [`Self::normal_pass`] (with the scenes' and layers' normal draws),
/// [`Self::shadow_pass`] and [`Self::light_pass`] in the frame before
/// the colour pass, and [`Self::writes`] in its writes.
pub struct Lighting2d {
    desc: LightingDesc,
    normal: Image,
    light: Image,
    shadow: Image,
    pass_layout: BindGroupLayout,
    pass_group: BindGroup,
    light_group: BindGroup,
    light_layout: BindGroupLayout,
    nearest: Sampler,
    linear: Sampler,
    shadow_sampler: Sampler,
    light_pipeline: GraphicsPipeline,
    shadow_pipeline: GraphicsPipeline,
    ambient: Color,
    lights: Vec<Light2d>,
    edges: Vec<Edge>,
    shadow_jobs: Vec<ShadowJob>,
    rank: Vec<(f32, u32)>,
    rows_of: Vec<u32>,
    grid: EdgeGrid,
    light_stream: Stream,
    edge_stream: Stream,
    shadow_draws: DrawList,
    light_draws: DrawList,
    stats: LightStats,
}

impl Lighting2d {
    /// Buffers and pipelines for `desc`, sampled by `renderer`'s lit
    /// draws.
    ///
    /// # Errors
    ///
    /// [`Render2dError::TextureBytes`] never; the rendering crate's
    /// errors creating the images, samplers, layouts, pipelines or
    /// streams.
    pub fn new(
        device: &Device,
        renderer: &Renderer2d,
        desc: &LightingDesc,
    ) -> Result<Self, Render2dError> {
        let desc = LightingDesc {
            extent: Extent {
                width: desc.extent.width.max(1),
                height: desc.extent.height.max(1),
            },
            // The map is four quadrants wide and a row per light tall,
            // and may not exceed the device's image size either way.
            shadow_resolution: desc
                .shadow_resolution
                .clamp(16, (device.limits().max_image_dimension / 4).max(16)),
            max_shadow_lights: desc
                .max_shadow_lights
                .clamp(1, device.limits().max_image_dimension.max(1)),
        };
        let nearest = device.create_sampler_with(&SamplerInfo::nearest())?;
        let linear = device.create_sampler_with(&SamplerInfo::linear().wrap(Wrap::ClampToEdge))?;
        // Repeating across the row: the row runs once around the light,
        // so a filter tap past one end reads the other.
        let shadow_sampler = device.create_sampler_with(&SamplerInfo::shadow().wrap_uvw(
            Wrap::Repeat,
            Wrap::ClampToEdge,
            Wrap::ClampToEdge,
        ))?;
        let pass_layout = device.create_bind_group_layout(&[
            LayoutEntry::sampled(0, Stages::FRAGMENT),
            LayoutEntry::sampled(1, Stages::FRAGMENT),
        ])?;
        let light_layouts = [VertexLayout {
            stride: LIGHT_STRIDE_BYTES,
            step: StepMode::Instance,
            attributes: &LIGHT_ATTRIBUTES,
        }];
        let light_targets = [ColorTargetState::blended(
            LIGHT_FORMAT,
            BlendState::ADDITIVE,
        )];
        let light_pipeline = device.create_graphics_pipeline(
            &GraphicsPipelineDesc::new(LIGHT_VS, LIGHT_FS)
                .vertex_layouts(&light_layouts)
                .bind_groups(&[&pass_layout])
                .push_constants(64)
                .color_targets(&light_targets),
        )?;
        let edge_layouts = [VertexLayout {
            stride: EDGE_STRIDE_BYTES,
            step: StepMode::Instance,
            attributes: &EDGE_ATTRIBUTES,
        }];
        let shadow_pipeline = device.create_graphics_pipeline(
            &GraphicsPipelineDesc::depth_only(SHADOW_VS)
                .vertex_layouts(&edge_layouts)
                .push_constants(16)
                .depth(DepthStencilState::new(Format::Depth32Float)),
        )?;
        let shadow = device.create_image(&ImageDesc::render_target(
            Format::Depth32Float,
            Extent {
                width: desc.shadow_resolution * 4,
                height: desc.max_shadow_lights,
            },
        ))?;
        let (normal, light, pass_group, light_group) = Self::buffers(
            device,
            desc.extent,
            &pass_layout,
            &renderer.light_layout,
            &nearest,
            &linear,
            &shadow,
            &shadow_sampler,
        )?;
        Ok(Self {
            desc,
            normal,
            light,
            shadow,
            pass_layout,
            pass_group,
            light_group,
            light_layout: renderer.light_layout.clone(),
            nearest,
            linear,
            shadow_sampler,
            light_pipeline,
            shadow_pipeline,
            ambient: Color::WHITE,
            lights: Vec::new(),
            edges: Vec::new(),
            shadow_jobs: Vec::new(),
            rank: Vec::new(),
            rows_of: Vec::new(),
            grid: EdgeGrid::default(),
            light_stream: device.create_stream(16 * 1024)?,
            edge_stream: device.create_stream(64 * 1024)?,
            shadow_draws: DrawList::new(),
            light_draws: DrawList::new(),
            stats: LightStats::default(),
        })
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "one call site; the pieces are all distinct"
    )]
    fn buffers(
        device: &Device,
        extent: Extent,
        pass_layout: &BindGroupLayout,
        light_layout: &BindGroupLayout,
        nearest: &Sampler,
        linear: &Sampler,
        shadow: &Image,
        shadow_sampler: &Sampler,
    ) -> Result<(Image, Image, BindGroup, BindGroup), Render2dError> {
        let normal = device.create_image(&ImageDesc::render_target(NORMAL_FORMAT, extent))?;
        let light = device.create_image(&ImageDesc::render_target(LIGHT_FORMAT, extent))?;
        let pass_group = device.create_bind_group(
            pass_layout,
            &[
                BindEntry::image(0, &normal, nearest),
                BindEntry::image(1, shadow, shadow_sampler),
            ],
        )?;
        let light_group =
            device.create_bind_group(light_layout, &[BindEntry::image(0, &light, linear)])?;
        Ok((normal, light, pass_group, light_group))
    }

    /// Rebuild the normal and light buffers at `extent` (the view was
    /// resized). Lights, occluders and the shadow map are kept.
    ///
    /// # Errors
    ///
    /// The rendering crate's errors creating the images or groups.
    pub fn resize(&mut self, device: &Device, extent: Extent) -> Result<(), Render2dError> {
        let extent = Extent {
            width: extent.width.max(1),
            height: extent.height.max(1),
        };
        let (normal, light, pass_group, light_group) = Self::buffers(
            device,
            extent,
            &self.pass_layout,
            &self.light_layout,
            &self.nearest,
            &self.linear,
            &self.shadow,
            &self.shadow_sampler,
        )?;
        self.normal = normal;
        self.light = light;
        self.pass_group = pass_group;
        self.light_group = light_group;
        self.desc.extent = extent;
        Ok(())
    }

    /// Start a frame lit by `ambient` everywhere: forget every light and
    /// occluder.
    pub fn begin(&mut self, ambient: Color) {
        self.ambient = ambient;
        self.lights.clear();
        self.edges.clear();
    }

    /// Add a light for this frame.
    pub fn push_light(&mut self, light: &Light2d) {
        self.lights.push(*light);
    }

    /// Add an occluder for this frame: the polygon through `points`
    /// (world units), closed back to its first point when `closed`.
    pub fn push_occluder(&mut self, points: &[Vec2], closed: bool, casting: OccluderCasting) {
        if points.len() < 2 {
            return;
        }
        // The outward side: for a closed polygon from its winding, so
        // either winding works; for an open one, the left of travel.
        let area: f32 = if closed {
            points
                .iter()
                .zip(points.iter().cycle().skip(1))
                .map(|(p, q)| p.x * q.y - q.x * p.y)
                .sum()
        } else {
            1.0
        };
        let sign = if area < 0.0 { -1.0 } else { 1.0 };
        let rule = match casting {
            OccluderCasting::AllEdges => 0.0,
            OccluderCasting::BackEdges => 1.0,
        };
        let count = if closed {
            points.len()
        } else {
            points.len() - 1
        };
        for i in 0..count {
            let a = points[i];
            let b = points[(i + 1) % points.len()];
            let e = b - a;
            self.edges.push(Edge {
                a,
                b,
                rule,
                outward: Vec2::new(e.y, -e.x) * sign,
            });
        }
    }

    /// Lights and occluders pushed since `begin`.
    #[must_use]
    pub fn counts(&self) -> (usize, usize) {
        (self.lights.len(), self.edges.len())
    }

    /// Cull the lights against the view of `camera` over `viewport`
    /// target pixels, assign shadow rows, bin the occluder edges near
    /// each shadowed light, and build the shadow and light draws.
    ///
    /// # Errors
    ///
    /// The rendering crate's errors growing the streams.
    pub fn prepare(
        &mut self,
        device: &Device,
        camera: &Camera2d,
        viewport: Vec2,
    ) -> Result<LightStats, Render2dError> {
        let visible = camera.visible_rect(viewport);
        let clip = camera.clip_from_world(viewport);
        let mut stats = LightStats {
            edges: u32::try_from(self.edges.len()).unwrap_or(u32::MAX),
            ..LightStats::default()
        };
        self.light_stream.clear();
        self.edge_stream.clear();
        self.shadow_draws.clear();
        self.light_draws.clear();
        self.bin(visible, &mut stats);
        self.light_stream.prepare(device)?;
        self.edge_stream.prepare(device)?;

        // The draws name the streams' buffers, so they are built only now
        // that a grown stream has its final buffer: one draw per quadrant
        // of each shadowed light, into that quadrant of its row.
        #[allow(
            clippy::cast_precision_loss,
            reason = "shadow-map sizes sit far below 2^24"
        )]
        let res = self.desc.shadow_resolution as f32;
        for job in &self.shadow_jobs {
            for quadrant in 0..4u8 {
                let q = f32::from(quadrant);
                #[allow(
                    clippy::cast_precision_loss,
                    reason = "rows are bounded by the map height"
                )]
                let row = job.row as f32;
                self.shadow_draws.push_with(
                    Draw::new(&self.shadow_pipeline)
                        .vertex_stream(0, self.edge_stream.buffer(), 0)
                        .vertices(0, 6)
                        .instances(job.first, job.count)
                        .viewport(Viewport::new(q * res, row, res, 1.0)),
                    &f32_bytes::<4, 16>([job.position.x, job.position.y, q, job.near]),
                );
            }
        }

        #[allow(
            clippy::cast_precision_loss,
            reason = "buffer sizes sit far below 2^24"
        )]
        let push = f32_bytes::<16, 64>([
            clip[0],
            clip[2],
            clip[4],
            0.0,
            clip[1],
            clip[3],
            clip[5],
            0.0,
            self.desc.extent.width as f32,
            self.desc.extent.height as f32,
            0.0,
            0.0,
            self.desc.shadow_resolution as f32,
            self.desc.max_shadow_lights as f32,
            NEAR_FRACTION,
            0.0,
        ]);
        if stats.lights > 0 {
            self.light_draws.push_with(
                Draw::new(&self.light_pipeline)
                    .bind(0, &self.pass_group)
                    .vertex_stream(0, self.light_stream.buffer(), 0)
                    .vertices(0, 6)
                    .instances(0, stats.lights),
                &push,
            );
        }
        self.stats = stats;
        Ok(stats)
    }

    /// Cull the lights, pack the visible ones, give the first
    /// `max_shadow_lights` shadowed ones a row, and pack the edges near
    /// each of those into the edge stream as one contiguous run.
    fn bin(&mut self, visible: Rect, stats: &mut LightStats) {
        self.shadow_jobs.clear();
        self.assign_rows(visible, stats);
        let use_grid = self.edges.len() > GRID_MIN_EDGES && stats.shadowed > 0;
        if use_grid {
            self.grid.build(&self.edges);
        }
        let mut edge_count = 0u32;
        for (index, light) in self.lights.iter().enumerate() {
            if !in_view(light, visible) {
                stats.culled += 1;
                continue;
            }
            let row = self
                .rows_of
                .get(index)
                .copied()
                .filter(|&row| row != NO_ROW);
            self.light_stream
                .push(&f32_bytes::<16, LIGHT_STRIDE>(light.record(row)));
            stats.lights += 1;
            let Some(row) = row else {
                continue;
            };
            let r = light.radius;
            let first = edge_count;
            let mut emit = |edge: &Edge| {
                if segment_distance_squared(light.position, edge.a, edge.b) < r * r {
                    self.edge_stream.push(&f32_bytes::<8, EDGE_STRIDE>([
                        edge.a.x,
                        edge.a.y,
                        edge.b.x,
                        edge.b.y,
                        edge.rule,
                        edge.outward.x,
                        edge.outward.y,
                        0.0,
                    ]));
                    edge_count += 1;
                }
            };
            if use_grid {
                let reach = Rect::from_center_size(light.position, Vec2::splat(r * 2.0));
                self.grid.query(reach, &self.edges, &mut emit);
            } else {
                self.edges.iter().for_each(&mut emit);
            }
            let count = edge_count - first;
            stats.shadow_edges += count;
            if count > 0 {
                self.shadow_jobs.push(ShadowJob {
                    position: light.position,
                    near: r * NEAR_FRACTION,
                    row,
                    first,
                    count,
                });
            }
        }
    }

    /// Give the shadow-map rows to the shadow-casting lights in view that
    /// matter most: the most light over the most of the view (the area of
    /// the light's square inside the view, times its brightness), ties by
    /// push order. Lights past the rows draw unshadowed and are counted.
    fn assign_rows(&mut self, visible: Rect, stats: &mut LightStats) {
        self.rank.clear();
        self.rows_of.clear();
        self.rows_of.resize(self.lights.len(), NO_ROW);
        for (index, light) in self.lights.iter().enumerate() {
            if light.shadows.is_none()
                || light.kind == LightKind::Directional
                || !in_view(light, visible)
            {
                continue;
            }
            let square = Rect::from_center_size(light.position, Vec2::splat(light.radius * 2.0));
            let covered = square.intersection(visible).map_or(0.0, Rect::area);
            let color = light.color;
            let brightness = light.intensity.abs() * color.r.max(color.g).max(color.b);
            let score = covered * brightness;
            let score = if score.is_nan() { 0.0 } else { score };
            self.rank
                .push((score, u32::try_from(index).unwrap_or(u32::MAX)));
        }
        self.rank
            .sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
        let rows = (self.desc.max_shadow_lights as usize).min(self.rank.len());
        for (row, &(_, index)) in (0u32..).zip(&self.rank[..rows]) {
            // The rank stores only indices into this frame's lights,
            // for which rows_of was sized before the sort.
            self.rows_of[index as usize] = row;
        }
        stats.shadowed = u32::try_from(rows).unwrap_or(u32::MAX);
        stats.shadow_overflow = u32::try_from(self.rank.len() - rows).unwrap_or(u32::MAX);
    }

    /// The light set the colour pass binds for lit draws.
    pub(crate) fn light_group(&self) -> &BindGroup {
        &self.light_group
    }

    /// The normal pass: clears the normal buffer. Add the lit draws of
    /// every scene and layer in this view with `.draws(..)`, in the
    /// order their colour draws go.
    #[must_use]
    pub fn normal_pass(&self) -> FramePass<'_> {
        FramePass::new(&[ColorTarget::clear(
            Target::image(&self.normal),
            renew_rhi::Color::new(0.0, 0.0, 0.0, 0.0),
        )])
    }

    /// The shadow pass: clears the shadow map and draws the occluders
    /// into the rows of the shadowed lights.
    #[must_use]
    pub fn shadow_pass(&self) -> FramePass<'_> {
        FramePass::new(&[])
            .depth(DepthTarget::clear(&self.shadow, 0.0))
            .draws(&self.shadow_draws)
    }

    /// The light pass: clears the light buffer to the ambient colour and
    /// adds every light in view.
    #[must_use]
    pub fn light_pass(&self) -> FramePass<'_> {
        let a = self.ambient;
        FramePass::new(&[ColorTarget::clear(
            Target::image(&self.light),
            renew_rhi::Color::new(a.r, a.g, a.b, 1.0),
        )])
        .draws(&self.light_draws)
    }

    /// The light and edge bytes, for `Frame::writes`.
    #[must_use]
    pub fn writes(&self) -> [BufferWrite<'_>; 2] {
        [self.light_stream.write(), self.edge_stream.write()]
    }

    /// The light buffer, for effects that want to read it (bloom from
    /// lights, debug views).
    #[must_use]
    pub fn light_image(&self) -> &Image {
        &self.light
    }

    /// The normal buffer.
    #[must_use]
    pub fn normal_image(&self) -> &Image {
        &self.normal
    }

    /// The shadow map: one row per shadowed light, four quadrants of
    /// `shadow_resolution` texels each, `near / distance` per texel.
    #[must_use]
    pub fn shadow_map(&self) -> &Image {
        &self.shadow
    }

    /// The sizes the lighting was built at.
    #[must_use]
    pub fn desc(&self) -> LightingDesc {
        self.desc
    }

    /// Counts from the last `prepare`.
    #[must_use]
    pub fn stats(&self) -> LightStats {
        self.stats
    }
}

impl core::fmt::Debug for Lighting2d {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Lighting2d")
            .field("desc", &self.desc)
            .field("lights", &self.lights.len())
            .field("edges", &self.edges.len())
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

/// Whether any of `light` can reach the `visible` rectangle.
fn in_view(light: &Light2d, visible: Rect) -> bool {
    let r = light.radius;
    !(r.is_nan()
        || r <= 0.0
        || light.position.x + r < visible.min.x
        || light.position.y + r < visible.min.y
        || light.position.x - r > visible.max.x
        || light.position.y - r > visible.max.y)
}

/// "This light has no shadow-map row."
const NO_ROW: u32 = u32::MAX;

/// Below this many edges every shadowed light tests every edge; above
/// it the edges are binned into a grid first.
const GRID_MIN_EDGES: usize = 64;

/// The most grid cells along one axis.
const GRID_MAX_SIDE: usize = 128;

/// A uniform grid over the frame's occluder edges, rebuilt each frame
/// a shadowed light needs it: each cell lists the edges whose bounding
/// box touches it, so a light tests only the edges near it. Every
/// buffer is reused.
#[derive(Default)]
struct EdgeGrid {
    origin: Vec2,
    inverse_cell: Vec2,
    side: [usize; 2],
    starts: Vec<u32>,
    items: Vec<u32>,
    /// The query an edge was last reported to, so an edge in several
    /// cells is reported once per query.
    stamps: Vec<u32>,
    query: u32,
}

impl EdgeGrid {
    fn cells_of(&self, rect: Rect) -> Option<([usize; 2], [usize; 2])> {
        let lo = (rect.min - self.origin) * self.inverse_cell;
        let hi = (rect.max - self.origin) * self.inverse_cell;
        if !(lo.is_finite() && hi.is_finite()) {
            return None;
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "clamped into the grid before the cast"
        )]
        let cell = |v: f32, side: usize| v.floor().clamp(0.0, (side - 1) as f32) as usize;
        if hi.x < 0.0 || hi.y < 0.0 {
            return None;
        }
        #[allow(clippy::cast_precision_loss, reason = "grid sides are at most 128")]
        let beyond = lo.x > self.side[0] as f32 || lo.y > self.side[1] as f32;
        if beyond {
            return None;
        }
        Some((
            [cell(lo.x, self.side[0]), cell(lo.y, self.side[1])],
            [cell(hi.x, self.side[0]), cell(hi.y, self.side[1])],
        ))
    }

    fn build(&mut self, edges: &[Edge]) {
        let mut lo = Vec2::splat(f32::INFINITY);
        let mut hi = Vec2::splat(f32::NEG_INFINITY);
        for edge in edges {
            if edge.a.is_finite() && edge.b.is_finite() {
                lo = lo.min(edge.a.min(edge.b));
                hi = hi.max(edge.a.max(edge.b));
            }
        }
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss,
            reason = "a small positive cell count"
        )]
        let side = ((edges.len() as f32).sqrt().ceil() as usize).clamp(1, GRID_MAX_SIDE);
        self.side = [side, side];
        self.origin = lo;
        let extent = (hi - lo).max(Vec2::splat(1e-3));
        #[allow(clippy::cast_precision_loss, reason = "grid sides are at most 128")]
        let cells = Vec2::splat(side as f32);
        self.inverse_cell = Vec2::new(cells.x / extent.x, cells.y / extent.y);
        let count = side * side;
        self.starts.clear();
        self.starts.resize(count + 1, 0);
        let ranges = |grid: &Self, edge: &Edge| {
            if edge.a.is_finite() && edge.b.is_finite() {
                grid.cells_of(Rect::from_corners(edge.a, edge.b))
            } else {
                None
            }
        };
        for edge in edges {
            if let Some((a, b)) = ranges(self, edge) {
                for y in a[1]..=b[1] {
                    for x in a[0]..=b[0] {
                        self.starts[y * side + x + 1] += 1;
                    }
                }
            }
        }
        for i in 0..count {
            self.starts[i + 1] += self.starts[i];
        }
        self.items.clear();
        self.items.resize(self.starts[count] as usize, 0);
        // `stamps` doubles as the fill cursor per cell before it is reset.
        let mut cursor = core::mem::take(&mut self.stamps);
        cursor.clear();
        cursor.extend_from_slice(&self.starts[..count]);
        for (index, edge) in (0u32..).zip(edges) {
            if let Some((a, b)) = ranges(self, edge) {
                for y in a[1]..=b[1] {
                    for x in a[0]..=b[0] {
                        let at = &mut cursor[y * side + x];
                        self.items[*at as usize] = index;
                        *at += 1;
                    }
                }
            }
        }
        cursor.clear();
        cursor.resize(edges.len(), 0);
        self.stamps = cursor;
        self.query = 0;
    }

    /// Report every edge whose bounding box shares a cell with `area`,
    /// each once.
    fn query(&mut self, area: Rect, edges: &[Edge], report: &mut impl FnMut(&Edge)) {
        self.query = self.query.wrapping_add(1);
        if self.query == 0 {
            self.stamps.fill(0);
            self.query = 1;
        }
        let Some((a, b)) = self.cells_of(area) else {
            return;
        };
        let side = self.side[0];
        for y in a[1]..=b[1] {
            for x in a[0]..=b[0] {
                let cell = y * side + x;
                let (start, end) = (self.starts[cell] as usize, self.starts[cell + 1] as usize);
                for &item in &self.items[start..end] {
                    let stamp = &mut self.stamps[item as usize];
                    if *stamp != self.query {
                        *stamp = self.query;
                        // The grid and stamps are built from this edge slice.
                        report(&edges[item as usize]);
                    }
                }
            }
        }
    }
}

/// The squared distance from `p` to the segment `a`-`b`.
fn segment_distance_squared(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let ab = b - a;
    let len = ab.length_squared();
    let t = if len > 0.0 {
        ((p - a).dot(ab) / len).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (a + ab * t - p).length_squared()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_point_light_has_no_cone_and_a_spot_light_does() {
        let sun = Light2d::directional(Vec2::new(1.0, 1.0), 2.0, Color::WHITE)
            .shadows(1.0)
            .record(Some(0));
        assert_eq!(sun[10], -3.0);
        assert_eq!(
            sun[12], -1.0,
            "a directional light never takes a shadow row"
        );
        let point = Light2d::point(Vec2::ZERO, 10.0, Color::WHITE).record(None);
        assert_eq!(point[10], -2.0);
        assert_eq!(point[12], -1.0);
        let spot = Light2d::spot(Vec2::ZERO, 10.0, Color::WHITE, Vec2::Y, 1.0)
            .shadows(2.0)
            .record(Some(3));
        assert!((spot[10] - 0.5f32.cos()).abs() < 1e-6);
        assert!((spot[11] - 0.25f32.cos()).abs() < 1e-6);
        assert_eq!(spot[12], 3.0);
        assert_eq!(spot[13], 2.0);
    }

    #[test]
    fn default_lights_stand_above_the_plane() {
        // At height 0 a normal-mapped surface facing the viewer gets no
        // light; the defaults must not do that.
        assert!(Light2d::point(Vec2::ZERO, 100.0, Color::WHITE).height > 0.0);
        assert!(Light2d::spot(Vec2::ZERO, 100.0, Color::WHITE, Vec2::X, 1.0).height > 0.0);
    }

    #[test]
    fn the_edge_grid_reports_each_nearby_edge_once() {
        let edges: Vec<Edge> = (0..200u16)
            .map(|i| {
                let x = f32::from(i % 20) * 10.0;
                let y = f32::from(i / 20) * 10.0;
                Edge {
                    a: Vec2::new(x, y),
                    b: Vec2::new(x + 25.0, y + 3.0),
                    rule: 0.0,
                    outward: Vec2::Y,
                }
            })
            .collect();
        let mut grid = EdgeGrid::default();
        grid.build(&edges);
        let area = Rect::from_center_size(Vec2::new(60.0, 40.0), Vec2::splat(30.0));
        grid.stamps.fill(1);
        grid.query = u32::MAX;
        for _ in 0..2 {
            let mut seen = Vec::new();
            grid.query(area, &edges, &mut |e: &Edge| seen.push(e.a));
            let mut unique = seen.clone();
            unique.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
            unique.dedup();
            assert_eq!(seen.len(), unique.len(), "an edge was reported twice");
            // Every edge whose box touches the area is among them.
            for e in &edges {
                if Rect::from_corners(e.a, e.b).intersects(area) {
                    assert!(seen.contains(&e.a), "missed {:?}", e.a);
                }
            }
        }
    }

    #[test]
    fn non_finite_edges_and_distant_queries_have_no_candidates() {
        let edges = [
            Edge {
                a: Vec2::ZERO,
                b: Vec2::ONE,
                rule: 0.0,
                outward: Vec2::X,
            },
            Edge {
                a: Vec2::splat(f32::NAN),
                b: Vec2::ONE,
                rule: 0.0,
                outward: Vec2::X,
            },
        ];
        let mut grid = EdgeGrid::default();
        grid.build(&edges);
        let mut seen = Vec::new();
        for start in [-2.0, 3.0, f32::INFINITY, 0.0] {
            grid.query(
                Rect::from_min_size(Vec2::splat(start), Vec2::ONE),
                &edges,
                &mut |edge| seen.push(edge.a),
            );
        }
        assert_eq!(seen, [Vec2::ZERO]);
    }

    #[test]
    fn segment_distance_clamps_to_the_ends() {
        assert_eq!(
            segment_distance_squared(Vec2::ONE, Vec2::ZERO, Vec2::ZERO),
            2.0
        );
        let a = Vec2::new(0.0, 0.0);
        let b = Vec2::new(10.0, 0.0);
        assert_eq!(segment_distance_squared(Vec2::new(5.0, 3.0), a, b), 9.0);
        assert_eq!(segment_distance_squared(Vec2::new(-4.0, 3.0), a, b), 25.0);
    }
}
