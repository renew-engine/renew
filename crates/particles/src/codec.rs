//! Saving and loading effects: a compact, versioned binary form of the
//! plain data in [`crate::Effect`].
//!
//! The reader trusts nothing: every length is checked against the bytes
//! that remain before anything is allocated, every tag against the
//! variants that exist, every number for finiteness and magnitude, every
//! curve for finite keys and tangents once it is built, and what an
//! instance of the effect would allocate, and how many solids, forces,
//! bursts and links one step walks, against [`EffectLimits`], so a
//! damaged or hostile file is an error rather than a crash, an enormous
//! allocation or a stalled frame — when it is read, and when it is
//! played.
//!
//! What loads saves to bytes that load again. A curve recomputes its
//! automatic tangents when it is built, so the tangents stored with an
//! automatic, linear or clamped key are only required to be finite (the
//! reader replaces them); the numbers a curve keeps — times, values,
//! authored tangents — are held to [`MAX_MAGNITUDE`] like every other
//! number. [`Effect::validate`] tells a tool before it saves whether an
//! effect built in code would load.

#![allow(
    clippy::cast_possible_truncation,
    reason = "lengths written are bounded by what was read or by in-memory collection sizes far below u32::MAX"
)]

use crate::desc::{
    Attractor, BlendMode, Burst, BySpeed, Collider, CollisionDesc, DrawDesc, Effect, EffectRibbon,
    EmitterDesc, Flipbook, ForcesDesc, InitDesc, LodDesc, OverLifetime, RenderMode, RibbonDesc,
    RibbonFacing, RibbonStyle, RibbonUv, SimulationSpace, SortMode, SpawnDesc, SpawnShape,
    SpeedLimit, SubEmitter, SubTrigger, SurfacePoint, TrailDesc, Turbulence, Vortex,
};
use renew_curve::{Curve, CurveError, Gradient, MinMaxCurve, MinMaxGradient, TangentMode};

const MAGIC: [u8; 4] = *b"RNFX";
const VERSION: u32 = 1;
/// The largest magnitude any number in an effect file may have. Effect
/// parameters are metres, seconds, rates and colours; nothing an effect
/// means needs more, and products of a few such numbers stay finite.
pub const MAX_MAGNITUDE: f32 = 1.0e6;

/// Ceilings on what a loaded effect may make one instance of it
/// allocate. [`Effect::from_bytes`] uses [`EffectLimits::default`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EffectLimits {
    /// Emitters in one effect.
    pub emitters: u32,
    /// Ribbons in one effect.
    pub ribbons: u32,
    /// Particles across every emitter of the effect (summed capacity).
    pub particles: u32,
    /// Points in one ribbon or one trail.
    pub points: u32,
    /// Bytes one instance's pools may take, as [`Effect::instance_bytes`]
    /// counts them.
    pub instance_bytes: u64,
    /// Solids in one emitter's collision list (each is tested against
    /// every particle every step).
    pub colliders: u32,
    /// Vortices in one emitter (each acts on every particle every step).
    pub vortices: u32,
    /// Attractors in one emitter (each acts on every particle every
    /// step).
    pub attractors: u32,
    /// Bursts on one emitter's timeline.
    pub bursts: u32,
    /// Sub-emitter links on one emitter.
    pub sub_emitters: u32,
}

impl Default for EffectLimits {
    /// 64 emitters, 64 ribbons, 65 536 particles, 4096 points per ribbon
    /// or trail, 64 MiB per instance, and per emitter 64 colliders,
    /// vortices, attractors, bursts and sub-emitter links — well above
    /// any effect a game spawns, well below what would take a machine
    /// down or make one step cost more than a frame.
    fn default() -> Self {
        Self {
            emitters: 64,
            ribbons: 64,
            particles: 1 << 16,
            points: 4096,
            instance_bytes: 64 << 20,
            colliders: 64,
            vortices: 64,
            attractors: 64,
            bursts: 64,
            sub_emitters: 64,
        }
    }
}

/// Why bytes could not be read as an effect.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EffectError {
    /// The bytes do not start with the effect format's signature.
    BadMagic,
    /// The file was written by a format version this build cannot read.
    UnsupportedVersion(u32),
    /// The bytes end before the effect does.
    Truncated,
    /// A variant tag names no variant of the thing being read.
    InvalidTag {
        /// What was being read.
        what: &'static str,
        /// The tag found.
        tag: u8,
    },
    /// A name is not valid UTF-8.
    InvalidText,
    /// A number is NaN or infinite, or a curve built from the file has
    /// a non-finite key or tangent.
    NonFinite,
    /// A number's magnitude is beyond [`MAX_MAGNITUDE`].
    OutOfRange,
    /// A pool or point count is beyond what any effect may ask for.
    TooLarge {
        /// What was being sized.
        what: &'static str,
        /// The size asked for.
        count: u32,
    },
    /// Bytes remain after the effect ended.
    TrailingBytes,
    /// A curve or gradient inside the effect is malformed.
    Curve(CurveError),
}

