//! Ribbons: strips laid behind a moving point, and the tessellation
//! that turns any run of points — a standalone ribbon's or a particle's
//! trail — into rows a renderer draws as quads.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    reason = "subdivision counts are tiny and slot counts are bounded by the pool's u32 capacity"
)]

use std::collections::VecDeque;
use std::sync::Arc;

use renew_math::{Aabb3, Vec3};

use crate::desc::{RibbonDesc, RibbonFacing, RibbonStyle, RibbonUv};
use crate::shape::normalize_or;
use crate::value::{ColorLut, ScalarLut};

/// A ribbon style's curves, baked.
#[derive(Debug, Clone)]
pub(crate) struct StyleLut {
    width: ScalarLut,
    length: ColorLut,
    age: ColorLut,
}

impl StyleLut {
    pub fn bake(style: &RibbonStyle) -> Self {
        Self {
            width: ScalarLut::bake_curve(&style.width_over_length),
            length: ColorLut::bake_gradient(&style.color_over_length),
            age: ColorLut::bake_gradient(&style.color_over_age),
        }
    }
}

/// One cross-section of a tessellated ribbon: the two vertices are
/// `position - side` and `position + side`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RibbonRow {
    /// Centre of the cross-section, world space.
    pub position: Vec3,
    /// Half the ribbon's width, as a vector across it.
    pub side: Vec3,
    /// Colour here: linear RGBA, straight alpha.
    pub color: [f32; 4],
    /// Texture coordinate along the length: `0.0..=1.0` head to tail
    /// when stretched, repeats when tiled.
    pub v: f32,
    /// Half the ribbon's width here, metres.
    pub half_width: f32,
    /// Whether this row starts a strip: no quad joins it to the row
    /// before.
    pub first: bool,
}

/// A point of a strip, as the tessellator reads it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StripPoint {
    pub position: Vec3,
    /// The surface normal the point was laid with, or zero.
    pub normal: Vec3,
    pub color: [f32; 4],
    pub width: f32,
    /// Age over lifetime, `0.0..=1.0`.
    pub age: f32,
    /// Path length at which the point was laid, for tiled mapping.
    pub distance: f32,
}

/// Everything a strip needs besides its points.
pub(crate) struct StripParams<'a> {
    pub style: &'a RibbonStyle,
    pub lut: &'a StyleLut,
    /// Full width in metres before the style's curve.
    pub width: f32,
    /// Lift along the facing direction.
    pub offset: f32,
    pub camera: Vec3,
}

/// A point on the Catmull-Rom spline through `p1` and `p2` (with `p0`
/// and `p3` beyond them), parameterised by chord length so unevenly
/// spaced points — a short live head before a full-length segment — do
/// not overshoot or loop: on a straight run the spline is the straight
/// line. A missing neighbour (equal to its endpoint) is reflected.
fn catmull_rom(p0: Vec3, p1: Vec3, p2: Vec3, p3: Vec3, t: f32) -> Vec3 {
    let span = (p2 - p1).length();
    if span <= 1.0e-12 {
        return p1;
    }
    let p0 = if (p1 - p0).length_squared() <= 1.0e-20 {
        p1 * 2.0 - p2
    } else {
        p0
    };
    let p3 = if (p3 - p2).length_squared() <= 1.0e-20 {
        p2 * 2.0 - p1
    } else {
        p3
    };
    // Knots at cumulative chord lengths (Barry and Goldman's pyramid).
    let t1 = (p1 - p0).length();
    let t2 = t1 + span;
    let t3 = t2 + (p3 - p2).length();
    let u = t1 + span * t;
    let mix = |a: Vec3, b: Vec3, from: f32, to: f32| {
        let width = to - from;
        if width <= 1.0e-12 {
            a
        } else {
            a + (b - a) * ((u - from) / width)
        }
    };
    let a1 = mix(p0, p1, 0.0, t1);
    let a2 = mix(p1, p2, t1, t2);
    let a3 = mix(p2, p3, t2, t3);
    let b1 = mix(a1, a2, 0.0, t2);
    let b2 = mix(a2, a3, t1, t3);
    mix(b1, b2, t1, t2)
}

