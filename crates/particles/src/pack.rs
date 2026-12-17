//! Packing for drawing: live particles and ribbons become flat
//! instance records a GPU pipeline — this crate's own, behind the
//! `render` feature, or anyone else's — draws as instanced quads.
//!
//! Device-free on purpose: culling, sorting, flipbook frames and ribbon
//! tessellation are arithmetic, testable and measurable without a GPU.
//! Every buffer is allocated when the packer is built and reused each
//! frame.
//!
//! # Record layouts (native-endian `f32`s)
//!
//! Billboard, [`BILLBOARD_STRIDE`] bytes, six `vec4`s:
//! `(position.xyz, rotation)`, `(width, height, frame, orientation)`,
//! `(colour rgba, straight alpha)`, `(axis.xyz, frame count)`,
//! `(tile min u, min v, max u, max v)`,
//! `(blend, lit, soft distance, flipbook grid)`.
//! Orientation is `0` camera-facing, `1` stretched along `axis`, `2`
//! upright about +Y, `3` facing `axis`. Blend is `0` alpha, `1`
//! additive, `2` premultiplied. The grid packs
//! `columns + 64 * rows + 4096 * cross_fade + 8192 * loops` (`loops`: the
//! sequence wraps from its last frame to its first; otherwise the
//! cross-fade holds the last frame).
//!
//! Ribbon segment, [`RIBBON_STRIDE`] bytes, eight `vec4`s: the two end
//! rows as `(centre.xyz, v)`, then their `(side.xyz, _)` with blend in
//! the first `w` and soft distance in the second, their colours, the
//! tile, and `(core width, core gain, lit, tiled)`.
//!
//! Mesh instance, [`MESH_STRIDE`] bytes, five `vec4`s:
//! `(position.xyz, angle)`, `(rotation axis.xyz, _)`,
//! `(scale.xyz, lit)`, colour, `(blend, _, soft distance, _)`.
//!
//! View block, [`VIEW_BLOCK_BYTES`] bytes, std140: `mat4
//! view_projection`, then `vec4`s camera right, up, forward, position,
//! depth parameters, `(1/width, 1/height, soft enabled, 0)`, sun travel
//! direction, sun colour, ambient colour.

#![allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::chunks_exact_to_as_chunks,
    clippy::many_single_char_names,
    clippy::too_many_lines,
    reason = "frame indices, grid sizes and counts are small non-negative integers by construction; records are written field by field in one place so the layout reads top to bottom"
)]

use renew_math::{Aabb3, Mat4, Vec3};

use crate::desc::{BlendMode, DrawDesc, RenderMode, RibbonStyle, RibbonUv, SortMode};
use crate::effect::{EffectInstance, EffectPlayer};
use crate::emitter::EmitterInstance;
use crate::ribbon::{Ribbon, RibbonPool, RibbonRow, StripScratch};
use crate::shape::normalize_or;
use crate::value::unit_hash;

/// Bytes per packed billboard record.
pub const BILLBOARD_STRIDE: usize = 96;
/// Bytes per packed ribbon segment record.
pub const RIBBON_STRIDE: usize = 128;
/// Bytes per packed mesh-particle record.
pub const MESH_STRIDE: usize = 80;
/// Bytes of the per-view uniform block.
pub const VIEW_BLOCK_BYTES: usize = 208;

const SALT_FRAME: u32 = 101;
const SALT_AXIS: u32 = 102;

/// The camera and light a frame of effects is packed and drawn for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewParams {
    /// World to clip space.
    pub view_projection: Mat4,
    /// View to clip space — what scene depth is turned back into
    /// distance with, for soft particles.
    pub projection: Mat4,
    /// The eye, world space.
    pub camera_position: Vec3,
    /// The direction that runs toward the right of the screen, unit
    /// length.
    pub camera_right: Vec3,
    /// The eye's up axis, unit length.
    pub camera_up: Vec3,
    /// The direction the eye looks, unit length.
    pub camera_forward: Vec3,
    /// Size in pixels of the whole target being drawn into — what
    /// turns a fragment's pixel position into a scene-depth texture
    /// coordinate. A view that fills only part of the target still
    /// names the whole target here.
    pub target_size: [f32; 2],
    /// The direction sunlight travels (a noon sun is `(0, -1, 0)`).
    pub sun_direction: Vec3,
    /// Sun colour, linear.
    pub sun_color: [f32; 3],
    /// Ambient colour, linear.
    pub ambient: [f32; 3],
}

