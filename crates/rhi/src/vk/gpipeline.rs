//! The general graphics pipeline: every piece of fixed state a draw
//! needs, declared once.
//!
//! A [`GraphicsPipeline`] is built from two SPIR-V stages (or one, for a
//! depth-only pipeline), explicit vertex layouts, up to
//! [`MAX_BIND_GROUPS`](crate::MAX_BIND_GROUPS) bind-group layouts, a push
//! constant block visible to both stages, and the target, blend, depth,
//! stencil, raster and multisample state. It draws only in passes whose
//! attachments have exactly the formats and sample count it declares.

use core::cell::Cell;
use std::rc::Rc;

use ash::vk;

use crate::error::PipelineError;
use crate::vk::bind::{BindGroupLayout, BindGroupLayoutInner, MAX_BIND_GROUPS};
use crate::vk::device::{Device, DeviceShared};
use crate::vk::format::{Compare, Format};
use crate::vk::frame::MAX_COLOR_TARGETS;
use crate::vk::pipeline::{Facing, creation};

/// How many vertex buffer slots one pipeline may read.
pub const MAX_VERTEX_STREAMS: usize = 4;

/// The type of one vertex attribute as stored in a vertex buffer.
///
/// `Unorm`/`Snorm` formats reach the shader as floats in `0..=1` /
/// `-1..=1`; `Uint`/`Sint` formats as integers (`uvec`/`ivec`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VertexFormat {
    /// One 32-bit float.
    Float32,
    /// Two 32-bit floats.
    Float32x2,
    /// Three 32-bit floats.
    Float32x3,
    /// Four 32-bit floats.
    Float32x4,
    /// One 32-bit unsigned integer.
    Uint32,
    /// Two 32-bit unsigned integers.
    Uint32x2,
    /// Three 32-bit unsigned integers.
    Uint32x3,
    /// Four 32-bit unsigned integers.
    Uint32x4,
    /// One 32-bit signed integer.
    Sint32,
    /// Two 32-bit signed integers.
    Sint32x2,
    /// Three 32-bit signed integers.
    Sint32x3,
    /// Four 32-bit signed integers.
    Sint32x4,
    /// Four bytes normalised to `0..=1` (colours, skin weights).
    Unorm8x4,
    /// Four bytes normalised to `-1..=1` (packed normals).
    Snorm8x4,
    /// Four bytes as unsigned integers (joint indices).
    Uint8x4,
    /// Four bytes as signed integers.
    Sint8x4,
    /// Two 16-bit values normalised to `0..=1`.
    Unorm16x2,
    /// Four 16-bit values normalised to `0..=1`.
    Unorm16x4,
    /// Two 16-bit values normalised to `-1..=1`.
    Snorm16x2,
    /// Four 16-bit values normalised to `-1..=1`.
    Snorm16x4,
    /// Two 16-bit unsigned integers.
    Uint16x2,
    /// Four 16-bit unsigned integers (wide joint indices).
    Uint16x4,
    /// Two 16-bit floats.
    Float16x2,
    /// Four 16-bit floats.
    Float16x4,
    /// Three 10-bit values and one 2-bit value in 32 bits, normalised to
    /// `0..=1` (x in the low bits).
    Unorm10x3_2,
}

impl VertexFormat {
    /// How many bytes the attribute occupies in a vertex record.
    #[must_use]
    pub const fn byte_len(self) -> u32 {
        match self {
            Self::Float32
            | Self::Uint32
            | Self::Sint32
            | Self::Unorm8x4
            | Self::Snorm8x4
            | Self::Uint8x4
            | Self::Sint8x4
            | Self::Unorm16x2
            | Self::Snorm16x2
            | Self::Uint16x2
            | Self::Float16x2
            | Self::Unorm10x3_2 => 4,
            Self::Float32x2
            | Self::Uint32x2
            | Self::Sint32x2
            | Self::Unorm16x4
            | Self::Snorm16x4
            | Self::Uint16x4
            | Self::Float16x4 => 8,
            Self::Float32x3 | Self::Uint32x3 | Self::Sint32x3 => 12,
            Self::Float32x4 | Self::Uint32x4 | Self::Sint32x4 => 16,
        }
    }

    const fn to_vk(self) -> vk::Format {
        match self {
            Self::Float32 => vk::Format::R32_SFLOAT,
            Self::Float32x2 => vk::Format::R32G32_SFLOAT,
            Self::Float32x3 => vk::Format::R32G32B32_SFLOAT,
            Self::Float32x4 => vk::Format::R32G32B32A32_SFLOAT,
            Self::Uint32 => vk::Format::R32_UINT,
            Self::Uint32x2 => vk::Format::R32G32_UINT,
            Self::Uint32x3 => vk::Format::R32G32B32_UINT,
            Self::Uint32x4 => vk::Format::R32G32B32A32_UINT,
            Self::Sint32 => vk::Format::R32_SINT,
            Self::Sint32x2 => vk::Format::R32G32_SINT,
            Self::Sint32x3 => vk::Format::R32G32B32_SINT,
            Self::Sint32x4 => vk::Format::R32G32B32A32_SINT,
            Self::Unorm8x4 => vk::Format::R8G8B8A8_UNORM,
            Self::Snorm8x4 => vk::Format::R8G8B8A8_SNORM,
            Self::Uint8x4 => vk::Format::R8G8B8A8_UINT,
            Self::Sint8x4 => vk::Format::R8G8B8A8_SINT,
            Self::Unorm16x2 => vk::Format::R16G16_UNORM,
            Self::Unorm16x4 => vk::Format::R16G16B16A16_UNORM,
            Self::Snorm16x2 => vk::Format::R16G16_SNORM,
            Self::Snorm16x4 => vk::Format::R16G16B16A16_SNORM,
            Self::Uint16x2 => vk::Format::R16G16_UINT,
            Self::Uint16x4 => vk::Format::R16G16B16A16_UINT,
            Self::Float16x2 => vk::Format::R16G16_SFLOAT,
            Self::Float16x4 => vk::Format::R16G16B16A16_SFLOAT,
            Self::Unorm10x3_2 => vk::Format::A2B10G10R10_UNORM_PACK32,
        }
    }
}

/// Whether a vertex buffer slot advances per vertex or per instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepMode {
    /// One record per vertex.
    Vertex,
    /// One record per instance.
    Instance,
}

/// One attribute of a vertex record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VertexAttr {
    /// The shader input location (`layout(location = N) in`).
    pub location: u32,
    /// How the attribute is stored.
    pub format: VertexFormat,
    /// Its byte offset inside the record.
    pub offset: u32,
}

/// The record layout of one vertex buffer slot.
#[derive(Debug, Clone, Copy)]
pub struct VertexLayout<'a> {
    /// The distance between records, in bytes.
    pub stride: u32,
    /// Whether the slot advances per vertex or per instance.
    pub step: StepMode,
    /// The attributes read from each record.
    pub attributes: &'a [VertexAttr],
}