impl core::fmt::Display for EffectError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::BadMagic => f.write_str("not an effect file: the signature is missing"),
            Self::UnsupportedVersion(version) => {
                write!(
                    f,
                    "effect format version {version} is not supported (this build reads {VERSION})"
                )
            }
            Self::Truncated => f.write_str("the effect data ends early"),
            Self::InvalidTag { what, tag } => write!(f, "{tag} is not a kind of {what}"),
            Self::InvalidText => f.write_str("a name in the effect is not valid UTF-8"),
            Self::NonFinite => f.write_str("the effect contains a NaN or infinite number"),
            Self::OutOfRange => write!(
                f,
                "the effect contains a number beyond {MAX_MAGNITUDE:e} in magnitude"
            ),
            Self::TooLarge { what, count } => write!(f, "{what} of {count} is too large"),
            Self::TrailingBytes => f.write_str("unexpected bytes after the end of the effect"),
            Self::Curve(error) => write!(f, "a curve in the effect is malformed: {error}"),
        }
    }
}

impl std::error::Error for EffectError {}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], EffectError> {
        if count > self.bytes.len() {
            return Err(EffectError::Truncated);
        }
        let (head, tail) = self.bytes.split_at(count);
        self.bytes = tail;
        Ok(head)
    }

    fn tag(&mut self) -> Result<u8, EffectError> {
        Ok(self.take(1)?[0])
    }
}

trait Codec: Sized {
    fn write(&self, out: &mut Vec<u8>);
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError>;
}

impl Codec for u32 {
    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
        let bytes = reader.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
}

impl Codec for f32 {
    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
        let value = f32::from_bits(u32::read(reader)?);
        if !value.is_finite() {
            Err(EffectError::NonFinite)
        } else if value.abs() > MAX_MAGNITUDE {
            Err(EffectError::OutOfRange)
        } else {
            Ok(value)
        }
    }
}

impl Codec for bool {
    fn write(&self, out: &mut Vec<u8>) {
        out.push(u8::from(*self));
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
        match reader.tag()? {
            0 => Ok(false),
            1 => Ok(true),
            tag => Err(EffectError::InvalidTag { what: "flag", tag }),
        }
    }
}

impl Codec for String {
    fn write(&self, out: &mut Vec<u8>) {
        (self.len() as u32).write(out);
        out.extend_from_slice(self.as_bytes());
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
        let length = u32::read(reader)? as usize;
        let bytes = reader.take(length)?;
        core::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| EffectError::InvalidText)
    }
}

impl<T: Codec, const N: usize> Codec for [T; N] {
    fn write(&self, out: &mut Vec<u8>) {
        for item in self {
            item.write(out);
        }
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
        let mut items = Vec::with_capacity(N);
        for _ in 0..N {
            items.push(T::read(reader)?);
        }
        // The loop pushed exactly N items, so the conversion holds.
        items.try_into().map_err(|_| EffectError::Truncated)
    }
}

impl<A: Codec, B: Codec> Codec for (A, B) {
    fn write(&self, out: &mut Vec<u8>) {
        self.0.write(out);
        self.1.write(out);
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
        Ok((A::read(reader)?, B::read(reader)?))
    }
}

impl<T: Codec> Codec for Option<T> {
    fn write(&self, out: &mut Vec<u8>) {
        match self {
            None => out.push(0),
            Some(value) => {
                out.push(1);
                value.write(out);
            }
        }
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
        match reader.tag()? {
            0 => Ok(None),
            1 => Ok(Some(T::read(reader)?)),
            tag => Err(EffectError::InvalidTag {
                what: "option",
                tag,
            }),
        }
    }
}

impl<T: Codec> Codec for Vec<T> {
    fn write(&self, out: &mut Vec<u8>) {
        (self.len() as u32).write(out);
        for item in self {
            item.write(out);
        }
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
        let count = u32::read(reader)? as usize;
        // Every element takes at least one byte, so a count beyond the
        // remaining bytes is a lie — refused before any allocation.
        if count > reader.bytes.len() {
            return Err(EffectError::Truncated);
        }
        // Grown as elements actually arrive, so memory follows the bytes
        // really present rather than the count claimed.
        let mut items = Vec::with_capacity(count.min(16));
        for _ in 0..count {
            items.push(T::read(reader)?);
        }
        Ok(items)
    }
}

