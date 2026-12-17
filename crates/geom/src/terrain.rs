//! Heightfield terrain: a grid of heights turned into meshes, whole or in
//! chunks with levels of detail and skirts, with height and normal
//! lookups that agree with those meshes.
//!
//! ```
//! use renew_geom::scatter;
//! use renew_geom::terrain::Heightfield;
//! use renew_math::{Vec2, Vec3};
//!
//! // Rolling ground, 64 m square, one sample per metre.
//! let ground = Heightfield::from_fn(65, 65, 1.0, |x, z| (x * 0.1).sin() * 3.0 + (z * 0.07).cos() * 2.0);
//!
//! // Drawn as 16-cell chunks: the near one in full detail, a far one at
//! // a quarter of the samples each way, both with a half-metre skirt.
//! let near = ground.chunk_mesh(0, 0, 16, 0, 0.5);
//! let far = ground.chunk_mesh(3, 3, 16, 2, 0.5);
//! assert!(far.triangle_count() < near.triangle_count());
//!
//! // Trees stood on it, no two closer than four metres.
//! let trees: Vec<Vec3> = scatter::poisson_disc(Vec2::ZERO, ground.size(), 4.0, 2024)
//!     .unwrap_or_default()
//!     .iter()
//!     .map(|p| Vec3::new(p.x, ground.height_at(p.x, p.y), p.y))
//!     .collect();
//! assert!(trees.len() > 100);
//!
//! // What the cursor points at.
//! let picked = ground.ray_cast(Vec3::new(10.0, 40.0, 10.0), Vec3::new(0.3, -1.0, 0.2), 200.0);
//! assert!(picked.is_some());
//! ```

use renew_math::{Vec2, Vec3};
use renew_mesh::MeshData;

use crate::MAX_VERTICES;
use crate::bvh::Shot;
use crate::util::{Builder, REACH, clamp, unit_or};

/// Where a ray met a [`Heightfield`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TerrainHit {
    /// Distance from the ray's origin, in metres.
    pub distance: f32,
    /// The point of impact.
    pub position: Vec3,
    /// The unit normal of the terrain triangle that was hit, pointing up.
    pub normal: Vec3,
}

/// A rectangular grid of height samples.
///
/// Sample `(ix, iz)` stands at `(ix * cell, height, iz * cell)`: the
/// field's corner is at the origin and it extends along `+X` and `+Z`.
/// Samples are stored row by row, a row running along `+X`.
#[derive(Clone, Debug, PartialEq)]
pub struct Heightfield {
    width: u32,
    depth: u32,
    cell: f32,
    heights: Vec<f32>,
    /// The lowest and highest sample, kept for ray casts.
    range: (f32, f32),
}

/// The most samples [`Heightfield::from_fn`] fills: 8193 × 8193 (a
/// heightmap of 8192 cells each way), about 270 megabytes of heights.
pub const MAX_FIELD_SAMPLES: usize = 8193 * 8193;

/// The size [`Heightfield::from_fn`] builds for a request: at least two
/// samples each way, a usable spacing, and no more than
/// [`MAX_FIELD_SAMPLES`] samples — coarsened by the smallest whole step
/// that fits while both sides keep two samples, then (only for a strip
/// too narrow for that) cut short along its longer side.
pub(crate) fn field_size(width: u32, depth: u32, cell: f32) -> (u32, u32, f32) {
    let (width, depth) = (u64::from(width.max(2)), u64::from(depth.max(2)));
    let cell = if cell > 0.0 && cell * (width.max(depth) as f32) <= REACH {
        cell
    } else {
        1.0
    };
    let most = MAX_FIELD_SAMPLES as u64;
    // Samples each way keeping every `step`-th grid point.
    let thinned = |step: u64| ((width - 1) / step + 1, (depth - 1) / step + 1);
    let fits = |step: u64| {
        let (w, d) = thinned(step);
        w * d <= most
    };
    // The coarsest step that still leaves two samples each way.
    let coarsest = (width - 1).min(depth - 1);
    let step = if fits(1) {
        1
    } else if !fits(coarsest) {
        coarsest
    } else {
        // Fewest samples come with the largest step: find the smallest
        // step that fits by halving the range (fits(low) is false and
        // fits(high) true throughout).
        let (mut low, mut high) = (1, coarsest);
        while high - low > 1 {
            let mid = low + (high - low) / 2;
            if fits(mid) {
                high = mid;
            } else {
                low = mid;
            }
        }
        high
    };
    let (mut w, mut d) = thinned(step);
    // A strip whose short side cannot be thinned further is cut short.
    if w * d > most {
        if w >= d {
            w = most / d;
        } else {
            d = most / w;
        }
    }
    (w as u32, d as u32, cell * step as f32)
}