/// Tessellate one unbroken run of points, newest first, appending rows
/// to `out`. Fewer than two points, or a run with no length, adds
/// nothing.
pub(crate) fn build_strip(
    points: &[StripPoint],
    params: &StripParams<'_>,
    out: &mut Vec<RibbonRow>,
) {
    let count = points.len();
    if count < 2 {
        return;
    }
    let total: f32 = points
        .windows(2)
        .map(|pair| (pair[1].position - pair[0].position).length())
        .sum();
    if total <= 1.0e-6 {
        return;
    }
    let style = params.style;
    let pieces = style.smoothing.min(8) as usize + 1;
    let first_row = out.len();
    let row = |position: Vec3, along: f32, a: &StripPoint, b: &StripPoint, t: f32| {
        let l = (along / total).clamp(0.0, 1.0);
        let age = a.age + (b.age - a.age) * t;
        let width = a.width + (b.width - a.width) * t;
        let tint = crate::value::lerp4(a.color, b.color, t);
        let over_length = params.lut.length.eval(l, 0, 0);
        let over_age = params.lut.age.eval(age, 0, 0);
        let half_width = 0.5 * params.width * params.lut.width.eval(l, 0, 0) * width;
        let v = match style.uv {
            RibbonUv::Stretch => l,
            RibbonUv::Tile { length } => {
                (a.distance + (b.distance - a.distance) * t) / length.max(1.0e-4)
            }
        };
        RibbonRow {
            position,
            // Carries the laid normal until the second pass turns it
            // into the side vector.
            side: a.normal + (b.normal - a.normal) * t,
            color: [
                tint[0] * over_length[0] * over_age[0],
                tint[1] * over_length[1] * over_age[1],
                tint[2] * over_length[2] * over_age[2],
                tint[3] * over_length[3] * over_age[3],
            ],
            v,
            half_width,
            first: false,
        }
    };
    let mut walked = 0.0;
    for i in 0..count {
        let here = &points[i];
        // A point sitting on the one before it (the live head on the
        // point it has just laid) adds no row: a zero-length quad has
        // no direction to take a side vector from.
        let coincident =
            i > 0 && (here.position - points[i - 1].position).length_squared() < 1.0e-10;
        if !coincident {
            out.push(row(here.position, walked, here, here, 0.0));
        }
        if i + 1 < count {
            let next = &points[i + 1];
            let segment = (next.position - here.position).length();
            if pieces > 1 && segment > 1.0e-5 {
                let before = points[i.saturating_sub(1)].position;
                let after = points[(i + 2).min(count - 1)].position;
                for piece in 1..pieces {
                    let t = piece as f32 / pieces as f32;
                    let position = catmull_rom(before, here.position, next.position, after, t);
                    out.push(row(position, walked + segment * t, here, next, t));
                }
            }
            walked += segment;
        }
    }
    // Second pass: side vectors from each row's neighbours.
    let rows = &mut out[first_row..];
    let last = rows.len() - 1;
    let mut previous_side = Vec3::ZERO;
    for k in 0..=last {
        let tangent = rows[(k + 1).min(last)].position - rows[k.saturating_sub(1)].position;
        let laid = rows[k].side;
        let facing = match style.facing {
            RibbonFacing::Camera => params.camera - rows[k].position,
            RibbonFacing::Fixed(axis) => {
                if laid.length_squared() > 1.0e-12 {
                    laid
                } else {
                    Vec3::new(axis[0], axis[1], axis[2])
                }
            }
        };
        let facing = normalize_or(facing, Vec3::Y);
        // Where the tangent runs along the facing direction the cross
        // product vanishes; hold the previous row's side instead of
        // collapsing the ribbon.
        let fallback = normalize_or(previous_side, crate::shape::basis(facing).0);
        let side = normalize_or(tangent.cross(facing), fallback);
        previous_side = side;
        rows[k].side = side * rows[k].half_width;
        if params.offset != 0.0 {
            rows[k].position += facing * params.offset;
        }
    }
    rows[0].first = true;
}

