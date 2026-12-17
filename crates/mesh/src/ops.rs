//! Operations on [`MeshData`]: computing the streams a file left out,
//! moving a mesh, joining meshes and welding duplicate vertices.
//!
//! These are inherent methods on [`MeshData`], defined here rather than
//! beside the type so the type's own file stays a description of data.

use std::collections::HashMap;

use renew_math::{Mat4, Vec3};

use crate::Mesh;
use crate::data::{MeshData, Submesh};

/// What to do about normals a mesh does not have.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Normals {
    /// Leave the stream absent.
    Keep,
    /// One normal per face: vertices are split so no two faces share one.
    Flat,
    /// One normal per vertex, averaged over the faces that meet there
    /// and weighted by the angle each face makes at the vertex.
    #[default]
    Smooth,
}

/// Which way is up in the data being converted.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpAxis {
    /// `+Y` up, the engine's own convention: nothing is changed.
    #[default]
    Y,
    /// `+Z` up: rotated a quarter turn about `X` so `+Z` becomes `+Y`.
    Z,
}

/// How a triangle soup becomes a [`MeshData`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SoupOptions {
    /// What to do when the file stated no normals.
    pub normals: Normals,
    /// Flip texture coordinates vertically, for formats whose origin is
    /// the image's bottom left.
    pub flip_v: bool,
    /// Unit scale applied to positions; `1.0` leaves them alone, and so
    /// does a value that is not a positive, finite number.
    pub scale: f32,
    /// The up axis the file was authored with.
    pub up: UpAxis,
    /// Compute tangents when the mesh ends up with normals and UVs.
    pub tangents: bool,
}