/// The lowest and highest of some heights.
fn range_of(heights: &[f32]) -> (f32, f32) {
    heights
        .iter()
        .fold((f32::MAX, f32::MIN), |(low, high), &h| {
            (low.min(h), high.max(h))
        })
}

impl Heightfield {
    /// A field of `width × depth` samples spaced `cell` metres apart, or
    /// `None` unless there are at least two samples each way, the sample
    /// count matches, the spacing is a positive finite number, and every
    /// height is finite (nothing may reach beyond 1e15 metres).
    #[must_use]
    pub fn new(width: u32, depth: u32, cell: f32, heights: Vec<f32>) -> Option<Self> {
        let samples = u64::from(width) * u64::from(depth);
        let valid = width >= 2
            && depth >= 2
            && cell > 0.0
            && cell * (width.max(depth) as f32) <= REACH
            && heights.len() as u64 == samples
            && heights.iter().all(|h| h.abs() <= REACH);
        valid.then(|| Self {
            width,
            depth,
            cell,
            range: range_of(&heights),
            heights,
        })
    }

    /// A field from 16-bit samples, as heightmap images store them: `0`
    /// maps to `low` metres and `65535` to `high`. `None` under the same
    /// conditions as [`Heightfield::new`].
    #[must_use]
    pub fn from_u16(
        width: u32,
        depth: u32,
        cell: f32,
        samples: &[u16],
        low: f32,
        high: f32,
    ) -> Option<Self> {
        let scale = (high - low) / 65535.0;
        let heights = samples
            .iter()
            .map(|&s| low + f32::from(s) * scale)
            .collect();
        Self::new(width, depth, cell, heights)
    }

    /// A field from 8-bit samples: `0` maps to `low` metres and `255` to
    /// `high`. `None` under the same conditions as [`Heightfield::new`].
    #[must_use]
    pub fn from_u8(
        width: u32,
        depth: u32,
        cell: f32,
        samples: &[u8],
        low: f32,
        high: f32,
    ) -> Option<Self> {
        let scale = (high - low) / 255.0;
        let heights = samples
            .iter()
            .map(|&s| low + f32::from(s) * scale)
            .collect();
        Self::new(width, depth, cell, heights)
    }

    /// A field whose samples are `height(x, z)` at each grid point.
    ///
    /// Every size up to [`MAX_FIELD_SAMPLES`] samples in all (8193 × 8193,
    /// the largest common heightmap) is built as asked. Nothing is
    /// refused: sizes below two are raised to two; a spacing that is not a
    /// positive finite number becomes one metre; a height that is not
    /// finite becomes zero; and a field of more samples than
    /// [`MAX_FIELD_SAMPLES`] keeps its extent but is sampled more coarsely,
    /// every `k`-th grid point for the smallest whole `k` that fits (so
    /// 16385 × 16385 at one metre becomes 8193 × 8193 at two), and only a
    /// strip too narrow to coarsen is cut short along its length. Check
    /// [`Heightfield::width`], [`Heightfield::depth`] and
    /// [`Heightfield::cell`] when asking for more.
    ///
    /// A field this large is drawn in chunks: [`Heightfield::to_mesh`]
    /// gives one mesh only for fields of up to [`MAX_VERTICES`] samples.
    #[must_use]
    pub fn from_fn(width: u32, depth: u32, cell: f32, height: impl Fn(f32, f32) -> f32) -> Self {
        let (width, depth, cell) = field_size(width, depth, cell);
        let mut heights = Vec::with_capacity(width as usize * depth as usize);
        for iz in 0..depth {
            for ix in 0..width {
                let h = height(ix as f32 * cell, iz as f32 * cell);
                heights.push(if h.abs() <= REACH { h } else { 0.0 });
            }
        }
        Self {
            width,
            depth,
            cell,
            range: range_of(&heights),
            heights,
        }
    }