impl ViewParams {
    /// A view from a world-to-view matrix and a projection (reversed Z,
    /// clip Y down — the engine's convention), lit by a white overhead
    /// sun and grey ambient until the caller says otherwise.
    #[must_use]
    pub fn from_matrices(view: Mat4, projection: Mat4, target_size: [f32; 2]) -> Self {
        // A rigid view matrix's rows are the camera's axes. Which way
        // view +X runs across the screen is the projection's choice, so
        // "right" is taken as the direction clip x grows in.
        let [c0, c1, c2, c3] = view.cols;
        let across = if projection.cols[0].x < 0.0 {
            -1.0
        } else {
            1.0
        };
        let right = Vec3::new(c0.x, c1.x, c2.x);
        let up = Vec3::new(c0.y, c1.y, c2.y);
        let back = Vec3::new(c0.z, c1.z, c2.z);
        let position = -(right * c3.x + up * c3.y + back * c3.z);
        Self {
            view_projection: projection * view,
            projection,
            camera_position: position,
            camera_right: right * across,
            camera_up: up,
            camera_forward: -back,
            target_size,
            sun_direction: normalize_or(Vec3::new(-0.4, -1.0, -0.3), -Vec3::Y),
            sun_color: [1.0; 3],
            ambient: [0.35; 3],
        }
    }

    /// A perspective view from `eye` toward `target` that fills a
    /// target of `target_size` pixels.
    #[must_use]
    pub fn look_at(
        eye: Vec3,
        target: Vec3,
        fov_y: f32,
        near: f32,
        far: f32,
        target_size: [f32; 2],
    ) -> Self {
        let aspect = target_size[0] / target_size[1].max(1.0);
        Self::from_matrices(
            Mat4::look_at(eye, target, Vec3::Y),
            Mat4::perspective(fov_y, aspect, near, far),
            target_size,
        )
    }

    /// The view block's bytes; `soft` says whether scene depth is bound
    /// for soft particles this frame.
    #[must_use]
    pub fn block(&self, soft: bool) -> [u8; VIEW_BLOCK_BYTES] {
        let p = self.projection.cols;
        let mut floats = [0.0f32; VIEW_BLOCK_BYTES / 4];
        for (column, out) in self
            .view_projection
            .cols
            .iter()
            .zip(floats.chunks_exact_mut(4))
        {
            out.copy_from_slice(&[column.x, column.y, column.z, column.w]);
        }
        let mut vec4 =
            |slot: usize, v: [f32; 4]| floats[16 + slot * 4..20 + slot * 4].copy_from_slice(&v);
        let v3 = |v: Vec3| [v.x, v.y, v.z, 0.0];
        vec4(0, v3(self.camera_right));
        vec4(1, v3(self.camera_up));
        vec4(2, v3(self.camera_forward));
        vec4(3, v3(self.camera_position));
        // distance = (d * x + y) / (d * z + w) for a stored depth d.
        vec4(4, [p[3].w, -p[3].z, p[2].w, -p[2].z]);
        vec4(
            5,
            [
                1.0 / self.target_size[0].max(1.0),
                1.0 / self.target_size[1].max(1.0),
                if soft { 1.0 } else { 0.0 },
                0.0,
            ],
        );
        vec4(6, v3(self.sun_direction));
        vec4(
            7,
            [self.sun_color[0], self.sun_color[1], self.sun_color[2], 0.0],
        );
        vec4(8, [self.ambient[0], self.ambient[1], self.ambient[2], 0.0]);
        let mut bytes = [0u8; VIEW_BLOCK_BYTES];
        for (out, value) in bytes.chunks_exact_mut(4).zip(floats) {
            out.copy_from_slice(&value.to_ne_bytes());
        }
        bytes
    }

