//! Static triangle geometry: indexed meshes and height fields.

use crate::bvh::Bvh;
use crate::math::{Fnv, div, normalize};
use crate::raycast::ray_triangle;
use crate::{Aabb, RigidError};
use renew_fixed::{Fixed, Vec3};

/// The furthest a mesh vertex or a height-field sample may lie from its shape's origin
/// along any axis, metres (2^20). Within it, every product the collision and ray tests
/// form fits their integer width.
const MAX_COORDINATE: Fixed = Fixed::from_int(1 << 20);

/// One triangle handed to the narrowphase, in the owning shape's local frame.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Triangle {
    /// Corners, counter-clockwise seen from the front.
    pub v: [Vec3; 3],
    /// Unit front-face normal.
    pub normal: Vec3,
    /// Bit `i` set: the edge from corner `i` to corner `i + 1` can be hit from the side
    /// (it is a boundary or a convex crease). Clear: the neighbour continues the surface.
    /// Bit `3 + k` set: corner `k` lies on a boundary even if neither of its edges here does.
    pub active_edges: u8,
    /// Index of the triangle within its shape.
    pub index: u32,
}

/// An indexed triangle mesh with a bounding-volume hierarchy.
///
/// Counter-clockwise triangles face outward. Collision is one-sided in
/// effect: contacts push along the front-face normal.
#[derive(Clone, Debug)]
pub struct TriMesh {
    pub(crate) vertices: Vec<Vec3>,
    pub(crate) triangles: Vec<[u32; 3]>,
    pub(crate) normals: Vec<Vec3>,
    pub(crate) active_edges: Vec<u8>,
    pub(crate) bvh: Bvh,
    pub(crate) aabb: Aabb,
    pub(crate) digest: u64,
}

fn tri_aabb(a: Vec3, b: Vec3, c: Vec3) -> Aabb {
    Aabb {
        min: a.component_min(b).component_min(c),
        max: a.component_max(b).component_max(c),
    }
}

impl TriMesh {
    /// Builds a mesh from vertices and counter-clockwise index triples.
    ///
    /// Degenerate triangles (zero area) are dropped.
    ///
    /// # Errors
    ///
    /// [`RigidError::InvalidMesh`] if an index is out of range, no usable triangle remains,
    /// or a vertex lies further than 1,048,576 m from the mesh's origin along any axis.
    pub fn new(vertices: Vec<Vec3>, indices: &[[u32; 3]]) -> Result<Self, RigidError> {
        let too_far = |c: Fixed| c.abs() > MAX_COORDINATE;
        if vertices
            .iter()
            .any(|v| too_far(v.x) || too_far(v.y) || too_far(v.z))
        {
            return Err(RigidError::InvalidMesh);
        }
        let mut triangles = Vec::with_capacity(indices.len());
        let mut normals = Vec::with_capacity(indices.len());
        let mut boxes = Vec::with_capacity(indices.len());
        let mut hash = Fnv::new();
        for v in &vertices {
            hash.vec3(*v);
        }
        for tri in indices {
            let get = |i: u32| {
                vertices
                    .get(i as usize)
                    .copied()
                    .ok_or(RigidError::InvalidMesh)
            };
            let (a, b, c) = (get(tri[0])?, get(tri[1])?, get(tri[2])?);
            let Some((n, _)) = normalize((b - a).cross(c - a)) else {
                continue;
            };
            hash.u32(tri[0]);
            hash.u32(tri[1]);
            hash.u32(tri[2]);
            triangles.push(*tri);
            normals.push(n);
            boxes.push(tri_aabb(a, b, c));
        }
        if triangles.is_empty() {
            return Err(RigidError::InvalidMesh);
        }
        let bvh = Bvh::build(&boxes);
        let aabb = bvh.bounds().unwrap_or(Aabb::point(Vec3::ZERO));
        let active_edges = Self::classify_edges(&vertices, &triangles, &normals);
        Ok(Self {
            vertices,
            triangles,
            normals,
            active_edges,
            bvh,
            aabb,
            digest: hash.0,
        })
    }

