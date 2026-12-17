//! The joint hierarchy, its rest pose, masks over it, and the pose buffers
//! that animation writes into.

use std::collections::BTreeSet;

use renew_fixed::{Fixed, Transform3, Vec3};

use crate::error::AnimError;
use renew_fixed::Affine3;

use crate::math::{self, Fnv, Trs};

/// Stored parent index of a root joint.
const NO_PARENT: u16 = u16::MAX;

/// A named attachment point on a joint: where a weapon, a prop or an effect
/// is parented.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Socket {
    /// The socket's name, unique within its skeleton.
    pub name: String,
    /// The joint the socket follows.
    pub joint: usize,
    /// The socket's transform in that joint's space.
    pub offset: Trs,
}

/// Builds a [`Skeleton`] joint by joint.
///
/// A joint's parent must be added before it, which is what guarantees the
/// parent-before-child order every loop in this crate relies on.
#[derive(Clone, Debug, Default)]
pub struct SkeletonBuilder {
    names: Vec<String>,
    parents: Vec<u16>,
    rest: Vec<Trs>,
    inverse_bind: Vec<Option<Affine3>>,
    sockets: Vec<Socket>,
    /// The names taken, so that a duplicate is found in `log n`.
    joint_names: BTreeSet<String>,
    socket_names: BTreeSet<String>,
}

impl SkeletonBuilder {
    /// An empty builder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a joint and returns its index.
    ///
    /// # Errors
    ///
    /// If the name is taken, the parent has not been added, or the skeleton
    /// is full.
    pub fn joint(
        &mut self,
        name: &str,
        parent: Option<usize>,
        rest: Trs,
    ) -> Result<usize, AnimError> {
        let index = self.names.len();
        let stored = u16::try_from(index).map_err(|_| AnimError::TooManyJoints)?;
        if stored == NO_PARENT {
            return Err(AnimError::TooManyJoints);
        }
        if self.joint_names.contains(name) {
            return Err(AnimError::DuplicateName(name.to_owned()));
        }
        let parent = match parent {
            None => NO_PARENT,
            Some(p) if p < index => u16::try_from(p).map_err(|_| AnimError::TooManyJoints)?,
            Some(p) => {
                return Err(AnimError::JointOutOfRange {
                    joint: p,
                    count: index,
                });
            }
        };
        self.joint_names.insert(name.to_owned());
        self.names.push(name.to_owned());
        self.parents.push(parent);
        self.rest.push(rest);
        self.inverse_bind.push(None);
        Ok(index)
    }

    /// [`Self::joint`] from importer data: translation `[x, y, z]`, rotation
    /// `[x, y, z, w]`, scale `[x, y, z]`.
    ///
    /// # Errors
    ///
    /// As [`Self::joint`].
    pub fn joint_f32(
        &mut self,
        name: &str,
        parent: Option<usize>,
        translation: [f32; 3],
        rotation: [f32; 4],
        scale: [f32; 3],
    ) -> Result<usize, AnimError> {
        self.joint(name, parent, Trs::from_f32(translation, rotation, scale))
    }

    /// Supplies a joint's inverse bind matrix (mesh space to joint space).
    /// Joints without one get the inverse of their model-space rest matrix.
    ///
    /// # Errors
    ///
    /// If the joint does not exist.
    pub fn inverse_bind(&mut self, joint: usize, matrix: Affine3) -> Result<(), AnimError> {
        let count = self.names.len();
        let slot = self
            .inverse_bind
            .get_mut(joint)
            .ok_or(AnimError::JointOutOfRange { joint, count })?;
        *slot = Some(matrix);
        Ok(())
    }

    /// [`Self::inverse_bind`] from a column-major 4×4 matrix.
    ///
    /// # Errors
    ///
    /// If the joint does not exist.
    pub fn inverse_bind_f32(&mut self, joint: usize, matrix: &[f32; 16]) -> Result<(), AnimError> {
        self.inverse_bind(joint, Affine3::from_cols_f32(matrix))
    }