    /// Whether a world-space box is entirely outside the view's side or
    /// near planes.
    #[must_use]
    pub fn culls(&self, bounds: Aabb3) -> bool {
        let (min, max) = (bounds.min(), bounds.max());
        // Bit i set: every corner is outside plane i.
        let mut outside = 0b1_1111u8;
        for corner in 0..8 {
            let p = Vec3::new(
                if corner & 1 == 0 { min.x } else { max.x },
                if corner & 2 == 0 { min.y } else { max.y },
                if corner & 4 == 0 { min.z } else { max.z },
            );
            let clip = self.view_projection.transform(p.extend(1.0));
            let mut mask = 0u8;
            mask |= u8::from(clip.x < -clip.w);
            mask |= u8::from(clip.x > clip.w) << 1;
            mask |= u8::from(clip.y < -clip.w) << 2;
            mask |= u8::from(clip.y > clip.w) << 3;
            // Reversed depth: beyond the near plane is z > w.
            mask |= u8::from(clip.z > clip.w) << 4;
            outside &= mask;
        }
        outside != 0
    }
}

/// How much a [`Packer`] can hold; all of it is allocated up front.
///
/// Each field is capped where it is used (see [`PackLimits::bounded`]),
/// so a careless number cannot ask for an unbounded allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackLimits {
    /// Texture layers emitters and ribbons may name.
    pub layers: u32,
    /// Billboards per layer per frame.
    pub billboards: u32,
    /// Ribbon segments per layer per frame.
    pub ribbon_segments: u32,
    /// Meshes mesh particles may name.
    pub meshes: u32,
    /// Instances per mesh per frame.
    pub mesh_instances: u32,
}

impl Default for PackLimits {
    fn default() -> Self {
        Self {
            layers: 1,
            billboards: 65_536,
            ribbon_segments: 16_384,
            meshes: 0,
            mesh_instances: 4_096,
        }
    }
}

impl PackLimits {
    /// The limits with every field capped: 64 layers, 4 194 304
    /// billboards, 1 048 576 ribbon segments, 256 meshes and 1 048 576
    /// mesh instances. What [`Packer::new`] and the renderers use.
    #[must_use]
    pub fn bounded(&self) -> Self {
        Self {
            layers: self.layers.min(64),
            billboards: self.billboards.min(1 << 22),
            ribbon_segments: self.ribbon_segments.min(1 << 20),
            meshes: self.meshes.min(256),
            mesh_instances: self.mesh_instances.min(1 << 20),
        }
    }
}

/// What a frame's packing left out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PackStats {
    /// Particles packed, quads and meshes together.
    pub particles: u32,
    /// Ribbon segments packed.
    pub ribbon_segments: u32,
    /// Emitters skipped because they were culled or out of view.
    pub emitters_culled: u32,
    /// Records dropped because a buffer was full or a layer or mesh
    /// index was out of range.
    pub dropped: u32,
}

#[derive(Debug)]
struct Records {
    bytes: Vec<u8>,
    stride: usize,
    limit: usize,
}

impl Records {
    fn new(stride: usize, limit: u32) -> Self {
        Self {
            bytes: Vec::with_capacity(stride * limit as usize),
            stride,
            limit: limit as usize,
        }
    }

    fn count(&self) -> usize {
        self.bytes.len() / self.stride
    }

    fn room(&self) -> usize {
        self.limit - self.count()
    }

    /// Forget every record from `count` on.
    fn truncate(&mut self, count: usize) {
        self.bytes.truncate(count * self.stride);
    }

    /// Reverse the order of records `from..to`.
    fn reverse(&mut self, from: usize, to: usize) {
        let stride = self.stride;
        let (mut low, mut high) = (from, to);
        while low + 1 < high {
            high -= 1;
            let (head, tail) = self.bytes.split_at_mut(high * stride);
            head[low * stride..(low + 1) * stride].swap_with_slice(&mut tail[..stride]);
            low += 1;
        }
    }

    /// Reserve `count` zeroed records and hand them back for writing.
    fn grow(&mut self, count: usize) -> &mut [u8] {
        let start = self.bytes.len();
        self.bytes.resize(start + count * self.stride, 0);
        &mut self.bytes[start..]
    }
}

#[inline]
fn write_record<const N: usize>(out: &mut [u8], record: &[f32; N]) {
    for (bytes, value) in out.chunks_exact_mut(4).zip(record) {
        bytes.copy_from_slice(&value.to_ne_bytes());
    }
}