impl crate::vk::pipeline::VertexAttribute {
    /// The general [`VertexFormat`] with the same storage.
    #[must_use]
    pub const fn vertex_format(self) -> VertexFormat {
        match self {
            Self::Vec2 => VertexFormat::Float32x2,
            Self::Vec3 => VertexFormat::Float32x3,
            Self::Vec4 => VertexFormat::Float32x4,
            Self::Uint32 => VertexFormat::Uint32,
            Self::Uint32x2 => VertexFormat::Uint32x2,
            Self::Unorm8x4 => VertexFormat::Unorm8x4,
        }
    }
}

/// Lay a list of [`VertexAttribute`](crate::VertexAttribute)s out back to
/// back, the way the first pipeline path packs them: consecutive
/// locations starting at `first_location`, each attribute at the byte
/// offset where the previous one ended. Returns the attributes and the
/// stride they pack to — the two halves of a [`VertexLayout`] — so a
/// shader written for that path can be given to a general pipeline
/// unchanged.
#[must_use]
pub fn packed_vertex_attributes(
    attributes: &[crate::vk::pipeline::VertexAttribute],
    first_location: u32,
) -> (Vec<VertexAttr>, u32) {
    let mut offset = 0u32;
    let packed = attributes
        .iter()
        .zip(first_location..)
        .map(|(attribute, location)| {
            let attr = VertexAttr {
                location,
                format: attribute.vertex_format(),
                offset,
            };
            offset = offset.saturating_add(attribute.byte_len());
            attr
        })
        .collect();
    (packed, offset)
}

/// How vertices are assembled into primitives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Topology {
    /// Every three vertices form a triangle.
    TriangleList,
    /// Each vertex after the second forms a triangle with the two before
    /// it.
    TriangleStrip,
    /// Every two vertices form a line.
    LineList,
    /// Each vertex after the first forms a line with the one before it.
    LineStrip,
    /// Every vertex is a point (`gl_PointSize` must be written).
    PointList,
}

/// A factor in the blend equation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlendFactor {
    /// 0.
    Zero,
    /// 1.
    One,
    /// The fragment's colour.
    SrcColor,
    /// One minus the fragment's colour.
    OneMinusSrcColor,
    /// The colour already in the target.
    DstColor,
    /// One minus the colour already in the target.
    OneMinusDstColor,
    /// The fragment's alpha.
    SrcAlpha,
    /// One minus the fragment's alpha.
    OneMinusSrcAlpha,
    /// The alpha already in the target.
    DstAlpha,
    /// One minus the alpha already in the target.
    OneMinusDstAlpha,
    /// `min(src alpha, 1 - dst alpha)` for colour, 1 for alpha.
    SrcAlphaSaturate,
}

impl BlendFactor {
    const fn to_vk(self) -> vk::BlendFactor {
        match self {
            Self::Zero => vk::BlendFactor::ZERO,
            Self::One => vk::BlendFactor::ONE,
            Self::SrcColor => vk::BlendFactor::SRC_COLOR,
            Self::OneMinusSrcColor => vk::BlendFactor::ONE_MINUS_SRC_COLOR,
            Self::DstColor => vk::BlendFactor::DST_COLOR,
            Self::OneMinusDstColor => vk::BlendFactor::ONE_MINUS_DST_COLOR,
            Self::SrcAlpha => vk::BlendFactor::SRC_ALPHA,
            Self::OneMinusSrcAlpha => vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
            Self::DstAlpha => vk::BlendFactor::DST_ALPHA,
            Self::OneMinusDstAlpha => vk::BlendFactor::ONE_MINUS_DST_ALPHA,
            Self::SrcAlphaSaturate => vk::BlendFactor::SRC_ALPHA_SATURATE,
        }
    }
}

/// How the two weighted terms of the blend equation combine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlendOp {
    /// `src * src_factor + dst * dst_factor`.
    Add,
    /// `src * src_factor - dst * dst_factor`.
    Subtract,
    /// `dst * dst_factor - src * src_factor`.
    ReverseSubtract,
    /// `min(src, dst)` (factors ignored).
    Min,
    /// `max(src, dst)` (factors ignored).
    Max,
}

impl BlendOp {
    const fn to_vk(self) -> vk::BlendOp {
        match self {
            Self::Add => vk::BlendOp::ADD,
            Self::Subtract => vk::BlendOp::SUBTRACT,
            Self::ReverseSubtract => vk::BlendOp::REVERSE_SUBTRACT,
            Self::Min => vk::BlendOp::MIN,
            Self::Max => vk::BlendOp::MAX,
        }
    }
}

/// The blend equation for the colour channels or for alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlendComponent {
    /// The factor on the fragment's value.
    pub src: BlendFactor,
    /// The factor on the value already in the target.
    pub dst: BlendFactor,
    /// How the two terms combine.
    pub op: BlendOp,
}

impl BlendComponent {
    /// `src * src_factor + dst * dst_factor`.
    #[must_use]
    pub const fn add(src: BlendFactor, dst: BlendFactor) -> Self {
        Self {
            src,
            dst,
            op: BlendOp::Add,
        }
    }
}

/// How a fragment combines with what its colour target already holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlendState {
    /// The equation for red, green and blue.
    pub color: BlendComponent,
    /// The equation for alpha.
    pub alpha: BlendComponent,
}

impl BlendState {
    /// Straight alpha: the fragment's colour is weighted by its alpha.
    pub const ALPHA: Self = Self {
        color: BlendComponent::add(BlendFactor::SrcAlpha, BlendFactor::OneMinusSrcAlpha),
        alpha: BlendComponent::add(BlendFactor::One, BlendFactor::OneMinusSrcAlpha),
    };
    /// Premultiplied alpha: the fragment's colour already carries its
    /// alpha.
    pub const PREMULTIPLIED: Self = Self {
        color: BlendComponent::add(BlendFactor::One, BlendFactor::OneMinusSrcAlpha),
        alpha: BlendComponent::add(BlendFactor::One, BlendFactor::OneMinusSrcAlpha),
    };
    /// Additive: the fragment is summed onto the target.
    pub const ADDITIVE: Self = Self {
        color: BlendComponent::add(BlendFactor::One, BlendFactor::One),
        alpha: BlendComponent::add(BlendFactor::One, BlendFactor::One),
    };
    /// Multiply: the target's colour is scaled by the fragment's; the
    /// target's alpha is kept.
    pub const MULTIPLY: Self = Self {
        color: BlendComponent::add(BlendFactor::DstColor, BlendFactor::Zero),
        alpha: BlendComponent::add(BlendFactor::Zero, BlendFactor::One),
    };
}

/// Which channels of a colour target a pipeline writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorWrites(u8);

impl ColorWrites {
    /// Red.
    pub const R: Self = Self(1);
    /// Green.
    pub const G: Self = Self(2);
    /// Blue.
    pub const B: Self = Self(4);
    /// Alpha.
    pub const A: Self = Self(8);
    /// Every channel.
    pub const ALL: Self = Self(15);
    /// No channel.
    pub const NONE: Self = Self(0);