    /// Adds an attachment socket and returns its index.
    ///
    /// # Errors
    ///
    /// If the joint does not exist or the name is taken.
    pub fn socket(&mut self, name: &str, joint: usize, offset: Trs) -> Result<usize, AnimError> {
        if joint >= self.names.len() {
            return Err(AnimError::JointOutOfRange {
                joint,
                count: self.names.len(),
            });
        }
        if self.socket_names.contains(name) {
            return Err(AnimError::DuplicateName(name.to_owned()));
        }
        self.socket_names.insert(name.to_owned());
        self.sockets.push(Socket {
            name: name.to_owned(),
            joint,
            offset,
        });
        Ok(self.sockets.len() - 1)
    }

    /// Finishes the skeleton.
    ///
    /// # Errors
    ///
    /// If a joint without a supplied inverse bind matrix has a rest pose
    /// that cannot be inverted (a zero scale somewhere above it).
    pub fn build(self) -> Result<Skeleton, AnimError> {
        let count = self.names.len();
        let mut model: Vec<Affine3> = Vec::with_capacity(count);
        let mut inverse_bind = Vec::with_capacity(count);
        for (joint, local) in self.rest.iter().enumerate() {
            let parent = self.parents[joint];
            let m = if parent == NO_PARENT {
                math::affine_from_trs(local)
            } else {
                math::affine_mul_trs(&model[usize::from(parent)], local)
            };
            model.push(m);
            let inverse = match self.inverse_bind[joint] {
                Some(supplied) => supplied,
                None => m.inverse().ok_or(AnimError::SingularBind { joint })?,
            };
            inverse_bind.push(inverse);
        }
        let mut by_name: Vec<u16> = (0..count).filter_map(|j| u16::try_from(j).ok()).collect();
        by_name.sort_by(|a, b| self.names[usize::from(*a)].cmp(&self.names[usize::from(*b)]));
        Ok(Skeleton {
            names: self.names,
            parents: self.parents,
            rest: self.rest,
            inverse_bind,
            by_name,
            sockets: self.sockets,
        })
    }
}

/// A joint hierarchy in parent-before-child order, with its rest pose,
/// inverse bind matrices and attachment sockets. Immutable once built and
/// shared by every character that uses it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skeleton {
    names: Vec<String>,
    parents: Vec<u16>,
    rest: Vec<Trs>,
    inverse_bind: Vec<Affine3>,
    by_name: Vec<u16>,
    sockets: Vec<Socket>,
}

impl Skeleton {
    /// Number of joints.
    #[must_use]
    pub fn joint_count(&self) -> usize {
        self.names.len()
    }

    /// A joint's name. Empty for an index out of range.
    #[must_use]
    pub fn name(&self, joint: usize) -> &str {
        self.names.get(joint).map_or("", String::as_str)
    }

    /// A joint's parent, or `None` for a root (or an index out of range).
    #[must_use]
    #[inline]
    pub fn parent(&self, joint: usize) -> Option<usize> {
        match self.parents.get(joint) {
            Some(&p) if p != NO_PARENT => Some(usize::from(p)),
            _ => None,
        }
    }

    /// The joint with this name.
    #[must_use]
    pub fn find(&self, name: &str) -> Option<usize> {
        self.by_name
            .binary_search_by(|j| self.names[usize::from(*j)].as_str().cmp(name))
            .ok()
            .map(|i| usize::from(self.by_name[i]))
    }

    /// A joint's rest transform relative to its parent.
    #[must_use]
    pub fn rest(&self, joint: usize) -> &Trs {
        self.rest.get(joint).unwrap_or(&Trs::IDENTITY)
    }

    /// Every joint's rest transform, in joint order.
    #[must_use]
    pub fn rest_pose(&self) -> &[Trs] {
        &self.rest
    }

    /// A joint's inverse bind matrix: mesh space to joint space at bind time.
    #[must_use]
    pub fn inverse_bind(&self, joint: usize) -> &Affine3 {
        self.inverse_bind.get(joint).unwrap_or(&Affine3::IDENTITY)
    }