impl Default for SoupOptions {
    fn default() -> Self {
        Self {
            normals: Normals::Smooth,
            flip_v: false,
            scale: 1.0,
            up: UpAxis::Y,
            tangents: false,
        }
    }
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn add(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

fn scaled(a: [f32; 3], by: f32) -> [f32; 3] {
    [a[0] * by, a[1] * by, a[2] * by]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// How far a squared length may be from one and still be called unit.
pub(crate) const UNIT_SLACK: f32 = 1e-6;

/// A unit scale as given, or one when it is not a positive, finite
/// number and so is not a scale at all.
pub(crate) fn unit_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// The unit vector along `v`, or `fallback` when `v` has no direction.
///
/// A vector that is already unit length to within [`UNIT_SLACK`] is
/// returned as it is: dividing by a length a rounding error away from
/// one would move a value that was right.
pub(crate) fn unit_or(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let squared = dot(v, v);
    if (squared - 1.0).abs() <= UNIT_SLACK {
        return v;
    }
    let length = squared.sqrt();
    if length > 0.0 && length.is_finite() {
        scaled(v, 1.0 / length)
    } else {
        fallback
    }
}

/// Any unit vector at right angles to the unit vector `n`.
fn any_perpendicular(n: [f32; 3]) -> [f32; 3] {
    let helper = if n[0].abs() < 0.9 {
        [1.0, 0.0, 0.0]
    } else {
        [0.0, 1.0, 0.0]
    };
    unit_or(cross(helper, n), [1.0, 0.0, 0.0])
}

/// Rewrites a stream so entry `i` is the old entry `indices[i]`; a
/// stream that is not one entry per vertex is dropped.
fn spread<T: Copy>(stream: &mut Vec<T>, vertices: usize, indices: &[u32]) {
    if stream.len() != vertices || vertices == 0 {
        stream.clear();
        return;
    }
    *stream = indices
        .iter()
        .map(|&index| stream[(index as usize).min(vertices - 1)])
        .collect();
}

/// Keeps only the entries of a per-vertex stream that `kept` names.
fn gather<T: Copy>(stream: &mut Vec<T>, vertices: usize, kept: &[u32]) {
    if stream.len() == vertices {
        *stream = kept.iter().map(|&at| stream[at as usize]).collect();
    }
}

/// Appends `from` to `into`, where each is a stream of a mesh with
/// `mine` and `theirs` vertices; a side that lacks the stream is filled.
fn join<T: Copy>(into: &mut Vec<T>, from: &[T], mine: usize, theirs: usize, fill: T) {
    let had = into.len() == mine && mine != 0;
    let has = from.len() == theirs && theirs != 0;
    if !had && !has {
        into.clear();
        return;
    }
    if !had {
        into.clear();
        into.resize(mine, fill);
    }
    if has {
        into.extend_from_slice(from);
    } else {
        into.resize(mine + theirs, fill);
    }
}

/// The corners of triangle `triangle`, when all three are real vertices.
fn corners(mesh: &MeshData, triangle: usize) -> Option<[usize; 3]> {
    let at = mesh.indices.get(triangle * 3..triangle * 3 + 3)?;
    let found = [at[0] as usize, at[1] as usize, at[2] as usize];
    found
        .iter()
        .all(|&corner| corner < mesh.positions.len())
        .then_some(found)
}

impl MeshData {
    /// Computes the normal stream from the triangles, replacing any that
    /// is there. [`Normals::Keep`] does nothing.
    ///
    /// [`Normals::Flat`] rewrites the mesh so every triangle owns its
    /// three vertices; the index order, and so every submesh, is kept.
    /// A vertex no triangle with area touches gets `+Y`.
    pub fn compute_normals(&mut self, mode: Normals) {
        match mode {
            Normals::Keep => {}
            Normals::Smooth => self.smooth_normals(),
            Normals::Flat => {
                self.split_vertices();
                self.normals.clear();
                self.normals.resize(self.positions.len(), [0.0, 1.0, 0.0]);
                for triangle in 0..self.indices.len() / 3 {
                    let Some([a, b, c]) = corners(self, triangle) else {
                        continue;
                    };
                    let face = cross(
                        sub(self.positions[b], self.positions[a]),
                        sub(self.positions[c], self.positions[a]),
                    );
                    let normal = unit_or(face, [0.0, 1.0, 0.0]);
                    self.normals[a] = normal;
                    self.normals[b] = normal;
                    self.normals[c] = normal;
                }
            }
        }
    }

    fn smooth_normals(&mut self) {
        let mut sums = vec![[0.0_f32; 3]; self.positions.len()];
        for triangle in 0..self.indices.len() / 3 {
            let Some(found) = corners(self, triangle) else {
                continue;
            };
            let p = found.map(|corner| self.positions[corner]);
            let face = unit_or(cross(sub(p[1], p[0]), sub(p[2], p[0])), [0.0; 3]);
            for corner in 0..3 {
                let here = p[corner];
                let next = unit_or(sub(p[(corner + 1) % 3], here), [0.0; 3]);
                let previous = unit_or(sub(p[(corner + 2) % 3], here), [0.0; 3]);
                let angle = dot(next, previous).clamp(-1.0, 1.0).acos();
                let at = found[corner];
                sums[at] = add(sums[at], scaled(face, angle));
            }
        }
        self.normals = sums
            .into_iter()
            .map(|sum| unit_or(sum, [0.0, 1.0, 0.0]))
            .collect();
    }

    /// Rewrites the mesh so no two triangles share a vertex.
    fn split_vertices(&mut self) {
        let vertices = self.positions.len();
        spread(&mut self.positions, vertices, &self.indices);
        spread(&mut self.normals, vertices, &self.indices);
        spread(&mut self.tangents, vertices, &self.indices);
        spread(&mut self.uv0, vertices, &self.indices);
        spread(&mut self.uv1, vertices, &self.indices);
        spread(&mut self.colors, vertices, &self.indices);
        spread(&mut self.joints, vertices, &self.indices);
        spread(&mut self.weights, vertices, &self.indices);
        let count = u32::try_from(self.positions.len()).unwrap_or(u32::MAX);
        self.indices = (0..count).collect();
    }

    /// Computes the tangent stream from positions, normals and `uv0`,
    /// replacing any that is there.
    ///
    /// The tangent follows increasing `u`; `w` is `+1` or `-1` so that
    /// `cross(normal, tangent) * w` points up the image, which is the
    /// frame a `+Y`-up tangent-space normal map expects. Returns `false`
    /// and changes nothing when the mesh lacks normals or `uv0`.
    #[expect(
        clippy::many_single_char_names,
        reason = "the corners, edges and tangent-space axes carry the names the derivation gives them"
    )]
    pub fn compute_tangents(&mut self) -> bool {
        let vertices = self.positions.len();
        if vertices == 0 || self.normals.len() != vertices || self.uv0.len() != vertices {
            return false;
        }
        let mut along_u = vec![[0.0_f32; 3]; vertices];
        let mut along_v = vec![[0.0_f32; 3]; vertices];
        for triangle in 0..self.indices.len() / 3 {
            let Some([a, b, c]) = corners(self, triangle) else {
                continue;
            };
            let e1 = sub(self.positions[b], self.positions[a]);
            let e2 = sub(self.positions[c], self.positions[a]);
            let du1 = self.uv0[b][0] - self.uv0[a][0];
            let dv1 = self.uv0[b][1] - self.uv0[a][1];
            let du2 = self.uv0[c][0] - self.uv0[a][0];
            let dv2 = self.uv0[c][1] - self.uv0[a][1];
            let det = du1 * dv2 - du2 * dv1;
            if det == 0.0 || !det.is_finite() {
                continue;
            }
            let r = 1.0 / det;
            let t = scaled(sub(scaled(e1, dv2), scaled(e2, dv1)), r);
            let s = scaled(sub(scaled(e2, du1), scaled(e1, du2)), r);
            if !(t.iter().all(|v| v.is_finite()) && s.iter().all(|v| v.is_finite())) {
                continue;
            }
            for corner in [a, b, c] {
                along_u[corner] = add(along_u[corner], t);
                along_v[corner] = add(along_v[corner], s);
            }
        }
        self.tangents = (0..vertices)
            .map(|at| {
                let n = self.normals[at];
                let raw = along_u[at];
                // Gram-Schmidt: remove the part of the tangent along the normal.
                let flat = sub(raw, scaled(n, dot(n, raw)));
                let t = unit_or(flat, any_perpendicular(n));
                // `v` grows down the image, so image-up is against it.
                let up_the_image = scaled(along_v[at], -1.0);
                let w = if dot(cross(n, t), up_the_image) < 0.0 {
                    -1.0
                } else {
                    1.0
                };
                [t[0], t[1], t[2], w]
            })
            .collect();
        true
    }

    /// Moves the mesh by a matrix: positions as points, normals by the
    /// inverse transpose, tangents as directions, both renormalised.
    ///
    /// A mirroring matrix reverses the winding and the tangent sign so
    /// the front faces stay front faces.
    pub fn transform(&mut self, matrix: &Mat4) {
        for position in &mut self.positions {
            *position = matrix
                .transform_point(Vec3::from_array(*position))
                .to_array();
        }
        let normal_matrix = matrix.normal_matrix().unwrap_or(*matrix);
        for normal in &mut self.normals {
            let moved = normal_matrix
                .transform_vector(Vec3::from_array(*normal))
                .to_array();
            *normal = unit_or(moved, *normal);
        }
        let x = matrix.cols[0].to_array();
        let y = matrix.cols[1].to_array();
        let z = matrix.cols[2].to_array();
        let determinant = dot(
            [x[0], x[1], x[2]],
            cross([y[0], y[1], y[2]], [z[0], z[1], z[2]]),
        );
        let mirrored = determinant < 0.0;
        for tangent in &mut self.tangents {
            let old = [tangent[0], tangent[1], tangent[2]];
            let moved = unit_or(
                matrix.transform_vector(Vec3::from_array(old)).to_array(),
                old,
            );
            let w = if mirrored { -tangent[3] } else { tangent[3] };
            *tangent = [moved[0], moved[1], moved[2], w];
        }
        if mirrored {
            for triangle in self.indices.as_chunks_mut::<3>().0 {
                triangle.swap(1, 2);
            }
        }
    }

    /// Multiplies every position by one factor. A factor that is not a
    /// finite number changes nothing.
    pub fn scale_uniform(&mut self, scale: f32) {
        if !scale.is_finite() {
            return;
        }
        for position in &mut self.positions {
            *position = scaled(*position, scale);
        }
    }

    /// Drops every vertex no index names, keeping the rest in order, and
    /// rewrites the indices to match.
    ///
    /// Returns `None` when every vertex was in use and nothing changed.
    /// Otherwise returns the old index of each vertex that was kept, in
    /// its new order, so data kept beside the mesh can be gathered the
    /// same way. An index that names no vertex is left as it is.
    pub fn remove_unused_vertices(&mut self) -> Option<Vec<u32>> {
        let vertices = self.positions.len();
        let mut slot = vec![u32::MAX; vertices];
        for &index in &self.indices {
            if let Some(entry) = slot.get_mut(index as usize) {
                *entry = 0;
            }
        }
        let mut kept: Vec<u32> = Vec::new();
        for (at, entry) in slot.iter_mut().enumerate() {
            if *entry == 0 {
                *entry = u32::try_from(kept.len()).unwrap_or(u32::MAX);
                kept.push(u32::try_from(at).unwrap_or(u32::MAX));
            }
        }
        if kept.len() == vertices {
            return None;
        }
        gather(&mut self.normals, vertices, &kept);
        gather(&mut self.tangents, vertices, &kept);
        gather(&mut self.uv0, vertices, &kept);
        gather(&mut self.uv1, vertices, &kept);
        gather(&mut self.colors, vertices, &kept);
        gather(&mut self.joints, vertices, &kept);
        gather(&mut self.weights, vertices, &kept);
        gather(&mut self.positions, vertices, &kept);
        for index in &mut self.indices {
            if let Some(&entry) = slot.get(*index as usize) {
                *index = entry;
            }
        }
        Some(kept)
    }

    /// Merges vertices whose every stream is bit-for-bit identical and
    /// rewrites the indices to match.
    ///
    /// Returns, for each old vertex, the vertex that replaced it, so data
    /// kept beside the mesh can be remapped the same way.
    pub fn weld(&mut self) -> Vec<u32> {
        let vertices = self.positions.len();
        let has = |len: usize| len == vertices;
        let key = |mesh: &Self, at: usize, out: &mut Vec<u32>| {
            out.clear();
            out.extend(mesh.positions[at].iter().map(|v| v.to_bits()));
            if has(mesh.normals.len()) {
                out.extend(mesh.normals[at].iter().map(|v| v.to_bits()));
            }
            if has(mesh.tangents.len()) {
                out.extend(mesh.tangents[at].iter().map(|v| v.to_bits()));
            }
            if has(mesh.uv0.len()) {
                out.extend(mesh.uv0[at].iter().map(|v| v.to_bits()));
            }
            if has(mesh.uv1.len()) {
                out.extend(mesh.uv1[at].iter().map(|v| v.to_bits()));
            }
            if has(mesh.colors.len()) {
                out.extend(mesh.colors[at].iter().map(|v| v.to_bits()));
            }
            if has(mesh.joints.len()) {
                out.extend(mesh.joints[at].iter().map(|&v| u32::from(v)));
            }
            if has(mesh.weights.len()) {
                out.extend(mesh.weights[at].iter().map(|v| v.to_bits()));
            }
        };
        let mut remap = vec![0_u32; vertices];
        let mut kept: Vec<u32> = Vec::new();
        // Hash to the first vertex with that hash, then chain through
        // `next` so a collision costs a comparison rather than a merge.
        let mut heads: HashMap<u64, u32> = HashMap::with_capacity(vertices);
        let mut next: Vec<u32> = Vec::new();
        let mut scratch = Vec::new();
        let mut other = Vec::new();
        for (at, replaced_by) in remap.iter_mut().enumerate() {
            key(self, at, &mut scratch);
            let mut hash = 0xcbf2_9ce4_8422_2325_u64;
            for word in &scratch {
                hash = (hash ^ u64::from(*word)).wrapping_mul(0x0000_0100_0000_01b3);
            }
            let mut candidate = heads.get(&hash).copied();
            let mut found = None;
            while let Some(slot) = candidate {
                key(self, kept[slot as usize] as usize, &mut other);
                if other == scratch {
                    found = Some(slot);
                    break;
                }
                let chained = next[slot as usize];
                candidate = (chained != u32::MAX).then_some(chained);
            }
            let slot = found.unwrap_or_else(|| {
                let slot = u32::try_from(kept.len()).unwrap_or(u32::MAX);
                kept.push(u32::try_from(at).unwrap_or(u32::MAX));
                next.push(heads.insert(hash, slot).unwrap_or(u32::MAX));
                slot
            });
            *replaced_by = slot;
        }
        gather(&mut self.positions, vertices, &kept);
        gather(&mut self.normals, vertices, &kept);
        gather(&mut self.tangents, vertices, &kept);
        gather(&mut self.uv0, vertices, &kept);
        gather(&mut self.uv1, vertices, &kept);
        gather(&mut self.colors, vertices, &kept);
        gather(&mut self.joints, vertices, &kept);
        gather(&mut self.weights, vertices, &kept);
        for index in &mut self.indices {
            if let Some(&slot) = remap.get(*index as usize) {
                *index = slot;
            }
        }
        remap
    }

    /// Appends another mesh's vertices, triangles and material runs.
    ///
    /// A stream only one of the two carries is filled in for the other:
    /// normals `+Y`, tangents `+X` with sign `+1`, texture coordinates
    /// zero, colours white, joints zero with the whole weight on the
    /// first. The result always states its submeshes explicitly.
    pub fn append(&mut self, other: &Self) {
        let mine = self.positions.len();
        let theirs = other.positions.len();
        let my_runs = if self.indices.is_empty() {
            Vec::new()
        } else {
            self.runs()
        };
        join(
            &mut self.normals,
            &other.normals,
            mine,
            theirs,
            [0.0, 1.0, 0.0],
        );
        join(
            &mut self.tangents,
            &other.tangents,
            mine,
            theirs,
            [1.0, 0.0, 0.0, 1.0],
        );
        join(&mut self.uv0, &other.uv0, mine, theirs, [0.0; 2]);
        join(&mut self.uv1, &other.uv1, mine, theirs, [0.0; 2]);
        join(&mut self.colors, &other.colors, mine, theirs, [1.0; 4]);
        join(&mut self.joints, &other.joints, mine, theirs, [0; 4]);
        join(
            &mut self.weights,
            &other.weights,
            mine,
            theirs,
            [1.0, 0.0, 0.0, 0.0],
        );
        self.positions.extend_from_slice(&other.positions);

        let vertex_base = u32::try_from(mine).unwrap_or(u32::MAX);
        let index_base = u32::try_from(self.indices.len()).unwrap_or(u32::MAX);
        self.indices.extend(
            other
                .indices
                .iter()
                .map(|&index| index.saturating_add(vertex_base)),
        );
        let mut runs = my_runs;
        if !other.indices.is_empty() {
            for run in other.runs() {
                let moved = Submesh {
                    first_index: run.first_index.saturating_add(index_base),
                    ..run
                };
                match runs.last_mut() {
                    Some(last)
                        if last.material == moved.material
                            && last.first_index.checked_add(last.index_count)
                                == Some(moved.first_index) =>
                    {
                        last.index_count = last.index_count.saturating_add(moved.index_count);
                    }
                    _ => runs.push(moved),
                }
            }
        }
        self.submeshes = runs;
    }
}

impl Mesh {
    /// Converts the triangle soup a reader returned into an indexed,
    /// welded [`MeshData`] with the default [`SoupOptions`]: normals the
    /// file stated are kept, missing ones are computed smooth, texture
    /// coordinates are passed through.
    #[must_use]
    pub fn to_mesh_data(&self) -> MeshData {
        self.to_mesh_data_with(&SoupOptions::default())
    }

