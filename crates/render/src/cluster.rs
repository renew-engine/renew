//! Clustered light culling: which lights reach which cell of a grid laid
//! over the view volume, rebuilt on the CPU every frame.
//!
//! The grid divides the screen into tiles and the depth range into slices
//! (logarithmic under a perspective projection, so near cells are not
//! starved). Every light is written into each cell its sphere of influence
//! touches; a fragment then looks up its own cell and shades only those.

use renew_math::Vec3;

use crate::xmath::ViewBasis;

/// Cells across, down and into the view.
pub(crate) const CLUSTER_DIMS: [u32; 3] = [16, 9, 24];
/// Total cell count.
pub(crate) const CLUSTER_CELLS: usize =
    (CLUSTER_DIMS[0] * CLUSTER_DIMS[1] * CLUSTER_DIMS[2]) as usize;

/// What clustering needs to know about a light.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClusterLight {
    /// World position.
    pub position: Vec3,
    /// Distance beyond which the light reaches nothing, metres.
    pub range: f32,
    /// Unit axis of a spot light's cone.
    pub direction: Vec3,
    /// Cosine of a spot's outer half angle; `-1` or less marks a point light.
    pub cos_outer: f32,
}

/// What a shader needs to find a fragment's cell: the slice is
/// `floor(log2(depth) * z_scale + z_bias)` when `logarithmic`, else
/// `floor(depth * z_scale + z_bias)`, with depth in metres along the view.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct ClusterParams {
    /// Multiplies the (log of the) depth.
    pub z_scale: f32,
    /// Added after scaling.
    pub z_bias: f32,
    /// Whether slices are spaced logarithmically.
    pub logarithmic: bool,
}

/// The grid of one view and the scratch space it is built in.
pub(crate) struct LightClusters {
    cells: Vec<[u32; 2]>,
    indices: Vec<u32>,
    pairs: Vec<[u32; 2]>,
    cursor: Vec<u32>,
    column_low: Vec<f32>,
    column_high: Vec<f32>,
    row_low: Vec<f32>,
    row_high: Vec<f32>,
    slice_depths: Vec<f32>,
    params: ClusterParams,
}

impl LightClusters {
    /// An empty grid.
    pub(crate) fn new() -> Self {
        Self {
            cells: vec![[0, 0]; CLUSTER_CELLS],
            indices: Vec::new(),
            pairs: Vec::new(),
            cursor: vec![0; CLUSTER_CELLS],
            column_low: Vec::new(),
            column_high: Vec::new(),
            row_low: Vec::new(),
            row_high: Vec::new(),
            slice_depths: Vec::new(),
            params: ClusterParams::default(),
        }
    }

    /// Per cell, the first entry in [`Self::indices`] and how many follow.
    /// Cell `(x, y, z)` is at `x + y * X + z * X * Y`; tile row zero is the
    /// top of the screen.
    pub(crate) fn cells(&self) -> &[[u32; 2]] {
        &self.cells
    }

    /// Light indices grouped per cell, ascending within a cell.
    pub(crate) fn indices(&self) -> &[u32] {
        &self.indices
    }

    /// The slice mapping of the last build.
    pub(crate) fn params(&self) -> ClusterParams {
        self.params
    }