    /// The direct children of a joint, in joint order.
    pub fn children(&self, joint: usize) -> impl Iterator<Item = usize> + '_ {
        let from = joint.saturating_add(1).min(self.parents.len());
        self.parents[from..]
            .iter()
            .enumerate()
            .filter(move |(_, p)| usize::from(**p) == joint)
            .map(move |(i, _)| from + i)
    }

    /// Whether `joint` is `ancestor` or lies below it.
    #[must_use]
    pub fn is_descendant(&self, joint: usize, ancestor: usize) -> bool {
        let mut at = Some(joint);
        while let Some(j) = at {
            if j == ancestor {
                return true;
            }
            if j < ancestor {
                return false;
            }
            at = self.parent(j);
        }
        false
    }

    /// Number of attachment sockets.
    #[must_use]
    pub fn socket_count(&self) -> usize {
        self.sockets.len()
    }

    /// A socket by index.
    #[must_use]
    pub fn socket(&self, index: usize) -> Option<&Socket> {
        self.sockets.get(index)
    }

    /// The index of the socket with this name.
    #[must_use]
    pub fn find_socket(&self, name: &str) -> Option<usize> {
        self.sockets.iter().position(|s| s.name == name)
    }

    /// The stored parent indices, for the crate's own loops.
    #[inline]
    pub(crate) fn parents_raw(&self) -> &[u16] {
        &self.parents
    }

    /// FNV-1a over the hierarchy, names, rest pose, inverse binds and sockets.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut h = Fnv::new();
        h.usize(self.names.len());
        for j in 0..self.names.len() {
            h.str(&self.names[j]);
            h.u32(u32::from(self.parents[j]));
            h.trs(&self.rest[j]);
            for c in self.inverse_bind[j].linear.cols {
                h.vec3(c);
            }
            h.vec3(self.inverse_bind[j].translation);
        }
        h.usize(self.sockets.len());
        for s in &self.sockets {
            h.str(&s.name);
            h.usize(s.joint);
            h.trs(&s.offset);
        }
        h.finish()
    }
}

/// A mask weight: clamped into `0..=1`.
fn unit(weight: Fixed) -> Fixed {
    weight.max(Fixed::ZERO).min(Fixed::ONE)
}

/// Whether a stored parent index is "no parent".
#[inline]
pub(crate) fn is_root(parent: u16) -> bool {
    parent == NO_PARENT
}

/// A weight in `0..=1` per joint: which part of a skeleton an operation
/// touches, and how strongly. Every weight written is clamped into
/// `0..=1`, so a mask can always be read as a fraction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JointMask {
    weights: Vec<Fixed>,
}

impl JointMask {
    /// A mask that selects nothing.
    #[must_use]
    pub fn none(skeleton: &Skeleton) -> Self {
        Self {
            weights: vec![Fixed::ZERO; skeleton.joint_count()],
        }
    }

    /// A mask that selects every joint fully.
    #[must_use]
    pub fn all(skeleton: &Skeleton) -> Self {
        Self {
            weights: vec![Fixed::ONE; skeleton.joint_count()],
        }
    }

    /// A mask from explicit weights, one per joint, each clamped into
    /// `0..=1`.
    #[must_use]
    pub fn from_weights(mut weights: Vec<Fixed>) -> Self {
        for w in &mut weights {
            *w = unit(*w);
        }
        Self { weights }
    }

    /// A mask selecting `root` and everything below it with `weight`.
    #[must_use]
    pub fn subtree(skeleton: &Skeleton, root: usize, weight: Fixed) -> Self {
        let mut mask = Self::none(skeleton);
        mask.set_subtree(skeleton, root, weight);
        mask
    }

    /// Sets one joint's weight, clamped into `0..=1`. Out-of-range joints
    /// are ignored.
    pub fn set(&mut self, joint: usize, weight: Fixed) {
        if let Some(w) = self.weights.get_mut(joint) {
            *w = unit(weight);
        }
    }

    /// Sets the weight of `root` and every joint below it, clamped into
    /// `0..=1`.
    pub fn set_subtree(&mut self, skeleton: &Skeleton, root: usize, weight: Fixed) {
        let weight = unit(weight);
        for joint in root..self.weights.len().min(skeleton.joint_count()) {
            if skeleton.is_descendant(joint, root) {
                self.weights[joint] = weight;
            }
        }
    }

    /// Sets the weight of the joints from `tip` up to and including
    /// `ancestor`, clamped into `0..=1`. Does nothing if `ancestor` is not
    /// above `tip`.
    pub fn set_chain(&mut self, skeleton: &Skeleton, tip: usize, ancestor: usize, weight: Fixed) {
        if !skeleton.is_descendant(tip, ancestor) {
            return;
        }
        let mut at = Some(tip);
        while let Some(j) = at {
            self.set(j, weight);
            if j == ancestor {
                break;
            }
            at = skeleton.parent(j);
        }
    }