    /// Marks, per triangle, which edges are boundaries or convex creases.
    fn classify_edges(vertices: &[Vec3], triangles: &[[u32; 3]], normals: &[Vec3]) -> Vec<u8> {
        // (low vertex, high vertex, triangle, edge slot), sorted so shared edges are adjacent.
        let mut edges: Vec<(u32, u32, u32, u8)> = Vec::with_capacity(triangles.len() * 3);
        for (t, tri) in triangles.iter().enumerate() {
            for e in 0..3u8 {
                let (a, b) = (tri[e as usize], tri[(e as usize + 1) % 3]);
                edges.push((a.min(b), a.max(b), u32::try_from(t).unwrap_or(u32::MAX), e));
            }
        }
        edges.sort_unstable();
        let mut flags = vec![0u8; triangles.len()];
        let crease = Fixed::from_ratio(1, 200);
        // Whether triangle `t` walks its edge `e` from the lower vertex index to the higher.
        let forward =
            |t: usize, e: u8| triangles[t][e as usize] < triangles[t][(e as usize + 1) % 3];
        let mut paired: Vec<bool> = Vec::new();
        let mut i = 0;
        while i < edges.len() {
            let mut j = i + 1;
            while j < edges.len() && edges[j].0 == edges[i].0 && edges[j].1 == edges[i].1 {
                j += 1;
            }
            // Within the triangles on this edge, neighbours on the same sheet walk it in
            // opposite directions and face the same way. (A two-sided sheet has two such
            // couples on every interior edge.) Whatever finds no neighbour is a boundary.
            let group = &edges[i..j];
            paired.clear();
            paired.resize(group.len(), false);
            for x in 0..group.len() {
                if paired[x] {
                    continue;
                }
                let (ta, ea) = (group[x].2 as usize, group[x].3);
                let partner = (x + 1..group.len()).find(|&y| {
                    let (tb, eb) = (group[y].2 as usize, group[y].3);
                    !paired[y]
                        && forward(ta, ea) != forward(tb, eb)
                        && normals[ta].dot(normals[tb]) > Fixed::ZERO
                });
                let Some(y) = partner else {
                    flags[ta] |= 1 << ea;
                    continue;
                };
                paired[x] = true;
                paired[y] = true;
                let (tb, eb) = (group[y].2 as usize, group[y].3);
                // The corner of B opposite the shared edge, measured against A's plane:
                // below it means the surface folds away (convex), so the edge can be hit.
                let opposite = vertices[triangles[tb][(eb as usize + 2) % 3] as usize];
                let on_edge = vertices[triangles[ta][ea as usize] as usize];
                let span = crate::math::length(opposite - on_edge);
                let height = normals[ta].dot(opposite - on_edge);
                if height < -(span * crease) {
                    flags[ta] |= 1 << ea;
                    flags[tb] |= 1 << eb;
                }
            }
            i = j;
        }
        flags
    }

    /// As [`TriMesh::new`], but every triangle is solid from both sides: each is stored
    /// twice, once per winding. Use it for thin sheets such as nets, fences and banners.
    ///
    /// # Errors
    ///
    /// As [`TriMesh::new`].
    pub fn two_sided(vertices: Vec<Vec3>, indices: &[[u32; 3]]) -> Result<Self, RigidError> {
        let mut both = Vec::with_capacity(indices.len() * 2);
        both.extend_from_slice(indices);
        both.extend(indices.iter().map(|t| [t[2], t[1], t[0]]));
        Self::new(vertices, &both)
    }