    /// Rebuilds the grid for one view over the depth range from the near
    /// plane to `far_limit` (or the far plane, when nearer). Returns how
    /// many lights touch at least one cell.
    #[expect(
        clippy::too_many_lines,
        clippy::cast_precision_loss,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "grid coordinates are small and clamped before conversion"
    )]
    pub(crate) fn build(
        &mut self,
        basis: &ViewBasis,
        far_limit: f32,
        lights: &[ClusterLight],
    ) -> u32 {
        let [nx, ny, nz] = CLUSTER_DIMS;
        let logarithmic = basis.perspective;
        // An orthographic volume may start at or behind its eye plane.
        let near = if logarithmic {
            basis.near.max(1.0e-4)
        } else {
            basis.near
        };
        let far = basis
            .far
            .min(far_limit)
            .max(near + near.abs() * 0.01 + 1.0e-3);
        let params = if logarithmic {
            let scale = nz as f32 / (far / near).log2();
            ClusterParams {
                z_scale: scale,
                z_bias: -near.log2() * scale,
                logarithmic,
            }
        } else {
            let scale = nz as f32 / (far - near);
            ClusterParams {
                z_scale: scale,
                z_bias: -near * scale,
                logarithmic,
            }
        };
        self.params = params;

        // Slice boundary depths.
        self.slice_depths.clear();
        for slice in 0..=nz {
            let t = slice as f32 / nz as f32;
            self.slice_depths.push(if logarithmic {
                near * (far / near).powf(t)
            } else {
                near + (far - near) * t
            });
        }

        // Tile boundaries in the camera frame. Under perspective they are
        // slopes (offset per metre of depth); under an orthographic
        // projection they are offsets.
        let reference = if logarithmic { 1.0 } else { near };
        let frame = |point: Vec3| {
            let rel = point - basis.position;
            (rel.dot(basis.right), rel.dot(basis.up))
        };
        let boundary_x = |column: u32| {
            frame(basis.point_at(-1.0 + 2.0 * column as f32 / nx as f32, 0.0, reference)).0
        };
        let boundary_y =
            |row: u32| frame(basis.point_at(0.0, -1.0 + 2.0 * row as f32 / ny as f32, reference)).1;
        self.column_low.clear();
        self.column_high.clear();
        self.row_low.clear();
        self.row_high.clear();
        for slice in 0..nz as usize {
            let (d0, d1) = (self.slice_depths[slice], self.slice_depths[slice + 1]);
            let (s0, s1) = if logarithmic { (d0, d1) } else { (1.0, 1.0) };
            for column in 0..nx {
                let (a, b) = (boundary_x(column), boundary_x(column + 1));
                let candidates = [a * s0, a * s1, b * s0, b * s1];
                self.column_low
                    .push(candidates.iter().copied().fold(f32::INFINITY, f32::min));
                self.column_high
                    .push(candidates.iter().copied().fold(f32::NEG_INFINITY, f32::max));
            }
            for row in 0..ny {
                let (a, b) = (boundary_y(row), boundary_y(row + 1));
                let candidates = [a * s0, a * s1, b * s0, b * s1];
                self.row_low
                    .push(candidates.iter().copied().fold(f32::INFINITY, f32::min));
                self.row_high
                    .push(candidates.iter().copied().fold(f32::NEG_INFINITY, f32::max));
            }
        }

        self.pairs.clear();
        let mut touching = 0;
        for (light_index, light) in lights.iter().enumerate() {
            // A light with no reach, or one that is not anywhere (the
            // frame boundary leaves those out; this keeps the grid sound
            // on its own), touches nothing.
            let placed = light.position.x.is_finite()
                && light.position.y.is_finite()
                && light.position.z.is_finite();
            if !placed || !light.range.is_finite() || light.range <= 0.0 {
                continue;
            }
            let rel = light.position - basis.position;
            let centre = Vec3::new(
                rel.dot(basis.right),
                rel.dot(basis.up),
                rel.dot(basis.forward),
            );
            let radius = light.range;
            if centre.z + radius < near || centre.z - radius > far {
                continue;
            }
            let slice_of = |depth: f32| {
                // Not `clamp`: it would panic on bounds that are not numbers.
                let depth = depth.max(near).min(far);
                let value = if logarithmic {
                    depth.log2() * params.z_scale + params.z_bias
                } else {
                    depth * params.z_scale + params.z_bias
                };
                (value.floor().max(0.0) as u32).min(nz - 1)
            };
            let first_slice = slice_of(centre.z - radius);
            let last_slice = slice_of(centre.z + radius);
            let spot = light.cos_outer > -1.0;
            let axis = Vec3::new(
                light.direction.dot(basis.right),
                light.direction.dot(basis.up),
                light.direction.dot(basis.forward),
            );
            let sin_outer = (1.0 - light.cos_outer * light.cos_outer).max(0.0).sqrt();
            let before = self.pairs.len();
            for slice in first_slice..=last_slice {
                let (z0, z1) = (
                    self.slice_depths[slice as usize],
                    self.slice_depths[slice as usize + 1],
                );
                let dz = (z0 - centre.z).max(centre.z - z1).max(0.0);
                let columns = &self.column_low[(slice * nx) as usize..((slice + 1) * nx) as usize];
                let columns_high =
                    &self.column_high[(slice * nx) as usize..((slice + 1) * nx) as usize];
                let rows = &self.row_low[(slice * ny) as usize..((slice + 1) * ny) as usize];
                let rows_high = &self.row_high[(slice * ny) as usize..((slice + 1) * ny) as usize];
                for row in 0..ny as usize {
                    let dy = (rows[row] - centre.y)
                        .max(centre.y - rows_high[row])
                        .max(0.0);
                    if dy > radius {
                        continue;
                    }
                    for column in 0..nx as usize {
                        let dx = (columns[column] - centre.x)
                            .max(centre.x - columns_high[column])
                            .max(0.0);
                        if dx * dx + dy * dy + dz * dz > radius * radius {
                            continue;
                        }
                        if spot {
                            let cell_centre = Vec3::new(
                                f32::midpoint(columns[column], columns_high[column]),
                                f32::midpoint(rows[row], rows_high[row]),
                                f32::midpoint(z0, z1),
                            );
                            let half = Vec3::new(
                                (columns_high[column] - columns[column]) * 0.5,
                                (rows_high[row] - rows[row]) * 0.5,
                                (z1 - z0) * 0.5,
                            );
                            let bound = half.length();
                            let to_cell = cell_centre - centre;
                            let along = to_cell.dot(axis);
                            let across = (to_cell.length_squared() - along * along).max(0.0).sqrt();
                            let outside = light.cos_outer * across - along * sin_outer;
                            if outside > bound || along < -bound || along > radius + bound {
                                continue;
                            }
                        }
                        let cell = column as u32 + row as u32 * nx + slice * nx * ny;
                        self.pairs.push([cell, light_index as u32]);
                    }
                }
            }
            if self.pairs.len() > before {
                touching += 1;
            }
        }

        // Counting sort of the (cell, light) pairs into per-cell runs.
        self.cells.fill([0, 0]);
        for pair in &self.pairs {
            self.cells[pair[0] as usize][1] += 1;
        }
        let mut offset = 0;
        for (cell, cursor) in self.cells.iter_mut().zip(self.cursor.iter_mut()) {
            cell[0] = offset;
            *cursor = offset;
            offset += cell[1];
        }
        self.indices.clear();
        self.indices.resize(self.pairs.len(), 0);
        for pair in &self.pairs {
            let slot = &mut self.cursor[pair[0] as usize];
            self.indices[*slot as usize] = pair[1];
            *slot += 1;
        }
        touching
    }
}