    /// Replaces every weight `w` with `1 - w`.
    pub fn invert(&mut self) {
        for w in &mut self.weights {
            *w = Fixed::ONE - *w;
        }
    }

    /// One joint's weight; zero for an index out of range.
    #[must_use]
    #[inline]
    pub fn weight(&self, joint: usize) -> Fixed {
        self.weights.get(joint).copied().unwrap_or(Fixed::ZERO)
    }

    /// All weights, in joint order.
    #[must_use]
    pub fn weights(&self) -> &[Fixed] {
        &self.weights
    }
}

/// A local transform per joint: what clips sample into and blends combine.
/// The caller owns it and reuses it every tick.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Pose {
    joints: Vec<Trs>,
}

impl Pose {
    /// A pose of identity transforms.
    #[must_use]
    pub fn new(joint_count: usize) -> Self {
        Self {
            joints: vec![Trs::IDENTITY; joint_count],
        }
    }

    /// A copy of a skeleton's rest pose.
    #[must_use]
    pub fn from_rest(skeleton: &Skeleton) -> Self {
        Self {
            joints: skeleton.rest_pose().to_vec(),
        }
    }

    /// Number of joints.
    #[must_use]
    pub fn len(&self) -> usize {
        self.joints.len()
    }

    /// Whether the pose has no joints.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.joints.is_empty()
    }

    /// Overwrites every joint with the skeleton's rest transform, resizing
    /// if the joint count differs.
    pub fn reset_to_rest(&mut self, skeleton: &Skeleton) {
        self.joints.clear();
        self.joints.extend_from_slice(skeleton.rest_pose());
    }

    /// Overwrites every joint with the identity: the starting point for
    /// sampling an additive clip.
    pub fn reset_to_identity(&mut self) {
        self.joints.fill(Trs::IDENTITY);
    }

    /// Changes the joint count, filling new joints with the identity.
    pub fn resize(&mut self, joint_count: usize) {
        self.joints.resize(joint_count, Trs::IDENTITY);
    }

    /// The local transforms, in joint order.
    #[must_use]
    #[inline]
    pub fn joints(&self) -> &[Trs] {
        &self.joints
    }

    /// The local transforms, mutably.
    #[must_use]
    #[inline]
    pub fn joints_mut(&mut self) -> &mut [Trs] {
        &mut self.joints
    }

    /// Copies another pose, resizing if needed. Does not allocate when the
    /// joint counts already match.
    pub fn copy_from(&mut self, other: &Pose) {
        self.joints.clear();
        self.joints.extend_from_slice(&other.joints);
    }

    /// FNV-1a over every joint's transform, in joint order.
    #[must_use]
    pub fn digest(&self) -> u64 {
        let mut h = Fnv::new();
        h.usize(self.joints.len());
        for j in &self.joints {
            h.trs(j);
        }
        h.finish()
    }
}

/// A model-space matrix per joint, computed from a [`Pose`].
///
/// This is what a renderer consumes: either one matrix per joint for meshes
/// parented rigidly to joints, or a skinning palette.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct ModelPose {
    joints: Vec<Affine3>,
}

impl ModelPose {
    /// A buffer of identity matrices.
    #[must_use]
    pub fn new(joint_count: usize) -> Self {
        Self {
            joints: vec![Affine3::IDENTITY; joint_count],
        }
    }

    /// Number of joints.
    #[must_use]
    pub fn len(&self) -> usize {
        self.joints.len()
    }