/// Retire the tail of a strip continuously: move its oldest point
/// (`older`, the last of the run) `cut` of the way toward its newer
/// neighbour, carrying every attribute along, so the tail shortens
/// smoothly instead of losing a whole segment at once.
pub(crate) fn retract(older: StripPoint, newer: &StripPoint, cut: f32) -> StripPoint {
    let t = crate::value::saturate(cut);
    StripPoint {
        position: older.position + (newer.position - older.position) * t,
        normal: older.normal + (newer.normal - older.normal) * t,
        color: crate::value::lerp4(older.color, newer.color, t),
        width: older.width + (newer.width - older.width) * t,
        age: older.age + (newer.age - older.age) * t,
        distance: older.distance + (newer.distance - older.distance) * t,
    }
}

/// How much of the last segment lies past the end of life, from the
/// ages over lifetime of its newer and older ends (the older may be
/// past one: it is kept until its neighbour expires too).
pub(crate) fn expired_share(newer: f32, older: f32) -> f32 {
    if older <= 1.0 {
        0.0
    } else if older > newer {
        ((older - 1.0) / (older - newer)).min(1.0)
    } else {
        1.0
    }
}

/// A point of a standalone ribbon.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RibbonPoint {
    /// Where it was laid, world space.
    pub position: Vec3,
    /// The surface normal it was laid with; zero when none was given.
    pub normal: Vec3,
    /// Colour multiplier it was laid with.
    pub color: [f32; 4],
    /// Width multiplier it was laid with.
    pub width: f32,
    stamp: f32,
    distance: f32,
    /// No quad joins this point to the next older one.
    gap: bool,
}

#[derive(Debug)]
pub(crate) struct RibbonCompiled {
    pub desc: RibbonDesc,
    pub lut: StyleLut,
}

/// The most points one ribbon holds, whatever its description asks for.
pub const MAX_RIBBON_POINTS: u32 = 1 << 16;

/// The most ribbons one [`RibbonPool`] holds.
pub const MAX_POOL_RIBBONS: u32 = 1 << 16;

impl RibbonCompiled {
    pub fn new(desc: &RibbonDesc) -> Self {
        let mut desc = desc.clone();
        desc.max_points = desc.max_points.min(MAX_RIBBON_POINTS);
        desc.min_vertex_distance = if desc.min_vertex_distance.is_finite() {
            desc.min_vertex_distance.max(0.0)
        } else {
            0.0
        };
        Self {
            desc: desc.clone(),
            lut: StyleLut::bake(&desc.style),
        }
    }
}

/// A strip laid behind a moving point: push where the point is each
/// frame, and the ribbon keeps a live head there, lays fixed points
/// behind it by distance, ages them, and drops them when they expire.
///
/// Storage is allocated once for the description's point count; pushing
/// and updating allocate nothing.
#[derive(Debug)]
pub struct Ribbon {
    compiled: Arc<RibbonCompiled>,
    /// Newest first: the front is the live head.
    points: VecDeque<RibbonPoint>,
    time: f32,
    odometer: f32,
    broken: bool,
}

impl Ribbon {
    /// An empty ribbon for `desc`, holding at most
    /// [`MAX_RIBBON_POINTS`] points whatever `desc.max_points` asks.
    #[must_use]
    pub fn new(desc: &RibbonDesc) -> Self {
        Self::from_compiled(Arc::new(RibbonCompiled::new(desc)))
    }

    pub(crate) fn from_compiled(compiled: Arc<RibbonCompiled>) -> Self {
        let capacity = compiled.desc.max_points.max(2) as usize;
        Self {
            points: VecDeque::with_capacity(capacity),
            compiled,
            time: 0.0,
            odometer: 0.0,
            broken: true,
        }
    }

    /// The description this ribbon runs.
    #[must_use]
    pub fn desc(&self) -> &RibbonDesc {
        &self.compiled.desc
    }

    /// Move the head to `position`, laying a fixed point behind it when
    /// it has travelled the minimum vertex distance. A position that is
    /// not finite is ignored.
    pub fn push(&mut self, position: Vec3) {
        self.push_with(position, Vec3::ZERO, [1.0; 4], 1.0);
    }