    /// Both sets of channels.
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// One colour target of a pipeline: its format and how fragments land in
/// it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ColorTargetState {
    /// The format of the image attached at this location.
    pub format: Format,
    /// The blend equation; `None` replaces what is there.
    pub blend: Option<BlendState>,
    /// Which channels are written.
    pub writes: ColorWrites,
}

impl ColorTargetState {
    /// A target fragments replace.
    #[must_use]
    pub const fn opaque(format: Format) -> Self {
        Self {
            format,
            blend: None,
            writes: ColorWrites::ALL,
        }
    }

    /// A target fragments blend into.
    #[must_use]
    pub const fn blended(format: Format, blend: BlendState) -> Self {
        Self {
            format,
            blend: Some(blend),
            writes: ColorWrites::ALL,
        }
    }

    /// Restrict the written channels.
    #[must_use]
    pub const fn writes(mut self, writes: ColorWrites) -> Self {
        self.writes = writes;
        self
    }
}

/// What happens to a stencil value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StencilOp {
    /// Leave it.
    Keep,
    /// Set it to zero.
    Zero,
    /// Set it to the draw's reference value.
    Replace,
    /// Add one, saturating.
    IncrementClamp,
    /// Subtract one, saturating.
    DecrementClamp,
    /// Flip every bit.
    Invert,
    /// Add one, wrapping.
    IncrementWrap,
    /// Subtract one, wrapping.
    DecrementWrap,
}

impl StencilOp {
    const fn to_vk(self) -> vk::StencilOp {
        match self {
            Self::Keep => vk::StencilOp::KEEP,
            Self::Zero => vk::StencilOp::ZERO,
            Self::Replace => vk::StencilOp::REPLACE,
            Self::IncrementClamp => vk::StencilOp::INCREMENT_AND_CLAMP,
            Self::DecrementClamp => vk::StencilOp::DECREMENT_AND_CLAMP,
            Self::Invert => vk::StencilOp::INVERT,
            Self::IncrementWrap => vk::StencilOp::INCREMENT_AND_WRAP,
            Self::DecrementWrap => vk::StencilOp::DECREMENT_AND_WRAP,
        }
    }
}

/// The stencil test and its outcomes for one side of a primitive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StencilFace {
    /// The test: the draw's reference value against the stored value.
    pub compare: Compare,
    /// When the stencil test fails.
    pub fail: StencilOp,
    /// When the stencil test passes and the depth test fails.
    pub depth_fail: StencilOp,
    /// When both pass.
    pub pass: StencilOp,
}

impl StencilFace {
    /// Always passes and changes nothing.
    pub const IGNORE: Self = Self {
        compare: Compare::Always,
        fail: StencilOp::Keep,
        depth_fail: StencilOp::Keep,
        pass: StencilOp::Keep,
    };

    fn to_vk(self, state: &StencilState) -> vk::StencilOpState {
        vk::StencilOpState::default()
            .compare_op(self.compare.to_vk())
            .fail_op(self.fail.to_vk())
            .depth_fail_op(self.depth_fail.to_vk())
            .pass_op(self.pass.to_vk())
            .compare_mask(state.read_mask)
            .write_mask(state.write_mask)
    }
}

/// Stencil state. The reference value comes from each draw
/// ([`Draw::stencil_reference`](crate::Draw::stencil_reference)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StencilState {
    /// The test for front-facing primitives.
    pub front: StencilFace,
    /// The test for back-facing primitives.
    pub back: StencilFace,
    /// The bits of the stored and reference values the test compares.
    pub read_mask: u32,
    /// The bits of the stored value an operation may change.
    pub write_mask: u32,
}

impl StencilState {
    /// The same test for both sides, over all eight bits.
    #[must_use]
    pub const fn both(face: StencilFace) -> Self {
        Self {
            front: face,
            back: face,
            read_mask: 0xFF,
            write_mask: 0xFF,
        }
    }
}

/// Depth and stencil state.
///
/// Depth is reversed: nearer is larger, the far plane is zero, depth
/// clears to zero, and the default comparison is
/// [`Compare::GreaterOrEqual`].
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub struct DepthStencilState {
    /// The format of the pass's depth target.
    pub format: Format,
    /// The depth test ([`Compare::Always`] to disable it).
    pub compare: Compare,
    /// Whether passing fragments write depth.
    pub write: bool,
    /// A constant added to each fragment's depth, in units of the
    /// smallest resolvable depth step. Under reversed Z a negative value
    /// pushes geometry away from the viewer (shadow casters).
    pub bias_constant: f32,
    /// A factor on the fragment's depth slope, added to its depth.
    pub bias_slope: f32,
    /// The largest magnitude the total bias may reach; zero for no
    /// limit.
    pub bias_clamp: f32,
    /// Clamp depth to the viewport's range instead of clipping at the
    /// near and far planes (shadow pancaking). Needs
    /// [`Limits::depth_clamp`](crate::Limits::depth_clamp).
    pub clamp: bool,
    /// Stencil state; `None` disables the stencil test. Needs a format
    /// with a stencil channel.
    pub stencil: Option<StencilState>,
}

impl DepthStencilState {
    /// Test `GreaterOrEqual` and write: the opaque default under
    /// reversed Z.
    #[must_use]
    pub const fn new(format: Format) -> Self {
        Self {
            format,
            compare: Compare::GreaterOrEqual,
            write: true,
            bias_constant: 0.0,
            bias_slope: 0.0,
            bias_clamp: 0.0,
            clamp: false,
            stencil: None,
        }
    }

    /// Test `GreaterOrEqual` without writing: translucent geometry, or a
    /// pass over a read-only depth target.
    #[must_use]
    pub const fn read_only(format: Format) -> Self {
        Self::new(format).write(false)
    }

    /// Set the depth comparison.
    #[must_use]
    pub const fn compare(mut self, compare: Compare) -> Self {
        self.compare = compare;
        self
    }

    /// Set whether passing fragments write depth.
    #[must_use]
    pub const fn write(mut self, on: bool) -> Self {
        self.write = on;
        self
    }

    /// Set the depth bias: constant, slope factor and clamp.
    #[must_use]
    pub const fn bias(mut self, constant: f32, slope: f32, clamp: f32) -> Self {
        self.bias_constant = constant;
        self.bias_slope = slope;
        self.bias_clamp = clamp;
        self
    }

    /// Set depth clamping.
    #[must_use]
    pub const fn clamp(mut self, on: bool) -> Self {
        self.clamp = on;
        self
    }

    /// Enable the stencil test.
    #[must_use]
    pub const fn stencil(mut self, state: StencilState) -> Self {
        self.stencil = Some(state);
        self
    }
}