    /// Number of (non-degenerate) triangles.
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.triangles.len()
    }

    /// The mesh vertices.
    #[must_use]
    pub fn vertices(&self) -> &[Vec3] {
        &self.vertices
    }

    /// Triangle `index`, if it exists.
    pub(crate) fn triangle(&self, index: u32) -> Option<Triangle> {
        let tri = self.triangles.get(index as usize)?;
        Some(Triangle {
            v: [
                self.vertices[tri[0] as usize],
                self.vertices[tri[1] as usize],
                self.vertices[tri[2] as usize],
            ],
            normal: self.normals[index as usize],
            active_edges: self.active_edges[index as usize],
            index,
        })
    }

    /// Calls `visit` with every triangle whose box overlaps `aabb` (mesh frame).
    pub(crate) fn triangles_in(&self, aabb: &Aabb, mut visit: impl FnMut(&Triangle)) {
        self.bvh.query(aabb, |i| {
            if let Some(t) = self.triangle(i) {
                // The tree hands back whole leaves; test the triangle's own box.
                if tri_aabb(t.v[0], t.v[1], t.v[2]).overlaps(*aabb) {
                    visit(&t);
                }
            }
        });
    }

    /// Calls `visit` with every triangle the segment `origin + t * dir`, `t` in `[0, max_t]`,
    /// may touch; `visit` returns the new `max_t`.
    pub(crate) fn triangles_along(
        &self,
        origin: Vec3,
        dir: Vec3,
        max_t: Fixed,
        mut visit: impl FnMut(&Triangle, Fixed) -> Fixed,
    ) {
        self.bvh
            .raycast(origin, dir, max_t, |i, t| match self.triangle(i) {
                Some(tri) => visit(&tri, t),
                None => t,
            });
    }
}

/// A regular grid of heights: sample `(x, z)` sits at local
/// `(x * cell.x, height * cell.y, z * cell.z)`. Each cell is two triangles
/// split along the diagonal from `(x, z)` to `(x + 1, z + 1)`, facing +Y.
#[derive(Clone, Debug)]
pub struct HeightField {
    pub(crate) columns: u32,
    pub(crate) rows: u32,
    pub(crate) cell: Vec3,
    pub(crate) heights: Vec<Fixed>,
    pub(crate) aabb: Aabb,
    pub(crate) digest: u64,
}

impl HeightField {
    /// Builds a height field of `columns_x` by `rows_z` samples.
    ///
    /// `cell.x` and `cell.z` are the sample spacing, `cell.y` scales the heights.
    ///
    /// # Errors
    ///
    /// [`RigidError::InvalidHeightField`] if either count is below two or above 32,768, a
    /// spacing is not positive, `heights.len() != columns_x * rows_z`, or the field would
    /// reach further than 1,048,576 m from its origin along any axis.
    pub fn new(
        columns_x: u32,
        rows_z: u32,
        cell: Vec3,
        heights: Vec<Fixed>,
    ) -> Result<Self, RigidError> {
        let expected = (columns_x as usize).checked_mul(rows_z as usize);
        if columns_x < 2
            || rows_z < 2
            || cell.x <= Fixed::ZERO
            || cell.z <= Fixed::ZERO
            || expected != Some(heights.len())
            || columns_x > (1 << 15)
            || rows_z > (1 << 15)
            || cell.x * Fixed::from_int((columns_x - 1) as i32) > MAX_COORDINATE
            || cell.z * Fixed::from_int((rows_z - 1) as i32) > MAX_COORDINATE
            || heights.iter().any(|h| (*h * cell.y).abs() > MAX_COORDINATE)
        {
            return Err(RigidError::InvalidHeightField);
        }
        let mut lo = heights[0] * cell.y;
        let mut hi = lo;
        let mut hash = Fnv::new();
        hash.u32(columns_x);
        hash.u32(rows_z);
        hash.vec3(cell);
        for h in &heights {
            let y = *h * cell.y;
            lo = lo.min(y);
            hi = hi.max(y);
            hash.fixed(*h);
        }
        let aabb = Aabb {
            min: Vec3::new(Fixed::ZERO, lo, Fixed::ZERO),
            max: Vec3::new(
                cell.x * Fixed::from_int((columns_x - 1) as i32),
                hi,
                cell.z * Fixed::from_int((rows_z - 1) as i32),
            ),
        };
        Ok(Self {
            columns: columns_x,
            rows: rows_z,
            cell,
            heights,
            aabb,
            digest: hash.0,
        })
    }

    fn sample(&self, x: u32, z: u32) -> Vec3 {
        let h = self.heights[(z * self.columns + x) as usize];
        Vec3::new(
            self.cell.x * Fixed::from_int(x as i32),
            h * self.cell.y,
            self.cell.z * Fixed::from_int(z as i32),
        )
    }