    /// [`Self::push`] with what this stretch is laid with: a surface
    /// `normal` for a fixed-facing ribbon to lie against (zero for the
    /// style's own axis), and colour and width multipliers — the paint
    /// of the surface underfoot, the pressure of the contact. A position
    /// that is not finite is ignored (the ribbon stays as it was); a
    /// normal that is not finite reads as zero, and a colour component
    /// or width that is not finite as one.
    pub fn push_with(&mut self, position: Vec3, normal: Vec3, color: [f32; 4], width: f32) {
        if !position.is_finite() {
            return;
        }
        let normal = if normal.is_finite() {
            normal
        } else {
            Vec3::ZERO
        };
        let color = color.map(|c| if c.is_finite() { c } else { 1.0 });
        let width = if width.is_finite() { width } else { 1.0 };
        let capacity = self.compiled.desc.max_points.max(2) as usize;
        let min_distance = self.compiled.desc.min_vertex_distance.max(0.0);
        let mut point = RibbonPoint {
            position,
            normal,
            color,
            width,
            stamp: self.time,
            distance: self.odometer,
            gap: false,
        };
        if self.broken || self.points.len() < 2 {
            // Start a strip: a fixed anchor that joins nothing older,
            // and the live head on top of it.
            self.broken = false;
            while self.points.len() + 2 > capacity {
                self.points.pop_back();
            }
            self.points.push_front(RibbonPoint { gap: true, ..point });
            self.points.push_front(point);
            return;
        }
        let anchor = self.points[1];
        let travelled = (position - anchor.position).length();
        point.distance = anchor.distance + travelled;
        self.odometer = point.distance;
        if let RibbonUv::Tile { length } = self.compiled.desc.style.uv {
            // Tiled mapping only needs the distance modulo the tile, so
            // the odometer is pulled back by whole tiles before it grows
            // large enough to lose precision.
            let length = length.max(1.0e-4);
            if self.odometer > length * 4096.0 && self.odometer.is_finite() {
                let shift = (self.odometer / length).floor() * length;
                self.odometer -= shift;
                point.distance -= shift;
                for laid in &mut self.points {
                    laid.distance -= shift;
                }
            }
        }
        self.points[0] = point;
        if travelled >= min_distance && travelled > 0.0 {
            // The head becomes a fixed point; a new head rides on it.
            if self.points.len() >= capacity {
                self.points.pop_back();
            }
            self.points.push_front(point);
        }
    }

    /// End the current strip: the next push starts a new one that is
    /// not joined to it — a wheel leaving the ground, a blade sheathed.
    pub fn break_strip(&mut self) {
        self.broken = true;
    }

    /// Age the ribbon by `dt` seconds and drop expired points. The
    /// newest expired point of a strip is kept while the point after it
    /// lives: it is where the tail is cut, part-way along the segment.
    pub fn update(&mut self, dt: f32) {
        self.time += dt.max(0.0);
        let lifetime = self.compiled.desc.lifetime;
        while let Some(oldest) = self.points.back() {
            if self.time - oldest.stamp <= lifetime {
                break;
            }
            let count = self.points.len();
            let neighbour_lives = count >= 2
                && !self.points[count - 2].gap
                && self.time - self.points[count - 2].stamp <= lifetime;
            if neighbour_lives {
                break;
            }
            self.points.pop_back();
        }
        if self.points.len() < 2 {
            self.points.clear();
            self.broken = true;
        }
    }

    /// Drop every point at once.
    pub fn clear(&mut self) {
        self.points.clear();
        self.broken = true;
        self.odometer = 0.0;
    }