    /// Samples along `x`.
    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    /// Samples along `z`.
    #[must_use]
    pub fn depth(&self) -> u32 {
        self.depth
    }

    /// Distance between neighbouring samples, in metres.
    #[must_use]
    pub fn cell(&self) -> f32 {
        self.cell
    }

    /// The field's extent along `x` and `z`, in metres.
    #[must_use]
    pub fn size(&self) -> Vec2 {
        Vec2::new(
            (self.width - 1) as f32 * self.cell,
            (self.depth - 1) as f32 * self.cell,
        )
    }

    /// The height samples, row by row.
    #[must_use]
    pub fn heights(&self) -> &[f32] {
        &self.heights
    }

    /// The lowest and highest sample.
    #[must_use]
    pub fn height_range(&self) -> (f32, f32) {
        self.range
    }

    /// The height of sample `(ix, iz)`, clamping indices to the field.
    #[must_use]
    pub fn sample(&self, ix: i64, iz: i64) -> f32 {
        let x = ix.clamp(0, i64::from(self.width) - 1) as usize;
        let z = iz.clamp(0, i64::from(self.depth) - 1) as usize;
        self.heights[z * self.width as usize + x]
    }

    /// The cell containing `(x, z)` and the position within it, clamped
    /// to the field.
    fn locate(&self, x: f32, z: f32) -> (i64, i64, f32, f32) {
        // NaN counts as zero.
        let fx = clamp(x / self.cell, 0.0, (self.width - 1) as f32);
        let fz = clamp(z / self.cell, 0.0, (self.depth - 1) as f32);
        let ix = (fx.floor() as i64).min(i64::from(self.width) - 2);
        let iz = (fz.floor() as i64).min(i64::from(self.depth) - 2);
        (ix, iz, fx - ix as f32, fz - iz as f32)
    }

    /// The height of the terrain surface at `(x, z)`, clamped to the
    /// field's edges. This is the height of the full-resolution mesh at
    /// that point exactly: each cell is two triangles split along the
    /// diagonal from its `(ix, iz)` corner to its `(ix + 1, iz + 1)`
    /// corner.
    #[must_use]
    pub fn height_at(&self, x: f32, z: f32) -> f32 {
        let (ix, iz, u, v) = self.locate(x, z);
        let a = self.sample(ix, iz);
        let b = self.sample(ix + 1, iz);
        let c = self.sample(ix + 1, iz + 1);
        let d = self.sample(ix, iz + 1);
        if v >= u {
            a + (c - d) * u + (d - a) * v
        } else {
            a + (b - a) * u + (c - b) * v
        }
    }

    /// The smooth normal at sample `(ix, iz)`, from the heights of its
    /// four neighbours (one-sided at the field's edges).
    #[must_use]
    pub fn sample_normal(&self, ix: i64, iz: i64) -> Vec3 {
        let (max_x, max_z) = (i64::from(self.width) - 1, i64::from(self.depth) - 1);
        let (ix, iz) = (ix.clamp(0, max_x), iz.clamp(0, max_z));
        let (x0, x1) = ((ix - 1).max(0), (ix + 1).min(max_x));
        let (z0, z1) = ((iz - 1).max(0), (iz + 1).min(max_z));
        let dx =
            (self.sample(x1, iz) - self.sample(x0, iz)) / ((x1 - x0).max(1) as f32 * self.cell);
        let dz =
            (self.sample(ix, z1) - self.sample(ix, z0)) / ((z1 - z0).max(1) as f32 * self.cell);
        unit_or(Vec3::new(-dx, 1.0, -dz), Vec3::Y)
    }

    /// The smooth shading normal at `(x, z)`: the sample normals of the
    /// surrounding cell, blended.
    #[must_use]
    pub fn normal_at(&self, x: f32, z: f32) -> Vec3 {
        let (ix, iz, u, v) = self.locate(x, z);
        let top = self
            .sample_normal(ix, iz)
            .lerp(self.sample_normal(ix + 1, iz), u);
        let bottom = self
            .sample_normal(ix, iz + 1)
            .lerp(self.sample_normal(ix + 1, iz + 1), u);
        unit_or(top.lerp(bottom, v), Vec3::Y)
    }