/// A curve blob's floats: a length, then that many finite numbers.
/// Their magnitude is judged once the curve is built, by [`Kept`].
fn read_blob(reader: &mut Reader<'_>) -> Result<Vec<f32>, EffectError> {
    let count = u32::read(reader)? as usize;
    if count.saturating_mul(4) > reader.bytes.len() {
        return Err(EffectError::Truncated);
    }
    let mut items = Vec::with_capacity(count);
    for _ in 0..count {
        let value = f32::from_bits(u32::read(reader)?);
        if !value.is_finite() {
            return Err(EffectError::NonFinite);
        }
        items.push(value);
    }
    Ok(items)
}

/// Whether a number is within [`MAX_MAGNITUDE`].
fn in_range(value: f32) -> bool {
    value.abs() <= MAX_MAGNITUDE
}

/// The numbers a built curve keeps from its file are within
/// [`MAX_MAGNITUDE`]; the tangents it recomputes for itself are not
/// held to it (they are only required to be finite).
trait Kept {
    fn kept_in_range(&self) -> bool;
}

impl Kept for Curve<f32> {
    fn kept_in_range(&self) -> bool {
        self.keys().iter().all(|key| {
            in_range(key.time)
                && in_range(key.value)
                && in_range(key.in_weight)
                && in_range(key.out_weight)
                && (key.tangent_mode != TangentMode::Free
                    || (in_range(key.in_tangent) && in_range(key.out_tangent)))
        })
    }
}

impl Kept for MinMaxCurve {
    fn kept_in_range(&self) -> bool {
        match self {
            Self::Constant(value) => in_range(*value),
            Self::Between(low, high) => in_range(*low) && in_range(*high),
            Self::Curve { curve, scale } => in_range(*scale) && curve.kept_in_range(),
            Self::BetweenCurves { min, max, scale } => {
                in_range(*scale) && min.kept_in_range() && max.kept_in_range()
            }
        }
    }
}

impl Kept for Gradient {
    fn kept_in_range(&self) -> bool {
        self.to_data().into_iter().all(in_range)
    }
}

impl Kept for MinMaxGradient {
    fn kept_in_range(&self) -> bool {
        self.to_data().into_iter().all(in_range)
    }
}

/// The curve crate's types travel in their own plain-data form, a
/// length-prefixed run of floats, and are validated by their own
/// reader, then here: the built form must be finite throughout and the
/// numbers it keeps within range.
macro_rules! codec_curve_data {
    ($type:ty) => {
        impl Codec for $type {
            fn write(&self, out: &mut Vec<u8>) {
                self.to_data().write(out);
            }
            fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
                let data = read_blob(reader)?;
                let value = Self::from_data(&data).map_err(EffectError::Curve)?;
                // The curve resolves its own tangents; reject one whose
                // resolved form is not finite.
                if !value.to_data().iter().all(|v| v.is_finite()) {
                    Err(EffectError::NonFinite)
                } else if !value.kept_in_range() {
                    Err(EffectError::OutOfRange)
                } else {
                    Ok(value)
                }
            }
        }
    };
}

codec_curve_data!(Curve<f32>);
codec_curve_data!(Gradient);
codec_curve_data!(MinMaxCurve);
codec_curve_data!(MinMaxGradient);

/// A struct is its fields in declaration order.
macro_rules! codec_struct {
    ($type:ident { $($field:ident),* $(,)? }) => {
        impl Codec for $type {
            fn write(&self, out: &mut Vec<u8>) {
                $( self.$field.write(out); )*
            }
            fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
                Ok(Self { $( $field: Codec::read(reader)?, )* })
            }
        }
    };
}

/// A field-less enum is one tag byte.
macro_rules! codec_unit_enum {
    ($type:ident, $what:literal, { $($variant:ident = $tag:literal),* $(,)? }) => {
        impl Codec for $type {
            fn write(&self, out: &mut Vec<u8>) {
                out.push(match self { $( Self::$variant => $tag, )* });
            }
            fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
                match reader.tag()? {
                    $( $tag => Ok(Self::$variant), )*
                    tag => Err(EffectError::InvalidTag { what: $what, tag }),
                }
            }
        }
    };
}