    /// Whether the buffer has no joints.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.joints.is_empty()
    }

    /// Converts local transforms to model space: each joint's matrix is its
    /// parent's times its own.
    /// Joints the pose does not cover keep the matrices they had.
    pub fn compute(&mut self, skeleton: &Skeleton, pose: &Pose) {
        self.joints
            .resize(skeleton.joint_count(), Affine3::IDENTITY);
        self.update_from(skeleton, pose, 0);
    }

    /// Recomputes joints `first..`, trusting the matrices before `first`.
    /// The cheap way to refresh after editing one joint's local transform:
    /// everything it can affect has a higher index.
    pub fn update_from(&mut self, skeleton: &Skeleton, pose: &Pose, first: usize) {
        self.update_range(skeleton, pose, first, usize::MAX);
    }

    /// Recomputes joints `first..end`, trusting the matrices before `first`.
    pub fn update_range(&mut self, skeleton: &Skeleton, pose: &Pose, first: usize, end: usize) {
        let parents = skeleton.parents_raw();
        let locals = pose.joints();
        let count = self.joints.len().min(parents.len()).min(locals.len());
        for joint in first..count.min(end) {
            let parent = parents[joint];
            self.joints[joint] = if is_root(parent) {
                math::affine_from_trs(&locals[joint])
            } else {
                math::affine_mul_trs(&self.joints[usize::from(parent)], &locals[joint])
            };
        }
    }

    /// A joint's model-space matrix. Identity for an index out of range.
    #[must_use]
    #[inline]
    pub fn joint(&self, joint: usize) -> &Affine3 {
        self.joints.get(joint).unwrap_or(&Affine3::IDENTITY)
    }

    /// Every joint's model-space matrix.
    #[must_use]
    pub fn joints(&self) -> &[Affine3] {
        &self.joints
    }

    /// Every joint's model-space matrix, mutably, for callers that place
    /// joints themselves.
    #[must_use]
    pub fn joints_mut(&mut self) -> &mut [Affine3] {
        &mut self.joints
    }

    /// A joint's model-space position.
    #[must_use]
    #[inline]
    pub fn position(&self, joint: usize) -> Vec3 {
        self.joint(joint).translation
    }

    /// A joint's model-space position and rotation, with scale dropped.
    #[must_use]
    pub fn rigid(&self, joint: usize) -> Transform3 {
        self.joint(joint).to_transform()
    }

    /// A joint's model-space matrix as a column-major 4×4: the transform of
    /// a mesh parented to that joint.
    #[must_use]
    pub fn matrix_f32(&self, joint: usize) -> [f32; 16] {
        self.joint(joint).to_cols_f32()
    }

    /// Every joint's model-space matrix as column-major 4×4s. Writes as many
    /// as fit in `out`.
    pub fn matrices_f32(&self, out: &mut [[f32; 16]]) {
        for (dst, m) in out.iter_mut().zip(&self.joints) {
            *dst = m.to_cols_f32();
        }
    }

    /// The skinning palette: each joint's model matrix times its inverse
    /// bind matrix, as column-major 4×4s. Writes as many as fit in `out`.
    pub fn palette(&self, skeleton: &Skeleton, out: &mut [[f32; 16]]) {
        for (joint, (dst, m)) in out.iter_mut().zip(&self.joints).enumerate() {
            *dst = math::affine_mul(m, skeleton.inverse_bind(joint)).to_cols_f32();
        }
    }

    /// A socket's model-space matrix, or `None` if the socket does not exist.
    #[must_use]
    pub fn socket(&self, skeleton: &Skeleton, socket: usize) -> Option<Affine3> {
        let s = skeleton.socket(socket)?;
        Some(math::affine_mul(
            self.joint(s.joint),
            &math::affine_from_trs(&s.offset),
        ))
    }

    /// A socket's model-space position and rotation, with scale dropped.
    #[must_use]
    pub fn socket_rigid(&self, skeleton: &Skeleton, socket: usize) -> Option<Transform3> {
        self.socket(skeleton, socket).map(|m| m.to_transform())
    }
}

/// The model-space rotation of a joint, composed from local rotations up the
/// chain. Scale does not enter it.
#[must_use]
pub(crate) fn model_rotation(
    skeleton: &Skeleton,
    pose: &Pose,
    joint: Option<usize>,
) -> renew_fixed::Quat {
    let mut rotation = renew_fixed::Quat::IDENTITY;
    let mut at = joint;
    while let Some(j) = at {
        if let Some(local) = pose.joints().get(j) {
            rotation = crate::math::quat_mul(local.rotation, rotation);
        }
        at = skeleton.parent(j);
    }
    rotation
}

impl ModelPose {
    /// The skinning palette as 3×4 matrices: the top three rows of each
    /// 4×4, row by row (`[m00, m01, m02, tx, m10, …]`). A quarter smaller to
    /// upload, for shaders that rebuild the last row themselves. Writes as
    /// many as fit in `out`.
    pub fn palette_3x4(&self, skeleton: &Skeleton, out: &mut [[f32; 12]]) {
        for (joint, (dst, m)) in out.iter_mut().zip(&self.joints).enumerate() {
            let skin = math::affine_mul(m, skeleton.inverse_bind(joint));
            let [a, b, c] = skin.linear.cols;
            let t = skin.translation;
            *dst = [
                a.x.to_f32(),
                b.x.to_f32(),
                c.x.to_f32(),
                t.x.to_f32(),
                a.y.to_f32(),
                b.y.to_f32(),
                c.y.to_f32(),
                t.y.to_f32(),
                a.z.to_f32(),
                b.z.to_f32(),
                c.z.to_f32(),
                t.z.to_f32(),
            ];
        }
    }