    /// The surface height at local `(x, z)`, or `None` outside the grid.
    #[must_use]
    pub fn height_at(&self, x: Fixed, z: Fixed) -> Option<Fixed> {
        if x < Fixed::ZERO || z < Fixed::ZERO || x > self.aabb.max.x || z > self.aabb.max.z {
            return None;
        }
        let (fx, fz) = (x / self.cell.x, z / self.cell.z);
        let cx = (fx.floor_int().max(0) as u32).min(self.columns - 2);
        let cz = (fz.floor_int().max(0) as u32).min(self.rows - 2);
        let (u, v) = (
            fx - Fixed::from_int(cx as i32),
            fz - Fixed::from_int(cz as i32),
        );
        let h00 = self.sample(cx, cz).y;
        let h10 = self.sample(cx + 1, cz).y;
        let h01 = self.sample(cx, cz + 1).y;
        let h11 = self.sample(cx + 1, cz + 1).y;
        // The cell is split along (0,0)-(1,1): v >= u is the triangle through (0,1).
        Some(if v >= u {
            h00 + (h11 - h01) * u + (h01 - h00) * v
        } else {
            h00 + (h10 - h00) * u + (h11 - h10) * v
        })
    }

    /// The two triangles of cell `(cx, cz)`; triangle index is `2 * (cz * (columns - 1) + cx) + k`.
    fn cell_triangles(&self, cx: u32, cz: u32) -> [Option<Triangle>; 2] {
        let p00 = self.sample(cx, cz);
        let p10 = self.sample(cx + 1, cz);
        let p01 = self.sample(cx, cz + 1);
        let p11 = self.sample(cx + 1, cz + 1);
        let base = 2 * (cz * (self.columns - 1) + cx);
        let make = |v: [Vec3; 3], index: u32, active_edges: u8| {
            normalize((v[1] - v[0]).cross(v[2] - v[0])).map(|(normal, _)| Triangle {
                v,
                normal,
                active_edges,
                index,
            })
        };
        // Interior edges are smoothed (the next cell continues the surface); the field's
        // outer border is a real edge, so a shape past it is not held up by an imagined
        // continuation of the border cells. Bit `e` is the edge from corner `e` to `e + 1`.
        // Bit `3 + k` marks corner `k` as lying on the border.
        let bit = |border: bool, e: u8| if border { 1u8 << e } else { 0 };
        let (low_x, high_x) = (cx == 0, cx + 2 == self.columns);
        let (low_z, high_z) = (cz == 0, cz + 2 == self.rows);
        let first = bit(low_x, 0)
            | bit(high_z, 1)
            | bit(low_x || low_z, 3)
            | bit(low_x || high_z, 4)
            | bit(high_x || high_z, 5);
        let second = bit(high_x, 1)
            | bit(low_z, 2)
            | bit(low_x || low_z, 3)
            | bit(high_x || high_z, 4)
            | bit(high_x || low_z, 5);
        [
            make([p00, p01, p11], base, first),
            make([p00, p11, p10], base + 1, second),
        ]
    }

    /// The inclusive cell range `(x0, z0, x1, z1)` a local box covers, if any.
    pub(crate) fn cell_range(&self, aabb: &Aabb) -> Option<(u32, u32, u32, u32)> {
        if !self.aabb.overlaps(*aabb) {
            return None;
        }
        let clamp = |v: Fixed, cell: Fixed, count: u32| -> u32 {
            let c = (v / cell).floor_int().max(0);
            (c.min(i64::from(count) - 2)) as u32
        };
        Some((
            clamp(aabb.min.x, self.cell.x, self.columns),
            clamp(aabb.min.z, self.cell.z, self.rows),
            clamp(aabb.max.x, self.cell.x, self.columns),
            clamp(aabb.max.z, self.cell.z, self.rows),
        ))
    }

    /// Whether any of the four samples of cell `(cx, cz)` puts its surface within `[lo, hi]`.
    fn cell_spans(&self, cx: u32, cz: u32, lo: Fixed, hi: Fixed) -> bool {
        let h = [
            self.sample(cx, cz).y,
            self.sample(cx + 1, cz).y,
            self.sample(cx, cz + 1).y,
            self.sample(cx + 1, cz + 1).y,
        ];
        h[0].min(h[1]).min(h[2]).min(h[3]) <= hi && h[0].max(h[1]).max(h[2]).max(h[3]) >= lo
    }