codec_unit_enum!(SimulationSpace, "simulation space", { World = 0, Local = 1 });
codec_unit_enum!(SubTrigger, "sub-emitter trigger", { Birth = 0, Death = 1, Collision = 2 });
codec_unit_enum!(BlendMode, "blend mode", { Alpha = 0, Additive = 1, Premultiplied = 2 });
codec_unit_enum!(SortMode, "sort mode", { None = 0, ByDistance = 1, OldestFirst = 2, YoungestFirst = 3 });

impl Codec for SpawnShape {
    fn write(&self, out: &mut Vec<u8>) {
        match self {
            Self::Point => out.push(0),
            Self::Sphere { radius, thickness } => {
                out.push(1);
                radius.write(out);
                thickness.write(out);
            }
            Self::Hemisphere { radius, thickness } => {
                out.push(2);
                radius.write(out);
                thickness.write(out);
            }
            Self::Cone {
                angle,
                radius,
                length,
            } => {
                out.push(3);
                angle.write(out);
                radius.write(out);
                length.write(out);
            }
            Self::Box {
                half_extents,
                shell,
            } => {
                out.push(4);
                half_extents.write(out);
                shell.write(out);
            }
            Self::Circle {
                radius,
                thickness,
                arc,
            } => {
                out.push(5);
                radius.write(out);
                thickness.write(out);
                arc.write(out);
            }
            Self::Line { length } => {
                out.push(6);
                length.write(out);
            }
            Self::Points(points) => {
                out.push(7);
                points.write(out);
            }
        }
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
        Ok(match reader.tag()? {
            0 => Self::Point,
            1 => Self::Sphere {
                radius: Codec::read(reader)?,
                thickness: Codec::read(reader)?,
            },
            2 => Self::Hemisphere {
                radius: Codec::read(reader)?,
                thickness: Codec::read(reader)?,
            },
            3 => Self::Cone {
                angle: Codec::read(reader)?,
                radius: Codec::read(reader)?,
                length: Codec::read(reader)?,
            },
            4 => Self::Box {
                half_extents: Codec::read(reader)?,
                shell: Codec::read(reader)?,
            },
            5 => Self::Circle {
                radius: Codec::read(reader)?,
                thickness: Codec::read(reader)?,
                arc: Codec::read(reader)?,
            },
            6 => Self::Line {
                length: Codec::read(reader)?,
            },
            7 => Self::Points(Codec::read(reader)?),
            tag => {
                return Err(EffectError::InvalidTag {
                    what: "spawn shape",
                    tag,
                });
            }
        })
    }
}

impl Codec for Collider {
    fn write(&self, out: &mut Vec<u8>) {
        match self {
            Self::Plane { normal, offset } => {
                out.push(0);
                normal.write(out);
                offset.write(out);
            }
            Self::Sphere { center, radius } => {
                out.push(1);
                center.write(out);
                radius.write(out);
            }
            Self::Box { min, max } => {
                out.push(2);
                min.write(out);
                max.write(out);
            }
        }
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
        Ok(match reader.tag()? {
            0 => Self::Plane {
                normal: Codec::read(reader)?,
                offset: Codec::read(reader)?,
            },
            1 => Self::Sphere {
                center: Codec::read(reader)?,
                radius: Codec::read(reader)?,
            },
            2 => Self::Box {
                min: Codec::read(reader)?,
                max: Codec::read(reader)?,
            },
            tag => {
                return Err(EffectError::InvalidTag {
                    what: "collider",
                    tag,
                });
            }
        })
    }
}

impl Codec for RenderMode {
    fn write(&self, out: &mut Vec<u8>) {
        match self {
            Self::Billboard => out.push(0),
            Self::Stretched {
                speed_scale,
                length_scale,
            } => {
                out.push(1);
                speed_scale.write(out);
                length_scale.write(out);
            }
            Self::Horizontal => out.push(2),
            Self::Vertical => out.push(3),
            Self::WorldAligned { normal } => {
                out.push(4);
                normal.write(out);
            }
            Self::Mesh { mesh } => {
                out.push(5);
                mesh.write(out);
            }
            Self::None => out.push(6),
        }
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
        Ok(match reader.tag()? {
            0 => Self::Billboard,
            1 => Self::Stretched {
                speed_scale: Codec::read(reader)?,
                length_scale: Codec::read(reader)?,
            },
            2 => Self::Horizontal,
            3 => Self::Vertical,
            4 => Self::WorldAligned {
                normal: Codec::read(reader)?,
            },
            5 => Self::Mesh {
                mesh: Codec::read(reader)?,
            },
            6 => Self::None,
            tag => {
                return Err(EffectError::InvalidTag {
                    what: "render mode",
                    tag,
                });
            }
        })
    }
}