/// Stable least-significant-digit radix sort of `order` by `keys`
/// (ascending), three 11-bit passes, using the two scratch vectors.
fn radix_sort(
    keys: &mut Vec<u32>,
    order: &mut Vec<u32>,
    keys_tmp: &mut Vec<u32>,
    order_tmp: &mut Vec<u32>,
) {
    let n = keys.len();
    keys_tmp.clear();
    keys_tmp.resize(n, 0);
    order_tmp.clear();
    order_tmp.resize(n, 0);
    for pass in 0..3 {
        let shift = pass * 11;
        let mut counts = [0u32; 2048];
        for key in keys.iter() {
            counts[((key >> shift) & 2047) as usize] += 1;
        }
        let mut total = 0u32;
        for slot in &mut counts {
            let here = *slot;
            *slot = total;
            total += here;
        }
        for (key, index) in keys.iter().zip(order.iter()) {
            let bucket = ((key >> shift) & 2047) as usize;
            let at = counts[bucket] as usize;
            counts[bucket] += 1;
            keys_tmp[at] = *key;
            order_tmp[at] = *index;
        }
        core::mem::swap(keys, keys_tmp);
        core::mem::swap(order, order_tmp);
    }
}

fn blend_code(blend: BlendMode) -> f32 {
    match blend {
        BlendMode::Alpha => 0.0,
        BlendMode::Additive => 1.0,
        BlendMode::Premultiplied => 2.0,
    }
}

/// Packs a frame's effects into instance records.
///
/// Call [`Self::begin`] with the view, add what should be drawn in the
/// order it should be drawn (within one layer, records keep the order
/// they were added in), then read the packed bytes.
#[derive(Debug)]
pub struct Packer {
    view: ViewParams,
    billboards: Vec<Records>,
    ribbons: Vec<Records>,
    meshes: Vec<Records>,
    keys: Vec<u32>,
    order: Vec<u32>,
    keys_tmp: Vec<u32>,
    order_tmp: Vec<u32>,
    rows: Vec<RibbonRow>,
    strip: StripScratch,
    instance_order: Vec<u32>,
    /// Record counts of every buffer at each instance boundary, when a
    /// player's instances have to be packed nearest first.
    marks: Vec<u32>,
    stats: PackStats,
}

impl Packer {
    /// A packer with room for `limits` (capped by
    /// [`PackLimits::bounded`]).
    #[must_use]
    pub fn new(limits: &PackLimits) -> Self {
        let limits = &limits.bounded();
        let per = |stride: usize, sets: u32, limit: u32| -> Vec<Records> {
            (0..sets).map(|_| Records::new(stride, limit)).collect()
        };
        let sort = limits.billboards.max(limits.mesh_instances) as usize;
        Self {
            view: ViewParams::from_matrices(Mat4::IDENTITY, Mat4::IDENTITY, [1.0, 1.0]),
            billboards: per(BILLBOARD_STRIDE, limits.layers, limits.billboards),
            ribbons: per(RIBBON_STRIDE, limits.layers, limits.ribbon_segments),
            meshes: per(MESH_STRIDE, limits.meshes, limits.mesh_instances),
            keys: Vec::with_capacity(sort),
            order: Vec::with_capacity(sort),
            keys_tmp: Vec::with_capacity(sort),
            order_tmp: Vec::with_capacity(sort),
            rows: Vec::with_capacity(limits.ribbon_segments as usize + 64),
            strip: StripScratch {
                points: Vec::with_capacity(1100),
                order: Vec::with_capacity(1100),
            },
            instance_order: Vec::with_capacity(256),
            marks: Vec::new(),
            stats: PackStats::default(),
        }
    }

    /// Start a frame seen through `view`, forgetting the last one.
    pub fn begin(&mut self, view: &ViewParams) {
        self.view = *view;
        for records in self
            .billboards
            .iter_mut()
            .chain(&mut self.ribbons)
            .chain(&mut self.meshes)
        {
            records.bytes.clear();
        }
        self.stats = PackStats::default();
    }

    /// The view this frame is packed for.
    #[must_use]
    pub fn view(&self) -> &ViewParams {
        &self.view
    }

    /// What this frame packed and what it had to leave out.
    #[must_use]
    pub fn stats(&self) -> PackStats {
        self.stats
    }