    /// The first front-face hit of the ray `origin + t * dir`, `t` in `[0, max_t]`: the
    /// distance and the triangle's normal (field frame).
    ///
    /// The cells under the ray are walked in the order the ray crosses them: column by
    /// column along the axis the ray covers more ground on, and within each column the
    /// rows the ray passes over. That visits at most a few times `columns + rows` cells
    /// however long the ray is; the caller should still clip the ray to the field's box so
    /// that `max_t` is no further than where the ray leaves it.
    pub(crate) fn ray(&self, origin: Vec3, dir: Vec3, max_t: Fixed) -> Option<(Fixed, Vec3)> {
        if max_t < Fixed::ZERO {
            return None;
        }
        // Slack on every cell range, so a ray running along a cell boundary tests both sides.
        let eps = Fixed::from_bits(8);
        let end = origin + dir * max_t;
        let x_major = dir.x.abs() >= dir.z.abs();
        let pick = |v: Vec3| if x_major { (v.x, v.z) } else { (v.z, v.x) };
        let ((o_m, o_n), (d_m, d_n), (e_m, _)) = (pick(origin), pick(dir), pick(end));
        let (cell_m, cell_n) = pick(self.cell);
        let (count_m, count_n) = if x_major {
            (self.columns, self.rows)
        } else {
            (self.rows, self.columns)
        };
        let index = |v: Fixed, cell: Fixed, count: u32| -> i64 {
            div(v, cell).floor_int().min(i64::from(count) - 2).max(0)
        };
        let first = index(o_m.min(e_m) - eps, cell_m, count_m);
        let last = index(o_m.max(e_m) + eps, cell_m, count_m);
        // A hard ceiling on the walk, whatever the arguments.
        let mut budget = (u64::from(self.columns) + u64::from(self.rows)) * 4 + 16;
        let mut best: Option<(Fixed, Vec3)> = None;
        for step in 0..=(last - first) {
            let i = if d_m >= Fixed::ZERO {
                first + step
            } else {
                last - step
            };
            // The stretch of the ray inside this column of cells.
            let (ta, tb) = if d_m == Fixed::ZERO {
                (Fixed::ZERO, max_t)
            } else {
                let lo = cell_m * Fixed::from_int(i as i32);
                let (a, b) = (div(lo - o_m, d_m), div(lo + cell_m - o_m, d_m));
                (
                    a.min(b).max(Fixed::ZERO).min(max_t),
                    a.max(b).max(Fixed::ZERO).min(max_t),
                )
            };
            let (na, nb) = (o_n + d_n * ta, o_n + d_n * tb);
            let j0 = index(na.min(nb) - eps, cell_n, count_n);
            let j1 = index(na.max(nb) + eps, cell_n, count_n);
            let (ya, yb) = (origin.y + dir.y * ta, origin.y + dir.y * tb);
            let (y_lo, y_hi) = (ya.min(yb) - eps, ya.max(yb) + eps);
            for along in 0..=(j1 - j0) {
                if budget == 0 {
                    return best;
                }
                budget -= 1;
                let j = if d_n >= Fixed::ZERO {
                    j0 + along
                } else {
                    j1 - along
                };
                let (cx, cz) = if x_major {
                    (i as u32, j as u32)
                } else {
                    (j as u32, i as u32)
                };
                if !self.cell_spans(cx, cz, y_lo, y_hi) {
                    continue;
                }
                for tri in self.cell_triangles(cx, cz).iter().flatten() {
                    if let Some(t) = ray_triangle(origin, dir, tri) {
                        if t <= max_t && best.is_none_or(|(b, _)| t < b) {
                            best = Some((t, tri.normal));
                        }
                    }
                }
            }
            // Later columns lie further along the ray than anything found in this one.
            if best.is_some_and(|(t, _)| t <= tb) {
                break;
            }
        }
        best
    }