impl Codec for RibbonUv {
    fn write(&self, out: &mut Vec<u8>) {
        match self {
            Self::Stretch => out.push(0),
            Self::Tile { length } => {
                out.push(1);
                length.write(out);
            }
        }
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
        Ok(match reader.tag()? {
            0 => Self::Stretch,
            1 => Self::Tile {
                length: Codec::read(reader)?,
            },
            tag => {
                return Err(EffectError::InvalidTag {
                    what: "ribbon mapping",
                    tag,
                });
            }
        })
    }
}

impl Codec for RibbonFacing {
    fn write(&self, out: &mut Vec<u8>) {
        match self {
            Self::Camera => out.push(0),
            Self::Fixed(axis) => {
                out.push(1);
                axis.write(out);
            }
        }
    }
    fn read(reader: &mut Reader<'_>) -> Result<Self, EffectError> {
        Ok(match reader.tag()? {
            0 => Self::Camera,
            1 => Self::Fixed(Codec::read(reader)?),
            tag => {
                return Err(EffectError::InvalidTag {
                    what: "ribbon facing",
                    tag,
                });
            }
        })
    }
}

codec_struct!(Burst {
    time,
    count,
    cycles,
    interval,
    probability
});
codec_struct!(SpawnDesc {
    rate_over_time,
    rate_over_distance,
    bursts
});
codec_struct!(SurfacePoint { position, normal });
codec_struct!(InitDesc {
    lifetime,
    speed,
    size,
    size_y,
    rotation,
    angular_velocity,
    color,
    spread,
    randomize_direction,
    inherit_velocity,
    velocity,
    flip_rotation,
});
codec_struct!(OverLifetime {
    color,
    alpha,
    size,
    size_x,
    size_y,
    velocity,
    speed,
    angular_velocity
});
codec_struct!(BySpeed { range, color, size });
codec_struct!(Vortex {
    position,
    axis,
    swirl,
    pull,
    lift,
    radius
});
codec_struct!(Attractor {
    position,
    strength,
    radius,
    kill_radius
});
codec_struct!(Turbulence {
    strength,
    frequency,
    scroll,
    octaves,
    over_life
});
codec_struct!(SpeedLimit { limit, dampen });
codec_struct!(ForcesDesc {
    gravity_scale,
    acceleration,
    drag,
    drag_by_size,
    radial,
    orbital,
    orbital_axis,
    vortices,
    turbulence,
    attractors,
    wind,
    speed_limit,
});
codec_struct!(CollisionDesc {
    colliders,
    ground,
    environment,
    bounce,
    dampen,
    lifetime_loss,
    kill,
    radius_scale,
    min_kill_speed,
});
codec_struct!(SubEmitter {
    trigger,
    emitter,
    count,
    probability,
    inherit_velocity,
    inherit_color,
});
codec_struct!(Flipbook {
    columns,
    rows,
    frames,
    cycles,
    fps,
    random_start,
    blend
});
codec_struct!(DrawDesc {
    mode,
    blend,
    sort,
    tile,
    flipbook,
    soft_distance,
    lit,
    layer
});
codec_struct!(LodDesc {
    cull_distance,
    lod_start,
    min_rate_scale,
    pause_when_culled
});
codec_struct!(RibbonStyle {
    width_over_length,
    color_over_length,
    color_over_age,
    uv,
    tile,
    blend,
    facing,
    smoothing,
    core_width,
    core_gain,
    soft_distance,
    lit,
    layer,
});
codec_struct!(TrailDesc {
    max_points,
    lifetime,
    min_vertex_distance,
    width,
    inherit_color,
    connect,
    die_with_particle,
    style
});
codec_struct!(RibbonDesc {
    max_points,
    lifetime,
    min_vertex_distance,
    width,
    offset,
    style
});
codec_struct!(EmitterDesc {
    name,
    capacity,
    start_delay,
    duration,
    looping,
    prewarm,
    space,
    wrap_volume,
    spawn,
    shape,
    shape_offset,
    init,
    over_life,
    by_speed,
    forces,
    collision,
    sub_emitters,
    trail,
    render,
    lod,
});
codec_struct!(EffectRibbon { desc, offset });
codec_struct!(Effect {
    name,
    emitters,
    ribbons
});