    /// The first point where a ray meets the terrain surface (the same
    /// surface [`Heightfield::to_mesh`] builds) within `max_distance`
    /// metres (infinity for no limit), from above or below. The ray is
    /// walked cell by cell, so the cost grows with the ground it covers,
    /// not with the size of the field, and the walk is bounded by the
    /// field's width plus its depth. `direction` need not be unit length.
    ///
    /// `None` also for a ray that is no ray: an origin that is NaN,
    /// infinite or beyond 1e15, a direction that is zero or not finite,
    /// or a `max_distance` that is NaN or negative.
    #[must_use]
    pub fn ray_cast(&self, origin: Vec3, direction: Vec3, max_distance: f32) -> Option<TerrainHit> {
        let shot = Shot::new(origin, direction)?;
        if !(max_distance >= 0.0) {
            return None;
        }
        let direction = shot.direction;
        let size = self.size();
        let (low, high) = self.range;
        // Clip the ray to the field's box.
        let (mut enter, mut exit) = (0.0_f32, max_distance);
        for (o, d, min, max) in [
            (origin.x, direction.x, 0.0, size.x),
            (origin.y, direction.y, low, high),
            (origin.z, direction.z, 0.0, size.y),
        ] {
            if d == 0.0 {
                if o < min || o > max {
                    return None;
                }
            } else {
                let (t1, t2) = ((min - o) / d, (max - o) / d);
                enter = enter.max(t1.min(t2));
                exit = exit.min(t1.max(t2));
            }
        }
        // Rounding of the clip itself must not shut out a ray that only
        // grazes the box; a ray that misses, or is NaN, stops here. The
        // box is finite and the direction is not zero, so `exit` is a
        // finite distance from here on.
        let grazing = 32.0 * f32::EPSILON * (enter.abs() + exit.abs());
        if !(enter <= exit + grazing) || !exit.is_finite() {
            return None;
        }
        let start = origin + direction * enter;
        let (max_x, max_z) = (i64::from(self.width) - 2, i64::from(self.depth) - 2);
        let mut ix = ((start.x / self.cell).floor() as i64).clamp(0, max_x);
        let mut iz = ((start.z / self.cell).floor() as i64).clamp(0, max_z);
        // Distance along the ray to the boundary a cell is left through,
        // worked out afresh for each cell so that no error builds up over
        // a long walk; and which way the walk steps on that axis.
        let crossing = |i: i64, o: f32, d: f32| -> (f32, i64) {
            if d > 0.0 {
                (((i + 1) as f32 * self.cell - o) / d, 1)
            } else if d < 0.0 {
                ((i as f32 * self.cell - o) / d, -1)
            } else {
                (f32::INFINITY, 0)
            }
        };
        // What rounding can do to a distance along the ray, and to the
        // height of the ray there.
        let reach = origin.x.abs().max(origin.y.abs()).max(origin.z.abs()) + size.x.max(size.y);
        let blur = 32.0 * f32::EPSILON * (reach + exit);
        let slack = (high - low).max(self.cell) * 1e-4 + blur;
        let test = |ix: i64, iz: i64, entered: f32, leaving: f32| -> Option<(f32, Vec3)> {
            if ix < 0 || iz < 0 || ix > max_x || iz > max_z {
                return None;
            }
            let corner = |dx: i64, dz: i64| {
                Vec3::new(
                    (ix + dx) as f32 * self.cell,
                    self.sample(ix + dx, iz + dz),
                    (iz + dz) as f32 * self.cell,
                )
            };
            let (a, b, c, d) = (corner(0, 0), corner(1, 0), corner(1, 1), corner(0, 1));
            // Most cells a ray crosses lie wholly below or above it: its
            // heights on the way in and out settle that without a
            // triangle test.
            let (y_in, y_out) = (
                origin.y + direction.y * entered,
                origin.y + direction.y * leaving,
            );
            let floor = a.y.min(b.y).min(c.y).min(d.y) - slack;
            let ceiling = a.y.max(b.y).max(c.y).max(d.y) + slack;
            if !(y_in.max(y_out) >= floor && y_in.min(y_out) <= ceiling) {
                return None;
            }
            let mut best: Option<(f32, Vec3)> = None;
            for tri in [[a, d, c], [a, c, b]] {
                if let Some((t, _, _)) = shot.triangle(max_distance, &tri)
                    && best.is_none_or(|(nearest, _)| t < nearest)
                {
                    best = Some((t, (tri[1] - tri[0]).cross(tri[2] - tri[0])));
                }
            }
            best
        };
        let mut entered = enter;
        // A straight line crosses at most one cell per row and per
        // column, so this many steps always suffice.
        for _ in 0..u64::from(self.width) + u64::from(self.depth) + 4 {
            let (next_x, step_x) = crossing(ix, origin.x, direction.x);
            let (next_z, step_z) = crossing(iz, origin.z, direction.z);
            let leaving = next_x.min(next_z).min(exit);
            let mut best = test(ix, iz, entered, leaving);
            // Where the ray runs within rounding of a side of this cell —
            // along a grid line, or out through a corner — it may in truth
            // be in the cell across that side: look there too.
            let near = |i: i64, o: f32, d: f32| -> [bool; 2] {
                let (a, b) = (o + d * entered, o + d * leaving);
                [
                    a.min(b) - i as f32 * self.cell <= blur,
                    (i + 1) as f32 * self.cell - a.max(b) <= blur,
                ]
            };
            let (near_x, near_z) = (
                near(ix, origin.x, direction.x),
                near(iz, origin.z, direction.z),
            );
            for dx in -1..=1_i64 {
                for dz in -1..=1_i64 {
                    let side = |step: i64, near: [bool; 2]| match step {
                        -1 => near[0],
                        1 => near[1],
                        _ => true,
                    };
                    if (dx, dz) == (0, 0) || !side(dx, near_x) || !side(dz, near_z) {
                        continue;
                    }
                    if let Some(hit) = test(ix + dx, iz + dz, entered, leaving)
                        && best.is_none_or(|(nearest, _)| hit.0 < nearest)
                    {
                        best = Some(hit);
                    }
                }
            }
            if let Some((distance, normal)) = best {
                return Some(TerrainHit {
                    distance,
                    position: origin + direction * distance,
                    normal: unit_or(normal, Vec3::Y),
                });
            }
            if next_x < next_z {
                ix += step_x;
                entered = next_x;
            } else {
                iz += step_z;
                entered = next_z;
            }
            // `entered` can be NaN only if the walk has no way on, which
            // ends it too.
            if !(entered <= exit + blur) || ix < 0 || iz < 0 || ix > max_x || iz > max_z {
                return None;
            }
        }
        None
    }