    /// Calls `visit` with every triangle whose cell overlaps `aabb` (field frame), in row order.
    pub(crate) fn triangles_in(&self, aabb: &Aabb, mut visit: impl FnMut(&Triangle)) {
        let Some((x0, z0, x1, z1)) = self.cell_range(aabb) else {
            return;
        };
        for cz in z0..=z1 {
            for cx in x0..=x1 {
                for t in self.cell_triangles(cx, cz).iter().flatten() {
                    let lo = t.v[0].y.min(t.v[1].y).min(t.v[2].y);
                    let hi = t.v[0].y.max(t.v[1].y).max(t.v[2].y);
                    if lo <= aabb.max.y && hi >= aabb.min.y {
                        visit(t);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two slopes meeting at x = 0 at height `ridge`: a roof when positive, a valley when
    /// negative. Triangles 1 and 2 share the ridge line; 0 and 1 share a flat diagonal.
    fn fold(ridge: Fixed) -> TriMesh {
        let p = |x: i32, y: Fixed, z: i32| Vec3::new(Fixed::from_int(x), y, Fixed::from_int(z));
        let vertices = vec![
            p(-1, Fixed::ZERO, -1),
            p(-1, Fixed::ZERO, 1),
            p(0, ridge, -1),
            p(0, ridge, 1),
            p(1, Fixed::ZERO, -1),
            p(1, Fixed::ZERO, 1),
        ];
        TriMesh::new(vertices, &[[0, 1, 3], [0, 3, 2], [2, 3, 5], [2, 5, 4]]).unwrap()
    }

    #[test]
    fn a_convex_crease_can_be_hit_and_a_valley_or_a_flat_seam_cannot() {
        let roof = fold(Fixed::HALF);
        // Triangle 1 walks the ridge as its edge 1 (corner 3 to 2), triangle 2 as edge 0.
        assert_ne!(roof.active_edges[1] & 0b010, 0, "the ridge is an edge");
        assert_ne!(roof.active_edges[2] & 0b001, 0);
        // The diagonal inside one slope continues the surface.
        assert_eq!(roof.active_edges[0] & 0b100, 0);
        assert_eq!(roof.active_edges[1] & 0b001, 0);

        let valley = fold(-Fixed::HALF);
        assert_eq!(valley.active_edges[1] & 0b010, 0, "a valley is no edge");
        assert_eq!(valley.active_edges[2] & 0b001, 0);
    }

    #[test]
    fn degenerate_triangles_are_dropped_and_a_mesh_of_nothing_else_is_refused() {
        let vertices = vec![Vec3::ZERO, Vec3::X, Vec3::Z, Vec3::from_ints(2, 0, 0)];
        // [0, 1, 3] lies on one line.
        let mesh = TriMesh::new(vertices.clone(), &[[0, 2, 1], [0, 1, 3]]).unwrap();
        assert_eq!(mesh.triangle_count(), 1);
        assert_eq!(mesh.vertices(), vertices.as_slice());
        assert_eq!(
            TriMesh::new(vertices, &[[0, 1, 3]]).unwrap_err(),
            RigidError::InvalidMesh
        );
    }

    #[test]
    fn a_height_field_answers_nothing_off_its_grid() {
        let field = HeightField::new(3, 3, Vec3::splat(Fixed::ONE), vec![Fixed::ZERO; 9]).unwrap();
        assert_eq!(field.height_at(Fixed::ONE, Fixed::ONE), Some(Fixed::ZERO));
        assert_eq!(field.height_at(-Fixed::ONE, Fixed::ONE), None);
        assert_eq!(field.height_at(Fixed::ONE, Fixed::from_int(3)), None);
        let away = Aabb {
            min: Vec3::from_ints(10, -1, 10),
            max: Vec3::from_ints(11, 1, 11),
        };
        assert_eq!(field.cell_range(&away), None);
        let mut seen = 0;
        field.triangles_in(&away, |_| seen += 1);
        assert_eq!(seen, 0);
        assert_eq!(
            field.ray(Vec3::from_ints(1, 5, 1), -Vec3::Y, -Fixed::ONE),
            None,
            "a negative reach meets nothing"
        );
        assert_eq!(
            field.ray(Vec3::from_ints(1, 5, 1), -Vec3::Y, Fixed::from_int(10)),
            Some((Fixed::from_int(5), Vec3::Y))
        );
    }
}
