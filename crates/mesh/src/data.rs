//! The mesh a renderer draws: indexed triangles with attribute streams.
//!
//! The readers in this crate produce the shape their file format states.
//! This is the shape everything downstream agrees on instead — what a
//! generator builds, what an importer converts to, and what a renderer
//! uploads — so those three never need to know about each other.

/// A run of indices drawn with one material.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Submesh {
    /// Offset of the run's first index in [`MeshData::indices`].
    pub first_index: u32,
    /// How many indices the run holds; a multiple of three.
    pub index_count: u32,
    /// Which of the model's material slots the run is drawn with.
    pub material: u32,
}

/// Indexed triangle geometry with optional per-vertex attribute streams.
///
/// `positions` is the only required stream. Every other stream is either
/// empty, meaning absent, or exactly `positions.len()` long. Triangles
/// wind counter-clockwise seen from their front. Units are metres and the
/// space is right-handed with `+Y` up.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshData {
    /// Vertex positions.
    pub positions: Vec<[f32; 3]>,
    /// Unit shading normals.
    pub normals: Vec<[f32; 3]>,
    /// Unit tangents in `xyz`; `w` is the bitangent's sign, `+1` or `-1`.
    pub tangents: Vec<[f32; 4]>,
    /// First texture coordinate set; the origin is the image's top left.
    pub uv0: Vec<[f32; 2]>,
    /// Second texture coordinate set, for lightmaps and detail layers.
    pub uv1: Vec<[f32; 2]>,
    /// Linear RGBA vertex colours.
    pub colors: Vec<[f32; 4]>,
    /// Indices of the up to four joints that move each vertex.
    pub joints: Vec<[u16; 4]>,
    /// The weight of each of those joints; the four sum to one.
    pub weights: Vec<[f32; 4]>,
    /// Triangle list: three indices into the vertex streams per triangle.
    pub indices: Vec<u32>,
    /// Material runs over `indices`. Empty means one run covering all of
    /// it with material slot zero.
    pub submeshes: Vec<Submesh>,
}

/// Why a [`MeshData`] is not drawable as it stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshDataError {
    /// A stream is neither empty nor as long as `positions`.
    StreamLength {
        /// The stream's field name.
        stream: &'static str,
        /// How many entries it holds.
        found: usize,
        /// How many it must hold.
        expected: usize,
    },
    /// The index count is not a multiple of three.
    IndexCount(usize),
    /// An index names a vertex that does not exist.
    IndexOutOfRange {
        /// Where in `indices` it sits.
        at: usize,
        /// The offending value.
        index: u32,
    },
    /// Joints and weights must be present together.
    SkinStreamsDisagree,
    /// A submesh reaches past the end of `indices` or is not whole triangles.
    Submesh(usize),
}

impl core::fmt::Display for MeshDataError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match *self {
            Self::StreamLength {
                stream,
                found,
                expected,
            } => write!(
                f,
                "vertex stream `{stream}` holds {found} entries where the mesh has {expected} vertices"
            ),
            Self::IndexCount(count) => {
                write!(f, "{count} indices do not make whole triangles")
            }
            Self::IndexOutOfRange { at, index } => {
                write!(f, "index {index} at position {at} names no vertex")
            }
            Self::SkinStreamsDisagree => {
                f.write_str("joints and weights must both be present or both be absent")
            }
            Self::Submesh(which) => {
                write!(
                    f,
                    "submesh {which} does not cover whole triangles inside the index list"
                )
            }
        }
    }
}

impl std::error::Error for MeshDataError {}

impl MeshData {
    /// How many vertices the mesh holds.
    #[must_use]
    pub fn vertex_count(&self) -> usize {
        self.positions.len()
    }

    /// How many triangles the mesh holds.
    #[must_use]
    pub fn triangle_count(&self) -> usize {
        self.indices.len() / 3
    }