    /// How many points the ribbon holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.points.len()
    }

    /// Whether the ribbon has nothing to draw.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.points.is_empty()
    }

    /// The points, newest first.
    pub fn points(&self) -> impl Iterator<Item = &RibbonPoint> {
        self.points.iter()
    }

    /// The world-space box around every point, padded by the widest the
    /// strip can be drawn and its lift; `None` when there is nothing to
    /// draw.
    #[must_use]
    pub fn bounds(&self) -> Option<Aabb3> {
        let mut points = self.points.iter();
        let first = points.next()?;
        let (mut min, mut max) = (first.position, first.position);
        let mut widest = first.width.abs();
        for point in points {
            min = min.min(point.position);
            max = max.max(point.position);
            widest = widest.max(point.width.abs());
        }
        let desc = &self.compiled.desc;
        let pad =
            0.5 * desc.width.abs() * widest * self.compiled.lut.width.max_abs() + desc.offset.abs();
        let pad = Vec3::splat(if pad.is_finite() { pad } else { 0.0 });
        Some(Aabb3::new(min - pad, max + pad))
    }

    /// Age of a point over the ribbon's lifetime, `0.0..=1.0`.
    #[must_use]
    pub fn age_of(&self, point: &RibbonPoint) -> f32 {
        ((self.time - point.stamp) / self.compiled.desc.lifetime.max(1.0e-4)).clamp(0.0, 1.0)
    }

    /// Tessellate into rows facing `camera` (world space), appended to
    /// `out`. Builds its working memory afresh on every call; a caller
    /// tessellating every frame uses [`Self::tessellate_with`], which
    /// allocates nothing once its scratch and `out` have grown.
    pub fn tessellate(&self, camera: Vec3, out: &mut Vec<RibbonRow>) {
        let mut scratch = StripScratch::default();
        self.tessellate_with(camera, &mut scratch, out);
    }

    /// [`Self::tessellate`] with caller-owned scratch, for callers that
    /// tessellate every frame and want no allocation at all.
    pub fn tessellate_with(
        &self,
        camera: Vec3,
        scratch: &mut StripScratch,
        out: &mut Vec<RibbonRow>,
    ) {
        let desc = &self.compiled.desc;
        let params = StripParams {
            style: &desc.style,
            lut: &self.compiled.lut,
            width: desc.width,
            offset: desc.offset,
            camera,
        };
        scratch.points.clear();
        let lifetime = desc.lifetime.max(1.0e-4);
        // At capacity the oldest point goes when the head next lays one:
        // the tail is drawn retreating toward that moment.
        let capacity = desc.max_points.max(2) as usize;
        let full_cut = if self.points.len() >= capacity && desc.min_vertex_distance > 0.0 {
            match (self.points.front(), self.points.get(1)) {
                (Some(head), Some(anchor)) => {
                    (head.position - anchor.position).length() / desc.min_vertex_distance
                }
                _ => 0.0,
            }
        } else {
            0.0
        };
        let last = self.points.len().saturating_sub(1);
        for (index, point) in self.points.iter().enumerate() {
            let mut here = StripPoint {
                position: point.position,
                normal: point.normal,
                color: point.color,
                width: point.width,
                age: (self.time - point.stamp) / lifetime,
                distance: point.distance,
            };
            if index == last
                && let Some(newer) = scratch.points.last()
            {
                let cut = expired_share(newer.age, here.age).max(full_cut);
                here = retract(here, newer, cut);
            }
            here.age = crate::value::saturate(here.age);
            scratch.points.push(here);
            if point.gap {
                build_strip(&scratch.points, &params, out);
                scratch.points.clear();
            }
        }
        build_strip(&scratch.points, &params, out);
        scratch.points.clear();
    }
}

/// Reusable working memory for tessellation.
#[derive(Debug, Default)]
pub struct StripScratch {
    pub(crate) points: Vec<StripPoint>,
    pub(crate) order: Vec<u32>,
}

/// Names a ribbon in a [`RibbonPool`]; stale once the slot is reused.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RibbonHandle {
    index: u32,
    generation: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotState {
    Free,
    Held,
    /// Let go by its owner; frees itself once every point has expired.
    Fading,
}

#[derive(Debug)]
struct Slot {
    ribbon: Ribbon,
    generation: u32,
    state: SlotState,
}

/// A fixed set of ribbons sharing one description, handed out and
/// taken back without allocating — one per wheel, per blade, per
/// streak, with marks left to fade after their owner has gone.
#[derive(Debug)]
pub struct RibbonPool {
    slots: Vec<Slot>,
}