    /// The whole field as one mesh at full resolution. A field with more
    /// samples than one mesh may hold ([`MAX_VERTICES`]) gives an empty
    /// mesh: draw it in chunks with [`Heightfield::chunk_mesh`].
    #[must_use]
    pub fn to_mesh(&self) -> MeshData {
        self.patch(0, 0, self.width - 1, self.depth - 1, 1, 0.0)
    }

    /// How many chunks of `chunk_cells × chunk_cells` cells cover the
    /// field along `x` and `z` (the last ones may be smaller).
    #[must_use]
    pub fn chunk_count(&self, chunk_cells: u32) -> (u32, u32) {
        let size = chunk_cells.max(1);
        (
            (self.width - 1).div_ceil(size),
            (self.depth - 1).div_ceil(size),
        )
    }

    /// The mesh of one chunk at a level of detail.
    ///
    /// Chunk `(chunk_x, chunk_z)` covers `chunk_cells` cells each way.
    /// Level `lod` keeps every `2^lod`-th sample (level `0` is full
    /// resolution); the chunk's border always lands on the same samples,
    /// and normals always come from the full-resolution field, so
    /// neighbouring chunks agree at their shared corners and are lit
    /// alike whatever their levels. Where levels differ the coarser edge
    /// skips samples the finer one keeps; a `skirt` — a wall hanging
    /// `skirt` metres down from the chunk's border — hides the slivers
    /// that opens. Texture coordinates span the whole field, not the
    /// chunk. A chunk outside the field is empty.
    #[must_use]
    pub fn chunk_mesh(
        &self,
        chunk_x: u32,
        chunk_z: u32,
        chunk_cells: u32,
        lod: u32,
        skirt: f32,
    ) -> MeshData {
        let size = chunk_cells.max(1);
        let (x0, z0) = (chunk_x.saturating_mul(size), chunk_z.saturating_mul(size));
        if x0 >= self.width - 1 || z0 >= self.depth - 1 {
            return MeshData::default();
        }
        let x1 = x0.saturating_add(size).min(self.width - 1);
        let z1 = z0.saturating_add(size).min(self.depth - 1);
        self.patch(x0, z0, x1, z1, 1 << lod.min(16), skirt)
    }