    /// Layer `layer`'s billboard records and how many there are.
    #[must_use]
    pub fn billboards(&self, layer: u32) -> (&[u8], u32) {
        self.billboards
            .get(layer as usize)
            .map_or((&[], 0), |records| {
                (&records.bytes[..], records.count() as u32)
            })
    }

    /// Layer `layer`'s ribbon segment records and how many there are.
    #[must_use]
    pub fn ribbon_segments(&self, layer: u32) -> (&[u8], u32) {
        self.ribbons
            .get(layer as usize)
            .map_or((&[], 0), |records| {
                (&records.bytes[..], records.count() as u32)
            })
    }

    /// Mesh `mesh`'s instance records and how many there are.
    #[must_use]
    pub fn mesh_instances(&self, mesh: u32) -> (&[u8], u32) {
        self.meshes.get(mesh as usize).map_or((&[], 0), |records| {
            (&records.bytes[..], records.count() as u32)
        })
    }

    /// Every buffer, billboards then ribbons then meshes.
    fn sets_mut(&mut self) -> impl Iterator<Item = &mut Records> {
        self.billboards
            .iter_mut()
            .chain(&mut self.ribbons)
            .chain(&mut self.meshes)
    }

    /// Note every buffer's record count in `marks`.
    fn mark(&mut self) {
        let Self {
            billboards,
            ribbons,
            meshes,
            marks,
            ..
        } = self;
        for records in billboards.iter().chain(&*ribbons).chain(&*meshes) {
            marks.push(records.count() as u32);
        }
    }

    /// Pack every live instance of a player.
    ///
    /// Instances are drawn farthest first, by the distance of each
    /// one's position from the camera, so alpha-blended effects that
    /// overlap on screen cover each other in the right order. When a
    /// buffer cannot hold them all, the farthest instances' records are
    /// the ones left out: the instances are then packed nearest first
    /// and each buffer's instance blocks put back in far-to-near order.
    pub fn add_player(&mut self, player: &EffectPlayer) {
        let eye = self.view.camera_position;
        self.keys.clear();
        self.order.clear();
        for (slot, instance) in player.slots() {
            let distance = (instance.position() - eye).length_squared();
            self.keys.push(!distance.to_bits());
            self.order.push(slot as u32);
        }
        radix_sort(
            &mut self.keys,
            &mut self.order,
            &mut self.keys_tmp,
            &mut self.order_tmp,
        );
        // `order` is reused by each emitter's own sort, so the ranking
        // is copied out before any emitter is packed.
        self.instance_order.clear();
        self.instance_order.extend_from_slice(&self.order);
        self.marks.clear();
        self.mark();
        let stats = self.stats;
        for rank in 0..self.instance_order.len() {
            if let Some(instance) = player.slot(self.instance_order[rank] as usize) {
                self.add_instance(instance);
            }
        }
        if self.sets_mut().all(|records| records.room() > 0) {
            return;
        }
        // A buffer filled up: pack again, nearest first, noting where
        // each instance's records start in every buffer.
        let sets = self.marks.len();
        for set in 0..sets {
            let start = self.marks[set] as usize;
            if let Some(records) = self.sets_mut().nth(set) {
                records.truncate(start);
            }
        }
        self.stats = stats;
        for rank in (0..self.instance_order.len()).rev() {
            if rank + 1 < self.instance_order.len() {
                self.mark();
            }
            if let Some(instance) = player.slot(self.instance_order[rank] as usize) {
                self.add_instance(instance);
            }
        }
        self.mark();
        // Reverse each buffer's run of records, then each instance's
        // block within it: the blocks come out far to near, each in its
        // own order.
        let marks = core::mem::take(&mut self.marks);
        let rows = marks.len() / sets;
        for (set, records) in self.sets_mut().enumerate() {
            let at = |row: usize| marks[row * sets + set] as usize;
            let (start, end) = (at(0), at(rows - 1));
            records.reverse(start, end);
            for row in 0..rows - 1 {
                let (from, to) = (at(row), at(row + 1));
                records.reverse(start + end - to, start + end - from);
            }
        }
        self.marks = marks;
    }

    /// Pack an effect instance: its emitters in order, then its ribbons.
    pub fn add_instance(&mut self, instance: &EffectInstance) {
        for emitter in instance.emitters() {
            self.add_emitter(emitter);
        }
        for ribbon in instance.ribbons() {
            self.add_ribbon(ribbon);
        }
    }