impl RibbonPool {
    /// `capacity` ribbons of `desc` (at most [`MAX_POOL_RIBBONS`]), all
    /// storage allocated now.
    #[must_use]
    pub fn new(desc: &RibbonDesc, capacity: u32) -> Self {
        let compiled = Arc::new(RibbonCompiled::new(desc));
        Self {
            slots: (0..capacity.min(MAX_POOL_RIBBONS))
                .map(|_| Slot {
                    ribbon: Ribbon::from_compiled(Arc::clone(&compiled)),
                    generation: 0,
                    state: SlotState::Free,
                })
                .collect(),
        }
    }

    /// Take a ribbon. Prefers a free slot; with none free, reuses the
    /// fading ribbon with the fewest points left; `None` when every
    /// ribbon is held.
    pub fn acquire(&mut self) -> Option<RibbonHandle> {
        let index = self
            .slots
            .iter()
            .position(|slot| slot.state == SlotState::Free)
            .or_else(|| {
                self.slots
                    .iter()
                    .enumerate()
                    .filter(|(_, slot)| slot.state == SlotState::Fading)
                    .min_by_key(|(_, slot)| slot.ribbon.len())
                    .map(|(index, _)| index)
            })?;
        let slot = &mut self.slots[index];
        slot.ribbon.clear();
        slot.generation = slot.generation.wrapping_add(1);
        slot.state = SlotState::Held;
        Some(RibbonHandle {
            index: index as u32,
            generation: slot.generation,
        })
    }

    /// The ribbon `handle` names, while it is held.
    pub fn get_mut(&mut self, handle: RibbonHandle) -> Option<&mut Ribbon> {
        let slot = self.slots.get_mut(handle.index as usize)?;
        (slot.generation == handle.generation && slot.state == SlotState::Held)
            .then_some(&mut slot.ribbon)
    }

    /// Let go of a ribbon: what it has laid stays and fades, and the
    /// slot frees itself when nothing is left. Answers whether the
    /// handle was live.
    pub fn release(&mut self, handle: RibbonHandle) -> bool {
        let Some(slot) = self.slots.get_mut(handle.index as usize) else {
            return false;
        };
        if slot.generation != handle.generation || slot.state != SlotState::Held {
            return false;
        }
        slot.ribbon.break_strip();
        slot.state = SlotState::Fading;
        true
    }

    /// Age every ribbon and free the faded ones.
    pub fn update(&mut self, dt: f32) {
        for slot in &mut self.slots {
            if slot.state == SlotState::Free {
                continue;
            }
            slot.ribbon.update(dt);
            if slot.state == SlotState::Fading && slot.ribbon.is_empty() {
                slot.state = SlotState::Free;
            }
        }
    }

    /// Every ribbon with something to draw.
    pub fn ribbons(&self) -> impl Iterator<Item = &Ribbon> {
        self.slots
            .iter()
            .filter(|slot| slot.state != SlotState::Free && !slot.ribbon.is_empty())
            .map(|slot| &slot.ribbon)
    }