    /// Builds the samples from `(x0, z0)` to `(x1, z1)` inclusive, taking
    /// every `step`-th one and always the last.
    fn patch(&self, x0: u32, z0: u32, x1: u32, z1: u32, step: u32, skirt: f32) -> MeshData {
        let line = |from: u32, to: u32| -> Vec<u32> {
            let mut list: Vec<u32> = (from..to).step_by(step.max(1) as usize).collect();
            list.push(to);
            list
        };
        let (xs, zs) = (line(x0, x1), line(z0, z1));
        let (nx, nz) = (xs.len() as u32, zs.len() as u32);
        // Room for the skirt's vertices too.
        if u64::from(nx) * u64::from(nz) + 2 * (u64::from(nx) + u64::from(nz)) > MAX_VERTICES as u64
        {
            return MeshData::default();
        }
        let (span_x, span_z) = ((self.width - 1) as f32, (self.depth - 1) as f32);
        let mut b = Builder::new();
        for &iz in &zs {
            for &ix in &xs {
                let h = self.sample(i64::from(ix), i64::from(iz));
                b.vertex(
                    Vec3::new(ix as f32 * self.cell, h, iz as f32 * self.cell),
                    self.sample_normal(i64::from(ix), i64::from(iz)),
                    Vec3::X,
                    [ix as f32 / span_x, iz as f32 / span_z],
                );
            }
        }
        for j in 0..nz - 1 {
            for i in 0..nx - 1 {
                let a = j * nx + i;
                let d = a + nx;
                b.triangle(a, d, d + 1);
                b.triangle(a, d + 1, a + 1);
            }
        }
        if skirt > 0.0 && skirt <= REACH {
            // Walk the border clockwise seen from above; the outside is
            // then on the left of travel.
            let mut border: Vec<u32> = Vec::with_capacity(2 * (nx + nz) as usize);
            border.extend(0..nx);
            border.extend((1..nz).map(|j| j * nx + nx - 1));
            border.extend((0..nx - 1).rev().map(|i| (nz - 1) * nx + i));
            border.extend((1..nz - 1).rev().map(|j| j * nx));
            let first_low = b.mesh.positions.len() as u32;
            for &top in &border {
                let p = b.mesh.positions[top as usize];
                let n = b.mesh.normals[top as usize];
                let uv = b.mesh.uv0[top as usize];
                b.vertex(
                    Vec3::new(p[0], p[1] - skirt, p[2]),
                    Vec3::new(n[0], n[1], n[2]),
                    Vec3::X,
                    uv,
                );
            }
            let count = border.len() as u32;
            for k in 0..count {
                let next = (k + 1) % count;
                let (p0, p1) = (border[k as usize], border[next as usize]);
                let (q0, q1) = (first_low + k, first_low + next);
                b.triangle(p1, q1, q0);
                b.triangle(p1, q0, p0);
            }
        }
        b.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bvh::Bvh;
    use crate::util::{corners, triangle_cross};

    fn hills() -> Heightfield {
        Heightfield::from_fn(33, 17, 0.5, |x, z| {
            (x * 0.7).sin() * 1.5 + (z * 0.9).cos() + 0.1 * x
        })
    }

    #[test]
    fn height_lookups_agree_with_the_mesh() {
        let field = hills();
        let mesh = field.to_mesh();
        assert_eq!(mesh.validate(), Ok(()));
        assert_eq!(mesh.vertex_count(), 33 * 17);
        assert_eq!(mesh.triangle_count(), 32 * 16 * 2);
        let bvh = Bvh::from_mesh(&mesh);
        for k in 0..200 {
            let (x, z) = (0.03 + 0.0797 * k as f32, 0.02 + 0.0391 * k as f32);
            let hit = bvh
                .ray_cast(Vec3::new(x, 50.0, z), -Vec3::Y, 100.0)
                .unwrap();
            assert!((hit.position.y - field.height_at(x, z)).abs() < 1e-4);
            assert!(hit.front_face);
            // The smooth normal is near the facet it shades.
            assert!(field.normal_at(x, z).dot(hit.normal) > 0.9);
        }
        // Walking the grid finds what the triangle tree finds.
        let mut rng = crate::util::SplitMix(5);
        let mut hits = 0;
        for _ in 0..500 {
            let origin = Vec3::new(
                rng.unit() * 20.0 - 2.0,
                rng.unit() * 8.0 - 2.0,
                rng.unit() * 12.0 - 2.0,
            );
            let direction = Vec3::new(rng.unit() - 0.5, rng.unit() - 0.7, rng.unit() - 0.5);
            let limit = 2.0 + rng.unit() * 20.0;
            let (walked, tree) = (
                field.ray_cast(origin, direction, limit),
                bvh.ray_cast(origin, direction, limit),
            );
            assert_eq!(
                walked.is_some(),
                tree.is_some(),
                "{origin:?} {direction:?} {limit}"
            );
            if let (Some(walked), Some(tree)) = (walked, tree) {
                hits += 1;
                assert!(
                    (walked.distance - tree.distance).abs() < 1e-3,
                    "{} vs {}",
                    walked.distance,
                    tree.distance
                );
                assert!(walked.normal.y > 0.0);
            }
        }
        assert!(hits > 100, "{hits} hits");
        assert!(
            field
                .ray_cast(Vec3::new(8.0, 50.0, 4.0), Vec3::Y, 100.0)
                .is_none()
        );
        // Every triangle faces up and shading normals are unit.
        for t in 0..mesh.triangle_count() {
            let [a, b, c] = corners(&mesh.positions, &mesh.indices, t);
            assert!(triangle_cross(a, b, c).y > 0.0);
        }
    }

    #[test]
    fn chunks_cover_the_field_and_levels_share_their_corners() {
        let field = hills();
        assert_eq!(field.chunk_count(8), (4, 2));
        let mut triangles = 0;
        for cz in 0..2 {
            for cx in 0..4 {
                triangles += field.chunk_mesh(cx, cz, 8, 0, 0.0).triangle_count();
            }
        }
        assert_eq!(triangles, 32 * 16 * 2);
        let fine = field.chunk_mesh(1, 1, 8, 0, 0.0);
        let coarse = field.chunk_mesh(1, 1, 8, 2, 0.0);
        assert_eq!(fine.triangle_count(), 128);
        assert_eq!(coarse.triangle_count(), 8);
        assert_eq!(
            fine.bounds().map(|b| (b.0[0], b.1[0])),
            coarse.bounds().map(|b| (b.0[0], b.1[0]))
        );
        assert_eq!(fine.positions[0], coarse.positions[0]);
        assert_eq!(fine.normals[0], coarse.normals[0]);
        // A skirt adds a wall of two triangles per border segment, facing
        // outward, hanging below the surface.
        let skirted = field.chunk_mesh(1, 1, 8, 2, 0.5);
        assert_eq!(skirted.validate(), Ok(()));
        assert_eq!(skirted.triangle_count(), 8 + 2 * 8);
        let centre = Vec3::new(6.0, 0.0, 6.0);
        for t in 8..skirted.triangle_count() {
            let [a, b, c] = corners(&skirted.positions, &skirted.indices, t);
            let outward = (a + b + c) / 3.0 - centre;
            let normal = triangle_cross(a, b, c);
            assert!(
                normal.dot(Vec3::new(outward.x, 0.0, outward.z)) > 0.0,
                "skirt triangle {t} faces in"
            );
        }
        assert!(field.chunk_mesh(9, 0, 8, 0, 0.0).is_empty());
        let bytes = Heightfield::from_u8(2, 2, 1.0, &[0, 255, 51, 102], -10.0, 10.0).unwrap();
        assert_eq!(bytes.heights(), [-10.0, 10.0, -6.0, -2.0]);
        let words = Heightfield::from_u16(2, 2, 1.0, &[0, 65535, 0, 0], 0.0, 100.0).unwrap();
        assert_eq!(words.height_range(), (0.0, 100.0));
        assert!(Heightfield::from_u8(3, 2, 1.0, &[0; 5], 0.0, 1.0).is_none());
    }
}