    /// Pack every ribbon of a pool.
    pub fn add_ribbon_pool(&mut self, pool: &RibbonPool) {
        for ribbon in pool.ribbons() {
            self.add_ribbon(ribbon);
        }
    }

    /// Pack a standalone ribbon.
    pub fn add_ribbon(&mut self, ribbon: &Ribbon) {
        if ribbon.is_empty() {
            return;
        }
        self.rows.clear();
        ribbon.tessellate_with(self.view.camera_position, &mut self.strip, &mut self.rows);
        self.flush_rows(&ribbon.desc().style);
    }

    /// Pack one emitter: its particles as quads or meshes, and their
    /// trails — including trails whose particles have died, which are
    /// drawn for as long as they last. The view test uses bounds that
    /// cover the trails, so a trail on screen is drawn even when its
    /// head is not.
    pub fn add_emitter(&mut self, emitter: &EmitterInstance) {
        // Bounds are `None` exactly when nothing is left to draw.
        let Some(bounds) = emitter.bounds() else {
            return;
        };
        if emitter.is_culled() || self.view.culls(bounds) {
            self.stats.emitters_culled += 1;
            return;
        }
        let draw = emitter.desc().render;
        if emitter.live() > 0 {
            self.sort(emitter, draw.sort);
            match draw.mode {
                RenderMode::None => {}
                RenderMode::Mesh { mesh } => self.pack_meshes(emitter, &draw, mesh),
                _ => self.pack_billboards(emitter, &draw),
            }
        }
        if let Some(trail) = &emitter.desc().trail {
            self.rows.clear();
            emitter.tessellate_trails(self.view.camera_position, &mut self.strip, &mut self.rows);
            self.flush_rows(&trail.style);
        }
    }

    /// Fill `order` with the emitter's particle indices in draw order.
    fn sort(&mut self, emitter: &EmitterInstance, mode: SortMode) {
        let count = emitter.live();
        self.order.clear();
        self.order.extend(0..count);
        self.keys.clear();
        match mode {
            SortMode::None => return,
            SortMode::ByDistance => {
                let forward = self.view.camera_forward;
                let eye = self.view.camera_position;
                if emitter.is_local() {
                    let (origin, rotation) = (emitter.origin(), emitter.orientation());
                    self.keys.extend(emitter.positions().iter().map(|p| {
                        let depth = (rotation.rotate(*p) + origin - eye).dot(forward);
                        !depth.max(0.0).to_bits()
                    }));
                } else {
                    self.keys.extend(
                        emitter
                            .positions()
                            .iter()
                            .map(|p| !(*p - eye).dot(forward).max(0.0).to_bits()),
                    );
                }
            }
            SortMode::OldestFirst => self
                .keys
                .extend(emitter.ages().iter().map(|age| !age.max(0.0).to_bits())),
            SortMode::YoungestFirst => self
                .keys
                .extend(emitter.ages().iter().map(|age| age.max(0.0).to_bits())),
        }
        radix_sort(
            &mut self.keys,
            &mut self.order,
            &mut self.keys_tmp,
            &mut self.order_tmp,
        );
    }