#[cfg(test)]
#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::manual_midpoint,
    reason = "test scaffolding over small integers"
)]
mod tests {
    use super::*;
    use crate::xmath::{look_to, perspective};

    fn basis() -> ViewBasis {
        let view = look_to(Vec3::new(0.0, 1.0, 5.0), Vec3::new(0.0, 0.0, -1.0), Vec3::Y);
        ViewBasis::new(&view, &perspective(1.0, 16.0 / 9.0, 0.1, 200.0)).unwrap()
    }

    fn point(position: Vec3, range: f32) -> ClusterLight {
        ClusterLight {
            position,
            range,
            direction: Vec3::new(0.0, -1.0, 0.0),
            cos_outer: -2.0,
        }
    }

    fn cell_of(grid: &LightClusters, basis: &ViewBasis, world: Vec3) -> usize {
        let ndc = crate::xmath::project_point(&basis.view_projection, world);
        let [nx, ny, nz] = CLUSTER_DIMS;
        let x = (((ndc.x * 0.5 + 0.5) * nx as f32) as u32).min(nx - 1);
        let y = (((ndc.y * 0.5 + 0.5) * ny as f32) as u32).min(ny - 1);
        let params = grid.params();
        let depth = basis.depth_of(world);
        let z = ((depth.log2() * params.z_scale + params.z_bias)
            .floor()
            .max(0.0) as u32)
            .min(nz - 1);
        (x + y * nx + z * nx * ny) as usize
    }

    fn holds(grid: &LightClusters, cell: usize, light: u32) -> bool {
        let [first, count] = grid.cells()[cell];
        grid.indices()[first as usize..(first + count) as usize].contains(&light)
    }

    #[test]
    fn a_light_lands_under_its_screen_position_and_nowhere_behind_the_camera() {
        let basis = basis();
        let mut grid = LightClusters::new();
        let lights = [
            point(Vec3::new(0.0, 1.0, 0.0), 1.0),
            point(Vec3::new(0.0, 1.0, 30.0), 2.0),
        ];
        let touching = grid.build(&basis, 100.0, &lights);
        assert_eq!(touching, 1);
        assert!(holds(
            &grid,
            cell_of(&grid, &basis, Vec3::new(0.0, 1.0, 0.0)),
            0
        ));
        assert!(
            !holds(&grid, 0, 0),
            "a small centred light must not reach the top-left near cell"
        );
        assert!(grid.indices().iter().all(|&index| index == 0));
    }