/// How to build a [`GraphicsPipeline`].
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct GraphicsPipelineDesc<'a> {
    /// Vertex stage SPIR-V.
    pub vertex_spirv: &'a [u8],
    /// Fragment stage SPIR-V; `None` for a depth-only pipeline.
    pub fragment_spirv: Option<&'a [u8]>,
    /// The record layout of each vertex buffer slot, slot `i` at index
    /// `i`.
    pub vertex_layouts: &'a [VertexLayout<'a>],
    /// The bind-group layout of each descriptor set, set `i` at index
    /// `i`.
    pub bind_groups: &'a [&'a BindGroupLayout],
    /// The size of the push-constant block, in bytes; zero for none.
    pub push_constant_bytes: u32,
    /// The colour targets, location `i` at index `i`.
    pub color_targets: &'a [ColorTargetState],
    /// Depth and stencil state; `None` for a pipeline that neither tests
    /// nor writes depth (it then draws only in passes without a depth
    /// target).
    pub depth: Option<DepthStencilState>,
    /// How vertices form primitives.
    pub topology: Topology,
    /// Which side of each triangle is drawn.
    pub facing: Facing,
    /// Samples per texel of the targets: 1 or 4.
    pub samples: u32,
    /// Derive a coverage mask from the fragment's alpha (multisampled
    /// cutouts).
    pub alpha_to_coverage: bool,
}

impl<'a> GraphicsPipelineDesc<'a> {
    /// A pipeline over two stages: triangle lists, both sides drawn, one
    /// sample, no vertex input, no bind groups and no targets until the
    /// builders add them.
    #[must_use]
    pub fn new(vertex_spirv: &'a [u8], fragment_spirv: &'a [u8]) -> Self {
        Self {
            fragment_spirv: Some(fragment_spirv),
            ..Self::depth_only(vertex_spirv)
        }
    }

    /// A pipeline with no fragment stage and no colour target: it writes
    /// depth only (shadow maps, depth prepasses).
    #[must_use]
    pub fn depth_only(vertex_spirv: &'a [u8]) -> Self {
        Self {
            vertex_spirv,
            fragment_spirv: None,
            vertex_layouts: &[],
            bind_groups: &[],
            push_constant_bytes: 0,
            color_targets: &[],
            depth: None,
            topology: Topology::TriangleList,
            facing: Facing::Both,
            samples: 1,
            alpha_to_coverage: false,
        }
    }

    /// Set the vertex buffer slot layouts (at most
    /// [`MAX_VERTEX_STREAMS`]).
    #[must_use]
    pub fn vertex_layouts(mut self, layouts: &'a [VertexLayout<'a>]) -> Self {
        self.vertex_layouts = layouts;
        self
    }

    /// Set the bind-group layouts (at most
    /// [`MAX_BIND_GROUPS`](crate::MAX_BIND_GROUPS)).
    #[must_use]
    pub fn bind_groups(mut self, layouts: &'a [&'a BindGroupLayout]) -> Self {
        self.bind_groups = layouts;
        self
    }

    /// Declare a push-constant block of `bytes` bytes (a multiple of
    /// four, at most
    /// [`Limits::max_push_constant_bytes`](crate::Limits::max_push_constant_bytes)),
    /// visible to both stages.
    #[must_use]
    pub fn push_constants(mut self, bytes: u32) -> Self {
        self.push_constant_bytes = bytes;
        self
    }

    /// Set the colour targets.
    #[must_use]
    pub fn color_targets(mut self, targets: &'a [ColorTargetState]) -> Self {
        self.color_targets = targets;
        self
    }

    /// Set the depth and stencil state.
    #[must_use]
    pub fn depth(mut self, state: DepthStencilState) -> Self {
        self.depth = Some(state);
        self
    }

    /// Set the primitive topology.
    #[must_use]
    pub fn topology(mut self, topology: Topology) -> Self {
        self.topology = topology;
        self
    }

    /// Choose which side of each triangle is drawn. Front is
    /// counter-clockwise in clip space.
    #[must_use]
    pub fn facing(mut self, facing: Facing) -> Self {
        self.facing = facing;
        self
    }

    /// Set the sample count of the targets: 1 or 4.
    #[must_use]
    pub fn samples(mut self, samples: u32) -> Self {
        self.samples = samples;
        self
    }

    /// Derive coverage from alpha.
    #[must_use]
    pub fn alpha_to_coverage(mut self, on: bool) -> Self {
        self.alpha_to_coverage = on;
        self
    }
}

pub(crate) struct GraphicsPipelineInner {
    pub(crate) shared: Rc<DeviceShared>,
    pub(crate) pipeline: vk::Pipeline,
    pub(crate) layout: vk::PipelineLayout,
    /// The declared bind-group layouts, set `i` at index `i`.
    pub(crate) group_layouts: Vec<Rc<BindGroupLayoutInner>>,
    pub(crate) color_formats: [Option<Format>; MAX_COLOR_TARGETS],
    pub(crate) depth_format: Option<Format>,
    pub(crate) depth_write: bool,
    pub(crate) stencil: bool,
    pub(crate) samples: u32,
    pub(crate) push_constant_bytes: u32,
    /// The stride of each declared vertex slot.
    pub(crate) stream_strides: [u32; MAX_VERTEX_STREAMS],
    pub(crate) stream_count: u32,
    /// Whether each declared vertex slot advances per instance.
    pub(crate) stream_instance: [bool; MAX_VERTEX_STREAMS],
    /// Whether the stencil state can change a stencil value.
    pub(crate) stencil_writes: bool,
    /// The last frame that retained this pipeline.
    pub(crate) frame_stamp: Cell<u64>,
}

impl Drop for GraphicsPipelineInner {
    fn drop(&mut self) {
        // SAFETY: category 2 (ash dispatch): device live via the spine;
        // both handles were created with these callbacks. No submit still
        // uses the pipeline: a frame retains this inner until its work
        // provably ended.
        unsafe {
            self.shared
                .device
                .destroy_pipeline(self.pipeline, Some(&self.shared.alloc_cbs()));
            self.shared
                .device
                .destroy_pipeline_layout(self.layout, Some(&self.shared.alloc_cbs()));
        }
    }
}

/// A compiled general pipeline. Cloning shares the same pipeline.
#[derive(Clone)]
pub struct GraphicsPipeline {
    pub(crate) inner: Rc<GraphicsPipelineInner>,
}

impl core::fmt::Debug for GraphicsPipeline {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("GraphicsPipeline")
            .field("color_formats", &self.inner.color_formats)
            .field("depth_format", &self.inner.depth_format)
            .field("samples", &self.inner.samples)
            .finish_non_exhaustive()
    }
}