    /// Converts the triangle soup into an indexed, welded [`MeshData`].
    ///
    /// Corner normals win over face normals; a face normal with no
    /// direction is replaced by the one its winding implies. Vertices
    /// that end up identical in every stream are merged.
    #[must_use]
    pub fn to_mesh_data_with(&self, options: &SoupOptions) -> MeshData {
        let corners = self.positions.len() / 3 * 3;
        let turn = |v: [f32; 3]| match options.up {
            UpAxis::Y => v,
            UpAxis::Z => [v[0], v[2], -v[1]],
        };
        let mut out = MeshData {
            positions: self.positions[..corners]
                .iter()
                .map(|&p| scaled(turn(p), unit_scale(options.scale)))
                .collect(),
            ..MeshData::default()
        };
        if self.corner_normals.len() >= corners && corners != 0 {
            out.normals = self.corner_normals[..corners]
                .iter()
                .map(|&n| unit_or(turn(n), [0.0, 1.0, 0.0]))
                .collect();
        } else if self.face_normals.len() >= corners / 3 && corners != 0 {
            out.normals = Vec::with_capacity(corners);
            for (triangle, &stated) in self.face_normals[..corners / 3].iter().enumerate() {
                let p = &out.positions[triangle * 3..triangle * 3 + 3];
                let wound = cross(sub(p[1], p[0]), sub(p[2], p[0]));
                let normal = unit_or(turn(stated), unit_or(wound, [0.0, 1.0, 0.0]));
                out.normals.extend([normal; 3]);
            }
        }
        if self.corner_texcoords.len() >= corners && corners != 0 {
            out.uv0 = self.corner_texcoords[..corners]
                .iter()
                .map(|&uv| {
                    if options.flip_v {
                        [uv[0], 1.0 - uv[1]]
                    } else {
                        uv
                    }
                })
                .collect();
        }
        out.indices = (0..u32::try_from(corners).unwrap_or(u32::MAX)).collect();
        out.weld();
        if out.normals.is_empty() {
            out.compute_normals(options.normals);
            if options.normals == Normals::Flat {
                out.weld();
            }
        }
        if options.tangents {
            out.compute_tangents();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad() -> MeshData {
        // In the XY plane facing +Z; `u` runs along +X and `v` runs down
        // the image, so against +Y.
        MeshData {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            uv0: vec![[0.0, 1.0], [1.0, 1.0], [1.0, 0.0], [0.0, 0.0]],
            indices: vec![0, 1, 2, 0, 2, 3],
            ..MeshData::default()
        }
    }

    #[test]
    fn normals_and_tangents_follow_the_winding_and_the_image() {
        let mut mesh = quad();
        mesh.compute_normals(Normals::Smooth);
        assert!(mesh.normals.iter().all(|n| (n[2] - 1.0).abs() < 1e-6));
        assert!(mesh.compute_tangents());
        for tangent in &mesh.tangents {
            assert!(
                (tangent[0] - 1.0).abs() < 1e-6,
                "tangent follows +u: {tangent:?}"
            );
            assert!(
                (tangent[3] - 1.0).abs() < 1e-6,
                "unmirrored UVs are right-handed"
            );
        }
        mesh.uv0.iter_mut().for_each(|uv| uv[0] = 1.0 - uv[0]);
        assert!(mesh.compute_tangents());
        assert!(mesh.tangents.iter().all(|t| t[0] < -0.99 && t[3] < 0.0));
    }

    #[test]
    fn flat_normals_split_and_welding_joins_again() {
        let mut mesh = quad();
        mesh.compute_normals(Normals::Flat);
        assert_eq!(mesh.positions.len(), 6);
        assert_eq!(mesh.validate(), Ok(()));
        let remap = mesh.weld();
        assert_eq!(remap.len(), 6);
        assert_eq!(mesh.positions.len(), 4);
        assert_eq!(mesh.validate(), Ok(()));
    }

    #[test]
    fn a_mirror_keeps_front_faces_in_front() {
        let mut mesh = quad();
        mesh.compute_normals(Normals::Smooth);
        mesh.transform(&Mat4::from_scale(Vec3::new(-1.0, 1.0, 1.0)));
        let p = &mesh.positions;
        let i = &mesh.indices;
        let wound = cross(
            sub(p[i[1] as usize], p[i[0] as usize]),
            sub(p[i[2] as usize], p[i[0] as usize]),
        );
        assert!(dot(wound, mesh.normals[0]) > 0.0);
    }

    #[test]
    fn appending_fills_streams_and_keeps_runs() {
        let mut a = quad();
        a.submeshes = vec![Submesh {
            first_index: 0,
            index_count: 6,
            material: 2,
        }];
        let mut b = quad();
        b.uv0.clear();
        b.colors = vec![[0.5; 4]; 4];
        a.append(&b);
        assert_eq!(a.validate(), Ok(()));
        assert_eq!(a.positions.len(), 8);
        assert_eq!(a.uv0[7], [0.0, 0.0]);
        assert_eq!(a.colors[0], [1.0; 4]);
        assert_eq!(a.submeshes.len(), 2);
        assert_eq!(a.submeshes[1].first_index, 6);
        assert_eq!(a.indices[6], 4);
    }

    #[test]
    fn an_obj_file_keeps_its_material_runs() {
        let text = [
            "v 0 0 0",
            "v 1 0 0",
            "v 1 1 0",
            "v 0 1 0",
            "vt 0 0",
            "vt 1 0",
            "vt 1 1",
            "vt 0 1",
            "f 1/1 2/2 3/3",
            "usemtl wood",
            "f 1/1 3/3 4/4",
            "usemtl paint",
            "f 1/1 2/2 3/3 4/4",
        ]
        .join("\n");
        let (mesh, names) = crate::obj::read_mesh_data(text.as_bytes()).unwrap();
        assert_eq!(mesh.validate(), Ok(()));
        assert_eq!(names, vec!["", "wood", "paint"]);
        assert_eq!(mesh.positions.len(), 4, "shared corners weld");
        let runs: Vec<_> = mesh
            .submeshes
            .iter()
            .map(|run| (run.first_index, run.index_count, run.material))
            .collect();
        assert_eq!(runs, vec![(0, 3, 0), (3, 3, 1), (6, 6, 2)]);
        assert!(
            mesh.uv0.contains(&[0.0, 1.0]),
            "V is flipped to a top-left origin"
        );
        assert!(mesh.normals.iter().all(|n| n[2] > 0.99));
    }

    #[test]
    fn unused_vertices_are_dropped_in_order() {
        let mut mesh = quad();
        mesh.indices = vec![0, 2, 3];
        let kept = mesh.remove_unused_vertices();
        assert_eq!(kept, Some(vec![0, 2, 3]));
        assert_eq!(mesh.positions.len(), 3);
        assert_eq!(mesh.uv0, vec![[0.0, 1.0], [1.0, 0.0], [0.0, 0.0]]);
        assert_eq!(mesh.indices, vec![0, 1, 2]);
        assert_eq!(mesh.remove_unused_vertices(), None);
    }

    #[test]
    fn a_soup_becomes_an_indexed_mesh() {
        let soup = Mesh {
            positions: vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 0.0, 0.0],
                [1.0, 1.0, 0.0],
                [0.0, 1.0, 0.0],
            ],
            ..Mesh::default()
        };
        let mesh = soup.to_mesh_data();
        assert_eq!(mesh.positions.len(), 4);
        assert_eq!(mesh.indices.len(), 6);
        assert_eq!(mesh.validate(), Ok(()));
        assert!(mesh.normals.iter().all(|n| n[2] > 0.99));
        let turned = soup.to_mesh_data_with(&SoupOptions {
            up: UpAxis::Z,
            ..SoupOptions::default()
        });
        assert!(turned.normals.iter().all(|n| n[1] > 0.99));
    }
}