    #[test]
    fn every_point_within_range_finds_its_light() {
        let basis = basis();
        let mut grid = LightClusters::new();
        let lights = [
            point(Vec3::new(-3.0, 0.5, -2.0), 4.0),
            point(Vec3::new(2.0, 3.0, 1.0), 2.5),
            point(Vec3::new(0.5, 1.0, 4.6), 1.5),
        ];
        grid.build(&basis, 60.0, &lights);
        let planes = crate::xmath::CullPlanes::new(&basis.view_projection);
        for (index, light) in lights.iter().enumerate() {
            for step in 0..2000_u32 {
                // A deterministic scatter of points inside the light's sphere.
                let f = step as f32;
                let offset = Vec3::new((f * 0.618).sin(), (f * 1.324).cos(), (f * 2.221).sin())
                    * (light.range * 0.99 * ((f * 0.37).sin().abs()));
                let world = light.position + offset;
                if offset.length() > light.range
                    || !planes.intersects_sphere(world, 0.0)
                    || basis.depth_of(world) > 60.0
                {
                    continue;
                }
                assert!(
                    holds(&grid, cell_of(&grid, &basis, world), index as u32),
                    "light {index} missing at {world:?}"
                );
            }
        }
    }

    #[test]
    fn lights_with_hostile_numbers_touch_nothing() {
        let basis = basis();
        let mut grid = LightClusters::new();
        let mut lights = Vec::new();
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            lights.push(point(Vec3::new(bad, 1.0, 0.0), 2.0));
            lights.push(point(Vec3::new(0.0, 1.0, 0.0), bad));
            lights.push(point(Vec3::new(0.0, bad, bad), bad));
        }
        lights.push(point(Vec3::new(0.0, 1.0, 0.0), 0.0));
        lights.push(point(Vec3::new(0.0, 1.0, 0.0), -5.0));
        assert_eq!(grid.build(&basis, 100.0, &lights), 0);
        assert_eq!(grid.indices(), []);
        // A far limit that is not a number still gives a usable grid.
        assert_eq!(
            grid.build(&basis, f32::NAN, &[point(Vec3::new(0.0, 1.0, 0.0), 1.0)]),
            1
        );
        assert!(grid.params().z_scale.is_finite() && grid.params().z_bias.is_finite());
    }

    #[test]
    fn an_orthographic_grid_slices_depth_evenly_and_finds_its_lights() {
        let view = look_to(
            Vec3::new(0.0, 20.0, 0.0),
            Vec3::new(0.0, -1.0, 0.0),
            Vec3::Z,
        );
        let projection = crate::xmath::orthographic(-10.0, 10.0, -10.0, 10.0, 0.0, 40.0);
        let basis = ViewBasis::new(&view, &projection).unwrap();
        let mut grid = LightClusters::new();
        let lights = [
            point(Vec3::new(3.0, 0.0, -2.0), 1.5),
            // Above the volume's near plane: nowhere.
            point(Vec3::new(0.0, 30.0, 0.0), 2.0),
        ];
        assert_eq!(grid.build(&basis, 100.0, &lights), 1);
        let params = grid.params();
        assert!(!params.logarithmic);
        let [nx, ny, nz] = CLUSTER_DIMS;
        // Linear slices: equal steps of depth to equal steps of slice.
        let slice = |depth: f32| depth * params.z_scale + params.z_bias;
        assert!(slice(0.0).abs() < 1.0e-3 && (slice(40.0) - nz as f32).abs() < 1.0e-2);
        assert!((slice(20.0) - nz as f32 / 2.0).abs() < 1.0e-2);
        // The light is found in the cell under it, at its depth.
        let ndc = crate::xmath::project_point(&basis.view_projection, lights[0].position);
        let x = ((ndc.x * 0.5 + 0.5) * nx as f32) as u32;
        let y = ((ndc.y * 0.5 + 0.5) * ny as f32) as u32;
        let z = slice(basis.depth_of(lights[0].position)) as u32;
        assert!(holds(&grid, (x + y * nx + z * nx * ny) as usize, 0));
        assert!(grid.indices().iter().all(|&index| index == 0));
    }

    #[test]
    fn a_narrow_spot_touches_fewer_cells_than_a_point_light() {
        let basis = basis();
        let mut grid = LightClusters::new();
        let position = Vec3::new(0.0, 3.0, -4.0);
        grid.build(&basis, 60.0, &[point(position, 6.0)]);
        let as_point = grid.indices().len();
        let spot = ClusterLight {
            position,
            range: 6.0,
            direction: Vec3::new(0.0, -1.0, 0.0),
            cos_outer: 0.3_f32.cos(),
        };
        grid.build(&basis, 60.0, &[spot]);
        assert!(grid.indices().len() < as_point && !grid.indices().is_empty());
    }
}