    /// Whether the mesh has nothing to draw.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.positions.is_empty() || self.indices.is_empty()
    }

    /// Whether the mesh carries joint indices and weights.
    #[must_use]
    pub fn is_skinned(&self) -> bool {
        !self.joints.is_empty() && !self.weights.is_empty()
    }

    /// The axis-aligned box around every position, as `(min, max)`, or
    /// `None` for a mesh with no vertices.
    #[must_use]
    pub fn bounds(&self) -> Option<([f32; 3], [f32; 3])> {
        let mut positions = self.positions.iter();
        let first = *positions.next()?;
        let mut low = first;
        let mut high = first;
        for position in positions {
            for axis in 0..3 {
                low[axis] = low[axis].min(position[axis]);
                high[axis] = high[axis].max(position[axis]);
            }
        }
        Some((low, high))
    }

    /// The material runs to draw: the stated ones, or a single run over
    /// the whole index list when none are stated.
    #[must_use]
    pub fn runs(&self) -> Vec<Submesh> {
        if self.submeshes.is_empty() {
            vec![Submesh {
                first_index: 0,
                index_count: u32::try_from(self.indices.len()).unwrap_or(u32::MAX),
                material: 0,
            }]
        } else {
            self.submeshes.clone()
        }
    }

    /// The same runs as [`MeshData::runs`], one at a time and without
    /// allocating: the form to use in a loop that runs every frame.
    pub fn runs_iter(&self) -> impl Iterator<Item = Submesh> + '_ {
        let whole = self.submeshes.is_empty().then(|| Submesh {
            first_index: 0,
            index_count: u32::try_from(self.indices.len()).unwrap_or(u32::MAX),
            material: 0,
        });
        whole.into_iter().chain(self.submeshes.iter().copied())
    }

    /// Checks every rule the type's documentation states.
    ///
    /// A submesh must cover whole triangles of the index list: it starts
    /// on a triangle boundary, holds a multiple of three indices and
    /// ends inside the list. Operations that work triangle by triangle
    /// over the whole list (re-winding a mirrored mesh, splitting
    /// vertices for flat shading) rely on every run starting on one.
    ///
    /// # Errors
    ///
    /// The first rule the mesh breaks.
    pub fn validate(&self) -> Result<(), MeshDataError> {
        let expected = self.positions.len();
        let streams: [(&'static str, usize); 7] = [
            ("normals", self.normals.len()),
            ("tangents", self.tangents.len()),
            ("uv0", self.uv0.len()),
            ("uv1", self.uv1.len()),
            ("colors", self.colors.len()),
            ("joints", self.joints.len()),
            ("weights", self.weights.len()),
        ];
        for (stream, found) in streams {
            if found != 0 && found != expected {
                return Err(MeshDataError::StreamLength {
                    stream,
                    found,
                    expected,
                });
            }
        }
        if self.joints.is_empty() != self.weights.is_empty() {
            return Err(MeshDataError::SkinStreamsDisagree);
        }
        if !self.indices.len().is_multiple_of(3) {
            return Err(MeshDataError::IndexCount(self.indices.len()));
        }
        for (at, &index) in self.indices.iter().enumerate() {
            if index as usize >= expected {
                return Err(MeshDataError::IndexOutOfRange { at, index });
            }
        }
        for (which, run) in self.submeshes.iter().enumerate() {
            let end = u64::from(run.first_index) + u64::from(run.index_count);
            if !run.first_index.is_multiple_of(3)
                || !run.index_count.is_multiple_of(3)
                || end > self.indices.len() as u64
            {
                return Err(MeshDataError::Submesh(which));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn triangle() -> MeshData {
        MeshData {
            positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 2.0, 0.0]],
            indices: vec![0, 1, 2],
            ..MeshData::default()
        }
    }

    #[test]
    fn a_bare_triangle_is_valid_and_bounded() {
        let mesh = triangle();
        assert_eq!(mesh.validate(), Ok(()));
        assert_eq!(mesh.bounds(), Some(([0.0, 0.0, 0.0], [1.0, 2.0, 0.0])));
        assert_eq!(mesh.runs().len(), 1);
        assert_eq!(mesh.runs()[0].index_count, 3);
    }

    #[test]
    fn a_run_must_start_and_end_on_a_triangle() {
        let mut mesh = triangle();
        mesh.indices = vec![0, 1, 2, 0, 2, 1];
        let run = |first_index, index_count| Submesh {
            first_index,
            index_count,
            material: 0,
        };
        mesh.submeshes = vec![run(0, 3), run(3, 3)];
        assert_eq!(mesh.validate(), Ok(()));
        assert_eq!(mesh.runs_iter().collect::<Vec<_>>(), mesh.runs());
        mesh.submeshes = vec![run(1, 3)];
        assert_eq!(mesh.validate(), Err(MeshDataError::Submesh(0)));
        mesh.submeshes = vec![run(0, 3), run(u32::MAX - 2, 3)];
        assert_eq!(mesh.validate(), Err(MeshDataError::Submesh(1)));
        mesh.submeshes.clear();
        assert_eq!(mesh.runs_iter().count(), 1);
    }

    #[test]
    fn a_short_stream_and_a_stray_index_are_refused() {
        let mut mesh = triangle();
        mesh.normals = vec![[0.0, 0.0, 1.0]];
        assert!(matches!(
            mesh.validate(),
            Err(MeshDataError::StreamLength {
                stream: "normals",
                ..
            })
        ));
        let mut mesh = triangle();
        mesh.indices = vec![0, 1, 3];
        assert_eq!(
            mesh.validate(),
            Err(MeshDataError::IndexOutOfRange { at: 2, index: 3 })
        );
    }
}