    fn pack_billboards(&mut self, emitter: &EmitterInstance, draw: &DrawDesc) {
        let Some(records) = self.billboards.get_mut(draw.layer as usize) else {
            self.stats.dropped += emitter.live();
            return;
        };
        // When the buffer is full, the records that would draw first are
        // dropped: under distance sorting those are the farthest.
        let wanted = self.order.len();
        let count = wanted.min(records.room());
        let skip = wanted - count;
        self.stats.dropped += skip as u32;
        self.stats.particles += count as u32;

        let local = emitter.is_local();
        let (origin, rotation) = (emitter.origin(), emitter.orientation());
        let positions = emitter.positions();
        let velocities = emitter.velocities();
        let sizes = emitter.sizes();
        let colors = emitter.colors();
        let rotations = emitter.rotations();
        let ages = emitter.ages();
        let inverse_lifetimes = emitter.inverse_lifetimes();
        let seeds = emitter.seeds();

        let (orientation, fixed_axis) = match draw.mode {
            RenderMode::Stretched { .. } => (1.0, Vec3::ZERO),
            RenderMode::Vertical => (2.0, Vec3::ZERO),
            RenderMode::Horizontal => (3.0, Vec3::Y),
            RenderMode::WorldAligned { normal } => {
                let normal = normalize_or(Vec3::new(normal[0], normal[1], normal[2]), Vec3::Y);
                (3.0, rotation.rotate(normal))
            }
            _ => (0.0, Vec3::ZERO),
        };
        let (frames, grid) = match &draw.flipbook {
            Some(book) => {
                // Whether the sequence runs past its last frame back to
                // the first; a play-once sequence cross-fades into its
                // last frame and holds it.
                let loops = book.random_start || book.fps != 0.0 || book.cycles > 1.0;
                (
                    book.frames.max(1) as f32,
                    (book.columns.clamp(1, 63) + 64 * book.rows.clamp(1, 63)) as f32
                        + if book.blend { 4096.0 } else { 0.0 }
                        + if loops { 8192.0 } else { 0.0 },
                )
            }
            None => (1.0, 65.0),
        };
        let misc = [blend_code(draw.blend), draw.lit, draw.soft_distance, grid];
        let tile = draw.tile;

        let out = records.grow(count);
        for (chunk, &index) in out
            .chunks_exact_mut(BILLBOARD_STRIDE)
            .zip(&self.order[skip..])
        {
            let i = index as usize;
            let p = if local {
                rotation.rotate(positions[i]) + origin
            } else {
                positions[i]
            };
            let frame = match &draw.flipbook {
                Some(book) => {
                    let start = if book.random_start {
                        (unit_hash(seeds[i], SALT_FRAME) * frames).floor()
                    } else {
                        0.0
                    };
                    let progress = (ages[i] * inverse_lifetimes[i]).min(0.9999);
                    (start + progress * frames * book.cycles + ages[i] * book.fps)
                        .rem_euclid(frames)
                }
                None => 0.0,
            };
            let axis = if let RenderMode::Stretched {
                speed_scale,
                length_scale,
            } = draw.mode
            {
                let v = if local {
                    rotation.rotate(velocities[i])
                } else {
                    velocities[i]
                };
                // The quad's full length along its velocity.
                let speed = v.length();
                let direction = if speed > 1.0e-6 {
                    v * (1.0 / speed)
                } else {
                    Vec3::Y
                };
                direction * (sizes[i][0] * length_scale + speed * speed_scale)
            } else {
                fixed_axis
            };
            let c = colors[i];
            write_record(
                chunk,
                &[
                    p.x,
                    p.y,
                    p.z,
                    rotations[i],
                    sizes[i][0],
                    sizes[i][1],
                    frame,
                    orientation,
                    c[0],
                    c[1],
                    c[2],
                    c[3],
                    axis.x,
                    axis.y,
                    axis.z,
                    frames,
                    tile[0],
                    tile[1],
                    tile[2],
                    tile[3],
                    misc[0],
                    misc[1],
                    misc[2],
                    misc[3],
                ],
            );
        }
    }

    fn pack_meshes(&mut self, emitter: &EmitterInstance, draw: &DrawDesc, mesh: u32) {
        let Some(records) = self.meshes.get_mut(mesh as usize) else {
            self.stats.dropped += emitter.live();
            return;
        };
        // When the buffer is full, the records that would draw first are
        // dropped: under distance sorting those are the farthest.
        let wanted = self.order.len();
        let count = wanted.min(records.room());
        let skip = wanted - count;
        self.stats.dropped += skip as u32;
        self.stats.particles += count as u32;
        let local = emitter.is_local();
        let (origin, rotation) = (emitter.origin(), emitter.orientation());
        let positions = emitter.positions();
        let sizes = emitter.sizes();
        let colors = emitter.colors();
        let rotations = emitter.rotations();
        let seeds = emitter.seeds();
        let blend = blend_code(draw.blend);
        let out = records.grow(count);
        for (chunk, &index) in out.chunks_exact_mut(MESH_STRIDE).zip(&self.order[skip..]) {
            let i = index as usize;
            let p = if local {
                rotation.rotate(positions[i]) + origin
            } else {
                positions[i]
            };
            // A fixed tumbling axis per particle, from its seed.
            let y = unit_hash(seeds[i], SALT_AXIS) * 2.0 - 1.0;
            let phi = unit_hash(seeds[i], SALT_AXIS + 1) * core::f32::consts::TAU;
            let r = (1.0 - y * y).max(0.0).sqrt();
            let c = colors[i];
            write_record(
                chunk,
                &[
                    p.x,
                    p.y,
                    p.z,
                    rotations[i],
                    r * phi.cos(),
                    y,
                    r * phi.sin(),
                    0.0,
                    sizes[i][0],
                    sizes[i][1],
                    sizes[i][0],
                    draw.lit,
                    c[0],
                    c[1],
                    c[2],
                    c[3],
                    blend,
                    0.0,
                    draw.soft_distance,
                    0.0,
                ],
            );
        }
    }