impl Effect {
    /// The effect as bytes: a signature, a format version, then every
    /// field. Little-endian, the same on every platform.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(1024);
        out.extend_from_slice(&MAGIC);
        VERSION.write(&mut out);
        self.write(&mut out);
        out
    }

    /// Read an effect written by [`Self::to_bytes`], within
    /// [`EffectLimits::default`].
    ///
    /// # Errors
    ///
    /// As [`Self::from_bytes_with`].
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, EffectError> {
        Self::from_bytes_with(bytes, &EffectLimits::default())
    }

    /// Read an effect written by [`Self::to_bytes`], refusing one whose
    /// instances would allocate beyond `limits`.
    ///
    /// # Errors
    ///
    /// Anything that is not a whole, well-formed effect of a supported
    /// version is refused with the reason; nothing is trusted. Reading
    /// allocates no more than a small multiple of the input's length,
    /// and an accepted effect's instance allocates no more than
    /// `limits.instance_bytes`.
    pub fn from_bytes_with(bytes: &[u8], limits: &EffectLimits) -> Result<Self, EffectError> {
        let mut reader = Reader { bytes };
        if reader.take(4).map_err(|_| EffectError::BadMagic)? != MAGIC {
            return Err(EffectError::BadMagic);
        }
        let version = u32::read(&mut reader)?;
        if version != VERSION {
            return Err(EffectError::UnsupportedVersion(version));
        }
        let effect = <Self as Codec>::read(&mut reader)?;
        if !reader.bytes.is_empty() {
            return Err(EffectError::TrailingBytes);
        }
        let too_large = |what: &'static str, count: u64| EffectError::TooLarge {
            what,
            count: u32::try_from(count).unwrap_or(u32::MAX),
        };
        let count = |items: usize| u64::try_from(items).unwrap_or(u64::MAX);
        if count(effect.emitters.len()) > u64::from(limits.emitters) {
            return Err(too_large(
                "the effect's emitter count",
                count(effect.emitters.len()),
            ));
        }
        if count(effect.ribbons.len()) > u64::from(limits.ribbons) {
            return Err(too_large(
                "the effect's ribbon count",
                count(effect.ribbons.len()),
            ));
        }
        // Pools are sized from these numbers, so their sum across the
        // effect is bounded, not only each one.
        let mut particles = 0u64;
        for emitter in &effect.emitters {
            particles += u64::from(emitter.capacity);
            if particles > u64::from(limits.particles) {
                return Err(too_large("the effect's particle capacity", particles));
            }
            if let Some(trail) = &emitter.trail
                && trail.max_points > limits.points
            {
                return Err(too_large(
                    "a trail's point count",
                    u64::from(trail.max_points),
                ));
            }
            // Lists one step walks for every particle, or per batch.
            let colliders = emitter
                .collision
                .as_ref()
                .map_or(0, |collision| collision.colliders.len());
            for (what, items, limit) in [
                ("an emitter's collider count", colliders, limits.colliders),
                (
                    "an emitter's vortex count",
                    emitter.forces.vortices.len(),
                    limits.vortices,
                ),
                (
                    "an emitter's attractor count",
                    emitter.forces.attractors.len(),
                    limits.attractors,
                ),
                (
                    "an emitter's burst count",
                    emitter.spawn.bursts.len(),
                    limits.bursts,
                ),
                (
                    "an emitter's sub-emitter count",
                    emitter.sub_emitters.len(),
                    limits.sub_emitters,
                ),
            ] {
                if count(items) > u64::from(limit) {
                    return Err(too_large(what, count(items)));
                }
            }
        }
        for ribbon in &effect.ribbons {
            if ribbon.desc.max_points > limits.points {
                return Err(too_large(
                    "a ribbon's point count",
                    u64::from(ribbon.desc.max_points),
                ));
            }
        }
        let bytes = effect.instance_bytes();
        if bytes > limits.instance_bytes {
            return Err(too_large("the bytes one instance needs", bytes));
        }
        Ok(effect)
    }

    /// Whether this effect, saved with [`Self::to_bytes`], would load
    /// again within `limits` — what a tool calls before it saves, so it
    /// never writes a file the engine refuses.
    ///
    /// # Errors
    ///
    /// What [`Self::from_bytes_with`] would refuse the saved bytes
    /// with: typically a number beyond [`MAX_MAGNITUDE`] or a pool or
    /// list beyond `limits`.
    pub fn validate(&self, limits: &EffectLimits) -> Result<(), EffectError> {
        Self::from_bytes_with(&self.to_bytes(), limits).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_library_effect_survives_a_round_trip() {
        for (name, effect) in crate::library::all() {
            let bytes = effect.to_bytes();
            let back = Effect::from_bytes(&bytes);
            assert_eq!(back.as_ref(), Ok(&effect), "{name} changed in a round trip");
        }
    }

    #[test]
    fn damaged_bytes_are_refused_not_trusted() {
        let bytes = crate::library::fire().to_bytes();
        assert_eq!(Effect::from_bytes(b"nope"), Err(EffectError::BadMagic));
        assert_eq!(Effect::from_bytes(&bytes[..2]), Err(EffectError::BadMagic));
        let mut wrong_version = bytes.clone();
        wrong_version[4] = 99;
        assert_eq!(
            Effect::from_bytes(&wrong_version),
            Err(EffectError::UnsupportedVersion(99))
        );
        let mut trailing = bytes.clone();
        trailing.push(0);
        assert_eq!(
            Effect::from_bytes(&trailing),
            Err(EffectError::TrailingBytes)
        );
        // Every truncation is an error, never a panic or a partial effect.
        for cut in 0..bytes.len() {
            assert!(
                Effect::from_bytes(&bytes[..cut]).is_err(),
                "cut at {cut} was accepted"
            );
        }
        // A flipped byte anywhere must not panic; it may or may not parse.
        for at in (8..bytes.len()).step_by(7) {
            let mut flipped = bytes.clone();
            flipped[at] ^= 0xFF;
            let _ = Effect::from_bytes(&flipped);
        }
        // A capacity no pool should be built with is refused.
        let huge = Effect {
            emitters: vec![EmitterDesc {
                capacity: u32::MAX,
                ..EmitterDesc::default()
            }],
            ..Effect::default()
        };
        assert!(matches!(
            Effect::from_bytes(&huge.to_bytes()),
            Err(EffectError::TooLarge { .. })
        ));
    }

    /// An effect that uses a variant of everything the format has more
    /// than one of that the library does not already use.
    fn rich_effect() -> Effect {
        let mut curve_min = Curve::from_points(&[(0.0, 1.0), (1.0, 2.0)]);
        curve_min.pre_wrap = renew_curve::Wrap::Loop;
        let modes = [
            RenderMode::Billboard,
            RenderMode::Stretched {
                speed_scale: 0.5,
                length_scale: 2.0,
            },
            RenderMode::Horizontal,
            RenderMode::Vertical,
            RenderMode::WorldAligned {
                normal: [0.0, 0.0, 1.0],
            },
            RenderMode::Mesh { mesh: 3 },
            RenderMode::None,
        ];
        let shapes = [
            SpawnShape::Point,
            SpawnShape::Sphere {
                radius: 1.0,
                thickness: 0.5,
            },
            SpawnShape::Hemisphere {
                radius: 2.0,
                thickness: 1.0,
            },
            SpawnShape::Cone {
                angle: 0.4,
                radius: 1.0,
                length: 2.0,
            },
            SpawnShape::Box {
                half_extents: [1.0, 2.0, 3.0],
                shell: true,
            },
            SpawnShape::Circle {
                radius: 1.0,
                thickness: 0.2,
                arc: 3.0,
            },
            SpawnShape::Line { length: 4.0 },
            SpawnShape::Points(vec![crate::desc::SurfacePoint {
                position: [1.0, 2.0, 3.0],
                normal: [0.0, 1.0, 0.0],
            }]),
        ];
        let emitters = modes
            .into_iter()
            .zip(shapes)
            .map(|(mode, shape)| EmitterDesc {
                name: format!("{mode:?}"),
                shape,
                render: crate::desc::DrawDesc {
                    mode,
                    ..crate::desc::DrawDesc::default()
                },
                collision: Some(crate::desc::CollisionDesc {
                    colliders: vec![
                        Collider::Plane {
                            normal: [0.0, 1.0, 0.0],
                            offset: 1.0,
                        },
                        Collider::Sphere {
                            center: [1.0, 2.0, 3.0],
                            radius: 4.0,
                        },
                        Collider::Box {
                            min: [-1.0, -1.0, -1.0],
                            max: [1.0, 1.0, 1.0],
                        },
                    ],
                    ..crate::desc::CollisionDesc::default()
                }),
                init: crate::desc::InitDesc {
                    speed: MinMaxCurve::BetweenCurves {
                        min: curve_min.clone(),
                        max: Curve::constant(5.0),
                        scale: 2.0,
                    },
                    ..crate::desc::InitDesc::default()
                },
                ..EmitterDesc::default()
            })
            .collect();
        Effect {
            name: "rich".to_owned(),
            emitters,
            ribbons: Vec::new(),
        }
    }

    #[test]
    fn every_variant_of_every_choice_survives_a_round_trip() {
        let effect = rich_effect();
        assert_eq!(Effect::from_bytes(&effect.to_bytes()), Ok(effect));
    }

    #[test]
    fn an_unknown_choice_is_named_not_guessed() {
        for (tag, what) in [(9u8, "collider"), (200, "collider")] {
            let mut reader = Reader { bytes: &[tag] };
            assert_eq!(
                Collider::read(&mut reader),
                Err(EffectError::InvalidTag { what, tag })
            );
        }
        let mut reader = Reader { bytes: &[77] };
        assert_eq!(
            RenderMode::read(&mut reader),
            Err(EffectError::InvalidTag {
                what: "render mode",
                tag: 77
            })
        );
        let mut reader = Reader { bytes: &[77] };
        assert_eq!(
            SpawnShape::read(&mut reader),
            Err(EffectError::InvalidTag {
                what: "spawn shape",
                tag: 77
            })
        );
        let mut reader = Reader { bytes: &[] };
        assert_eq!(Collider::read(&mut reader), Err(EffectError::Truncated));
    }

    #[test]
    fn numbers_beyond_the_magnitude_limit_are_out_of_range_inside_curves_too() {
        let mut effect = rich_effect();
        effect.emitters.truncate(1);
        effect.emitters[0].init.speed = MinMaxCurve::BetweenCurves {
            min: Curve::constant(1.0),
            max: Curve::constant(1.0),
            scale: 2.0 * MAX_MAGNITUDE,
        };
        assert_eq!(
            Effect::from_bytes(&effect.to_bytes()),
            Err(EffectError::OutOfRange)
        );
        effect.emitters[0].init.speed = MinMaxCurve::BetweenCurves {
            min: Curve::constant(1.0),
            max: Curve::constant(2.0 * MAX_MAGNITUDE),
            scale: 1.0,
        };
        assert_eq!(
            Effect::from_bytes(&effect.to_bytes()),
            Err(EffectError::OutOfRange)
        );
        effect.emitters[0].init.speed = MinMaxCurve::Curve {
            curve: Curve::constant(2.0 * MAX_MAGNITUDE),
            scale: 1.0,
        };
        assert_eq!(
            Effect::from_bytes(&effect.to_bytes()),
            Err(EffectError::OutOfRange)
        );
    }

    #[test]
    fn every_error_says_what_went_wrong() {
        let errors = [
            EffectError::BadMagic,
            EffectError::UnsupportedVersion(7),
            EffectError::Truncated,
            EffectError::InvalidTag {
                what: "blend mode",
                tag: 9,
            },
            EffectError::InvalidText,
            EffectError::NonFinite,
            EffectError::OutOfRange,
            EffectError::TooLarge {
                what: "a pool",
                count: 5,
            },
            EffectError::TrailingBytes,
            EffectError::Curve(CurveError::Truncated),
        ];
        let texts: Vec<String> = errors.iter().map(ToString::to_string).collect();
        assert!(texts[1].contains('7'));
        assert!(texts[3].contains("blend mode") && texts[3].contains('9'));
        assert!(texts[6].contains("1e6"));
        assert!(texts[7].contains("a pool") && texts[7].contains('5'));
        assert!(texts[9].contains(&CurveError::Truncated.to_string()));
        for (i, a) in texts.iter().enumerate() {
            for b in &texts[i + 1..] {
                assert_ne!(a, b);
            }
        }
        let boxed: Box<dyn std::error::Error> = Box::new(EffectError::Truncated);
        assert_eq!(boxed.to_string(), texts[2]);
    }

    #[test]
    fn the_limits_the_caller_sets_are_the_limits_that_apply() {
        let bytes = crate::library::fire().to_bytes();
        let tight = EffectLimits {
            instance_bytes: 16,
            ..EffectLimits::default()
        };
        assert!(matches!(
            Effect::from_bytes_with(&bytes, &tight),
            Err(EffectError::TooLarge {
                what: "the bytes one instance needs",
                ..
            })
        ));
        let no_points = EffectLimits {
            points: 1,
            ..EffectLimits::default()
        };
        let streak = Effect {
            ribbons: vec![crate::desc::EffectRibbon {
                desc: crate::library::light_streak(),
                offset: [0.0; 3],
            }],
            ..Effect::default()
        };
        assert!(matches!(
            Effect::from_bytes_with(&streak.to_bytes(), &no_points),
            Err(EffectError::TooLarge {
                what: "a ribbon's point count",
                ..
            })
        ));
        let trailed = Effect {
            emitters: vec![EmitterDesc {
                trail: Some(crate::desc::TrailDesc::default()),
                ..EmitterDesc::default()
            }],
            ..Effect::default()
        };
        assert!(matches!(
            Effect::from_bytes_with(&trailed.to_bytes(), &no_points),
            Err(EffectError::TooLarge {
                what: "a trail's point count",
                ..
            })
        ));
    }
}