    /// How many ribbons are held or still fading.
    #[must_use]
    pub fn in_use(&self) -> u32 {
        self.slots
            .iter()
            .filter(|slot| slot.state != SlotState::Free)
            .count() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::value::gradient_two;
    use renew_curve::Curve;

    fn desc() -> RibbonDesc {
        RibbonDesc {
            max_points: 8,
            lifetime: 1.0,
            min_vertex_distance: 1.0,
            width: 2.0,
            style: RibbonStyle {
                width_over_length: Curve::linear(0.0, 1.0, 1.0, 0.0),
                color_over_age: gradient_two([1.0; 4], [1.0, 1.0, 1.0, 0.0]),
                facing: RibbonFacing::Fixed([0.0, 1.0, 0.0]),
                ..RibbonStyle::default()
            },
            ..RibbonDesc::default()
        }
    }

    #[test]
    fn a_ribbon_lays_points_by_distance_and_keeps_a_live_head() {
        let mut ribbon = Ribbon::new(&desc());
        for step in 0..=10 {
            ribbon.push(Vec3::new(step as f32 * 0.25, 0.0, 0.0));
        }
        // 2.5 m travelled at one point per metre: anchor, two laid, head.
        assert_eq!(ribbon.len(), 4);
        let head = ribbon.points().next().map(|p| p.position.x);
        assert_eq!(head, Some(2.5), "the head rides the pushed position");
    }

    #[test]
    fn tessellation_follows_the_width_curve_and_lies_flat() {
        let mut ribbon = Ribbon::new(&desc());
        for step in 0..=8 {
            ribbon.push(Vec3::new(step as f32 * 0.5, 0.0, 0.0));
        }
        let mut rows = Vec::new();
        ribbon.tessellate(Vec3::new(0.0, 10.0, 0.0), &mut rows);
        assert!(rows.len() >= 4);
        assert!(rows[0].first);
        let head = rows[0];
        let tail = rows[rows.len() - 1];
        assert!(
            (head.half_width - 1.0).abs() < 1e-3,
            "full width at the head"
        );
        assert!(tail.half_width < 1e-3, "tapered to nothing at the tail");
        assert!(
            head.side.y.abs() < 1e-5,
            "a flat ribbon's side stays in the ground plane"
        );
        assert!(
            (head.side.z.abs() - 1.0).abs() < 1e-3,
            "across the direction of travel"
        );
        assert!((head.v - 0.0).abs() < 1e-5 && (tail.v - 1.0).abs() < 1e-5);
    }

    #[test]
    fn a_break_starts_a_second_strip_and_age_expires_points() {
        let mut ribbon = Ribbon::new(&desc());
        ribbon.push(Vec3::ZERO);
        ribbon.push(Vec3::new(2.0, 0.0, 0.0));
        ribbon.break_strip();
        ribbon.push(Vec3::new(10.0, 0.0, 0.0));
        ribbon.push(Vec3::new(12.0, 0.0, 0.0));
        let mut rows = Vec::new();
        ribbon.tessellate(Vec3::Y, &mut rows);
        assert_eq!(rows.iter().filter(|row| row.first).count(), 2, "two strips");
        ribbon.update(2.0);
        assert!(
            ribbon.is_empty(),
            "everything older than the lifetime is gone"
        );
    }

    #[test]
    fn a_pool_reuses_slots_and_refuses_stale_handles() {
        let mut pool = RibbonPool::new(&desc(), 2);
        let a = pool.acquire().expect("first slot");
        let b = pool.acquire().expect("second slot");
        assert!(pool.acquire().is_none(), "both held");
        pool.get_mut(a).expect("held").push(Vec3::ZERO);
        assert!(pool.release(a));
        assert!(pool.get_mut(a).is_none(), "released handles are stale");
        pool.update(5.0);
        assert_eq!(pool.in_use(), 1, "the faded slot freed itself");
        let c = pool.acquire().expect("reused slot");
        assert_ne!(a, c, "a reused slot has a new generation");
        assert!(pool.get_mut(b).is_some());
    }

    #[test]
    fn a_spline_through_coincident_points_stays_put_and_a_straight_run_stays_straight() {
        let p = Vec3::new(1.0, 2.0, 3.0);
        assert_eq!(catmull_rom(p, p, p, p, 0.5), p);
        let at = catmull_rom(
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(2.0, 0.0, 0.0),
            Vec3::new(3.0, 0.0, 0.0),
            0.5,
        );
        assert!((at - Vec3::new(1.5, 0.0, 0.0)).length() < 1e-5);
    }

    #[test]
    fn the_expired_share_of_a_segment_follows_the_ages_of_its_ends() {
        assert_eq!(expired_share(0.5, 0.9), 0.0, "nothing past the end of life");
        assert!((expired_share(0.5, 1.5) - 0.5).abs() < 1e-6, "half of it");
        assert_eq!(expired_share(1.2, 1.2), 1.0, "both ends past: all of it");
        assert_eq!(expired_share(2.0, 1.5), 1.0);
    }
}