    /// Turn the tessellated rows in `self.rows` into segment records.
    fn flush_rows(&mut self, style: &RibbonStyle) {
        let Some(records) = self.ribbons.get_mut(style.layer as usize) else {
            self.stats.dropped += self.rows.len() as u32;
            return;
        };
        let blend = blend_code(style.blend);
        let tiled = if matches!(style.uv, RibbonUv::Tile { .. }) {
            1.0
        } else {
            0.0
        };
        for pair in self.rows.windows(2) {
            let (a, b) = (&pair[0], &pair[1]);
            if b.first {
                continue;
            }
            if records.room() == 0 {
                self.stats.dropped += 1;
                continue;
            }
            self.stats.ribbon_segments += 1;
            write_record(
                records.grow(1),
                &[
                    a.position.x,
                    a.position.y,
                    a.position.z,
                    a.v,
                    b.position.x,
                    b.position.y,
                    b.position.z,
                    b.v,
                    a.side.x,
                    a.side.y,
                    a.side.z,
                    blend,
                    b.side.x,
                    b.side.y,
                    b.side.z,
                    style.soft_distance,
                    a.color[0],
                    a.color[1],
                    a.color[2],
                    a.color[3],
                    b.color[0],
                    b.color[1],
                    b.color[2],
                    b.color[3],
                    style.tile[0],
                    style.tile[1],
                    style.tile[2],
                    style.tile[3],
                    style.core_width,
                    style.core_gain,
                    style.lit,
                    tiled,
                ],
            );
        }
        self.rows.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_radix_sort_orders_indices_by_key_and_is_stable() {
        let mut keys = vec![5u32, 1, 0xFFFF_FFFF, 1, 70_000, 0];
        let mut order: Vec<u32> = (0..6).collect();
        radix_sort(&mut keys, &mut order, &mut Vec::new(), &mut Vec::new());
        assert_eq!(order, vec![5, 1, 3, 0, 4, 2]);
        assert_eq!(keys, vec![0, 1, 1, 5, 70_000, 0xFFFF_FFFF]);
    }

    #[test]
    fn a_view_recovers_the_camera_from_its_matrices_and_culls_what_is_behind_it() {
        let eye = Vec3::new(1.0, 2.0, 5.0);
        let view = ViewParams::look_at(
            eye,
            Vec3::new(1.0, 2.0, 0.0),
            1.0,
            0.1,
            100.0,
            [640.0, 480.0],
        );
        assert!((view.camera_position - eye).length() < 1e-4);
        assert!((view.camera_forward - Vec3::new(0.0, 0.0, -1.0)).length() < 1e-4);
        // Stepping along "right" moves a point toward positive clip x.
        let ahead_point = eye + view.camera_forward * 5.0;
        let clip_x = |p: Vec3| {
            let clip = view.view_projection.transform(p.extend(1.0));
            clip.x / clip.w
        };
        assert!(clip_x(ahead_point + view.camera_right) > clip_x(ahead_point));
        assert!((view.camera_up - Vec3::Y).length() < 1e-4);
        let ahead = Aabb3::new(Vec3::new(0.5, 1.5, -1.0), Vec3::new(1.5, 2.5, 0.0));
        let behind = Aabb3::new(Vec3::new(0.5, 1.5, 8.0), Vec3::new(1.5, 2.5, 9.0));
        let beside = Aabb3::new(Vec3::new(500.0, 1.5, -1.0), Vec3::new(501.0, 2.5, 0.0));
        assert!(!view.culls(ahead));
        assert!(view.culls(behind));
        assert!(view.culls(beside));
    }
}