    /// The smallest axis-aligned box around every joint position, as
    /// `(min, max)` in model space; `None` for an empty pose. Grow it by
    /// the mesh's reach beyond its joints to get a culling bound that
    /// follows the animation.
    #[must_use]
    pub fn bounds(&self) -> Option<(Vec3, Vec3)> {
        let first = self.joints.first()?.translation;
        Some(self.joints.iter().fold((first, first), |(lo, hi), m| {
            (
                lo.component_min(m.translation),
                hi.component_max(m.translation),
            )
        }))
    }
}

impl Skeleton {
    /// Assembles a skeleton from parts that have already been validated.
    pub(crate) fn from_parts(
        names: Vec<String>,
        parents: Vec<u16>,
        rest: Vec<Trs>,
        inverse_bind: Vec<Affine3>,
        sockets: Vec<Socket>,
    ) -> Self {
        let mut by_name: Vec<u16> = (0..names.len())
            .filter_map(|j| u16::try_from(j).ok())
            .collect();
        by_name.sort_by(|a, b| names[usize::from(*a)].cmp(&names[usize::from(*b)]));
        Self {
            names,
            parents,
            rest,
            inverse_bind,
            by_name,
            sockets,
        }
    }

    /// The sockets, in the order they were added.
    #[must_use]
    pub fn sockets(&self) -> &[Socket] {
        &self.sockets
    }
}

/// The stored parent value that means "root".
pub(crate) const ROOT: u16 = NO_PARENT;

impl JointMask {
    /// Like [`Self::set_subtree`], but with a soft edge: weights rise from
    /// `1 / (levels + 1)` at `root` to one `levels` joints below it, so a
    /// layer fades in along the spine instead of starting at a seam.
    pub fn set_subtree_feathered(&mut self, skeleton: &Skeleton, root: usize, levels: u32) {
        let full = Fixed::from_int(i32::try_from(levels).unwrap_or(i32::MAX)) + Fixed::ONE;
        for joint in root..self.weights.len().min(skeleton.joint_count()) {
            // Depth below the root, or nothing if the joint is elsewhere.
            let mut depth = 0i32;
            let mut at = Some(joint);
            let mut inside = false;
            while let Some(j) = at {
                if j == root {
                    inside = true;
                    break;
                }
                if j < root {
                    break;
                }
                depth = depth.saturating_add(1);
                at = skeleton.parent(j);
            }
            if inside {
                let step = Fixed::from_int(depth) + Fixed::ONE;
                self.weights[joint] = (step / full).min(Fixed::ONE);
            }
        }
    }
}

impl ModelPose {
    /// Writes each joint's model-space velocity in metres per second: how
    /// far it moved since `previous`, over `dt`. Zero when `dt` is not
    /// positive. What a physically driven body needs to follow animation
    /// without lagging behind it.
    pub fn velocities(&self, previous: &ModelPose, dt: Fixed, out: &mut [Vec3]) {
        for (v, (now, before)) in out.iter_mut().zip(self.joints.iter().zip(&previous.joints)) {
            *v = if dt > Fixed::ZERO {
                (now.translation - before.translation) / dt
            } else {
                Vec3::ZERO
            };
        }
    }
}

impl Skeleton {
    /// Fills `out` with the joints from `root` down to `tip`, root first:
    /// the chain the IK solvers take. Returns false (and leaves `out`
    /// empty) if `tip` is not `root` or below it.
    pub fn chain(&self, root: usize, tip: usize, out: &mut Vec<usize>) -> bool {
        out.clear();
        if !self.is_descendant(tip, root) {
            return false;
        }
        let mut at = Some(tip);
        while let Some(joint) = at {
            out.push(joint);
            if joint == root {
                break;
            }
            at = self.parent(joint);
        }
        out.reverse();
        true
    }
}