/// Check a description against the crate's and the adapter's limits; the
/// message names the first problem.
#[expect(
    clippy::too_many_lines,
    reason = "one list of limits, each a refusal with the message that names it"
)]
fn check_desc(shared: &DeviceShared, desc: &GraphicsPipelineDesc<'_>) -> Result<(), &'static str> {
    use crate::vk::bind::BindKind;
    let limits = &shared.caps.limits;
    if desc.vertex_layouts.len() > MAX_VERTEX_STREAMS {
        return Err("a pipeline reads at most MAX_VERTEX_STREAMS vertex slots");
    }
    if desc.bind_groups.len() > MAX_BIND_GROUPS {
        return Err("a pipeline declares at most MAX_BIND_GROUPS bind groups");
    }
    if !desc.push_constant_bytes.is_multiple_of(4)
        || desc.push_constant_bytes > limits.max_push_constant_bytes
    {
        return Err(
            "push constants are a multiple of four bytes within Limits::max_push_constant_bytes",
        );
    }
    if desc.color_targets.len() > limits.max_color_targets as usize {
        return Err("more colour targets than Limits::max_color_targets");
    }
    if desc.fragment_spirv.is_none() && !desc.color_targets.is_empty() {
        return Err("a pipeline without a fragment stage has no colour targets");
    }
    if desc.color_targets.is_empty() && desc.depth.is_none() {
        return Err("a pipeline needs a colour target or depth state");
    }
    if desc.samples != 1 && !(desc.samples == 4 && limits.msaa4) {
        return Err("sample counts other than 1 and 4 (where the adapter offers it)");
    }
    for target in desc.color_targets {
        if target.format.is_depth() || target.format.is_compressed() {
            return Err("a colour target needs an uncompressed colour format");
        }
        if target.format.to_vk(shared).is_none() {
            return Err("a colour target's format is not available on this adapter");
        }
    }
    if let Some(first) = desc.color_targets.first() {
        let uniform = desc
            .color_targets
            .iter()
            .all(|target| target.blend == first.blend && target.writes == first.writes);
        if !uniform && !shared.caps.independent_blend {
            return Err("this adapter needs the same blend state on every colour target");
        }
    }
    if let Some(depth) = &desc.depth {
        if !depth.format.is_depth() || depth.format.to_vk(shared).is_none() {
            return Err("depth state needs a depth format this adapter offers");
        }
        if depth.stencil.is_some() && !depth.format.has_stencil() {
            return Err("stencil state needs a format with a stencil channel");
        }
        if depth.clamp && !limits.depth_clamp {
            return Err("depth clamp is not available on this adapter");
        }
    }
    if let Some(depth) = &desc.depth
        && !(depth.bias_constant.is_finite()
            && depth.bias_slope.is_finite()
            && depth.bias_clamp.is_finite())
    {
        return Err("depth bias values must be finite");
    }
    // Vertex input: every attribute inside its record, no location used
    // twice, and the adapter's ceilings on stride and attribute count.
    let mut locations: Vec<u32> = Vec::new();
    for layout in desc.vertex_layouts {
        if layout.stride == 0 || layout.stride > shared.caps.max_vertex_stride {
            return Err("a vertex slot's stride is zero or past the adapter's limit");
        }
        for attribute in layout.attributes {
            let end = attribute.offset.checked_add(attribute.format.byte_len());
            if end.is_none_or(|end| end > layout.stride) {
                return Err("a vertex attribute reaches past the end of its record");
            }
            if attribute.location >= shared.caps.max_vertex_attributes {
                return Err("a vertex attribute's location is past the adapter's limit");
            }
            if locations.contains(&attribute.location) {
                return Err("two vertex attributes share a location");
            }
            locations.push(attribute.location);
        }
    }
    if locations.len() > shared.caps.max_vertex_attributes as usize {
        return Err("more vertex attributes than the adapter allows");
    }
    // What each stage is shown, against the adapter's per-stage ceilings.
    for vertex_stage in [true, false] {
        let count = |kinds: &[BindKind]| {
            desc.bind_groups
                .iter()
                .flat_map(|layout| layout.inner.entries.iter())
                .filter(|entry| {
                    kinds.contains(&entry.kind)
                        && if vertex_stage {
                            entry.stages.vertex()
                        } else {
                            entry.stages.fragment()
                        }
                })
                .count()
        };
        if count(&[BindKind::SampledImage]) > shared.caps.max_stage_samplers as usize
            || count(&[BindKind::UniformBlock, BindKind::UniformBlockDynamic])
                > shared.caps.max_stage_uniform_blocks as usize
            || count(&[BindKind::StorageBuffer]) > shared.caps.max_stage_storage_buffers as usize
        {
            return Err("more entries visible to one stage than the adapter allows");
        }
    }
    for target in desc.color_targets {
        if target.blend.is_none() {
            continue;
        }
        let Some(format) = target.format.to_vk(shared) else {
            continue;
        };
        // SAFETY: category 2 (ash dispatch): instance and physical device
        // live via the spine; the query has no failure mode.
        let features = unsafe {
            shared
                .instance
                .get_physical_device_format_properties(shared.physical, format)
        }
        .optimal_tiling_features;
        if !features.contains(vk::FormatFeatureFlags::COLOR_ATTACHMENT_BLEND) {
            return Err("this adapter cannot blend into one of the colour target formats");
        }
    }
    let dynamic: u32 = desc
        .bind_groups
        .iter()
        .map(|layout| layout.inner.dynamic_count)
        .sum();
    if dynamic > shared.caps.max_dynamic_uniform_blocks {
        return Err("more dynamic uniform entries than the adapter allows");
    }
    if dynamic as usize > crate::vk::bind::MAX_DYNAMIC_OFFSETS {
        return Err("a pipeline declares at most MAX_DYNAMIC_OFFSETS dynamic uniform entries");
    }
    Ok(())
}

impl Device {
    /// Build a general pipeline.
    ///
    /// # Errors
    ///
    /// [`PipelineError::InvalidSpirv`] for implausible shader bytes,
    /// [`PipelineError::Unsupported`] for a description outside the
    /// crate's or the adapter's limits, and creation errors from the
    /// driver.
    #[expect(
        clippy::too_many_lines,
        reason = "one create-info ladder; splitting it separates state from the structs that borrow it"
    )]
    pub fn create_graphics_pipeline(
        &self,
        desc: &GraphicsPipelineDesc<'_>,
    ) -> Result<GraphicsPipeline, PipelineError> {
        let shared = &self.shared;
        check_desc(shared, desc).map_err(|what| PipelineError::Unsupported { what })?;
        let device = &shared.device;

        let vertex_words = crate::spirv::words_from_bytes("vertex", desc.vertex_spirv)?;
        let fragment_words = match desc.fragment_spirv {
            Some(bytes) => Some(crate::spirv::words_from_bytes("fragment", bytes)?),
            None => None,
        };

        // Layout first: it outlives the modules and is owned by the
        // result.
        let set_layouts: Vec<vk::DescriptorSetLayout> = desc
            .bind_groups
            .iter()
            .map(|layout| layout.inner.layout)
            .collect();
        let push_ranges = [vk::PushConstantRange::default()
            .stage_flags(vk::ShaderStageFlags::VERTEX | vk::ShaderStageFlags::FRAGMENT)
            .offset(0)
            .size(desc.push_constant_bytes)];
        let mut layout_info = vk::PipelineLayoutCreateInfo::default().set_layouts(&set_layouts);
        if desc.push_constant_bytes > 0 {
            layout_info = layout_info.push_constant_ranges(&push_ranges);
        }
        // SAFETY: category 2 (ash dispatch): device live via the spine;
        // the info and its arrays are locals; the set layouts are alive
        // through the `BindGroupLayout`s the description borrows.
        let layout =
            unsafe { device.create_pipeline_layout(&layout_info, Some(&shared.alloc_cbs())) }
                .map_err(|code| creation("vkCreatePipelineLayout", code))?;

        let module = |words: &[u32]| {
            // SAFETY: device live; the info borrows `words`, which
            // outlives the call.
            unsafe {
                device.create_shader_module(
                    &vk::ShaderModuleCreateInfo::default().code(words),
                    Some(&shared.alloc_cbs()),
                )
            }
        };
        let destroy_module = |module: vk::ShaderModule| {
            // SAFETY: the module was created above with these callbacks
            // and no pipeline creation is in progress.
            unsafe { device.destroy_shader_module(module, Some(&shared.alloc_cbs())) };
        };
        let destroy_layout = || {
            // SAFETY: the layout was created above with these callbacks
            // and nothing else holds it yet.
            unsafe { device.destroy_pipeline_layout(layout, Some(&shared.alloc_cbs())) };
        };
        let vertex_module = match module(&vertex_words) {
            Ok(module) => module,
            Err(code) => {
                destroy_layout();
                return Err(creation("vkCreateShaderModule(vertex)", code));
            }
        };
        let fragment_module = match fragment_words.as_deref().map(module) {
            Some(Ok(module)) => Some(module),
            Some(Err(code)) => {
                destroy_module(vertex_module);
                destroy_layout();
                return Err(creation("vkCreateShaderModule(fragment)", code));
            }
            None => None,
        };

        let mut stages = vec![
            vk::PipelineShaderStageCreateInfo::default()
                .stage(vk::ShaderStageFlags::VERTEX)
                .module(vertex_module)
                .name(c"main"),
        ];
        if let Some(fragment_module) = fragment_module {
            stages.push(
                vk::PipelineShaderStageCreateInfo::default()
                    .stage(vk::ShaderStageFlags::FRAGMENT)
                    .module(fragment_module)
                    .name(c"main"),
            );
        }

        let mut bindings = Vec::with_capacity(desc.vertex_layouts.len());
        let mut attributes = Vec::new();
        let mut stream_strides = [0u32; MAX_VERTEX_STREAMS];
        for (slot, vertex_layout) in desc.vertex_layouts.iter().enumerate() {
            let slot_index = u32::try_from(slot).unwrap_or(0);
            stream_strides[slot] = vertex_layout.stride;
            bindings.push(
                vk::VertexInputBindingDescription::default()
                    .binding(slot_index)
                    .stride(vertex_layout.stride)
                    .input_rate(match vertex_layout.step {
                        StepMode::Vertex => vk::VertexInputRate::VERTEX,
                        StepMode::Instance => vk::VertexInputRate::INSTANCE,
                    }),
            );
            for attribute in vertex_layout.attributes {
                attributes.push(
                    vk::VertexInputAttributeDescription::default()
                        .location(attribute.location)
                        .binding(slot_index)
                        .format(attribute.format.to_vk())
                        .offset(attribute.offset),
                );
            }
        }
        let vertex_input = vk::PipelineVertexInputStateCreateInfo::default()
            .vertex_binding_descriptions(&bindings)
            .vertex_attribute_descriptions(&attributes);
        let input_assembly =
            vk::PipelineInputAssemblyStateCreateInfo::default().topology(match desc.topology {
                Topology::TriangleList => vk::PrimitiveTopology::TRIANGLE_LIST,
                Topology::TriangleStrip => vk::PrimitiveTopology::TRIANGLE_STRIP,
                Topology::LineList => vk::PrimitiveTopology::LINE_LIST,
                Topology::LineStrip => vk::PrimitiveTopology::LINE_STRIP,
                Topology::PointList => vk::PrimitiveTopology::POINT_LIST,
            });
        let viewport_state = vk::PipelineViewportStateCreateInfo::default()
            .viewport_count(1)
            .scissor_count(1);
        let depth = desc.depth;
        let biased =
            depth.is_some_and(|state| state.bias_constant != 0.0 || state.bias_slope != 0.0);
        let raster = vk::PipelineRasterizationStateCreateInfo::default()
            .polygon_mode(vk::PolygonMode::FILL)
            // "Which side is drawn" is the public vocabulary; the
            // hardware's is "which side is dropped".
            .cull_mode(match desc.facing {
                Facing::Both => vk::CullModeFlags::NONE,
                Facing::Front => vk::CullModeFlags::BACK,
                Facing::Back => vk::CullModeFlags::FRONT,
            })
            // Front is counter-clockwise in clip space, where Y points
            // down; the framebuffer's Y points down too but its winding
            // rule is stated with Y up, hence clockwise here.
            .front_face(vk::FrontFace::CLOCKWISE)
            .depth_clamp_enable(depth.is_some_and(|state| state.clamp))
            .depth_bias_enable(biased)
            .depth_bias_constant_factor(depth.map_or(0.0, |state| state.bias_constant))
            .depth_bias_slope_factor(depth.map_or(0.0, |state| state.bias_slope))
            .depth_bias_clamp(if shared.caps.depth_bias_clamp {
                depth.map_or(0.0, |state| state.bias_clamp)
            } else {
                0.0
            })
            .line_width(1.0);
        let multisample = vk::PipelineMultisampleStateCreateInfo::default()
            .rasterization_samples(if desc.samples == 4 {
                vk::SampleCountFlags::TYPE_4
            } else {
                vk::SampleCountFlags::TYPE_1
            })
            .alpha_to_coverage_enable(desc.alpha_to_coverage);
        let stencil = depth.and_then(|state| state.stencil);
        let mut depth_stencil = vk::PipelineDepthStencilStateCreateInfo::default();
        if let Some(state) = depth {
            depth_stencil = depth_stencil
                .depth_test_enable(true)
                .depth_write_enable(state.write)
                .depth_compare_op(state.compare.to_vk());
        }
        if let Some(state) = stencil {
            depth_stencil = depth_stencil
                .stencil_test_enable(true)
                .front(state.front.to_vk(&state))
                .back(state.back.to_vk(&state));
        }
        let blend_attachments: Vec<vk::PipelineColorBlendAttachmentState> = desc
            .color_targets
            .iter()
            .map(|target| {
                let mut state = vk::PipelineColorBlendAttachmentState::default().color_write_mask(
                    vk::ColorComponentFlags::from_raw(u32::from(target.writes.0)),
                );
                if let Some(blend) = target.blend {
                    state = state
                        .blend_enable(true)
                        .src_color_blend_factor(blend.color.src.to_vk())
                        .dst_color_blend_factor(blend.color.dst.to_vk())
                        .color_blend_op(blend.color.op.to_vk())
                        .src_alpha_blend_factor(blend.alpha.src.to_vk())
                        .dst_alpha_blend_factor(blend.alpha.dst.to_vk())
                        .alpha_blend_op(blend.alpha.op.to_vk());
                }
                state
            })
            .collect();
        let blend =
            vk::PipelineColorBlendStateCreateInfo::default().attachments(&blend_attachments);
        let mut dynamic_states = vec![vk::DynamicState::VIEWPORT, vk::DynamicState::SCISSOR];
        if stencil.is_some() {
            dynamic_states.push(vk::DynamicState::STENCIL_REFERENCE);
        }
        let dynamic = vk::PipelineDynamicStateCreateInfo::default().dynamic_states(&dynamic_states);

        let mut color_formats = [None; MAX_COLOR_TARGETS];
        let vk_color_formats: Vec<vk::Format> = desc
            .color_targets
            .iter()
            .enumerate()
            .map(|(index, target)| {
                color_formats[index] = Some(target.format);
                target.format.to_vk(shared).unwrap_or(vk::Format::UNDEFINED)
            })
            .collect();
        let vk_depth_format = depth
            .and_then(|state| state.format.to_vk(shared))
            .unwrap_or(vk::Format::UNDEFINED);
        let mut rendering = vk::PipelineRenderingCreateInfo::default()
            .color_attachment_formats(&vk_color_formats)
            .depth_attachment_format(vk_depth_format)
            .stencil_attachment_format(if depth.is_some_and(|state| state.format.has_stencil()) {
                vk_depth_format
            } else {
                vk::Format::UNDEFINED
            });
        let info = vk::GraphicsPipelineCreateInfo::default()
            .stages(&stages)
            .vertex_input_state(&vertex_input)
            .input_assembly_state(&input_assembly)
            .viewport_state(&viewport_state)
            .rasterization_state(&raster)
            .multisample_state(&multisample)
            .depth_stencil_state(&depth_stencil)
            .color_blend_state(&blend)
            .dynamic_state(&dynamic)
            .layout(layout)
            .push_next(&mut rendering);
        // SAFETY: category 2: device, layout and modules live; every
        // struct the info points at is a local outliving the call.
        let created = unsafe {
            device.create_graphics_pipelines(
                shared.pipeline_cache(),
                &[info],
                Some(&shared.alloc_cbs()),
            )
        };
        destroy_module(vertex_module);
        if let Some(fragment_module) = fragment_module {
            destroy_module(fragment_module);
        }
        let pipeline = match created {
            Ok(pipelines) => pipelines.into_iter().next(),
            Err((_, code)) => {
                destroy_layout();
                return Err(creation("vkCreateGraphicsPipelines", code));
            }
        };
        let Some(pipeline) = pipeline else {
            destroy_layout();
            return Err(PipelineError::Creation {
                call: "vkCreateGraphicsPipelines",
                code: 0,
            });
        };
        Ok(GraphicsPipeline {
            inner: Rc::new(GraphicsPipelineInner {
                shared: Rc::clone(shared),
                pipeline,
                layout,
                group_layouts: desc
                    .bind_groups
                    .iter()
                    .map(|layout| Rc::clone(&layout.inner))
                    .collect(),
                color_formats,
                depth_format: depth.map(|state| state.format),
                depth_write: depth.is_some_and(|state| state.write),
                stencil: stencil.is_some(),
                samples: desc.samples,
                push_constant_bytes: desc.push_constant_bytes,
                stream_strides,
                stream_count: u32::try_from(desc.vertex_layouts.len()).unwrap_or(0),
                stream_instance: std::array::from_fn(|slot| {
                    desc.vertex_layouts
                        .get(slot)
                        .is_some_and(|layout| layout.step == StepMode::Instance)
                }),
                stencil_writes: stencil.is_some_and(|state| {
                    state.write_mask != 0
                        && [state.front, state.back].iter().any(|face| {
                            [face.fail, face.depth_fail, face.pass]
                                .iter()
                                .any(|op| *op != StencilOp::Keep)
                        })
                }),
                frame_stamp: Cell::new(0),
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{VertexFormat, packed_vertex_attributes};

    #[test]
    fn packing_matches_the_first_paths_layout() {
        let (attributes, stride) = packed_vertex_attributes(crate::builtin::MESH_LAYOUT, 0);
        assert_eq!(stride, crate::builtin::MESH_STRIDE);
        assert_eq!(attributes.len(), crate::builtin::MESH_LAYOUT.len());
        assert_eq!(attributes[1].location, 1);
        assert_eq!(attributes[1].offset, 12);
        assert_eq!(attributes[1].format, VertexFormat::Float32x4);
        // Per-instance attributes continue the location count.
        let (instance, instance_stride) =
            packed_vertex_attributes(crate::builtin::INSTANCED_LAYOUT, 5);
        assert_eq!(
            (instance[0].location, instance[1].offset, instance_stride),
            (5, 8, 24)
        );
    }

    #[test]
    fn every_vertex_format_reaches_the_driver_as_its_own_format() {
        use ash::vk;
        let table = [
            (VertexFormat::Float32, vk::Format::R32_SFLOAT),
            (VertexFormat::Float32x2, vk::Format::R32G32_SFLOAT),
            (VertexFormat::Float32x3, vk::Format::R32G32B32_SFLOAT),
            (VertexFormat::Float32x4, vk::Format::R32G32B32A32_SFLOAT),
            (VertexFormat::Uint32, vk::Format::R32_UINT),
            (VertexFormat::Uint32x2, vk::Format::R32G32_UINT),
            (VertexFormat::Uint32x3, vk::Format::R32G32B32_UINT),
            (VertexFormat::Uint32x4, vk::Format::R32G32B32A32_UINT),
            (VertexFormat::Sint32, vk::Format::R32_SINT),
            (VertexFormat::Sint32x2, vk::Format::R32G32_SINT),
            (VertexFormat::Sint32x3, vk::Format::R32G32B32_SINT),
            (VertexFormat::Sint32x4, vk::Format::R32G32B32A32_SINT),
            (VertexFormat::Unorm8x4, vk::Format::R8G8B8A8_UNORM),
            (VertexFormat::Snorm8x4, vk::Format::R8G8B8A8_SNORM),
            (VertexFormat::Uint8x4, vk::Format::R8G8B8A8_UINT),
            (VertexFormat::Sint8x4, vk::Format::R8G8B8A8_SINT),
            (VertexFormat::Unorm16x2, vk::Format::R16G16_UNORM),
            (VertexFormat::Unorm16x4, vk::Format::R16G16B16A16_UNORM),
            (VertexFormat::Snorm16x2, vk::Format::R16G16_SNORM),
            (VertexFormat::Snorm16x4, vk::Format::R16G16B16A16_SNORM),
            (VertexFormat::Uint16x2, vk::Format::R16G16_UINT),
            (VertexFormat::Uint16x4, vk::Format::R16G16B16A16_UINT),
            (VertexFormat::Float16x2, vk::Format::R16G16_SFLOAT),
            (VertexFormat::Float16x4, vk::Format::R16G16B16A16_SFLOAT),
            (
                VertexFormat::Unorm10x3_2,
                vk::Format::A2B10G10R10_UNORM_PACK32,
            ),
        ];
        for (format, vk_format) in table {
            assert_eq!(format.to_vk(), vk_format, "{format:?}");
        }
    }

    #[test]
    fn first_path_attributes_name_their_general_vertex_format() {
        use crate::vk::pipeline::VertexAttribute;
        for (attribute, format) in [
            (VertexAttribute::Vec2, VertexFormat::Float32x2),
            (VertexAttribute::Vec3, VertexFormat::Float32x3),
            (VertexAttribute::Vec4, VertexFormat::Float32x4),
            (VertexAttribute::Uint32, VertexFormat::Uint32),
            (VertexAttribute::Uint32x2, VertexFormat::Uint32x2),
            (VertexAttribute::Unorm8x4, VertexFormat::Unorm8x4),
        ] {
            assert_eq!(attribute.vertex_format(), format, "{attribute:?}");
        }
    }

    #[test]
    fn blend_and_stencil_terms_reach_the_driver_unchanged() {
        use super::{BlendComponent, BlendFactor, BlendOp, ColorWrites, StencilOp};
        use ash::vk;
        for (factor, vk_factor) in [
            (BlendFactor::Zero, vk::BlendFactor::ZERO),
            (BlendFactor::One, vk::BlendFactor::ONE),
            (BlendFactor::SrcColor, vk::BlendFactor::SRC_COLOR),
            (
                BlendFactor::OneMinusSrcColor,
                vk::BlendFactor::ONE_MINUS_SRC_COLOR,
            ),
            (BlendFactor::DstColor, vk::BlendFactor::DST_COLOR),
            (
                BlendFactor::OneMinusDstColor,
                vk::BlendFactor::ONE_MINUS_DST_COLOR,
            ),
            (BlendFactor::SrcAlpha, vk::BlendFactor::SRC_ALPHA),
            (
                BlendFactor::OneMinusSrcAlpha,
                vk::BlendFactor::ONE_MINUS_SRC_ALPHA,
            ),
            (BlendFactor::DstAlpha, vk::BlendFactor::DST_ALPHA),
            (
                BlendFactor::OneMinusDstAlpha,
                vk::BlendFactor::ONE_MINUS_DST_ALPHA,
            ),
            (
                BlendFactor::SrcAlphaSaturate,
                vk::BlendFactor::SRC_ALPHA_SATURATE,
            ),
        ] {
            assert_eq!(factor.to_vk(), vk_factor, "{factor:?}");
        }
        for (op, vk_op) in [
            (BlendOp::Add, vk::BlendOp::ADD),
            (BlendOp::Subtract, vk::BlendOp::SUBTRACT),
            (BlendOp::ReverseSubtract, vk::BlendOp::REVERSE_SUBTRACT),
            (BlendOp::Min, vk::BlendOp::MIN),
            (BlendOp::Max, vk::BlendOp::MAX),
        ] {
            assert_eq!(op.to_vk(), vk_op, "{op:?}");
        }
        for (op, vk_op) in [
            (StencilOp::Keep, vk::StencilOp::KEEP),
            (StencilOp::Zero, vk::StencilOp::ZERO),
            (StencilOp::Replace, vk::StencilOp::REPLACE),
            (
                StencilOp::IncrementClamp,
                vk::StencilOp::INCREMENT_AND_CLAMP,
            ),
            (
                StencilOp::DecrementClamp,
                vk::StencilOp::DECREMENT_AND_CLAMP,
            ),
            (StencilOp::Invert, vk::StencilOp::INVERT),
            (StencilOp::IncrementWrap, vk::StencilOp::INCREMENT_AND_WRAP),
            (StencilOp::DecrementWrap, vk::StencilOp::DECREMENT_AND_WRAP),
        ] {
            assert_eq!(op.to_vk(), vk_op, "{op:?}");
        }
        // `add` is the common shape: the given factors, summed.
        assert_eq!(
            BlendComponent::add(BlendFactor::DstAlpha, BlendFactor::Zero),
            BlendComponent {
                src: BlendFactor::DstAlpha,
                dst: BlendFactor::Zero,
                op: BlendOp::Add,
            }
        );
        // A union of channel masks is the channels of both, and nothing
        // else: all four together are ALL, and NONE adds nothing.
        let rgb = ColorWrites::R.union(ColorWrites::G).union(ColorWrites::B);
        assert_eq!(rgb.union(ColorWrites::A), ColorWrites::ALL);
        assert_eq!(rgb.union(ColorWrites::NONE), rgb);
        assert_ne!(rgb, ColorWrites::ALL);
    }

    /// The adapter's own ceiling on dynamic uniform entries, whatever it
    /// is: one entry more than it reports is refused by name. Four full
    /// groups cannot always exceed it, so the count is set past it on a
    /// real layout rather than declared entry by entry.
    #[test]
    fn more_dynamic_entries_than_the_adapter_allows_are_refused() {
        use super::{ColorTargetState, GraphicsPipelineDesc, check_desc};
        use crate::vk::bind::{LayoutEntry, Stages};
        use crate::{Device, DeviceDesc, Format, Validation};
        let desc = DeviceDesc {
            app_name: "renew-rhi-gpipeline-unit",
            validation: Validation::Off,
        };
        let Ok(device) = Device::new(&desc) else {
            return;
        };
        let mut layout = device
            .create_bind_group_layout(&[LayoutEntry::uniform_dynamic(0, Stages::FRAGMENT)])
            .expect("layout");
        let limit = device.shared.caps.max_dynamic_uniform_blocks;
        std::rc::Rc::get_mut(&mut layout.inner)
            .expect("the only handle")
            .dynamic_count = limit + 1;
        let groups = [&layout];
        let targets = [ColorTargetState::opaque(Format::Rgba8Unorm)];
        let past = GraphicsPipelineDesc::new(&[], &[])
            .bind_groups(&groups)
            .color_targets(&targets);
        assert_eq!(
            check_desc(&device.shared, &past),
            Err("more dynamic uniform entries than the adapter allows")
        );
        // At the ceiling the adapter's answer is yes, and only this
        // crate's own per-draw bound can still refuse.
        std::rc::Rc::get_mut(&mut layout.inner)
            .expect("the only handle")
            .dynamic_count = limit;
        let groups = [&layout];
        let at = GraphicsPipelineDesc::new(&[], &[])
            .bind_groups(&groups)
            .color_targets(&targets);
        assert_ne!(
            check_desc(&device.shared, &at),
            Err("more dynamic uniform entries than the adapter allows")
        );
    }

    #[test]
    fn every_vertex_format_reports_its_width() {
        assert_eq!(VertexFormat::Unorm8x4.byte_len(), 4);
        assert_eq!(VertexFormat::Float16x4.byte_len(), 8);
        assert_eq!(VertexFormat::Sint32x3.byte_len(), 12);
        assert_eq!(VertexFormat::Float32x4.byte_len(), 16);
    }
}
